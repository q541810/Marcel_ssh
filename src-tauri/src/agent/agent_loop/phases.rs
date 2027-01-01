//! 各阶段只决定继续或返回结局，最终事件由 manager 在写完回合后发送。
//! - `prepare_turn`：回合准备；
//! - `resolve_summarizer_manager`：压缩模型解析；
//! - `request_round_reply`：单轮 LLM 请求（取消检查 → 工具门控 →
//!   压力压缩 → 流式请求 → 用量记账 → 错误/溢出处置）；
//! - `finish_text_reply`：无工具调用回复的处置与自然结束守卫；
//! - `persist_assistant_tool_calls`：工具轮 assistant 持久化；

use std::collections::{HashMap, HashSet};
use tauri::AppHandle;
use tokio::sync::mpsc;

use super::{
    build_job_settlement_notice, classify_text_reply, forward_compaction_event, is_task_cancelled,
    round_context_snapshot, PersistedAssistantToolCall, TextReply, EMPTY_REPLY_MAX_RETRIES,
    EMPTY_REPLY_NUDGE,
};
use crate::agent::completion::LoopOutcome;
use crate::agent::conversation::ConversationDb;
use crate::agent::conversation_persister::{ConversationPersister, PromptOrigin, ROLE_NOTICE};
use crate::agent::plan_handler::{
    build_plan_context, is_plan_context_message, plan_finish_reminder,
};
use crate::agent::thinking_filter::{filter_thinking_tags, ThinkingFilterState};
use crate::agent::tools::hand_back::HandBack;
use crate::config::settings::AgentModeSettings;
use crate::emit_event;
use crate::error::AppError;
use crate::llm::manager::LlmManager;
use crate::llm::provider::{LlmMessage, ToolCall};
use crate::llm::streaming::{AttemptUsage, StreamEvent};
use crate::AppState;

// —— LLM delta 微批（`request_round_reply` 的 forwarder 用）───────────────
// 模型输出快时每个几字节的 delta 一次 emit，是每秒上百次的 IPC/序列化开销；
// 同类连续 delta 攒一个窗口合成一条。批次首片立即发保首字上屏；异类 delta /
// 非 delta 事件先 flush 再发，顺序语义不变。

/// delta 合批窗口（首片立即发后，窗口内到达的同类 delta 合成一条）。
const DELTA_BATCH_WINDOW: std::time::Duration = std::time::Duration::from_millis(25);

/// 工具卡靠 Start 和最终结果配对。只有本轮实际开放且能唯一识别的调用
/// 才能预览流式参数，避免被禁止的可交互内容在正式派发前短暂展示。
fn forward_tool_preview(
    event: &StreamEvent,
    visible: &HashSet<String>,
    started: &mut HashMap<String, bool>,
) -> bool {
    match event {
        StreamEvent::ToolCallStart { id, name } => {
            started
                .entry(id.clone())
                .and_modify(|allowed| *allowed = false)
                .or_insert_with(|| !id.is_empty() && visible.contains(name));
        }
        StreamEvent::ToolCallDelta { id, .. } => return started.get(id) == Some(&true),
        StreamEvent::Retrying { .. } => started.clear(),
        _ => {}
    }
    true
}

/// 工具卡开始时，前端会提交并关闭前一段正文。加工开启时只在模型成功后，
/// 按「最终正文 → 同轮工具占位」交付一次。参数由审批和工具结果提供，
/// 不能在派发前把完整的交互内容当作流式预览重放。
fn emit_transformed_reply(reply: &LlmMessage, mut send: impl FnMut(StreamEvent)) {
    if !reply.content.trim().is_empty() {
        send(StreamEvent::TextDelta {
            text: reply.content.clone(),
        });
    }
    if reply.finish_reason.as_deref() == Some("length") {
        return;
    }
    for call in reply.tool_calls.iter().flatten() {
        send(StreamEvent::ToolCallStart {
            id: call.id.clone(),
            name: call.name.clone(),
        });
    }
}

fn defer_stream_event(event: &StreamEvent) -> bool {
    matches!(
        event,
        StreamEvent::TextDelta { .. }
            | StreamEvent::ToolCallStart { .. }
            | StreamEvent::ToolCallDelta { .. }
    )
}

/// 攒在批里的同类 delta（三类各自合并，互不粘连）。
enum PendingDelta {
    Text(String),
    Thinking(String),
    ToolArguments { id: String, arguments: String },
}

impl PendingDelta {
    fn variant_matches(&self, other: &PendingDelta) -> bool {
        match (self, other) {
            (PendingDelta::Text(_), PendingDelta::Text(_)) => true,
            (PendingDelta::Thinking(_), PendingDelta::Thinking(_)) => true,
            (
                PendingDelta::ToolArguments { id: a, .. },
                PendingDelta::ToolArguments { id: b, .. },
            ) => a == b,
            _ => false,
        }
    }

    fn into_event(self) -> StreamEvent {
        match self {
            PendingDelta::Text(text) => StreamEvent::TextDelta { text },
            PendingDelta::Thinking(text) => StreamEvent::ThinkingDelta { text },
            PendingDelta::ToolArguments { id, arguments } => StreamEvent::ToolCallDelta {
                id,
                arguments_delta: arguments,
            },
        }
    }
}

/// 把一批攒下的 delta 合成一条事件发出（空批不发）。
fn flush_delta_batch(
    app: &AppHandle,
    event_name: &str,
    pending: Option<PendingDelta>,
    deadline: &mut Option<tokio::time::Instant>,
) {
    *deadline = None;
    if let Some(delta) = pending {
        emit_event(app, event_name, delta.into_event());
    }
}

/// 收进一个 delta：空闲首片立即发并开窗；窗口内的同类追加进批；异类先交出
/// 当前批、新 delta 立即发并重开窗。返回新的批状态。
fn push_delta(
    app: &AppHandle,
    event_name: &str,
    pending: Option<PendingDelta>,
    next: PendingDelta,
    deadline: &mut Option<tokio::time::Instant>,
) -> Option<PendingDelta> {
    match pending {
        None => {
            if deadline.is_some() {
                // 首片刚发过、窗口仍开着：进批等窗口到期合并。
                Some(next)
            } else {
                emit_event(app, event_name, next.into_event());
                *deadline = Some(tokio::time::Instant::now() + DELTA_BATCH_WINDOW);
                None
            }
        }
        Some(current) => {
            if current.variant_matches(&next) {
                match (current, next) {
                    (PendingDelta::Text(mut a), PendingDelta::Text(b)) => {
                        a.push_str(&b);
                        Some(PendingDelta::Text(a))
                    }
                    (PendingDelta::Thinking(mut a), PendingDelta::Thinking(b)) => {
                        a.push_str(&b);
                        Some(PendingDelta::Thinking(a))
                    }
                    (
                        PendingDelta::ToolArguments { id, mut arguments },
                        PendingDelta::ToolArguments {
                            id: _,
                            arguments: more,
                        },
                    ) => {
                        arguments.push_str(&more);
                        Some(PendingDelta::ToolArguments { id, arguments })
                    }
                    // variant_matches 已保证同型；这里只是让编译器核对穷尽。
                    _ => unreachable!("variant_matches 与合并分支不一致"),
                }
            } else {
                // 异类边界（如正文转思维、并行工具调用交替）：先交出旧批再发新片。
                flush_delta_batch(app, event_name, Some(current), deadline);
                emit_event(app, event_name, next.into_event());
                *deadline = Some(tokio::time::Instant::now() + DELTA_BATCH_WINDOW);
                None
            }
        }
    }
}

