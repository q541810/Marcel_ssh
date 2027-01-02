//! Agent 回合主循环（`run_agent_loop`）。
//!
//! 任务的最终写入与通知由 manager 统一协调。
//! - `mod.rs`：回合主干与共享的常量 / 类型 / 纯辅助函数；
//! - `phases.rs`：回合的各阶段函数（回合准备 / 单轮 LLM 请求 / 无工具回复
//!   处置 / 工具轮持久化）；
//! - `tool_exec.rs`：工具调用分批与单工具执行。

use tauri::AppHandle;

use crate::agent::completion::LoopOutcome;
use crate::agent::conversation::ConversationDb;
use crate::agent::conversation_persister::{PromptOrigin, ROLE_NOTICE};
use crate::agent::history_services::{self, Summary};
use crate::agent::hooks::workflow::AfterReply;
use crate::agent::task::AgentMode;
use crate::agent::thinking_filter::strip_thinking_tags;
use crate::agent::tool_dispatcher::ToolDispatcher;
use crate::agent::tools::hand_back::take_hand_back;
use crate::agent::tools::suggest_next;
use crate::agent::tools::ToolRegistry;
use crate::config::settings::AgentModeSettings;
use crate::emit_event;
use crate::llm::jev::JevConfig;
use crate::llm::manager::LlmManager;
use crate::llm::provider::{LlmConfig, LlmMessage, ToolDefinition};
use crate::llm::streaming::StreamEvent;
use crate::plugins::ProviderKind;
use crate::ssh::connection::SshManager;
use crate::AppState;

mod model_routing;
mod phases;
mod task_context;
pub(super) use model_routing::ModelRouting;
mod tool_exec;

#[cfg(all(test, target_os = "windows"))]
mod scripted_tests;
#[cfg(all(test, target_os = "windows"))]
pub(crate) use scripted_tests::isolated_test_state;

use self::phases::{
    finish_text_reply, finish_turn, persist_assistant_tool_calls, prepare_turn,
    request_round_reply, resolve_summarizer_manager, RoundOutcome, TextReplyOutcome,
};
use self::tool_exec::execute_tool_batches;

/// 最大并发执行的 tool 调用数量（超出则排队等待 permit 释放）。
/// 移动端收紧：单 WebView + 电池/内存约束下，10 路并发 tool（含多机
/// subagent 各自拉起 SSH + LLM 流）容易导致 UI 卡顿与系统杀进程。
#[cfg(desktop)]
const MAX_CONCURRENT_TOOL_EXECUTIONS: usize = 10;
#[cfg(not(desktop))]
const MAX_CONCURRENT_TOOL_EXECUTIONS: usize = 2;

/// 持久化的工具执行结果元数据（存入 role=tool 的 tool_calls_json）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct PersistedToolResult {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
    /// 历史行里这个键叫 `risk_level`、值是五档严重度（`LowRisk` 之类）。
    /// 这里的别名加上 `Disposition` 自带的变体别名一起把它们读进来，
    /// 老会话照常打开、不需要数据迁移。
    #[serde(alias = "risk_level")]
    pub disposition: crate::agent::risk::Disposition,
    pub summary: String,
    pub success: bool,
    pub blocked: bool,
    #[serde(default)]
    pub was_timeout: bool,
    #[serde(default)]
    pub was_aborted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

/// 持久化的 assistant tool_calls 列表（存入 role=assistant 的 tool_calls_json）。
/// 与 PersistedToolResult 区分：assistant 侧是完整并行 tool call 列表，
/// 用于跨 task 重建 LLM history，避免被拆成多条假 assistant。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct PersistedAssistantToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

/// Checks if a task has been cancelled by the user.
///
/// 问的是「因取消而终止」而不是「已终态」—— 失败的任务不该让循环表现为被取消
/// （谓词语义见 `AgentStatus::is_cancelled`）。
fn is_task_cancelled(state: &AppState, task_id: &str) -> bool {
    state
        .agent_tasks
        .read()
        .get(task_id)
        .is_some_and(|t| t.status.is_cancelled())
}

/// 消息落库成功后广播 DB row id（前端据此回填 live 消息的 `dbId`，见
/// [`StreamEvent::MessageSaved`]）。三个落库点共用：回合 user/notice 锚点、
/// assistant 正文（含带工具调用的轮次）、工具结果行。
pub(super) fn emit_message_saved(
    app: &AppHandle,
    event_name: &str,
    conversation_id: &str,
    role: &str,
    db_id: &str,
    tool_call_id: Option<&str>,
) {
    emit_event(
        app,
        event_name,
        StreamEvent::MessageSaved {
            conversation_id: conversation_id.to_string(),
            role: role.to_string(),
            db_id: db_id.to_string(),
            tool_call_id: tool_call_id.map(str::to_string),
        },
    );
}

/// 把一批已结算的后台作业渲染成一条给模型的 user 通知。
/// 格式对齐 DSH completion notice：列出 job_id、描述与终态，
/// 并指示用 `job_output` 读取输出。多条合并为一条（一次决策）。
///
/// **两个调用方共用这一份文本**：本轮内注入（模型还在跑，见本文件的自然
/// 结束守卫）与跨轮唤醒（前端经 `job_pending_notice` 取走，开新一轮交给
/// 模型）。两处各写一份必然分叉。
///
/// `still_running` 是该对话名下**此刻仍在运行**的作业数（本机 + 远端，见
/// [`count_running_jobs`]）。它决定末尾的收尾指令：界面只展开回合里最后一条
/// 回复，其余全部折叠，所以「最后一个作业的结局」到达时模型若只回一句
/// 「作业也完成了」，真正的总结就被折叠掉了。
pub(crate) fn build_job_settlement_notice(
    jobs: &[crate::command_exec::JobInfo],
    still_running: usize,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    for j in jobs {
        let status = match j.status {
            crate::command_exec::JobStatus::Completed => "已完成",
            crate::command_exec::JobStatus::Killed => "已被终止",
            crate::command_exec::JobStatus::Failed => "执行失败",
            // 恢复出来的历史作业本不该走到这里（它们的结算发生在
            // 上一次运行）；穷尽列出，真出现时如实说。
            crate::command_exec::JobStatus::Interrupted => "随应用退出中断",
            crate::command_exec::JobStatus::Running => "仍在运行", // 理论不可达
        };
        let desc = if j.description.is_empty() {
            j.command.clone()
        } else {
            j.description.clone()
        };
        lines.push(format!("后台作业 {}（{}）{}", j.job_id, desc, status));
        // 被终止的作业必须带上「谁动的手」和「进程不保证已结束」。到这里的 Killed 一定
        // 不是 Agent 自己 job_kill 的（那条路径已置位已通知、不会进通知），所以只可能是
        // 用户在界面终止，或用户停止任务时随之级联终止——都是别人动的手，模型事先不知情。
        // 终止只是关闭我们这侧的通道，与命令超时、用户中断同一口径：进程可能还活着，
        // 要不要收尾由模型自己查了再决定。
        if j.status == crate::command_exec::JobStatus::Killed {
            lines.push(killed_job_lifecycle_hint(&j.job_id));
        }
    }
    lines.push(
        "用 job_output(job_id=...) 读取其输出并纳入结论；\
         若作业已不再需要，可用 job_kill 终止。"
            .to_string(),
    );
    if still_running == 0 {
        lines.push(
            "这是最后一个后台作业，名下已没有仍在运行的作业。如果你读完输出后就要收尾，\
             最终回复必须是对整件任务的完整总结（结果、结论、改了什么、还剩什么），\
             要重新写完整，不能只讲这个作业的结果，也不能写“见上文”：\
             在界面上，最后一条回复之前的内容都会被折叠，用户只会读到最后这一条。"
                .to_string(),
        );
    } else {
        lines.push(format!(
            "名下还有 {still_running} 个后台作业仍在运行。先不要写最终总结，\
             除非你决定不再等它们、就此收尾；等它们都结束后，最后一条回复再统一给出完整总结。"
        ));
    }
    lines.join("\n")
}

/// 被终止作业的收尾提醒。按作业所在机器（本机作业 id 带 `local_job_` 前缀）指路不同的确认 / 结束手段。
fn killed_job_lifecycle_hint(job_id: &str) -> String {
    let local =
        job_id.starts_with(crate::command_exec::CommandExecutionManager::LOCAL_JOB_ID_PREFIX);
    let how = if local {
        "本机进程不保证已结束——静默运行、重定向了输出或已脱离的命令会继续在这台电脑上跑。\
         要收尾就自己查了再结束：Windows 用 `Get-Process` / `tasklist` 找到它、`Stop-Process -Id <pid>`；\
         macOS/Linux 用 `ps` / `pgrep` 找到它、`kill <pid>`。"
    } else {
        "远端进程不保证已终止——只有它之后还往 stdout/stderr 写东西时才可能因管道断开退出；\
         静默运行、重定向了输出、被 nohup/setsid/& 脱离的命令会继续在服务器上运行。\
         要收尾就用 bash 执行 ps/pgrep 确认，按需 kill 清理。"
    };
    format!(
        "  这个作业不是你终止的：是用户在界面手动终止，或用户停止任务时随之终止。\
         终止只关闭了我们这侧的通道，{how}"
    )
}

/// 某对话名下仍在运行的后台作业数（本机 + 远端；按归属对话计，另并入
/// 本轮 `task_id` 名下的，以免漏掉没带归属的记录）。通知的收尾指令据此分叉。
pub(crate) async fn count_running_jobs(
    remote: &crate::command_exec::CommandExecutionManager,
    local: &crate::command_exec::CommandExecutionManager,
    conversation_id: &str,
    task_id: Option<&str>,
) -> usize {
    use crate::command_exec::JobFilter;
    let mut ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    for mgr in [remote, local] {
        for j in mgr
            .list_jobs(
                JobFilter::OwnerConversation(conversation_id),
                Some("running"),
            )
            .await
        {
            ids.insert(j.job_id);
        }
        if let Some(t) = task_id {
            for j in mgr.running_jobs_for_task(t).await {
                ids.insert(j.job_id);
            }
        }
    }
    ids.len()
}

/// 一轮请求结束后的上下文快照（占用环那几个数）。
///
/// provider 报了用量 → 用它的 prompt 总量（**精确值**）；没报 → 退回本地估算
/// 并置 `estimated`（界面加 `~`，不能把估算讲成精确值）。三段构成**始终是估算**
/// —— provider 不给这个拆分，这也是为什么前端分段条只有长度可信。
fn round_context_snapshot(
    round: Option<&crate::llm::provider::TokenUsage>,
    breakdown: crate::agent::context::meter::ContextBreakdown,
) -> crate::agent::conversation::LastContext {
    let estimated_total = (breakdown.system + breakdown.tools + breakdown.messages) as u64;
    crate::agent::conversation::LastContext {
        used_tokens: round
            .map(|u| u.prompt_tokens as u64)
            .unwrap_or(estimated_total),
        estimated: round.is_none(),
        system_tokens: breakdown.system as u64,
        tools_tokens: breakdown.tools as u64,
        message_tokens: breakdown.messages as u64,
    }
}

/// 把单个压缩生命周期事件实时转发为前端 stream 事件（压缩可感知/可监视）。
/// 压缩期间摘要文本增量也会经 `Progress` 事件实时推送，前端据此显示进度。
pub(crate) fn forward_compaction_event(
    app: &AppHandle,
    event_name: &str,
    ev: crate::agent::context::CompactionEvent,
) {
    match ev {
        crate::agent::context::CompactionEvent::SummarizingStart { trigger } => {
            emit_event(
                app,
                event_name,
                StreamEvent::CompactionStart {
                    trigger: trigger.to_string(),
                },
            );
        }
        crate::agent::context::CompactionEvent::Progress { text } => {
            emit_event(app, event_name, StreamEvent::CompactionProgress { text });
        }
        crate::agent::context::CompactionEvent::Done { outcome } => {
            emit_event(
                app,
                event_name,
                StreamEvent::CompactionDone {
                    summary: outcome.summary.clone(),
                    shadowed_messages: outcome.shadowed_messages,
                    shadowed_tokens: outcome.shadowed_tokens,
                    tail_db_id: outcome.tail_db_id.clone(),
                },
            );
        }
        crate::agent::context::CompactionEvent::Skipped { reason, attempted } => {
            emit_event(
                app,
                event_name,
                StreamEvent::CompactionSkipped {
                    reason: reason.clone(),
                    attempted,
                },
            );
        }
    }
}

/// 连续没有进展（没有可见正文也没有可用工具调用）时只允许再试一次。
/// 无正文截断与普通哑火共用预算，防止两种结果交替出现时绕过上限。
const EMPTY_REPLY_MAX_RETRIES: usize = 1;

/// 哑火补问文本（落库 + 进消息链，与作业结算通知同一条生命周期）。
const EMPTY_REPLY_NUDGE: &str =
    "你上一条回复没有任何可见正文：内容为空，或整段都包在思维标签里——思维内容用户看不到。\
     请用正文直接给出你的回答或结论，不要只写在思维标签里。";

/// 无工具调用的 assistant 回复的处置方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextReply {
    /// 有可见正文：照常落库、进消息链。
    Visible,
    /// 截断（`finish_reason == "length"`）且无可见正文：本片不落库、不进消息链，
    /// 只在无进展预算内再试。
    TruncatedEmpty,
    /// 非截断且无可见正文：模型哑火。不落库（空 assistant 行会与 live store
    /// 漂移），也**不能**当自然结束。
    Empty,
}