/// select! 的定时臂：未开窗时永不算就绪。
async fn delta_batch_deadline_wait(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(d) => tokio::time::sleep_until(d).await,
        None => std::future::pending::<()>().await,
    }
}

/// 回合准备：唤醒轮标记、persister 构建、`db_id_known` 回填与
/// 回合锚点落库（原 `run_agent_loop` 开头段，原样搬出）。
///
/// 返回的第三个值是回合锚点行的 DB id（None = 没有可落的 user 行）——调用方
/// 拿它广播 `MessageSaved`，前端把刚发的那条 user/notice 消息对上库内身份。
pub(super) fn prepare_turn(
    conv_db: std::sync::Arc<ConversationDb>,
    conversation_id: &str,
    prompt_origin: PromptOrigin,
    user_input: Option<&serde_json::Value>,
    messages: &mut Vec<LlmMessage>,
    state: &AppState,
    task_id: &str,
) -> (ConversationPersister, bool, Option<String>) {
    // 唤醒轮：prompt 是系统替后台作业写的结算告知，不是用户打的字。
    let is_notice_turn = !prompt_origin.is_user_input();
    let persister = ConversationPersister::new(conv_db, conversation_id.to_string())
        .with_prompt_origin(prompt_origin);

    // history 由后端从有序快照投影：携带 dbId 的消息对前端 store 可见
    // （db_id_known=true，自动 pressure 压缩据此收缩到前端能找到的区间末条）。
    // 本回合锚点（begin_turn 刚落库的 user 行）紧随其后广播 messageSaved，
    // 前端同样拿得到 id——所以回填循环放在 begin_turn **之后**，锚点一并置
    // known；否则单回合长任务的整个可压区间都无已知锚点，pressure 压缩必跳过。
    // 回合锚点：落库 user 消息并把这一行标成 running（崩溃时它就是「没收尾」
    // 的持久证据）。行 id 记到任务上——收尾在 `manager::finalize_task` 里，
    // 那里只能从任务记录拿锚点。写失败/无 user 行 → None，本回合不记录状态。
    let turn_anchor_id = persister.begin_turn(messages, user_input);
    for m in &mut *messages {
        if m.db_id.is_some() {
            m.db_id_known = true;
        }
    }
    if let Some(anchor_id) = &turn_anchor_id {
        if let Some(task) = state.agent_tasks.write().get_mut(task_id) {
            task.turn_anchor_id = Some(anchor_id.clone());
        }
    }

    (persister, is_notice_turn, turn_anchor_id)
}

/// ── 上下文压缩（摘要）模型 ──
/// 显式「上下文压缩模型」槽位存在 → 压缩调用用该模型（用户选定优先）；
/// 否则压缩**复用主模型 manager**——主模型即本会话 agent 正在用的模型
/// （会话级记忆 > 全局最近使用），自动压缩天然「跟随会话模型」。
/// （原 `run_agent_loop` 内联块，原样搬出。）
pub(super) async fn resolve_summarizer_manager(
    state: &AppState,
    conversation_id: &str,
) -> Option<std::sync::Arc<LlmManager>> {
    let reg = state.settings.read().await.llm_registry.clone();
    if reg.slots.summarizer_model_id.is_empty() {
        None
    } else {
        match reg.resolve_model(&reg.slots.summarizer_model_id) {
            Ok(r) => match LlmManager::new(r.config) {
                Ok(m) => {
                    log::info!(
                        "上下文压缩使用独立模型: {}（会话 {}）",
                        m.config().model,
                        conversation_id
                    );
                    Some(std::sync::Arc::new(m))
                }
                Err(e) => {
                    log::warn!("上下文压缩独立模型创建失败，回落主模型: {}", e);
                    None
                }
            },
            Err(e) => {
                log::warn!("上下文压缩独立模型解析失败，回落主模型: {}", e);
                None
            }
        }
    }
}

/// 单轮请求后，处理回复、进入下一轮或结束整个任务。
pub(super) enum RoundOutcome {
    /// 拿到本轮 assistant 回复，继续处理。
    Reply(LlmMessage),
    /// 对应原回合内的 `continue`：跳过本轮余下步骤，进入下一轮。
    Continue,
    Stop(LoopOutcome),
}

/// 压缩和恢复本身会重建历史，只在这些边界替换旧快照。
pub(super) fn restore_plan_context(
    state: &AppState,
    task_id: &str,
    messages: &mut Vec<LlmMessage>,
) {
    messages.retain(|m| !is_plan_context_message(m));
    if let Some(snapshot) = build_plan_context(state, task_id, messages) {
        messages.push(LlmMessage::system(snapshot));
    }
}