impl TextReply {
    fn check_progress(self, retries: &mut usize) -> Result<(), String> {
        if self == Self::Visible {
            *retries = 0;
            return Ok(());
        }
        *retries += 1;
        if *retries <= EMPTY_REPLY_MAX_RETRIES {
            return Ok(());
        }
        if self == Self::TruncatedEmpty {
            return Err(format!(
                "模型连续 {} 轮没有可见输出，本轮已达到输出长度上限。请调高模型的输出上限或降低思考强度后重试。",
                *retries
            ));
        }
        Err(format!(
            "模型连续 {} 次没有返回任何可见正文（内容为空，或整段都包在思维标签里），任务终止",
            *retries
        ))
    }
}

/// 判定一次「无工具调用」的回复该怎么处置，并给出清理后的正文。
///
/// 判据必须落在**清理后**的正文上：整段内容都在思维标签里（或纯空白）的回复
/// 会被 `strip_thinking_tags` 清成空串，而 `finish_reason` 正常是 `stop` ——
/// 只看「截断且为空」会把这种哑火放进自然结束路径。
fn classify_text_reply(raw_content: &str, truncated: bool) -> (TextReply, String) {
    let cleaned = strip_thinking_tags(raw_content);
    if cleaned.trim().is_empty() {
        return (
            if truncated {
                TextReply::TruncatedEmpty
            } else {
                TextReply::Empty
            },
            cleaned,
        );
    }
    (TextReply::Visible, cleaned)
}

/// Groups all parameters needed by the agent loop into a single context struct.
pub(crate) struct LoopContext {
    pub ssh: SshManager,
    pub session_id: String,
    pub app: AppHandle,
    pub state: AppState,
    pub registry: std::sync::Arc<ToolRegistry>,
    pub conversation_id: String,
    pub conv_db: std::sync::Arc<ConversationDb>,
    /// Watch channel receiver for cancellation signals.
    /// When the value changes to `true`, the LLM call in progress should be aborted.
    pub cancel_rx: tokio::sync::watch::Receiver<bool>,
    /// 子agent（subagent 工具派发的调研任务）标记：跳过系统通知，
    /// 避免子agent完成/失败与主任务的通知叠加打扰用户。
    pub is_subtask: bool,
    /// **本机侧标记**：这个任务的目标机器是用户自己这台电脑（本机子 agent，
    /// 由 `AgentRole::LocalSub` 在 manager 里置位）。
    ///
    /// 只用在本工具 ctx 的构造分支上（见 `execute_single_tool`）：置位时 ctx 挂
    /// `AppState.local_command_exec` 且 `local_side = true`，于是 `local_bash` 与
    /// 本机文件工具打的是这台电脑；不置位时一行行为都不变。
    pub local_side: bool,
    /// 本轮 prompt 的来源（用户输入 / 作业结算告知）。决定它落库的身份，
    /// 以及这一轮是不是「唤醒轮」（唤醒轮不触发计划收尾提醒——那个标记按
    /// 任务算，唤醒一次就重来一遍，会把模型念烦）。
    pub prompt_origin: PromptOrigin,
    pub hooks: crate::agent::hooks::PluginHooks,
    pub(super) extensions: Option<crate::agent::extensions::TaskExtensions>,
    pub plugin_memory: Option<crate::agent::extensions::PluginMemory>,
    pub model_routing: Option<ModelRouting>,
    pub user_input: Option<serde_json::Value>,
}

/// The main agentic loop:
///   LLM call → tool_calls? → execute → feed result → repeat
///
/// 所有结束路径都把结局交给 manager；在最后一次写入前不能提前通知下一轮。
pub(super) async fn run_agent_loop(
    task_id: String,
    llm_manager: LlmManager,
    mut messages: Vec<LlmMessage>,
    // 注册表全量构建出的工具清单（**未**过状态门控）。每轮发请求前再过一遍
    // `manager::apply_state_gate`——会话中途发生压缩时，`read_history` 从那一轮
    // 起才该出现（见 `tools::STATE_GATED_TOOLS`）。
    base_tools: Vec<ToolDefinition>,
    mode: AgentMode,
    approval_mode: Option<AgentMode>,
    agent_settings: AgentModeSettings,
    approval_cfg: Option<LlmConfig>,
    // Jev 引擎的客户端配置（API Key + 钉住的模型 ID + 全局 NetPolicy）。
    // `None` = 没配 Key；引擎选了 Jev 时审批者仍会构造，但每次调用明确报错，
    // 不静默回退到会话模型。
    jev_cfg: Option<JevConfig>,
    ctx: LoopContext,
) -> LoopOutcome {
    let event_name = format!("agent://stream/{}", task_id);
    let LoopContext {
        ssh,
        session_id,
        app,
        state,
        registry,
        conversation_id,
        conv_db,
        mut cancel_rx,
        is_subtask,
        local_side,
        prompt_origin,
        hooks,
        extensions,
        plugin_memory,
        mut model_routing,
        mut user_input,
    } = ctx;

    // 组装期间发生的断开可能早于任务登记。登记后再复核一次，仍走正常的取消
    // 收尾（保留用户消息与回合锚点）。本机子任务的 "local" 是哨兵，不需要 SSH。
    if !local_side && !ssh.is_connected(&session_id).await {
        log::info!("Agent task {task_id} 的 SSH 会话 {session_id} 已断开，按停止收场");
        crate::agent::manager::request_cancel(&state, &task_id);
    }

    // 在标题、历史和压缩读取正文之前完成改写。拒绝时撤回前端乐观消息，
    // 避免下一轮把未通过检查的原文当成历史再发出。
    if !is_subtask && prompt_origin.is_user_input() {
        use crate::agent::hooks::emit_change;
        match hooks
            .user_message(&mut messages, &mut user_input, &mut cancel_rx)
            .await
        {
            Ok(checked) => {
                let rewritten = hooks.accept(checked);
                state.memory.reflector.on_user_accepted(&conversation_id);
                if let Some(text) = rewritten {
                    emit_change(&app, &event_name, &conversation_id, None, Some(&text));
                }
            }
            Err(outcome) => {
                emit_change(&app, &event_name, &conversation_id, None, None);
                return outcome;
            }
        }
    }

    // 回合锚点先写入并回执。标题插件等待期间断线也不应撤回已经送达的消息。
    let (persister, mut is_notice_turn, turn_anchor_id) = prepare_turn(
        conv_db,
        &conversation_id,
        prompt_origin,
        user_input.as_ref(),
        &mut messages,
        &state,
        &task_id,
    );
    // 回合锚点已落库：把库内 id 广播出去，前端把刚发的那条 user/notice 消息
    // （live 临时 id）对上库内身份。此刻前端早已 append 该消息并挂好监听
    // （startTask 的顺序保证），事件不会落空。
    if let Some(anchor_id) = turn_anchor_id.as_ref() {
        emit_message_saved(
            &app,
            &event_name,
            &conversation_id,
            if is_notice_turn { ROLE_NOTICE } else { "user" },
            anchor_id,
            None,
        );
        let title_service = extensions
            .as_ref()
            .map(|ext| ext.history_service(ProviderKind::ConversationTitle));
        if let Some(title) = Box::pin(history_services::title(
            title_service.as_ref(),
            &persister,
            &messages,
            user_input.as_ref(),
            !is_subtask && !is_notice_turn,
            &mut cancel_rx,
        ))
        .await
        {
            emit_event(
                &app,
                &event_name,
                serde_json::json!({
                    "type":"conversationTitle", "conversationId":conversation_id,
                    "dbId":anchor_id, "title":title
                }),
            );
        }
    }
    drop(user_input);

    if let Some(memory) = plugin_memory {
        if let Err(error) = memory.inject(&state, &mut messages, &mut cancel_rx).await {
            if matches!(error, crate::error::AppError::Cancelled(_)) || *cancel_rx.borrow() {
                return LoopOutcome::Cancelled;
            }
            // 记忆是参考资料。读取失败仍能聊天，绝不改读内置库或向模型披露错误详情。
            if !is_subtask && !is_notice_turn {
                crate::emit_event(
                    &app,
                    &event_name,
                    serde_json::json!({
                        "type": "pluginMemoryUnavailable",
                        "conversationId": conversation_id,
                    }),
                );
            }
        }
    }
    let max_rounds = agent_settings.max_tool_rounds.max(10);
    // 上下文超限恢复预算：每成功一轮重置（对齐 DSH maxOverflowRetries 语义）
    let mut overflow_retries = 0usize;
    // 压力压缩的真实锚点：上一轮请求 provider 报的 prompt_tokens（精确值）。
    // chars/4 估算对中文/图片系统性低估，单靠它判压力会在面板已显示 100% 时
    // 压缩沉默；锚点每轮请求后刷新、压缩后失效（见 phases.rs 的 request_round_reply）。
    // 启动兜底：任务重启后的第一轮还没有内存锚点，用落库最近一次请求的真实值。
    let mut pressure_anchor: Option<u64> = persister
        .conv_db
        .conversation_usage(&conversation_id)
        .ok()
        .and_then(|usage| usage.last_context)
        .filter(|last| !last.estimated)
        .map(|last| last.used_tokens);
    // 连续哑火（无可见正文、无工具调用）计数：模型产出可见正文或工具调用即清零，
    // 上限见 `EMPTY_REPLY_MAX_RETRIES`。
    let mut empty_reply_retries = 0usize;

    // Wrap the manager in Arc so the dispatcher's command approver can share
    // it without cloning the underlying HTTP client / config.
    let llm_manager = std::sync::Arc::new(llm_manager);

    let selection = extensions
        .as_ref()
        .map(|ext| ext.history_service(ProviderKind::HistorySummary));
    let summarizer_manager;
    // 独立任务连历史摘要也不需要。没有模型接收摘要，不得为它解析凭据或触发压缩。
    let summary = if llm_manager.is_disabled() {
        None
    } else if let Some(service) = selection.as_ref().filter(|s| s.custom()) {
        Some(Summary::Plugin {
            service,
            persister: &persister,
        })
    } else {
        summarizer_manager = resolve_summarizer_manager(&state, &conversation_id).await;
        Some(Summary::Builtin {
            manager: summarizer_manager.as_deref().unwrap_or(&llm_manager),
            images: Some((&state, &conversation_id)),
            selection: selection.as_ref(),
            persister: Some(&persister),
        })
    };
    let task_context = extensions
        .as_ref()
        .and_then(|ext| ext.task_context())
        .map(task_context::TaskData::new);

    // Create the dispatcher once and reuse it.
    let dispatcher = std::sync::Arc::new(ToolDispatcher::new(
        mode.clone(),
        approval_mode,
        agent_settings.clone(),
        task_id.clone(),
        app.clone(),
        state.clone(),
        registry.clone(),
        llm_manager.clone(),
        approval_cfg,
        jev_cfg,
        hooks.clone(),
    ));

    // 设置快照的共享句柄：dispatcher 的审批判定用的是上面那份 `agent_settings.clone()`
    // （任务启动时读的一次），工具 ctx 也拿同一份 —— `local_subagent` 要在自己内部
    // 重算一遍「dispatcher 问不问」（补问面恰好是它不问的组合），两处输入必须是同一个
    // 值，否则任务中途改设置会让两边错位（重复问 / 谁都不问）。
    let agent_settings_snapshot = std::sync::Arc::new(agent_settings.clone());

    // 续跑时只补缺失的计划，随后所有进度只随工具结果追加。
    phases::restore_plan_context(&state, &task_id, &mut messages);
    let mut task_tools = crate::agent::manager::TaskTools::new(base_tools);
    let mut history_images = crate::agent::message_images::HistoryImages::default();
    let mut previous_tools = Vec::new();
    // 随任务而非会话或插件存活。取消或离开循环时，未批准的步骤随即释放。
    let team_queue = crate::agent::hooks::workflow::TeamQueue::default();
    let engine = crate::agent::hooks::workflow::EngineState::default();
    'round: for round in 0..max_rounds {
        log::info!("Agent {} round {}", task_id, round);
        let previous = std::mem::take(&mut previous_tools);
        let workflow = crate::agent::hooks::workflow::WorkflowRound {
            hooks: &hooks,
            registry: &registry,
            round: round + 1,
            max_rounds,
            previous: &previous,
            team: &team_queue,
            engine: &engine,
        };

        // 单轮 LLM 请求（原回合体前半段原样搬出）：取消检查、工具
        // 门控、压力压缩、流式请求、用量记账与错误/溢出处置。
        let assistant_msg = match request_round_reply(
            &state,
            &mut history_images,
            &app,
            &event_name,
            &task_id,
            &conversation_id,
            &mut messages,
            &mut task_tools,
            summary.as_ref(),
            task_context.as_ref(),
            &persister,
            &llm_manager,
            &mut cancel_rx,
            &mut overflow_retries,
            &mut pressure_anchor,
            &mut is_notice_turn,
            is_subtask,
            &agent_settings,
            &mode,
            turn_anchor_id.as_deref(),
            &workflow,
            model_routing.as_mut(),
        )
        .await
        {
            RoundOutcome::Reply(msg) => msg,
            RoundOutcome::Continue => continue 'round,
            RoundOutcome::Stop(outcome) => return outcome,
        };

        // 2. max-tokens 截断处理（对齐 DSH BlockAssembler：丢弃未闭合的 tool-call block）。
        //    finish_reason == "length" 时，工具调用参数可能被截断不完整，执行会以残缺
        //    参数跑命令（安全相关）。整体丢弃 tool_calls（无法区分完整/残缺），
        //    并把本轮视为"未完成"：有文本则保存后继续下一轮补完，无文本则检查无进展预算。
        let truncated = assistant_msg.finish_reason.as_deref() == Some("length");
        let mut assistant_msg = assistant_msg;
        if truncated {
            if let Some(calls) = assistant_msg.tool_calls.take() {
                if !calls.is_empty() {
                    log::info!(
                        "Agent {} response truncated at token cap: dropped {} incomplete tool call(s)",
                        task_id,
                        calls.len()
                    );
                }
            }
        }

        // 3. Check if assistant returned tool calls
        //
        //    子 agent 交回：`hand_back` 不执行，它的 `report` 就是这一轮的最终回复。
        //    在落库之前把它从本轮调用里摘掉（它在子 agent 的对话历史里从不出现），
        //    后面的落库与收尾走的都是「模型直接给出结论」那条链路（机制见
        //    `tools/hand_back.rs`）。
        let hand_back = if is_subtask {
            assistant_msg.tool_calls.as_mut().and_then(take_hand_back)
        } else {
            None
        };
        let finish_policy = phases::FinishPolicy {
            is_notice_turn,
            can_continue: round + 1 < max_rounds,
        };
        let tool_calls = assistant_msg.tool_calls.clone().unwrap_or_default();
        if tool_calls.is_empty() {
            // 这一轮没有别的调用：交回的内容就是最终回复。
            if let Some(hand_back) = &hand_back {
                assistant_msg.content = hand_back.report.clone();
            }
            // 无工具调用的回复处置（原 if 块原样搬出）：哑火补问 / 作业结算
            // 注入 / 计划收尾提醒 / 自然结束。
            match finish_text_reply(
                &state,
                &app,
                &event_name,
                &task_id,
                &mut messages,
                &persister,
                &mut empty_reply_retries,
                finish_policy,
                truncated,
                assistant_msg,
                hand_back.as_ref(),
            )
            .await
            {
                TextReplyOutcome::Continue => continue 'round,
                TextReplyOutcome::Stop(LoopOutcome::Completed(text)) if engine.awaits_reply() => {
                    // 完整回复已通过收尾守卫。申请续跑不会抹去本次回复或回滚其费用。
                    let decision = tokio::select! {
                        biased;
                        _ = cancel_rx.wait_for(|stopped| *stopped) => return LoopOutcome::Cancelled,
                        result = Box::pin(workflow.after_reply(
                            &app, &state, &task_id, &mode, &text
                        )) => result,
                    };
                    if *cancel_rx.borrow() || is_task_cancelled(&state, &task_id) {
                        return LoopOutcome::Cancelled;
                    }
                    match decision {
                        Ok(AfterReply::Interjection) => continue 'round,
                        Ok(AfterReply::Resume) => {
                            // 已完成的答复有独立的历史记录。续跑不能再往这条气泡追加。
                            emit_event(
                                &app,
                                &event_name,
                                serde_json::json!({
                                    "type":"pluginEngineContinued", "conversationId":conversation_id,
                                }),
                            );
                            continue 'round;
                        }
                        Ok(AfterReply::Complete) => return LoopOutcome::Completed(text),
                        Err(outcome) => return outcome,
                    }
                }
                TextReplyOutcome::Stop(outcome) => return outcome,
            }
        }

        let schedule = match Box::pin(hooks.tool_schedule(
            &mode,
            round + 1,
            &tool_calls,
            &mut cancel_rx,
        ))
        .await
        {
            Ok(schedule) => schedule,
            Err(outcome) => return outcome,
        };

        // 这一轮只放了建议卡片：卡片执行完就收尾，结论文字就是这条消息的正文
        // （机制见 `tools/suggest_next.rs`）。要在正文被落库搬走之前取出来。
        let card_conclusion = (hooks.allows_tool(suggest_next::SUGGEST_NEXT_TOOL)
            && suggest_next::ends_turn(&tool_calls))
        .then(|| strip_thinking_tags(&assistant_msg.content));

        // 3. 将带 tool_calls 的 assistant 消息写入 history。（原样搬出）
        //    首个工具调用标识把整组关联到这条助手记录。没有正文时，前端也能按
        //    原顺序引用它，下一轮由后端从库里取回完整调用组和加密思考。
        if let Some(db_id) = persist_assistant_tool_calls(
            &persister,
            &tool_calls,
            assistant_msg,
            &mut messages,
            &mut empty_reply_retries,
        ) {
            emit_message_saved(
                &app,
                &event_name,
                &conversation_id,
                "assistant",
                &db_id,
                tool_calls.first().map(|call| call.id.as_str()),
            );
        }

        // 4. Execute tool calls via the dispatcher.
        //    Concurrent-safe tools (like `SubagentTool`) are batched and run in parallel using
        //    `futures::future::join_all`. Sequential tools are run one by one to preserve
        //    causal order, security policies (read-before-edit), and approval flows.
        //    （分批 + 逐批执行 + 结果回填，原样搬出）
        //
        //    能走到这里的调用都会执行并落结果：交回用的那次 `hand_back` 在上面已经被
        //    摘掉，不在这里面。
        let batch = execute_tool_batches(
            &state,
            &app,
            &event_name,
            &task_id,
            &session_id,
            &conversation_id,
            &ssh,
            &dispatcher,
            &registry,
            &mut messages,
            &persister,
            local_side,
            &agent_settings_snapshot,
            &tool_calls,
            &schedule,
            hooks.tracks_workflow().then_some(&mut previous_tools),
        )
        .await;

        if batch.cancelled || is_task_cancelled(&state, &task_id) {
            log::info!(
                "Agent task {} cancelled during tool batch execution, stopping",
                task_id
            );
            return LoopOutcome::Cancelled;
        }

        // 子 agent 交回，且同一轮里还调用了别的工具：其它调用执行完之后，这一轮以
        // 交回的内容收尾。交回的内容是另起的一条纯文本 assistant——落库与收尾守卫
        // 都走 `finish_text_reply`，与「模型直接给出结论」完全相同。
        if let Some(hand_back) = &hand_back {
            log::info!(
                "Agent {} 子agent 交回主 agent（调用 {}）",
                task_id,
                hand_back.tool_call_id
            );
            match finish_text_reply(
                &state,
                &app,
                &event_name,
                &task_id,
                &mut messages,
                &persister,
                &mut empty_reply_retries,
                finish_policy,
                false,
                LlmMessage::assistant(hand_back.report.clone()),
                Some(hand_back),
            )
            .await
            {
                TextReplyOutcome::Continue => continue 'round,
                TextReplyOutcome::Stop(outcome) => return outcome,
            }
        }

        // 建议卡片已经展示：本轮就此结束，不再请求模型。收尾守卫与自然结束同一套
        // （有作业刚结算仍会注入告知、回下一轮让模型读结局；计划没收尾仍会提醒）。
        if let Some(conclusion) = card_conclusion.filter(|_| batch.cards_delivered) {
            match finish_turn(
                &state,
                &task_id,
                &mut messages,
                &persister,
                finish_policy,
                conclusion,
                None,
            )
            .await
            {
                TextReplyOutcome::Continue => continue 'round,
                TextReplyOutcome::Stop(outcome) => return outcome,
            }
        }
    }

    LoopOutcome::failed(format!("Agent 达到最大执行轮数 ({max_rounds})，已停止"))
}