/// 单轮 LLM 请求（原 `run_agent_loop` 回合体前半段，原样搬出）：
/// 取消检查 → 工具门控 → 压力压缩 → 上下文构成估算 →
/// 流式请求（含前端转发任务）→ 用量记账 → 响应处置（取消 / 溢出重试 / 失败）。
#[allow(clippy::too_many_arguments)]
pub(super) async fn request_round_reply(
    state: &AppState,
    history_images: &mut crate::agent::message_images::HistoryImages,
    app: &AppHandle,
    event_name: &str,
    task_id: &str,
    conversation_id: &str,
    messages: &mut Vec<LlmMessage>,
    task_tools: &mut crate::agent::manager::TaskTools,
    summary: &crate::agent::history_services::Summary<'_>,
    persister: &ConversationPersister,
    llm_manager: &std::sync::Arc<LlmManager>,
    mut cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    overflow_retries: &mut usize,
    pressure_anchor: &mut Option<u64>,
    is_notice_turn: &mut bool,
    is_subtask: bool,
    agent_settings: &AgentModeSettings,
    mode: &crate::agent::task::AgentMode,
    turn_anchor_id: Option<&str>,
    workflow: &crate::agent::hooks::workflow::WorkflowRound<'_>,
    model_routing: Option<&mut super::ModelRouting>,
) -> RoundOutcome {
    let hooks = workflow.hooks;
    if is_task_cancelled(state, task_id) {
        log::info!("Agent task {} cancelled, stopping loop", task_id);
        return RoundOutcome::Stop(LoopOutcome::Cancelled);
    }

    // 本轮该下发的工具清单：注册表是任务启动时全量构建、整任务共用的，而
    // "这个会话有没有读不到的东西"会随压缩在任务中途翻转（见
    // `tools::STATE_GATED_TOOLS`），所以每轮按当前状态过一遍门控。
    // 判据算不出来时按"宁可早给"给全量——少给一次工具会让模型失去一个它
    // 需要的能力，比多付一份说明严重得多。
    let mut tools = task_tools.tools_for_round(is_subtask, &persister.conv_db, conversation_id);

    // 0.5 运行时上下文治理（pressure 触发，对齐 DSH compaction）：
    //     估算 token 超窗口阈值（context_window × 0.8）时，先修剪旧工具结果，
    //     再对旧轮次做 LLM 摘要替换。压缩全过程经 on_event 实时发前端事件
    //     （开始即显示进行中卡片，摘要文本增量实时推送，可感知/可监视）。
    //     成功写入会话库后才通过事件通知前端更新视图。失败不阻断任务。
    let on_event = |ev: crate::agent::context::CompactionEvent| {
        forward_compaction_event(app, event_name, ev);
    };
    let run = crate::agent::context::compact_if_needed(
        messages,
        summary,
        tools,
        agent_settings.context_window,
        *pressure_anchor,
        crate::agent::context::CompactionTrigger::Pressure,
        cancel_rx,
        &on_event,
    )
    .await;
    if let Some(outcome) = &run.outcome {
        crate::memory::reflect::on_compacted(state, conversation_id);
        // 旧锚点代表压缩前的请求，不能再次用于判断是否需要压缩。
        *pressure_anchor = None;
        log::info!(
            "Agent {} compacted: {} messages, ~{} tokens",
            task_id,
            outcome.shadowed_messages,
            outcome.shadowed_tokens
        );
    }

    // 这次压缩刚给本会话造出归档段：同一次请求就该带上 read_history，不拖到
    // 下一轮——模型越早知道能回读原文，越不会去重跑已经不可复现的现场。
    if run.outcome.is_some() {
        restore_plan_context(state, task_id, messages);
        tools = task_tools.tools_for_round(is_subtask, &persister.conv_db, conversation_id);
    }

    // 在压缩结束后、请求发出前接纳插话。上一轮的输出、工具及其结果都已完整入库。
    let mut interjected = false;
    if !is_subtask {
        match crate::agent::interjection::deliver(
            state, app, event_name, task_id, messages, hooks, cancel_rx,
        )
        .await
        {
            Ok(true) => {
                *is_notice_turn = false;
                interjected = true;
            }
            Ok(false) => {}
            Err(outcome) => return RoundOutcome::Stop(outcome),
        }
    }

    // 先确定可用工具。纯流程步骤不用模型，不触发任何模型请求的正文授权。
    let request_mode = match hooks.request_mode(mode, tools, cancel_rx).await {
        Ok(request_mode) => request_mode,
        Err(outcome) => return RoundOutcome::Stop(outcome),
    };
    let tools = request_mode.tools.as_ref().unwrap_or(tools);

    // 插件只能从模式过滤后的本轮工具中委派。审批期间的停用、撤权和用户取消
    // 必须先于消息入库和请求发送处理，恢复时也不能继续消费旧修订的结果。
    let reply = if !is_subtask && !*is_notice_turn && hooks.tracks_workflow() {
        tokio::select! {
            biased;
            _ = cancel_rx.wait_for(|stopped| *stopped) => return RoundOutcome::Stop(LoopOutcome::Cancelled),
            decision = Box::pin(workflow.prepare(app, state, task_id, mode, tools.definitions(), interjected)) => {
                match decision {
                    Ok(reply) => reply,
                    Err(outcome) => return RoundOutcome::Stop(outcome),
                }
            }
        }
    } else {
        None
    };
    if *cancel_rx.borrow() || is_task_cancelled(state, task_id) {
        return RoundOutcome::Stop(LoopOutcome::Cancelled);
    }
    if let Some(reply) = reply {
        if let Err(error) = hooks.verify_controls().await {
            return RoundOutcome::Stop(LoopOutcome::failed(error));
        }
        if *cancel_rx.borrow() || is_task_cancelled(state, task_id) {
            return RoundOutcome::Stop(LoopOutcome::Cancelled);
        }
        crate::agent::hooks::workflow::emit_reply(app, event_name, &reply);
        *overflow_retries = 0;
        return RoundOutcome::Reply(reply);
    }

    // 只有流程决定请求模型才调用临时历史、正文和发出前检查。失败或取消也自动恢复。
    let mut projection = match Box::pin(hooks.project_request(
        messages,
        &request_mode.system,
        turn_anchor_id,
        agent_settings.context_window,
        persister,
        cancel_rx,
    ))
    .await
    {
        Ok(projection) => projection,
        Err(outcome) => return RoundOutcome::Stop(outcome),
    };
    // 按真正发出的历史补图。不下载已被插件裁掉的消息，也不为纯工作流步骤取图。
    if llm_manager.config().vision {
        let images = history_images.select(projection.messages(), projection.omitted());
        if !images.is_empty()
            && !crate::agent::message_images::prepare_history_images(
                state,
                conversation_id,
                images,
                llm_manager.config(),
                cancel_rx,
            )
            .await
        {
            return RoundOutcome::Stop(LoopOutcome::Cancelled);
        }
    }
    if *cancel_rx.borrow() || is_task_cancelled(state, task_id) {
        return RoundOutcome::Stop(LoopOutcome::Cancelled);
    }
    projection.ensure_plan(|visible| build_plan_context(state, task_id, visible));

    // 这一轮请求的上下文构成估算（system / 工具 schema / 对话消息）。
    // 只用于界面展示「上下文都花在哪了」，不参与任何压缩判定；取在发请求
    // **之前**，与真正发出去的 messages/tools 同一份。
    let breakdown = crate::agent::context::meter::context_breakdown(projection.messages(), tools);

    // 1. Call LLM (streaming) — with cancellation support
    let (tx, mut rx) = mpsc::unbounded_channel::<StreamEvent>();
    let app_fwd = app.clone();
    let evn = event_name.to_string();
    // 开启工具改写后，模型刚提出的参数还未通过本轮决策。只给占位，
    // 避免交互控件先展示最终不会采用的内容，整段回复加工后的重放同理。
    let visible = if hooks.plans_tools() {
        std::sync::Arc::default()
    } else {
        tools.names()
    };
    let defer_reply = hooks.transforms_reply();
    let forwarder = tokio::spawn(async move {
        let mut started = HashMap::new();
        let mut attempts = AttemptUsage::default();
        // 跨片状态必须活到整条流结束（标签字面量会被分片切开，见
        // `thinking_filter`）。`filtered` 已经是「可上屏正文」——
        // 思维内容与待定的标签前缀都不会出现在里面。
        let mut thinking_filter = ThinkingFilterState::default();
        // delta 微批：模型输出快时每个几字节的 delta 一次 emit，是每秒上百次
        // 的 IPC/序列化开销。同类连续 delta 攒一个窗口合成一条事件；批次首片
        // 立即发保首字上屏，异类 delta / 非 delta 事件（工具边界、Usage、Done、
        // 错误）先 flush 再发——顺序语义不变，前端只是少收几条拼接等价的事件。
        let mut pending: Option<PendingDelta> = None;
        let mut batch_deadline: Option<tokio::time::Instant> = None;
        loop {
            tokio::select! {
                ev = rx.recv() => {
                    if let Some(event) = &ev {
                        attempts.observe(event);
                        if defer_reply && defer_stream_event(event) {
                            continue;
                        }
                        if !forward_tool_preview(event, &visible, &mut started) {
                            continue;
                        }
                    }
                    match ev {
                        None => break,
                        Some(StreamEvent::TextDelta { ref text }) => {
                            let filtered = filter_thinking_tags(text, &mut thinking_filter);
                            if !filtered.is_empty() {
                                pending = push_delta(&app_fwd, &evn, pending, PendingDelta::Text(filtered), &mut batch_deadline);
                            }
                        }
                        Some(StreamEvent::ThinkingDelta { text }) => {
                            pending = push_delta(&app_fwd, &evn, pending, PendingDelta::Thinking(text), &mut batch_deadline);
                        }
                        Some(StreamEvent::ToolCallDelta { id, arguments_delta }) => {
                            pending = push_delta(&app_fwd, &evn, pending, PendingDelta::ToolArguments { id, arguments: arguments_delta }, &mut batch_deadline);
                        }
                        // 原始用量已由 attempts 收集，界面只接收写库后的 ContextUsage。
                        // provider 的错误只代表这次请求（可能还会重试），不等于任务终态。
                        Some(StreamEvent::Usage { .. } | StreamEvent::Error { .. } | StreamEvent::Done | StreamEvent::Cancelled
                            | StreamEvent::AwaitingParent { .. }) => {
                            flush_delta_batch(&app_fwd, &evn, pending.take(), &mut batch_deadline);
                        }
                        Some(other) => {
                            flush_delta_batch(&app_fwd, &evn, pending.take(), &mut batch_deadline);
                            // 流中途断线重试：上一次尝试已半截丢弃，其思维标签的
                            // 半解析状态不能带进重发的那次。
                            if matches!(other, StreamEvent::Retrying { discard_partial: true, .. }) {
                                thinking_filter = ThinkingFilterState::default();
                            }
                            emit_event(&app_fwd, &evn, other);
                        }
                    }
                }
                // 窗口到期：把攒下的同类 delta 合成一条发出（不吞尾）
                _ = delta_batch_deadline_wait(batch_deadline) => {
                    flush_delta_batch(&app_fwd, &evn, pending.take(), &mut batch_deadline);
                }
            }
        }
        // 流结束（通道关闭 = 回合收尾）：先交出批里的尾货，再走思维过滤器收尾。
        flush_delta_batch(&app_fwd, &evn, pending.take(), &mut batch_deadline);
        // 流收尾：补发仍待定的尾巴（只可能是标签字面量的半截，例如整条流
        // 以 `<` 结尾）。吞掉它就等于悄悄改了模型的可见输出。
        let tail = thinking_filter.take_pending();
        if !tail.is_empty() {
            emit_event(&app_fwd, &evn, StreamEvent::TextDelta { text: tail });
        }
        attempts
    });

    let mut invalidated_provider_outputs = Vec::new();
    let routed = model_routing.is_some();
    let service = model_routing.as_ref().map(|route| route.service());
    let mut routing =
        model_routing.map(|route| route.round(app, state, task_id, conversation_id, workflow));
    let request = llm_manager.stream_chat_with_route(
        projection.messages(),
        tools.definitions(),
        &tx,
        Some(&mut cancel_rx),
        &mut invalidated_provider_outputs,
        workflow.retry_policy(),
        routing
            .as_mut()
            .map(|round| round as &mut dyn crate::llm::manager::ModelRoute),
    );
    // 撤权时仍执行下面的清理、用量记账与回程票失效处理。
    let guarded = super::model_routing::guard(service, request);
    let result = Box::pin(hooks.guard_controls(guarded))
        .await
        .unwrap_or_else(|reason| Err(AppError::Agent(reason)));
    drop(projection);
    drop(tx);
    let attempts = forwarder.await.unwrap_or_else(|err| {
        log::warn!("LLM 流事件转发异常，未能收集本轮用量: {}", err);
        AttemptUsage::default()
    });

    // 回程票一旦被服务端拒绝就是已作废事实，无论本轮最终成功、失败还是取消，
    // 都要清掉内存与库里的票；manager 随后的重试也已经不再发送它们。
    if !invalidated_provider_outputs.is_empty() {
        persister.invalidate_provider_outputs(messages, &invalidated_provider_outputs);
    }

    // 1.5 用量记账（放在这里 = 成功/报错/重试/取消四条路都会记上）：
    //     累计包含各次尝试的最终用量；占用环和压力锚点只看最后一次尝试。
    //     最后一次报了用量就用精确值，没报就退回本地估算并置
    //     `estimated`（界面加 `~`，别把估算讲成精确值）。先写库再发事件，
    //     事件带的就是库里的数字——前端只覆盖不累加，重启后读到的同一个。
    {
        let last = round_context_snapshot(attempts.latest(), breakdown);
        match persister
            .conv_db
            .record_attempts(conversation_id, attempts.reports(), Some(last))
        {
            Ok(Some(usage)) => emit_event(
                app,
                event_name,
                StreamEvent::ContextUsage {
                    prompt_tokens: usage.prompt_tokens,
                    completion_tokens: usage.completion_tokens,
                    total_tokens: usage.total_tokens,
                    reasoning_tokens: usage.reasoning_tokens,
                    cached_read_tokens: usage.cached_read_tokens,
                    context_window: agent_settings.context_window,
                    used_tokens: last.used_tokens,
                    estimated: last.estimated,
                    system_tokens: last.system_tokens,
                    tools_tokens: last.tools_tokens,
                    message_tokens: last.message_tokens,
                },
            ),
            // 会话行没了（用户把会话删了）：不新建行、也不发数字
            Ok(None) => {}
            Err(e) => log::warn!("记录 token 用量失败（会话 {}）: {}", conversation_id, e),
        }
        // provider 报了用量就把它变成下一轮的压力锚点（精确 prompt 计数，见
        // `pressure_measurement`）；没报则保持现状（None 或更早一轮的值，估算兜底）。
        if let Some(u) = attempts.latest() {
            *pressure_anchor = Some(u.prompt_tokens as u64);
        }
    }

    match result {
        Ok(mut msg) => {
            if defer_reply {
                if let Err(outcome) = Box::pin(hooks.transform_reply(&mut msg, cancel_rx)).await {
                    return RoundOutcome::Stop(outcome);
                }
                if *cancel_rx.borrow() || is_task_cancelled(state, task_id) {
                    return RoundOutcome::Stop(LoopOutcome::Cancelled);
                }
                emit_transformed_reply(&msg, |event| emit_event(app, event_name, event));
            }
            // 一轮成功响应重置溢出恢复预算（对齐 DSH：assistant/message 重置）
            // 已接收的空回复也可能计费。不能由 Agent 的哑火补问绕过路由的重试边界。
            let truncated = msg.finish_reason.as_deref() == Some("length");
            if routed
                && (truncated || msg.tool_calls.as_ref().is_none_or(Vec::is_empty))
                && classify_text_reply(&msg.content, truncated).0 != TextReply::Visible
            {
                return RoundOutcome::Stop(LoopOutcome::model_failed(
                    "模型未返回可用正文或工具调用，可能已计费，未自动重发".into(),
                ));
            }
            *overflow_retries = 0;
            RoundOutcome::Reply(msg)
        }
        Err(e) => {
            if let AppError::Cancelled(_) = e {
                log::info!("Agent task {} cancelled during LLM call", task_id);
                return RoundOutcome::Stop(LoopOutcome::Cancelled);
            }
            let err_msg = e.to_string();
            // 上下文超限恢复（对齐 DSH request-error 恢复）：压缩一次后重试该轮
            if routing.as_ref().is_none_or(|round| round.context_rejected)
                && crate::agent::context::is_context_overflow_error(&err_msg)
                && *overflow_retries < crate::agent::context::DEFAULT_MAX_OVERFLOW_RETRIES
            {
                let on_event = |ev: crate::agent::context::CompactionEvent| {
                    forward_compaction_event(app, event_name, ev);
                };
                let run = crate::agent::context::compact_if_needed(
                    messages,
                    summary,
                    tools,
                    agent_settings.context_window,
                    *pressure_anchor,
                    crate::agent::context::CompactionTrigger::ContextOverflow,
                    cancel_rx,
                    &on_event,
                )
                .await;
                if let Some(outcome) = &run.outcome {
                    crate::memory::reflect::on_compacted(state, conversation_id);
                    // 同 pressure：压缩后旧锚点失真，重跑的下一轮先回到纯估算。
                    *pressure_anchor = None;
                    restore_plan_context(state, task_id, messages);
                    *overflow_retries += 1;
                    log::info!(
                        "Agent {} context overflow: compacted {} messages, retrying round",
                        task_id,
                        outcome.shadowed_messages
                    );
                    return RoundOutcome::Continue;
                }
                let reasons = run
                    .events
                    .iter()
                    .filter_map(|ev| match ev {
                        crate::agent::context::CompactionEvent::Skipped { reason, .. } => {
                            Some(reason.clone())
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                log::warn!(
                    "Agent {} context overflow recovery failed: {}",
                    task_id,
                    if reasons.is_empty() {
                        "no compactable range"
                    } else {
                        &reasons
                    }
                );
                // 压缩期间用户取消 → 走取消路径而非错误路径
                if is_task_cancelled(state, task_id) {
                    return RoundOutcome::Stop(LoopOutcome::Cancelled);
                }
            }
            RoundOutcome::Stop(LoopOutcome::model_failed(err_msg))
        }
    }
}

pub(super) enum TextReplyOutcome {
    Continue,
    Stop(LoopOutcome),
}

#[derive(Clone, Copy)]
pub(super) struct FinishPolicy {
    pub is_notice_turn: bool,
    pub can_continue: bool,
}

/// 无工具调用的回复处置与自然结束守卫（原 `run_agent_loop` 的
/// `if tool_calls.is_empty()` 分支，原样搬出）：截断丢弃 / 哑火补问 /
/// 有正文落库 → 作业结算告知注入 → 计划收尾提醒 → 取消兜底 / 完成收尾。
///
/// `hand_back` = 这一轮是子 agent 交回（正文就是交回的内容）：落库与各项守卫
/// 不变，只有最终收尾不同，见 [`finish_turn`]。
#[allow(clippy::too_many_arguments)]
pub(super) async fn finish_text_reply(
    state: &AppState,
    app: &AppHandle,
    event_name: &str,
    task_id: &str,
    messages: &mut Vec<LlmMessage>,
    persister: &ConversationPersister,
    empty_reply_retries: &mut usize,
    policy: FinishPolicy,
    truncated: bool,
    assistant_msg: LlmMessage,
    hand_back: Option<&HandBack>,
) -> TextReplyOutcome {
    let (reply, cleaned_content) = classify_text_reply(&assistant_msg.content, truncated);
    if let Err(msg) = reply.check_progress(empty_reply_retries) {
        log::warn!("Agent {} {}", task_id, msg);
        return TextReplyOutcome::Stop(LoopOutcome::failed(msg));
    }
    let mut cleaned_msg = LlmMessage {
        estimate_cache: Default::default(),
        sent_at: None,
        content: cleaned_content.clone(),
        ..assistant_msg
    };
    // 截断且无有效文本：不落库、不进消息链（对齐 DSH"空内容不进派生历史"），
    // 在预算内再试一轮。save_msg 必须在此检查之后：否则空 content 会落库成一条空
    // assistant 行（save_message 无条件 INSERT），与 live store（前端收不到
    // 空文本）漂移——重启后出现空消息，压缩 count-walk 也与前端投影对不上。
    if reply == TextReply::TruncatedEmpty {
        log::warn!(
            "Agent {} truncated at token cap with empty text; skipping message and continuing",
            task_id
        );
        return TextReplyOutcome::Continue;
    }
    // 非截断的哑火（正文为空 / 纯空白 / 整段都在思维标签里）：同样不落库、
    // 不进消息链；但它也**不是自然结束**——顺着往下走会把「什么都没说」
    // 记成 Completed 并给用户发「任务已成功完成」。有界补问一次，仍哑火
    // 就按失败收场（Failed + 失败通知），绝不谎报完成。
    if reply == TextReply::Empty {
        log::warn!(
            "Agent {} empty visible reply ({}/{}); asking the model for a visible answer",
            task_id,
            *empty_reply_retries,
            EMPTY_REPLY_MAX_RETRIES
        );
        // 补问落库再进消息链：与作业结算通知同一条生命周期（重启后仍在，
        // 历史投影与前端一致）。
        if let Some(db_id) = persister.save_msg("user", EMPTY_REPLY_NUDGE, None, None) {
            let mut m = LlmMessage::user(EMPTY_REPLY_NUDGE);
            m.db_id = Some(db_id);
            messages.push(m);
        } else {
            messages.push(LlmMessage::user(EMPTY_REPLY_NUDGE));
        }
        return TextReplyOutcome::Continue;
    }
    // 保存并回填 DB row id：压缩的 tail_db_id 指针依赖它
    if let Some(db_id) = persister.save_msg(
        "assistant",
        &cleaned_msg.content,
        None,
        cleaned_msg.reasoning_content.as_deref(),
    ) {
        cleaned_msg.db_id = Some(db_id.clone());
        // 落库 id 已广播（下方 emit）→ 对前端可见，pressure 压缩可用作锚点。
        cleaned_msg.db_id_known = true;
        // Responses 的回程票（没有票时是空操作）
        persister.attach_provider_output(&cleaned_msg);
        // 广播库内 id：前端 live 消息（临时 UUID）据此对上库内身份，
        // 分叉等「拿 live 消息定位」的功能不再依赖会话重载。
        super::emit_message_saved(
            app,
            event_name,
            &persister.conversation_id,
            "assistant",
            &db_id,
            None,
        );
    }
    messages.push(cleaned_msg);
    // 截断但已产生文本：保存消息后继续下一轮，让模型补完（不视为自然结束）
    if truncated {
        log::info!(
            "Agent {} truncated at token cap; continuing to next round",
            task_id
        );
        return TextReplyOutcome::Continue;
    }
    // ── 自然结束守卫：模型已给出文本，但可能刚有作业结算（对齐 DSH）──
    // 1. 已有待通知的结算（作业在这场对话还活着的时候跑完）→ 注入一条
    //    「作业已完成」通知（落库，role=notice）并回 'round，让模型把
    //    结局读进来再给结论。这是 DSH 的 busy-owner 注入：只要模型还在
    //    跑，就当场把通知塞给它，不攒到下一轮。
    // 2. 名下仍有 running 作业 → **不持住回合**。DSH 的回合结束与作业
    //    毫无关系（作业结算走「唤醒」：空闲时开新一轮把通知交给模型）。
    //    这里持住过：任务停在 Executing、前端按钮一直是「停止」、用户
    //    在输入框按回车被静默吞掉，而且超过 600 秒后就无限挂起 —— 一条
    //    跑一小时的作业把整段对话锁一小时。现在正常收尾，作业的结局由
    //    `command_exec` 的待播报告知 + 前端自动继续
    //    （`src/stores/jobWake.ts`）投递。
    // 3. 计划还有非终态项 → 收尾提醒一次（有界——本任务只提醒一次，
    //    见 `plan_finish_reminder`；提醒过之后仍要结束就放行，绝不把
    //    任务卡死）。唤醒轮不提醒：那个「已提醒」标记按任务算，唤醒一次
    //    就重来一遍，模型会被反复念同一句话。
    finish_turn(
        state,
        task_id,
        messages,
        persister,
        policy,
        cleaned_content,
        hand_back,
    )
    .await
}

/// 回合收尾守卫（自然结束、子 agent 交回与「只放了建议卡片」三条结束路径共用）：
/// 作业结算告知注入 → 计划收尾提醒 → 取消兜底 → 返回完成或交回。
/// 调用前这一轮的消息必须已经落库并进了消息链。
///
/// `hand_back` = 这一轮是子 agent 交回：守卫全部照常，只有最后的收尾不同——
/// 任务记下「这次是交回」，前端收到的是 `AwaitingParent` 而不是 `Done`（见
/// `tools/hand_back.rs`）。
pub(super) async fn finish_turn(
    state: &AppState,
    task_id: &str,
    messages: &mut Vec<LlmMessage>,
    persister: &ConversationPersister,
    policy: FinishPolicy,
    final_text: String,
    hand_back: Option<&HandBack>,
) -> TextReplyOutcome {
    // (a) 已结算待通知的作业：注入为一条通知，然后 continue 'round——
    //     回 for round 下一轮，让模型看到 notice 并 job_output 收集
    //     （不能 break 走 Done，那会把结局丢掉）。
    //     本机作业与远端作业同构、同属这套「跑完再开一轮」的语义，所以
    //     两边的结算**并进同一个列表**（各自的 `take_...` 只在自己的
    //     在册表里置「已播报」，合起来不会重复告知同一条作业）；按启动
    //     时间重排一次，通知里的先后与实际发生顺序一致。
    let mut settled_jobs = state.command_exec.take_settled_jobs_for_task(task_id);
    settled_jobs.extend(state.local_command_exec.take_settled_jobs_for_task(task_id));
    settled_jobs.sort_by_key(|job| job.started_at_millis);
    if !settled_jobs.is_empty() {
        let still_running = super::count_running_jobs(
            &state.command_exec,
            &state.local_command_exec,
            &persister.conversation_id,
            Some(task_id),
        )
        .await;
        let notice = build_job_settlement_notice(&settled_jobs, still_running);
        log::info!(
            "Agent {} job settled notice: {}",
            task_id,
            notice.lines().next().unwrap_or_default()
        );
        // 落库 role=notice（不是 user）：它是系统写的告知，不是用户打的
        // 字 —— 回读时显示成「系统告知」，与跨轮唤醒那条同一个身份。
        if let Some(db_id) = persister.save_msg(ROLE_NOTICE, &notice, None, None) {
            let mut m = LlmMessage::user(notice);
            m.db_id = Some(db_id);
            messages.push(m);
        } else {
            messages.push(LlmMessage::user(notice));
        }
        return TextReplyOutcome::Continue;
    }

    // 最后一次请求已给出完整结论时正常收尾，选中的消息由队列开新任务。
    // 不能为了插话让已完成的任务撞上轮数上限。
    if policy.can_continue && crate::agent::interjection::reserve(state, task_id) {
        return TextReplyOutcome::Continue;
    }

    // (b) 结束前再看一眼计划：还有非终态项就先把模型叫回来收尾。
    if !policy.is_notice_turn {
        if let Some(reminder) = plan_finish_reminder(state, task_id) {
            log::info!(
                "Agent {} plan has unfinished items; asking the model to wrap up",
                task_id
            );
            // 落库再进消息链：与作业结算通知同一条生命周期。
            if let Some(db_id) = persister.save_msg("user", &reminder, None, None) {
                let mut m = LlmMessage::user(reminder);
                m.db_id = Some(db_id);
                messages.push(m);
            } else {
                messages.push(LlmMessage::user(reminder));
            }
            return TextReplyOutcome::Continue;
        }
    }

    // (c) 收尾兜底：取消的任务不得走 Done/Completed 路径。
    if is_task_cancelled(state, task_id) {
        log::info!("Agent {} cancelled at finish guard, exiting", task_id);
        return TextReplyOutcome::Stop(LoopOutcome::Cancelled);
    }
    TextReplyOutcome::Stop(match hand_back {
        Some(hand_back) => LoopOutcome::HandedBack {
            tool_call_id: hand_back.tool_call_id.clone(),
            report: final_text,
        },
        None => LoopOutcome::Completed(final_text),
    })
}

/// 将带 tool_calls 的 assistant 消息持久化并写入 history（原 `run_agent_loop`
/// 的工具轮持久化段，原样搬出）。返回落库行 id（None = 落库失败），调用方
/// 拿它广播 `MessageSaved`。
pub(super) fn persist_assistant_tool_calls(
    persister: &ConversationPersister,
    tool_calls: &[ToolCall],
    mut assistant_msg: LlmMessage,
    messages: &mut Vec<LlmMessage>,
    empty_reply_retries: &mut usize,
) -> Option<String> {
    // 3. 将带 tool_calls 的 assistant 消息写入 history。
    //    工具调用轮是「模型在工作」的另一种证据：哑火预算清零。
    *empty_reply_retries = 0;
    //    完整持久化 tool_calls 列表，跨 task 重建 history 时才能把并行调用
    //    保留在同一条 assistant 上，避免被拆成多条假 assistant。
    //    reasoning_content 一并落库：DeepSeek thinking 模式要求带 tool_calls
    //    的 assistant 消息回传 reasoning_content，重载后缺失会 400。
    //    （前端 live 流里 handleToolCallStart 会清掉临时 thinking 的显示，
    //    落库保留不影响 UI；重载后 UI 由 toolCalls 条件控制不显示。）
    let tool_calls_json = serde_json::to_string(
        &tool_calls
            .iter()
            .map(|tc| PersistedAssistantToolCall {
                id: tc.id.clone(),
                name: tc.name.clone(),
                arguments: tc.arguments.clone(),
            })
            .collect::<Vec<_>>(),
    )
    .ok();
    // 保存并回填 DB row id：压缩的 tail_db_id 指针依赖它
    let db_id = persister.save_msg(
        "assistant",
        &assistant_msg.content,
        tool_calls_json.as_deref(),
        assistant_msg.reasoning_content.as_deref(),
    );
    if let Some(id) = &db_id {
        assistant_msg.db_id = Some(id.clone());
        // 调用方（agent loop）落库后立刻广播 messageSaved → 前端可见。
        assistant_msg.db_id_known = true;
    }
    // Responses 的回程票（没有票时是空操作）
    persister.attach_provider_output(&assistant_msg);
    messages.push(assistant_msg);
    db_id
}

#[cfg(test)]
mod delta_batch_tests {
    use std::sync::Arc;

    use parking_lot::Mutex;
    use tauri::{AppHandle, Listener};

    use super::{
        defer_stream_event, emit_transformed_reply, flush_delta_batch, forward_tool_preview,
        push_delta, PendingDelta,
    };
    use crate::llm::provider::{LlmMessage, ToolCall};
    use crate::llm::streaming::StreamEvent;

    #[test]
    fn transformed_stream_releases_one_body_then_only_tool_placeholders() {
        assert!(defer_stream_event(&StreamEvent::TextDelta {
            text: "原始正文".into()
        }));
        assert!(!defer_stream_event(&StreamEvent::ThinkingDelta {
            text: "思考".into()
        }));
        assert!(!defer_stream_event(&StreamEvent::Cancelled));
        assert!(defer_stream_event(&StreamEvent::ToolCallDelta {
            id: "chart".into(),
            arguments_delta: "不可预览".into()
        }));
        let call = |id: &str, name: &str| ToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            arguments: serde_json::json!({"value":id}),
        };
        let mut reply = LlmMessage::assistant("最终正文");
        reply.tool_calls = Some(vec![
            call("chart", "render_html"),
            call("hidden", "blocked"),
            call("duplicate", "visible"),
            call("duplicate", "visible"),
        ]);
        let mut events = Vec::new();
        emit_transformed_reply(&reply, |event| events.push(event));
        assert!(matches!(&events[0], StreamEvent::TextDelta { text } if text == "最终正文"));
        assert_eq!(events.len(), 5);
        assert!(events.iter().all(defer_stream_event));
        assert!(events[1..]
            .iter()
            .all(|event| matches!(event, StreamEvent::ToolCallStart { .. })));
        events.clear();
        reply.finish_reason = Some("length".into());
        emit_transformed_reply(&reply, |event| events.push(event));
        assert_eq!(events.len(), 1, "被截断的工具不应显示卡片");
        reply.content.clear();
        emit_transformed_reply(&reply, |event| events.push(event));
        assert_eq!(events.len(), 1, "空白重试不应产生新气泡");
    }

    #[test]
    fn preview_requires_an_unambiguous_start_for_a_visible_tool_in_this_attempt() {
        let visible = std::collections::HashSet::from(["render_html".to_owned()]);
        let mut started = std::collections::HashMap::new();
        let mut send = |event| forward_tool_preview(&event, &visible, &mut started);
        let start = |id: &str, name: &str| StreamEvent::ToolCallStart {
            id: id.to_owned(),
            name: name.to_owned(),
        };
        let delta = |id: &str| StreamEvent::ToolCallDelta {
            id: id.to_owned(),
            arguments_delta: "preview".into(),
        };
        assert!(!send(delta("early")));
        assert!(send(start("a", "render_html")));
        assert!(send(start("b", "write_file")));
        assert!(send(delta("a")));
        assert!(!send(delta("b")));
        assert!(send(start("b", "render_html")));
        assert!(!send(delta("b")), "同一尝试重复的 id 不能冒用授权");
        assert!(send(StreamEvent::Retrying {
            attempt: 2,
            max_attempts: 3,
            delay_secs: 1.0,
            last_error: "断开".into(),
            discard_partial: true,
        }));
        assert!(!send(delta("a")), "重试不继承旧授权");
        assert!(send(start("b", "render_html")));
        assert!(send(delta("b")));
        assert!(send(StreamEvent::TextDelta {
            text: "文本不受影响".into()
        }));
    }

    fn mock_host() -> (AppHandle, Arc<Mutex<Vec<serde_json::Value>>>) {
        let app = crate::test_app_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("windowless Tauri host");
        let events: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
        let captured = events.clone();
        app.listen("unit://delta", move |e| {
            captured
                .lock()
                .push(serde_json::from_str(e.payload()).expect("event json"));
        });
        (app.handle().clone(), events)
    }

    fn texts(events: &Arc<Mutex<Vec<serde_json::Value>>>) -> Vec<String> {
        events
            .lock()
            .iter()
            .filter(|e| e["type"] == "textDelta")
            .map(|e| e["text"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    /// 同类连续 delta：首片立即发，窗口内的合成一条，内容一字不丢。
    #[test]
    fn same_kind_deltas_merge_with_immediate_first() {
        let (app, events) = mock_host();
        let mut pending = None;
        let mut deadline = None;

        pending = push_delta(
            &app,
            "unit://delta",
            pending,
            PendingDelta::Text("你".into()),
            &mut deadline,
        );
        assert_eq!(texts(&events), vec!["你".to_string()], "首片必须立即发");
        assert!(deadline.is_some(), "首片后必须开窗");
        assert!(pending.is_none());

        pending = push_delta(
            &app,
            "unit://delta",
            pending,
            PendingDelta::Text("好".into()),
            &mut deadline,
        );
        pending = push_delta(
            &app,
            "unit://delta",
            pending,
            PendingDelta::Text("呀".into()),
            &mut deadline,
        );
        assert_eq!(texts(&events).len(), 1, "窗口内不得逐片发");

        flush_delta_batch(&app, "unit://delta", pending.take(), &mut deadline);
        assert_eq!(texts(&events), vec!["你".to_string(), "好呀".to_string()]);
        assert!(deadline.is_none(), "flush 后必须关窗");
    }

    /// 异类边界（正文转思维）：旧批先交出、新片立即发，顺序不变。
    #[test]
    fn different_kind_boundary_flushes_in_order() {
        let (app, events) = mock_host();
        let mut pending = None;
        let mut deadline = None;
        pending = push_delta(
            &app,
            "unit://delta",
            pending,
            PendingDelta::Text("正".into()),
            &mut deadline,
        );
        pending = push_delta(
            &app,
            "unit://delta",
            pending,
            PendingDelta::Text("文".into()),
            &mut deadline,
        );
        // 异类到来：批里的「文」必须先于思维片发出
        pending = push_delta(
            &app,
            "unit://delta",
            pending,
            PendingDelta::Thinking("想".into()),
            &mut deadline,
        );

        let got: Vec<(String, String)> = events
            .lock()
            .iter()
            .map(|e| {
                (
                    e["type"].as_str().unwrap_or_default().to_string(),
                    e["text"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("textDelta".to_string(), "正".to_string()),
                ("textDelta".to_string(), "文".to_string()),
                ("thinkingDelta".to_string(), "想".to_string()),
            ],
            "异类边界必须保序且不吞批"
        );
        assert!(pending.is_none());
    }

    /// 并行工具调用的参数 delta：不同 id 不得粘连成一条。
    #[test]
    fn parallel_tool_argument_deltas_stay_separate_by_id() {
        let (app, events) = mock_host();
        let mut pending = None;
        let mut deadline = None;
        pending = push_delta(
            &app,
            "unit://delta",
            pending,
            PendingDelta::ToolArguments {
                id: "a".into(),
                arguments: "{\"x\":".into(),
            },
            &mut deadline,
        );
        pending = push_delta(
            &app,
            "unit://delta",
            pending,
            PendingDelta::ToolArguments {
                id: "b".into(),
                arguments: "{\"y\":".into(),
            },
            &mut deadline,
        );
        pending = push_delta(
            &app,
            "unit://delta",
            pending,
            PendingDelta::ToolArguments {
                id: "b".into(),
                arguments: "1}".into(),
            },
            &mut deadline,
        );
        flush_delta_batch(&app, "unit://delta", pending.take(), &mut deadline);

        let got: Vec<(String, String, String)> = events
            .lock()
            .iter()
            .map(|e| {
                (
                    e["type"].as_str().unwrap_or_default().to_string(),
                    e["id"].as_str().unwrap_or_default().to_string(),
                    e["argumentsDelta"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect();
        // a 首片立即发并开窗；b 的两片进批合成一条——不同 id 的参数绝不粘连。
        assert_eq!(
            got,
            vec![
                (
                    "toolCallDelta".to_string(),
                    "a".to_string(),
                    "{\"x\":".to_string()
                ),
                (
                    "toolCallDelta".to_string(),
                    "b".to_string(),
                    "{\"y\":1}".to_string()
                ),
            ]
        );
    }

    /// 事件载荷形态与逐 delta 直发一致（字段名 camelCase，前端无需感知合批）。
    #[test]
    fn merged_event_payload_shape_matches_single_delta_events() {
        let (app, events) = mock_host();
        let mut pending = None;
        let mut deadline = None;
        pending = push_delta(
            &app,
            "unit://delta",
            pending,
            PendingDelta::Text("a".into()),
            &mut deadline,
        );
        pending = push_delta(
            &app,
            "unit://delta",
            pending,
            PendingDelta::Text("b".into()),
            &mut deadline,
        );
        flush_delta_batch(&app, "unit://delta", pending.take(), &mut deadline);
        // 首片 "a" 已立即发，批里只有 "b"：全部事件的拼接即完整正文（不丢字）。
        assert_eq!(texts(&events), vec!["a".to_string(), "b".to_string()]);
        let merged = events.lock()[1].clone();
        assert_eq!(merged["type"], "textDelta");
        assert_eq!(merged["text"], "b");
        // 与单条直发的事件结构完全一致
        let single = StreamEvent::TextDelta { text: "b".into() };
        assert_eq!(
            serde_json::to_value(&single).unwrap()["type"],
            merged["type"]
        );
    }
}