#[cfg(test)]
mod tests {
    use super::tool_exec::{group_tool_calls_into_batches, interruption_notice};
    use super::{
        build_job_settlement_notice, classify_text_reply, round_context_snapshot,
        PersistedAssistantToolCall, PersistedToolResult, TextReply, MAX_CONCURRENT_TOOL_EXECUTIONS,
    };
    use crate::agent::risk::Disposition;
    use crate::agent::tools::CommandHost;
    use crate::agent::tools::{AgentTool, ToolContext, ToolOutput, ToolRegistry};
    use crate::error::AppError;
    use crate::llm::provider::ToolCall;
    use async_trait::async_trait;
    use serde_json::json;
    use std::sync::Arc;

    struct DummyTool {
        name: String,
        concurrent: bool,
    }

    #[async_trait]
    impl AgentTool for DummyTool {
        fn name(&self) -> &str {
            &self.name
        }
        fn description(&self) -> &str {
            "dummy"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            json!({})
        }
        fn disposition(&self) -> Disposition {
            Disposition::Allow
        }
        fn is_concurrent_safe(&self) -> bool {
            self.concurrent
        }
        async fn execute(
            &self,
            _params: serde_json::Value,
            _ctx: &ToolContext,
        ) -> Result<ToolOutput, AppError> {
            Ok(ToolOutput::ok("ok", "dummy"))
        }
    }

    #[test]
    fn group_tool_calls_batches_adjacent_concurrent_tools() {
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(DummyTool {
            name: "subagent".into(),
            concurrent: true,
        }));
        registry.register(Arc::new(DummyTool {
            name: "bash".into(),
            concurrent: false,
        }));
        registry.register(Arc::new(DummyTool {
            name: "read_file".into(),
            concurrent: false,
        }));

        let calls = vec![
            ToolCall {
                id: "c1".into(),
                name: "subagent".into(),
                arguments: json!({"prompt": "subtask 1"}),
            },
            ToolCall {
                id: "c2".into(),
                name: "subagent".into(),
                arguments: json!({"prompt": "subtask 2"}),
            },
            ToolCall {
                id: "c3".into(),
                name: "bash".into(),
                arguments: json!({"command": "ls"}),
            },
            ToolCall {
                id: "c4".into(),
                name: "subagent".into(),
                arguments: json!({"prompt": "subtask 3"}),
            },
            ToolCall {
                id: "c5".into(),
                name: "read_file".into(),
                arguments: json!({"path": "/tmp/a"}),
            },
        ];

        let batches = group_tool_calls_into_batches(&calls, &registry, &Default::default());
        assert_eq!(batches.len(), 4);

        // Batch 0: [c1, c2] concurrent
        assert!(batches[0].is_concurrent);
        assert_eq!(batches[0].calls.len(), 2);
        assert_eq!(batches[0].calls[0].0, 0);
        assert_eq!(batches[0].calls[0].1.id, "c1");
        assert_eq!(batches[0].calls[1].0, 1);
        assert_eq!(batches[0].calls[1].1.id, "c2");

        // Batch 1: [c3] sequential
        assert!(!batches[1].is_concurrent);
        assert_eq!(batches[1].calls.len(), 1);
        assert_eq!(batches[1].calls[0].0, 2);
        assert_eq!(batches[1].calls[0].1.id, "c3");

        // Batch 2: [c4] concurrent (single call in batch)
        assert!(batches[2].is_concurrent);
        assert_eq!(batches[2].calls.len(), 1);
        assert_eq!(batches[2].calls[0].0, 3);
        assert_eq!(batches[2].calls[0].1.id, "c4");

        // Batch 3: [c5] sequential
        assert!(!batches[3].is_concurrent);
        assert_eq!(batches[3].calls.len(), 1);
        assert_eq!(batches[3].calls[0].0, 4);
        assert_eq!(batches[3].calls[0].1.id, "c5");
    }

    #[test]
    fn tool_registry_batches_keep_sequential_boundaries_and_original_indexes() {
        use crate::agent::hooks::tool_registry::ToolSchedule;
        let mut registry = ToolRegistry::new();
        for (name, concurrent) in [("safe", true), ("sequential", false)] {
            registry.register(Arc::new(DummyTool {
                name: name.into(),
                concurrent,
            }));
        }
        let calls: Vec<_> = ["safe", "safe", "sequential", "safe", "safe"]
            .into_iter()
            .enumerate()
            .map(|(i, name)| ToolCall {
                id: format!("id-{i}"),
                name: name.into(),
                arguments: json!({"original":i}),
            })
            .collect();
        // 同组不得强行并发非安全工具，跨组不得自动合并相邻的安全工具。
        let plan = ToolSchedule::checked(vec![vec![4, 2, 3], vec![1, 0]], calls.len()).unwrap();
        let batches = group_tool_calls_into_batches(&calls, &registry, &plan);
        assert_eq!(batches.len(), 4);
        assert!(!batches[1].is_concurrent);
        assert_eq!(batches[3].calls.len(), 2);
        let indexes: Vec<_> = batches
            .iter()
            .flat_map(|batch| &batch.calls)
            .map(|&(i, call)| {
                assert_eq!(call.arguments["original"], i);
                assert_eq!(call.id, format!("id-{i}"));
                i
            })
            .collect();
        assert_eq!(indexes, [4, 2, 3, 1, 0]);
    }

    #[test]
    fn group_tool_calls_all_concurrent() {
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(DummyTool {
            name: "subagent".into(),
            concurrent: true,
        }));

        let calls = vec![
            ToolCall {
                id: "c1".into(),
                name: "subagent".into(),
                arguments: json!({"prompt": "subtask 1"}),
            },
            ToolCall {
                id: "c2".into(),
                name: "subagent".into(),
                arguments: json!({"prompt": "subtask 2"}),
            },
            ToolCall {
                id: "c3".into(),
                name: "subagent".into(),
                arguments: json!({"prompt": "subtask 3"}),
            },
        ];

        let batches = group_tool_calls_into_batches(&calls, &registry, &Default::default());
        assert_eq!(batches.len(), 1);
        assert!(batches[0].is_concurrent);
        assert_eq!(batches[0].calls.len(), 3);
    }

    #[tokio::test]
    async fn concurrent_semaphore_limits_in_flight_tasks() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let active = Arc::new(AtomicUsize::new(0));
        let max_observed = Arc::new(AtomicUsize::new(0));
        let semaphore = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_TOOL_EXECUTIONS));

        let total_tasks = 25;
        let futures = (0..total_tasks).map(|idx| {
            let sem = semaphore.clone();
            let act = active.clone();
            let max_obs = max_observed.clone();
            async move {
                let _permit = sem.acquire().await.unwrap();
                let current = act.fetch_add(1, Ordering::SeqCst) + 1;
                max_obs.fetch_max(current, Ordering::SeqCst);
                // Simulate some work
                tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
                act.fetch_sub(1, Ordering::SeqCst);
                idx
            }
        });

        let results = futures::future::join_all(futures).await;
        assert_eq!(results.len(), total_tasks);
        for (i, &res) in results.iter().enumerate() {
            assert_eq!(res, i); // preserved original ordering
        }
        assert!(
            max_observed.load(Ordering::SeqCst) <= MAX_CONCURRENT_TOOL_EXECUTIONS,
            "Max concurrent in-flight was {}, expected <= {}",
            max_observed.load(Ordering::SeqCst),
            MAX_CONCURRENT_TOOL_EXECUTIONS
        );
    }

    /// 历史行里这个键叫 `risk_level`、值是五档严重度。老会话必须照样能打开 ——
    /// 这条测试盯的是「别名 + 变体别名」这条兼容链：去掉 `PersistedToolResult`
    /// 上的 `alias = "risk_level"`，或者去掉 `Disposition` 变体上的旧值别名，
    /// 这里都会解析失败。
    #[test]
    fn persisted_tool_result_reads_legacy_risk_level_key_and_values() {
        let raw = r#"{
            "id": "call-1",
            "name": "bash",
            "arguments": {"command": "ls"},
            "risk_level": "LowRisk",
            "summary": "$ ls",
            "success": true,
            "blocked": false
        }"#;

        let result: PersistedToolResult = serde_json::from_str(raw).unwrap();

        assert!(!result.was_timeout);
        assert!(!result.was_aborted);
        // 值也要映射对：LowRisk 属于四档里的 Allow，不是别的档。
        assert_eq!(result.disposition, crate::agent::risk::Disposition::Allow);
    }

    /// 新写入的行用新键名 `disposition`，读回来不能走别名那条路。
    #[test]
    fn persisted_tool_result_reads_current_disposition_key() {
        let raw = r#"{
            "id": "call-3",
            "name": "bash",
            "arguments": {"command": "reboot"},
            "disposition": "ForceApproval",
            "summary": "$ reboot",
            "success": true,
            "blocked": false
        }"#;

        let result: PersistedToolResult = serde_json::from_str(raw).unwrap();

        assert_eq!(
            result.disposition,
            crate::agent::risk::Disposition::ForceApproval
        );
    }

    #[test]
    fn persisted_tool_result_reads_was_aborted() {
        let raw = r#"{
            "id": "call-2",
            "name": "bash",
            "arguments": {"command": "ls"},
            "risk_level": "Moderate",
            "summary": "$ ls (aborted)",
            "success": false,
            "blocked": false,
            "was_timeout": false,
            "was_aborted": true
        }"#;

        let result: PersistedToolResult = serde_json::from_str(raw).unwrap();

        assert!(result.was_aborted);
        assert_eq!(
            result.disposition,
            crate::agent::risk::Disposition::Approval
        );
    }

    #[test]
    fn persisted_assistant_tool_calls_roundtrip() {
        let calls = vec![
            PersistedAssistantToolCall {
                id: "call-a".into(),
                name: "bash".into(),
                arguments: serde_json::json!({"command": "ls"}),
            },
            PersistedAssistantToolCall {
                id: "call-b".into(),
                name: "system_info".into(),
                arguments: serde_json::json!({"category": "os"}),
            },
        ];
        let json = serde_json::to_string(&calls).unwrap();
        let parsed: Vec<PersistedAssistantToolCall> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, "call-a");
        assert_eq!(parsed[1].name, "system_info");
    }

    fn job_info(
        job_id: &str,
        description: &str,
        command: &str,
        status: crate::command_exec::JobStatus,
    ) -> crate::command_exec::JobInfo {
        crate::command_exec::JobInfo {
            job_id: job_id.into(),
            session_id: "s1".into(),
            task_id: Some("task-1".into()),
            owner_conversation_id: Some("conv-1".into()),
            description: description.into(),
            command: command.into(),
            status,
            detail: None,
            started_at_millis: 0,
            finished_at_millis: Some(1),
            total_output_bytes: 0,
        }
    }

    /// 「整段内容都是思维标签」是一条真实路径：上游的
    /// `is_effectively_empty_response` 看的是**原始** content（非空 → 不触发
    /// 自动重试），`strip_thinking_tags` 把它清成空串。旧守卫只认「截断且为空」，
    /// 于是这种哑火会落一条空 assistant 行、一路走到 Done（Completed）。
    #[test]
    fn text_reply_made_only_of_thinking_tags_is_empty() {
        for raw in [
            "<thinking>先看看磁盘再回答</thinking>",
            "<think>只有思维</think>",
            "<Thought>只有思维</Thought>",
            // 未闭合的思维标签同样清成空（后面的内容都是思维）
            "<thinking>没闭合的思维",
            "",
            "   \n\t ",
        ] {
            let (kind, cleaned) = classify_text_reply(raw, false);
            assert_eq!(kind, TextReply::Empty, "{raw:?} 应判为哑火");
            assert!(cleaned.trim().is_empty(), "{raw:?} 清理后应为空");
        }
        // 截断时同样一份输入走「跳过本片、下一轮补完」，而不是哑火补问
        let (kind, _) = classify_text_reply("<thinking>没说完", true);
        assert_eq!(kind, TextReply::TruncatedEmpty);
    }

    #[test]
    fn empty_truncations_share_one_retry_budget_and_visible_text_resets_it() {
        let mut retries = 0;
        let truncated = classify_text_reply("<think>unfinished", true).0;
        truncated.check_progress(&mut retries).unwrap();
        let error = truncated.check_progress(&mut retries).unwrap_err();
        assert!(error.contains("输出长度上限"));
        TextReply::Visible.check_progress(&mut retries).unwrap();
        assert_eq!(retries, 0);
        truncated.check_progress(&mut retries).unwrap();
        assert!(TextReply::Empty.check_progress(&mut retries).is_err());
    }

    /// 有可见正文（哪怕被思维标签包着）必须照常落库/收尾——守卫不能过宽。
    #[test]
    fn text_reply_with_visible_text_stays_usable() {
        for (raw, expected) in [
            ("正文", "正文"),
            ("正文 <thinking>思维</thinking> 结尾", "正文  结尾"),
            ("<thinking>思维</thinking>正文", "正文"),
        ] {
            let (kind, cleaned) = classify_text_reply(raw, false);
            assert_eq!(kind, TextReply::Visible, "{raw:?}");
            assert_eq!(cleaned, expected);
        }
        // 截断但有正文：不是哑火
        let (kind, cleaned) = classify_text_reply("被截断的正文", true);
        assert_eq!(kind, TextReply::Visible);
        assert_eq!(cleaned, "被截断的正文");
    }

    /// 中断文案必须落到**跑命令的那台机器**上：远端 `bash` 指 ps/pgrep，本机
    /// `local_bash` 指 Get-Process / Stop-Process -Id；两端都不许声称进程已经
    /// 终止（超时 / 取消只停止等待，见 `command_exec::local_transport`）。
    #[test]
    fn interruption_notice_matches_the_machine_the_command_ran_on() {
        let remote = interruption_notice(Some(CommandHost::Remote));
        assert!(remote.contains("SSH 通道"));
        assert!(remote.contains("远端进程不保证已终止"));
        assert!(remote.contains("ps/pgrep"));
        assert!(
            !remote.contains("Get-Process"),
            "远端命令不该指路本机手段：{remote}"
        );

        let local = interruption_notice(Some(CommandHost::Local));
        assert!(local.contains("关闭我们这侧的读端"), "{local}");
        assert!(local.contains("本机进程不保证已结束"), "{local}");
        assert!(
            local.contains("Get-Process") && local.contains("tasklist"),
            "本机命令要指路本机确认手段：{local}"
        );
        assert!(
            local.contains("Stop-Process -Id"),
            "本机命令要指路本机结束手段：{local}"
        );
        assert!(
            local.contains("pgrep") && local.contains("kill <pid>"),
            "其它平台的本机收尾手段也要说：{local}"
        );
        assert!(
            !local.contains("SSH 通道"),
            "本机命令不经 SSH，别把用户引到远端：{local}"
        );
        for text in [&remote, &local] {
            assert!(
                !text.contains("已终止进程") && !text.contains("已杀掉"),
                "取消只停止等待，不得声称进程已结束：{text}"
            );
        }

        // 其余工具（read_file / web_search / …）走中性文案：本机 / 远端都不占。
        let other = interruption_notice(None);
        assert!(other.contains("工具可能已执行完成"), "{other}");
        assert!(!other.contains("Get-Process") && !other.contains("SSH 通道"));
    }

    #[test]
    fn job_settlement_notice_lists_completed_jobs_and_collection_hint() {
        let jobs = vec![
            job_info(
                "job_1",
                "编译 release",
                "cargo build --release",
                crate::command_exec::JobStatus::Completed,
            ),
            job_info(
                "job_2",
                "下载模型",
                "wget big.bin",
                crate::command_exec::JobStatus::Killed,
            ),
        ];
        let notice = build_job_settlement_notice(&jobs, 0);
        assert!(notice.contains("job_1"));
        assert!(notice.contains("编译 release"));
        assert!(notice.contains("已完成"));
        assert!(notice.contains("job_2"));
        assert!(notice.contains("已被终止"));
        assert!(notice.contains("job_output"));
        // 单条 notice 覆盖全部作业（一次决策，不逐条打断）
        assert!(notice.contains("job_1") && notice.contains("job_2"));
    }

    /// 被终止的作业通知要说明「不是你终止的」和「进程不保证已结束」，并按机器分档；
    /// 正常完成的作业不带这段。
    #[test]
    fn killed_job_notice_carries_lifecycle_reminder_per_host() {
        use crate::command_exec::JobStatus;
        let remote =
            build_job_settlement_notice(&[job_info("job_1", "d", "c", JobStatus::Killed)], 0);
        assert!(remote.contains("不是你终止的"), "{remote}");
        assert!(
            remote.contains("ps/pgrep") && remote.contains("远端进程不保证已终止"),
            "{remote}"
        );
        assert!(!remote.contains("Get-Process"), "{remote}");

        let local =
            build_job_settlement_notice(&[job_info("local_job_1", "d", "c", JobStatus::Killed)], 0);
        assert!(
            local.contains("Stop-Process -Id") && local.contains("本机进程不保证已结束"),
            "{local}"
        );
        assert!(!local.contains("nohup/setsid"), "{local}");

        let done =
            build_job_settlement_notice(&[job_info("job_2", "d", "c", JobStatus::Completed)], 0);
        assert!(!done.contains("不保证"), "{done}");
    }

    #[test]
    fn job_settlement_notice_fallback_description_to_command() {
        let jobs = vec![job_info(
            "job_3",
            "",
            "cargo test",
            crate::command_exec::JobStatus::Failed,
        )];
        let notice = build_job_settlement_notice(&jobs, 0);
        assert!(notice.contains("job_3"));
        assert!(notice.contains("cargo test"));
        assert!(notice.contains("执行失败"));
    }

    #[test]
    fn job_settlement_notice_closing_depends_on_remaining_jobs() {
        let jobs = vec![job_info(
            "job_1",
            "编译",
            "make",
            crate::command_exec::JobStatus::Completed,
        )];
        let last = build_job_settlement_notice(&jobs, 0);
        assert!(last.contains("最后一个后台作业"), "{last}");
        assert!(last.contains("完整总结") && last.contains("折叠"), "{last}");
        let more = build_job_settlement_notice(&jobs, 2);
        assert!(more.contains("还有 2 个后台作业仍在运行"), "{more}");
        assert!(more.contains("先不要写最终总结"), "{more}");
        assert!(!more.contains("最后一个后台作业"), "{more}");
        // 收尾句不能被前端误认成作业行
        for t in [&last, &more] {
            assert_eq!(t.lines().filter(|l| l.starts_with("后台作业 ")).count(), 1);
        }
    }

    fn breakdown(
        system: usize,
        tools: usize,
        messages: usize,
    ) -> crate::agent::context::meter::ContextBreakdown {
        crate::agent::context::meter::ContextBreakdown {
            system,
            tools,
            messages,
        }
    }

    /// provider 报了用量：用它的 prompt 总量，**不许**标成估算。
    #[test]
    fn context_snapshot_prefers_provider_usage() {
        let round = crate::llm::provider::TokenUsage {
            prompt_tokens: 84_213,
            completion_tokens: 30,
            total_tokens: 84_243,
            ..Default::default()
        };
        let snap = round_context_snapshot(Some(&round), breakdown(3000, 12_000, 69_213));
        assert_eq!(snap.used_tokens, 84_213);
        assert!(!snap.estimated);
        // 构成始终是估算（provider 不给这个拆分）
        assert_eq!(snap.system_tokens, 3000);
        assert_eq!(snap.tools_tokens, 12_000);
        assert_eq!(snap.message_tokens, 69_213);
    }

    /// provider 没报用量（有些中转会忽略 `include_usage`）：退回本地估算并标
    /// `estimated` —— 环仍有数，但界面会加 `~`，不会把估算讲成精确值。
    #[test]
    fn context_snapshot_falls_back_to_estimate() {
        let snap = round_context_snapshot(None, breakdown(100, 200, 300));
        assert_eq!(snap.used_tokens, 600);
        assert!(snap.estimated);
    }
}
