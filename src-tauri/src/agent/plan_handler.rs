use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tauri::AppHandle;

use crate::agent::task::{AgentTaskPlan, PlanItem, PlanItemStatus};
use crate::agent::tools::plan::acceptance_criteria;
use crate::emit_event;
use crate::llm::provider::{LlmMessage, LlmRole};
use crate::AppState;

/// 恢复或压缩时补入的「当前计划状态」system 消息前缀。
/// 构建与清理共用同一前缀，避免多轮累积污染 history。
pub(crate) const PLAN_CONTEXT_PREFIX: &str = "当前计划:";

/// 计划可以只跟踪进度。只有明确列出验收标准时才额外提醒核对。
fn needs_plan_review(plan: &AgentTaskPlan) -> bool {
    !plan.acceptance_criteria.is_empty()
}

const PLAN_REVIEW: &str = "对照原始请求和后续补充，按「完成任务前的检查」核对计划中的验收标准。实际操作的证据是否覆盖目标范围？后续改动是否让证据失效？有遗漏时在授权范围内继续处理，必要时用 edit_plan 补充步骤。";
const PLAN_WRAP_UP: &str = "请用 update_plan_item 如实更新进度。完成的标 completed，做不了或不再需要的标 failed 或 skipped 并说明原因。";

/// 最后一步真正完成后附在工具返回里的收尾提醒。
///
/// 系统提示词已经要求最终回复自足，但计划完成是模型最容易在这里直接结束的
/// 时机：它可能刚在工具调用前写过总结，随后只调一次 update_plan_item 就收场。
/// 因此在最有效的时机再提醒一次，且只提醒「本次更新让计划进入终态」这一回。
const PLAN_COMPLETION_REMINDER: &str = "计划已全部收尾。请现在给出最终回复：哪怕你上面已经完成了任务的回答，收尾时你也要再说一遍。因为上面的消息都会被折叠，用户看不到。请直接给出完整的交付物或结论，不要只回复“已完成”或“见上文”。";

/// 是否是「计划上下文注入」——恢复或压缩时由 agent loop 生成的那条
/// 消息，**不属于会话历史**。
///
/// 注入与压缩共用这一个判据（别处再写一遍前缀判断就会分叉）：
/// - agent loop 在重建历史时清理旧注入（历史版本曾用 `User` 角色注入，所以
///   两种角色都算，免得老会话里残留的注入被当成用户新发言）；
/// - 压缩选保留尾部时把它排除在预算之外（见 `agent::context` 的
///   `is_transient_injection`）——否则 `retain = 0`（上下文超限恢复）时它会占住
///   唯一的保留位，把最新用户指令整条挤进被压区间；
/// - 落在区间中间的旧快照也不发给摘要模型。
pub(crate) fn is_plan_context_message(m: &LlmMessage) -> bool {
    // 真实用户也可能以「当前计划:」开头。历史临时注入既不落库也没有用户时间戳。
    m.db_id.is_none()
        && m.sent_at.is_none()
        && matches!(m.role, LlmRole::System | LlmRole::User)
        && m.content.starts_with(PLAN_CONTEXT_PREFIX)
}

/// 把 plan 序列化存盘。在 create/update/edit 改完内存 plan 后调用。
/// 失败只记日志，不影响主流程（plan 持久化是 best-effort）。
fn persist_plan(state: &AppState, task_id: &str, plan: &AgentTaskPlan) {
    let conversation_id = state
        .agent_tasks
        .read()
        .get(task_id)
        .map(|t| t.conversation_id.clone());
    let Some(conversation_id) = conversation_id else {
        log::warn!("persist_plan: task {} not found in agent_tasks", task_id);
        return;
    };
    match serde_json::to_string(plan) {
        Ok(plan_json) => {
            if let Err(e) = state
                .conversation_db
                .save_plan(task_id, &conversation_id, &plan_json)
            {
                log::warn!("persist_plan: save_plan failed for task {}: {}", task_id, e);
                return;
            }
            // 成功落盘后写时间点快照，供撤回消息时恢复 plan
            if let Err(e) =
                state
                    .conversation_db
                    .insert_plan_snapshot(&conversation_id, task_id, &plan_json)
            {
                log::warn!(
                    "persist_plan: insert_plan_snapshot failed for task {}: {}",
                    task_id,
                    e
                );
            }
        }
        Err(e) => {
            log::warn!("persist_plan: serialize failed for task {}: {}", task_id, e);
        }
    }
}

/// Events emitted during agent planning and step execution.
///
/// 事件只描述变更，所有变体统一由 `emit_plan_event` 附上整份计划快照。
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub(crate) enum PlanStreamEvent {
    PlanCreated,
    #[serde(rename_all = "camelCase")]
    PlanItemStarted {
        item_id: String,
        title: String,
        index: usize,
        total: usize,
    },
    #[serde(rename_all = "camelCase")]
    PlanItemCompleted {
        item_id: String,
        title: String,
        index: usize,
        total: usize,
    },
    #[serde(rename_all = "camelCase")]
    PlanItemFailed {
        item_id: String,
        title: String,
        error: String,
        index: usize,
        total: usize,
    },
    #[serde(rename_all = "camelCase")]
    PlanItemSkipped {
        item_id: String,
        title: String,
        index: usize,
        total: usize,
    },
    #[serde(rename_all = "camelCase")]
    PlanCompleted {
        completed: usize,
        total: usize,
        failed: usize,
    },
    /// 计划步骤或验收标准被 edit_plan 工具调整。
    /// 整体替换 items，前端无需逐 op 渲染。
    #[serde(rename_all = "camelCase")]
    PlanEdited {
        ops: Vec<serde_json::Value>,
    },
}

/// Emit a plan event to `agent://plan/` channel.
///
/// 不再推到 `agent://stream/`：stream listener 不处理 plan-* 事件，推过去
/// 只会触发 `console.warn('[agent] unknown event type')` 污染控制台。
fn emit_plan_event(app: &AppHandle, task_id: &str, plan: &AgentTaskPlan, event: PlanStreamEvent) {
    #[derive(Clone, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Snapshot<'a> {
        #[serde(flatten)]
        event: PlanStreamEvent,
        items: &'a [PlanItem],
        current_index: usize,
        acceptance_criteria: &'a [String],
    }
    emit_event(
        app,
        &format!("agent://plan/{}", task_id),
        Snapshot {
            event,
            items: &plan.items,
            current_index: plan.current_index,
            acceptance_criteria: &plan.acceptance_criteria,
        },
    );
}

/// 把持久化恢复的 plan 以 `plan-edited` 事件重新发射到 `agent://plan/` 通道。
///
/// 场景：应用重启 / 切换会话后，前端经 `agent_load_plans_by_conversation`
/// 从 SQLite 恢复 plan，此时 agent 没在跑，不会再有 plan-* 实时事件。
/// 但插件（如桌宠）只监听 `plugin://events` 通道，恢复的数据不会触发任何
/// 事件，导致插件侧 plan 状态与主界面脱节。这里在恢复时补发一次全量事件，
/// 让所有监听该通道的插件感知到 plan 已加载。
///
/// `PlanEdited` 变体携带完整 items + current_index，前后端均已兼容该形状。
/// 用 `ops: vec![]` 表示"非编辑触发的整量刷新"。
pub(crate) fn emit_plan_loaded(app: &AppHandle, task_id: &str, plan: &AgentTaskPlan) {
    emit_plan_event(
        app,
        task_id,
        plan,
        PlanStreamEvent::PlanEdited { ops: vec![] },
    );
}

/// 判断 task 是否正在运行（agent 还在跑）。
/// 用于决定向前端发送 plan 时是否需要把 in_progress 降级为 pending。
pub(crate) fn is_task_running_for_load(state: &AppState, task_id: &str) -> bool {
    state
        .agent_tasks
        .read()
        .get(task_id)
        .is_some_and(|t| t.status.is_running())
}

/// 把 plan 的 in_progress item 转为 pending（agent 没跑时的降级）。
///
/// 后端 state.plans 保留真实状态（in_progress），只在**发送给前端**时降级。
/// 这样前端 store 里的 data 就是 pending，UI 不会显示 spinning 误导用户
/// 以为 task 还在跑，排查问题时 data 和 UI 也一致。
///
/// 降级时机：
/// - agent_load_plans_by_conversation 返回前（重启后前端拉取）
/// - task 终止时主动 emit 一次降级后的 plan（见 emit_final_plan_normalized）
pub(crate) fn normalize_plan_for_frontend(plan: &AgentTaskPlan, is_running: bool) -> AgentTaskPlan {
    if is_running {
        return plan.clone();
    }
    let mut normalized = plan.clone();
    for item in &mut normalized.items {
        if item.status == PlanItemStatus::InProgress {
            item.status = PlanItemStatus::Pending;
        }
    }
    normalized
}

/// task 终止时调用：如果 plan 有非终态 item，emit 一次降级后的 plan 给前端。
/// manager 在 emit Done/Error 之前调用，确保前端收到的最终 plan 状态
/// 是降级后的（in_progress → pending），避免 spinning 图标永久转下去。
pub(crate) fn emit_final_plan_normalized(app: &AppHandle, state: &AppState, task_id: &str) {
    let plan = match state.plans.read().get(task_id).cloned() {
        Some(p) => p,
        None => return,
    };
    // agent 已终止，is_running 一定为 false，这里显式传 false
    let normalized = normalize_plan_for_frontend(&plan, false);
    // 只有 plan 确实有变化时才 emit（避免无 plan 或全终态 plan 的无意义 emit）
    if normalized.items == plan.items {
        return;
    }
    emit_plan_event(app, task_id, &normalized, PlanStreamEvent::PlanCreated);
}

/// 恢复或压缩后，历史已包含完整计划及其进度时不重复注入。
pub(crate) fn build_plan_context(
    state: &AppState,
    task_id: &str,
    history: &[LlmMessage],
) -> Option<String> {
    let plans = state.plans.read();
    let plan = plans.get(task_id)?;
    if plan
        .tool_history_digest
        .is_some_and(|expected| history_digest(history) == Some(expected))
    {
        return None;
    }
    render_plan_context(plan)
}

// 只有实际应用的步骤更新才带进度行。失败和验收提醒不改变计划，也不参与历史比对。
const PLAN_PROGRESS: &str = "计划进度：";
const PLAN_FINISHED: &str = "计划已收尾（";

/// 创建和编辑给出全量计划，从这里重新计。更新只有增量，缺少基准时不能单独作证。
fn append_result(
    previous: Option<[u8; 32]>,
    name: &str,
    id: &str,
    output: &str,
) -> Option<[u8; 32]> {
    let base = match name {
        "create_plan" | "edit_plan" if output.lines().any(|line| line == PLAN_CONTEXT_PREFIX) => {
            None
        }
        "update_plan_item" => {
            let progress = output.lines().next_back().unwrap_or_default();
            if !progress.starts_with(PLAN_PROGRESS) && !progress.starts_with(PLAN_FINISHED) {
                return previous;
            }
            Some(previous?)
        }
        _ => return previous,
    };
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, &(base, name, id, output)).ok()?;
    Some(hash.finalize().into())
}

/// 只认本组助手调用配对的结果。缺行、改写或压缩过的计划仍会补最新快照。
fn history_digest(messages: &[LlmMessage]) -> Option<[u8; 32]> {
    let mut digest = None;
    let mut group = &[][..];
    for message in messages {
        if message.role != LlmRole::Tool {
            group = match message.role {
                LlmRole::Assistant => message.tool_calls.as_deref().unwrap_or_default(),
                _ => &[],
            };
            continue;
        }
        if let Some(call) = group
            .iter()
            .find(|c| Some(&c.id) == message.tool_call_id.as_ref())
        {
            digest = append_result(digest, &call.name, &call.id, &message.content);
        }
    }
    digest
}

fn render_plan_context(plan: &AgentTaskPlan) -> Option<String> {
    (!is_plan_complete(plan)).then(|| render_plan_snapshot(plan))
}

fn render_plan_snapshot(plan: &AgentTaskPlan) -> String {
    let status_symbol = |s: &PlanItemStatus| -> &str {
        match s {
            PlanItemStatus::Completed => "\u{2713}",
            PlanItemStatus::InProgress => "\u{25B6}",
            PlanItemStatus::Pending => "\u{25CB}",
            PlanItemStatus::Failed => "\u{2717}",
            PlanItemStatus::Skipped => "\u{2298}",
        }
    };

    let mut lines = Vec::with_capacity(plan.items.len() + 2);
    lines.push(PLAN_CONTEXT_PREFIX.to_string());
    for item in plan.items.iter() {
        let symbol = status_symbol(&item.status);
        // 用 item.id 作为编号，与用户在 PlanList UI 看到的编号一致。
        // id 不重排（删除留空洞），删除后可能跳号（1, 3, 4），但保证
        // LLM 和用户看到的编号指向同一个 item，无歧义。
        lines.push(format!("[{}] {}. {}", symbol, item.id, item.title));
    }
    if needs_plan_review(plan) {
        lines.push("验收标准（预期结果）：".into());
        lines.extend(
            plan.acceptance_criteria
                .iter()
                .map(|goal| format!("- {goal}")),
        );
    }
    if is_plan_complete(plan) {
        lines.push("计划已收尾。".into());
    } else {
        lines.push("请先完成当前步骤，然后调用 update_plan_item 标记状态为 \"completed\"、\"failed\" 或 \"skipped\"。".to_string());
    }

    lines.join("\n")
}

/// 自然结束前的计划收尾提醒。
///
/// 任务准备结束（模型给出最终文本、名下无 running 作业）但计划里仍有非终态项时，
/// 返回一段提醒文本让模型先收尾计划。
///
/// **有界**：同一个任务只提醒一次（复用 `reflection_reminded` —— 与
/// `handle_update_plan_item` 的反思拦截共用「本任务已提醒过」这一个语义，不新开
/// 计数器）。提醒过之后模型再想结束就放行：把「有计划就不许结束」做成硬拦截会把
/// 任务卡死（模型可能已经推进不动那一步了），带一份没写完的计划给出结论，比让
/// 用户永远等下去好。
///
/// `has_plan` 是本任务「有没有计划」的内存镜像（写侧：`handle_create_plan` 与
/// `restore_latest_plan`），先看它再抢 `plans` 的写锁——绝大多数任务没有计划。
pub(crate) fn plan_finish_reminder(state: &AppState, task_id: &str) -> Option<String> {
    let has_plan = state
        .agent_tasks
        .read()
        .get(task_id)
        .is_some_and(|t| t.has_plan);
    let mut plans = state.plans.write();
    let reminder = take_plan_finish_reminder(has_plan, plans.get_mut(task_id))?;
    drop(plans);
    // 保留当前计划快照。提醒标记仅在本任务内有效。
    if let Some(p) = state.plans.read().get(task_id) {
        persist_plan(state, task_id, p);
    }
    Some(reminder)
}

/// [`plan_finish_reminder`] 的判定与状态推进（纯函数，边界直接可测）：
/// - 无计划（`has_plan == false`）或 plan 已被剪掉 → 不提醒；
/// - 没有 item，或 item 全已终态 → 不提醒；
/// - 本任务已提醒过（`reflection_reminded`）→ 放行（不提醒）；
/// - 否则置位并返回提醒文本。
fn take_plan_finish_reminder(has_plan: bool, plan: Option<&mut AgentTaskPlan>) -> Option<String> {
    if !has_plan {
        return None;
    }
    let plan = plan?;
    if plan.items.is_empty() || is_plan_complete(plan) || plan.reflection_reminded {
        return None;
    }
    plan.reflection_reminded = true;

    let mut lines = vec!["你打算给出最终答复，但计划里还有未收尾的步骤：".to_string()];
    for item in plan.items.iter().filter(|i| !is_terminal_status(&i.status)) {
        lines.push(format!("- [{}] {}", item.id, item.title));
    }
    if needs_plan_review(plan) {
        lines.push(PLAN_REVIEW.to_string());
    }
    lines.push(PLAN_WRAP_UP.to_string());
    Some(lines.join("\n"))
}

/// 工具层只校验参数；在这里对照真实计划后才能确认操作是否生效。
pub(crate) enum PlanToolOverride {
    Reminder(String),
    Failure(String),
}

/// 正常进度原地追加到工具结果。需要替换原输出时区分验收提醒和实际错误。
pub(crate) async fn handle_plan_tool_output(
    tool_name: &str,
    tool_call_id: &str,
    task_id: &str,
    meta: &serde_json::Value,
    tool_output: &mut String,
    app: &AppHandle,
    state: &AppState,
) -> Option<PlanToolOverride> {
    let result = match tool_name {
        "create_plan" => {
            if meta["plan_created"] != true {
                return None;
            }
            handle_create_plan(state, task_id, meta, meta["items"].as_array()?);
            if let Some(plan) = state.plans.read().get(task_id) {
                *tool_output = format!("计划已创建:\n{}", render_plan_snapshot(plan));
            }
            None
        }
        "edit_plan" => {
            let edited = meta
                .get("plan_edited")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !edited {
                return None;
            }
            // plan 不存在时返回错误提示，覆盖 tool output（tool 层无 state 访问，
            // 会返回误导性成功）。让 LLM 知道需要先 create_plan。
            if state.plans.read().get(task_id).is_none() {
                return Some(PlanToolOverride::Failure(
                    "当前任务没有 plan，无法执行 edit_plan。请先调用 create_plan 创建计划。"
                        .to_string(),
                ));
            }
            let ops = meta
                .get("ops")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            handle_edit_plan(app, state, task_id, &ops).await;
            if let Some(plan) = state.plans.read().get(task_id) {
                tool_output.push_str("\n\n以下状态取代此前的计划和验收标准。\n");
                tool_output.push_str(&render_plan_snapshot(plan));
            }
            None
        }
        "update_plan_item" => {
            let updated = meta
                .get("plan_item_updated")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !updated {
                return None;
            }
            let item_id = meta
                .get("item_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let status = meta
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let error = meta.get("error").and_then(|v| v.as_str()).map(String::from);
            handle_update_plan_item(app, state, task_id, &item_id, &status, &error, tool_output)
                .await
        }
        _ => return None,
    };
    if result.is_none() {
        // 状态和实际工具结果一起保存，不能把失败或验收拦截当作已完成的进度。
        let snapshot = {
            let mut plans = state.plans.write();
            let plan = plans.get_mut(task_id)?;
            plan.tool_history_digest = append_result(
                plan.tool_history_digest,
                tool_name,
                tool_call_id,
                tool_output,
            );
            plan.clone()
        };
        persist_plan(state, task_id, &snapshot);
        if tool_name == "create_plan" {
            emit_plan_event(app, task_id, &snapshot, PlanStreamEvent::PlanCreated);
        }
    }
    result
}

/// 创建计划；由分派处统一保存工具结果对应的计划并通知前端。
fn handle_create_plan(
    state: &AppState,
    task_id: &str,
    action: &serde_json::Value,
    items_json: &[serde_json::Value],
) {
    let mut plan_items = Vec::with_capacity(items_json.len());
    for item_val in items_json {
        let id = item_val
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        let title = item_val
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("未命名步骤")
            .to_string();
        let status_str = item_val
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("pending");
        let status = match status_str {
            "pending" => PlanItemStatus::Pending,
            "in_progress" => PlanItemStatus::InProgress,
            "completed" => PlanItemStatus::Completed,
            "failed" => PlanItemStatus::Failed,
            "skipped" => PlanItemStatus::Skipped,
            _ => PlanItemStatus::Pending,
        };
        let error = item_val
            .get("error")
            .and_then(|v| v.as_str())
            .map(String::from);
        plan_items.push(PlanItem {
            id,
            title,
            status,
            error,
        });
    }

    let plan = AgentTaskPlan {
        task_id: task_id.to_string(),
        items: plan_items.clone(),
        acceptance_criteria: acceptance_criteria(action).unwrap_or_default(),
        current_index: 0,
        // id 用 1-based（i+1），已用 id 范围 1..=len，下一个未用 id 是 len+1。
        // 之前误初始化为 len，会导致首次 edit_plan add 生成与最后一个 item
        // 相同的 id（都是 len），后续 update/remove 按 id 查找命中错误 item。
        next_item_seq: plan_items.len() + 1,
        tool_history_digest: None,
        reflection_reminded: false,
    };

    state.plans.write().insert(task_id.to_string(), plan);

    if let Some(task) = state.agent_tasks.write().get_mut(task_id) {
        task.has_plan = true;
    }

    log::info!(
        "Plan created for task {} with {} items",
        task_id,
        plan_items.len()
    );
}

/// Process `update_plan_item` tool output: update item status, advance index, emit events.
///
/// 无效步骤返回失败，触发反思拦截返回提醒，其余更新直接写入工具结果。
///
/// 反思拦截逻辑：
/// - 仅当计划有验收标准、本次更新让计划进入终态且本任务尚未提醒时触发。
/// - 触发时：回滚本次状态变更（item 改回原值），设 `reflection_reminded = true`，
///   不 emit PlanCompleted（前端保持"进行中"），返回反思提醒文本
/// - LLM 再次调用 update_plan_item 把最后一个 item 标记为终态时，`reflection_reminded
///   == true`，正常走完成流程，不再拦截
async fn handle_update_plan_item(
    app: &AppHandle,
    state: &AppState,
    task_id: &str,
    item_id: &str,
    status: &str,
    error: &Option<String>,
    tool_output: &mut String,
) -> Option<PlanToolOverride> {
    let mut plans = state.plans.write();
    let Some(plan) = plans.get_mut(task_id) else {
        return Some(PlanToolOverride::Failure(
            "当前任务没有计划，请先调用 create_plan 创建计划。".into(),
        ));
    };

    let Some(item_index) = plan.items.iter().position(|item| item.id == item_id) else {
        let ids = plan
            .items
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>();
        return Some(PlanToolOverride::Failure(if ids.is_empty() {
            "当前计划没有步骤，请先调用 create_plan 创建计划。".into()
        } else {
            format!(
                "步骤 {item_id} 不存在。有效编号：{}。请按有效编号更新。",
                ids.join("、")
            )
        }));
    };
    let total = plan.items.len();
    // 只提醒「本次更新让计划进入终态」这一回；重复把已完成的步骤再标一次
    // completed 不该再把同一段收尾指令塞给模型。
    let was_plan_complete = is_plan_complete(plan);

    let new_status = match status {
        "completed" => PlanItemStatus::Completed,
        "failed" => PlanItemStatus::Failed,
        "skipped" => PlanItemStatus::Skipped,
        "in_progress" => PlanItemStatus::InProgress,
        _ => return None,
    };

    // 记录原状态和原 error，用于反思拦截时回滚
    let original_status = plan.items[item_index].status.clone();
    let original_error = plan.items[item_index].error.clone();

    let title = plan.items[item_index].title.clone();
    plan.items[item_index].status = new_status.clone();
    // 非 failed 终态清除旧 error；failed 设置新 error；其他状态保留原 error
    if matches!(
        new_status,
        PlanItemStatus::Completed | PlanItemStatus::Skipped
    ) {
        plan.items[item_index].error = None;
    } else if let Some(e) = error {
        plan.items[item_index].error = Some(e.clone());
    }
    let error_msg = plan.items[item_index].error.clone();

    // 与自然结束前的提醒共用一次机会，纯进度计划直接收尾。
    if !was_plan_complete
        && !plan.reflection_reminded
        && needs_plan_review(plan)
        && is_plan_complete(plan)
    {
        // 回滚本次状态变更（status 和 error 都恢复原值）
        plan.items[item_index].status = original_status.clone();
        plan.items[item_index].error = original_error;
        plan.reflection_reminded = true;

        log::info!(
            "Plan reflection triggered for task {}: item {} rolled back to {:?}",
            task_id,
            item_id,
            original_status
        );

        let reminder = format!(
            "你尝试把计划的最后一步（{item_id}「{title}」）标记为终态的操作已被系统拦截，已恢复原状态。请核对后再次更新该步骤（本任务只提醒一次）。\n\n{PLAN_REVIEW}\n{PLAN_WRAP_UP}"
        );
        // NLL: plan 的最后一次使用已结束，释放对 plans 的写锁借用
        drop(plans);
        if let Some(p) = state.plans.read().get(task_id) {
            persist_plan(state, task_id, p);
        }
        return Some(PlanToolOverride::Reminder(reminder));
    }

    match new_status {
        PlanItemStatus::InProgress => {
            let event = PlanStreamEvent::PlanItemStarted {
                item_id: item_id.to_string(),
                title,
                index: item_index,
                total,
            };
            emit_plan_event(app, task_id, plan, event);
        }
        PlanItemStatus::Completed => {
            advance_current_index(plan);
            let event = PlanStreamEvent::PlanItemCompleted {
                item_id: item_id.to_string(),
                title,
                index: item_index,
                total,
            };
            emit_plan_event(app, task_id, plan, event);
        }
        PlanItemStatus::Failed => {
            let event = PlanStreamEvent::PlanItemFailed {
                item_id: item_id.to_string(),
                title,
                error: error_msg.unwrap_or_else(|| "未知错误".to_string()),
                index: item_index,
                total,
            };
            emit_plan_event(app, task_id, plan, event);
        }
        PlanItemStatus::Skipped => {
            advance_current_index(plan);
            let event = PlanStreamEvent::PlanItemSkipped {
                item_id: item_id.to_string(),
                title,
                index: item_index,
                total,
            };
            emit_plan_event(app, task_id, plan, event);
        }
        PlanItemStatus::Pending => {}
    }

    if is_plan_complete(plan) {
        let completed = plan
            .items
            .iter()
            .filter(|item| matches!(item.status, PlanItemStatus::Completed))
            .count();
        let failed = plan
            .items
            .iter()
            .filter(|item| matches!(item.status, PlanItemStatus::Failed))
            .count();
        let event = PlanStreamEvent::PlanCompleted {
            completed,
            total,
            failed,
        };
        emit_plan_event(app, task_id, plan, event);
        log::info!(
            "Plan completed for task {}: {}/{} completed, {} failed",
            task_id,
            completed,
            total,
            failed
        );
    }

    let completion_reminder = plan_completion_reminder(was_plan_complete, plan, status);
    let finished = plan
        .items
        .iter()
        .filter(|item| is_terminal_status(&item.status))
        .count();
    let progress = if is_plan_complete(plan) {
        format!("{PLAN_FINISHED}{finished}/{total} 步已结束）。")
    } else {
        format!("{PLAN_PROGRESS}{finished}/{total} 步已结束。")
    };
    if let Some(reminder) = completion_reminder {
        if !tool_output.is_empty() {
            tool_output.push_str("\n\n");
        }
        tool_output.push_str(reminder);
    }
    tool_output.push_str("\n\n");
    tool_output.push_str(&progress);
    None
}

/// Advance current_index to the next Pending item.
fn advance_current_index(plan: &mut AgentTaskPlan) {
    for i in 0..plan.items.len() {
        if matches!(plan.items[i].status, PlanItemStatus::Pending) {
            plan.current_index = i;
            return;
        }
    }
    plan.current_index = plan.items.len();
}

/// 单条 item 是否已到终态（completed / failed / skipped）。
///
/// 「计划收尾了没有」只在这一处定义：`build_plan_context`（要不要注入计划）、
/// `is_plan_complete`（要不要发 PlanCompleted）、`plan_finish_reminder`（能不能
/// 结束任务）全走它，新增状态位时只有这一处要回答。
fn is_terminal_status(status: &PlanItemStatus) -> bool {
    matches!(
        status,
        PlanItemStatus::Completed | PlanItemStatus::Failed | PlanItemStatus::Skipped
    )
}

/// Check whether all plan items are in a terminal state.
fn is_plan_complete(plan: &AgentTaskPlan) -> bool {
    plan.items
        .iter()
        .all(|item| is_terminal_status(&item.status))
}

/// 只有「本次把最后一项标为 completed，且计划因此进入终态」才提醒。
/// failed / skipped 也会让计划收尾，但用户明确要的是最后一步完成成功后的提醒；
/// 反思拦截会在调用本函数前直接返回，因此被回滚的那次不会走到这里。
fn plan_completion_reminder(
    was_plan_complete: bool,
    plan: &AgentTaskPlan,
    status: &str,
) -> Option<&'static str> {
    if !was_plan_complete && status == "completed" && is_plan_complete(plan) {
        Some(PLAN_COMPLETION_REMINDER)
    } else {
        None
    }
}

/// 处理 `edit_plan` 工具输出：按 ops 批量调整 plan 结构（增删改 item）。
///
/// 规则：
/// - `add`：必填 `after_item_id` + `title`，在指定 item 后插入，id 由 `next_item_seq` 生成
/// - `remove`：必填 `item_id`，允许删除 in_progress 的 item
/// - `rename`：必填 `item_id` + `title`
/// - ops 顺序执行，无效 op（item_id 不存在等）跳过不中断
/// - 删除/插入后修正 `current_index`：若指向的 item 不再是 pending/in_progress，重置到第一个 pending
/// - id 不重排，删除留空洞（item-0/item-2 这种），避免 id 漂移
async fn handle_edit_plan(
    app: &AppHandle,
    state: &AppState,
    task_id: &str,
    ops: &[serde_json::Value],
) {
    let mut plans = state.plans.write();
    let Some(plan) = plans.get_mut(task_id) else {
        return;
    };
    let total = plan.items.len();

    let mut applied_ops: Vec<serde_json::Value> = Vec::with_capacity(ops.len());
    for op in ops {
        let action = op.get("action").and_then(|v| v.as_str()).unwrap_or("");
        match action {
            "add" => {
                let after_id = op.get("after_item_id").and_then(|v| v.as_str());
                let title = op
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("未命名步骤");
                let Some(after_id) = after_id else { continue };
                let Some(after_idx) = plan.items.iter().position(|it| it.id == after_id) else {
                    continue;
                };
                let new_id = format!("{}", plan.next_item_seq);
                plan.next_item_seq += 1;
                plan.items.insert(
                    after_idx + 1,
                    PlanItem {
                        id: new_id.clone(),
                        title: title.to_string(),
                        status: PlanItemStatus::Pending,
                        error: None,
                    },
                );
                applied_ops.push(json!({
                    "action": "add",
                    "item_id": new_id,
                    "after_item_id": after_id,
                    "title": title
                }));
            }
            "remove" => {
                let Some(item_id) = op.get("item_id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let Some(idx) = plan.items.iter().position(|it| it.id == item_id) else {
                    continue;
                };
                plan.items.remove(idx);
                applied_ops.push(json!({
                    "action": "remove",
                    "item_id": item_id
                }));
            }
            "rename" => {
                let Some(item_id) = op.get("item_id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let Some(title) = op.get("title").and_then(|v| v.as_str()) else {
                    continue;
                };
                let Some(item) = plan.items.iter_mut().find(|it| it.id == item_id) else {
                    continue;
                };
                item.title = title.to_string();
                applied_ops.push(json!({
                    "action": "rename",
                    "item_id": item_id,
                    "title": title
                }));
            }
            "set_acceptance_criteria" => {
                let Some(criteria) = acceptance_criteria(op) else {
                    continue;
                };
                plan.acceptance_criteria = criteria;
                applied_ops.push(op.clone());
            }
            _ => continue,
        }
    }

    // current_index 修正：若越界或指向的 item 已是终态，重置到第一个 pending
    let need_fix = plan.current_index >= plan.items.len()
        || !matches!(
            plan.items.get(plan.current_index).map(|it| &it.status),
            Some(PlanItemStatus::Pending) | Some(PlanItemStatus::InProgress)
        );
    if need_fix {
        plan.current_index = plan
            .items
            .iter()
            .position(|it| matches!(it.status, PlanItemStatus::Pending))
            .unwrap_or(plan.items.len());
    }

    let event = PlanStreamEvent::PlanEdited {
        ops: applied_ops.clone(),
    };
    emit_plan_event(app, task_id, plan, event);

    log::info!(
        "Plan edited for task {}: {} ops applied, items {} -> {}",
        task_id,
        applied_ops.len(),
        total,
        plan.items.len()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan_with(statuses: &[PlanItemStatus]) -> AgentTaskPlan {
        AgentTaskPlan {
            task_id: "t1".into(),
            items: statuses
                .iter()
                .enumerate()
                .map(|(i, status)| PlanItem {
                    id: (i + 1).to_string(),
                    title: format!("步骤{}", i + 1),
                    status: status.clone(),
                    error: None,
                })
                .collect(),
            current_index: 0,
            acceptance_criteria: vec![],
            next_item_seq: statuses.len() + 1,
            tool_history_digest: None,
            reflection_reminded: false,
        }
    }

    #[test]
    fn only_applied_plan_results_can_change_the_history_digest() {
        let full = format!("计划已创建:\n{PLAN_CONTEXT_PREFIX}\n[○] 1. 检查");
        let base = append_result(None, "create_plan", "c", &full);
        assert!(base.is_some());
        for (name, output) in [
            ("create_plan", "参数无效"),
            ("edit_plan", "拒绝执行"),
            ("update_plan_item", "步骤 2 不存在"),
            ("update_plan_item", PLAN_REVIEW),
        ] {
            assert_eq!(append_result(base, name, "x", output), base);
        }
        let progress = format!("步骤 1 进行中\n\n{PLAN_PROGRESS}0/1 步已结束。");
        let updated = append_result(base, "update_plan_item", "u", &progress);
        assert_ne!(updated, base);
        assert!(append_result(None, "update_plan_item", "u", &progress).is_none());
        assert_eq!(
            append_result(updated, "edit_plan", "edit", &full),
            append_result(None, "edit_plan", "edit", &full)
        );
    }

    #[test]
    fn active_context_preserves_goals_across_reload_and_drops_closed_plans() {
        let mut plan = plan_with(&[PlanItemStatus::Pending]);
        assert!(!render_plan_context(&plan).unwrap().contains("验收标准"));
        plan.acceptance_criteria = vec!["原地址可访问".into(), "数据完整".into()];
        let saved = serde_json::to_string(&plan).unwrap();
        let mut restored: AgentTaskPlan = serde_json::from_str(&saved).unwrap();
        let context = render_plan_context(&restored).unwrap();
        assert!(context.contains("原地址可访问"));
        assert!(context.contains("数据完整"));
        assert!(is_plan_context_message(&LlmMessage::system(context)));
        restored.items[0].status = PlanItemStatus::Completed;
        assert!(render_plan_context(&restored).is_none());
    }

    #[test]
    fn completion_reminder_only_when_completed_update_finishes_plan() {
        let plan = plan_with(&[PlanItemStatus::Completed, PlanItemStatus::Completed]);
        let reminder = plan_completion_reminder(false, &plan, "completed").expect("应提醒");
        assert!(reminder.contains("哪怕你上面已经完成了任务的回答"));
        assert!(reminder.contains("因为上面的消息都会被折叠，用户看不到"));

        assert_eq!(plan_completion_reminder(false, &plan, "failed"), None);
        assert_eq!(plan_completion_reminder(false, &plan, "skipped"), None);
        assert_eq!(plan_completion_reminder(false, &plan, "in_progress"), None);
        assert_eq!(
            plan_completion_reminder(true, &plan, "completed"),
            None,
            "重复标记已完成的计划不再提醒"
        );
    }

    #[test]
    fn completion_reminder_stays_silent_while_plan_is_unfinished() {
        let plan = plan_with(&[PlanItemStatus::Completed, PlanItemStatus::Pending]);
        assert_eq!(plan_completion_reminder(false, &plan, "completed"), None);
    }

    /// 计划还有非终态项 → 提醒一次（并把未收尾的步骤列出来）；置位之后再问就
    /// 不提醒了——这就是「有界」：只打扰一次，之后模型要结束就放行。
    #[test]
    fn finish_reminder_fires_once_when_plan_unfinished() {
        let mut plan = plan_with(&[PlanItemStatus::Completed, PlanItemStatus::Pending]);
        let reminder = take_plan_finish_reminder(true, Some(&mut plan)).expect("应提醒");
        assert!(
            reminder.contains("步骤2"),
            "未收尾的步骤要列出来：{reminder}"
        );
        assert!(
            !reminder.contains("步骤1"),
            "已收尾的步骤不用再列：{reminder}"
        );
        assert!(reminder.contains(PLAN_WRAP_UP));
        assert!(!reminder.contains(PLAN_REVIEW));
        assert!(plan.reflection_reminded, "提醒过要置位");
        assert_eq!(
            take_plan_finish_reminder(true, Some(&mut plan)),
            None,
            "同一个任务只提醒一次"
        );
    }

    #[test]
    fn unfinished_plan_with_criteria_includes_review_in_same_reminder() {
        let mut plan = plan_with(&[PlanItemStatus::InProgress]);
        plan.acceptance_criteria = vec!["原地址可访问".into()];
        let reminder = take_plan_finish_reminder(true, Some(&mut plan)).unwrap();
        assert!(reminder.contains(PLAN_REVIEW));
        assert!(reminder.contains(PLAN_WRAP_UP));
        assert!(take_plan_finish_reminder(true, Some(&mut plan)).is_none());
    }

    /// 全终态 / 空计划 / 无计划 / 计划被剪掉都不提醒，且**不该白白置位**
    /// （置位会吃掉那个任务唯一的一次提醒）。
    #[test]
    fn finish_reminder_stays_silent_when_nothing_to_wrap_up() {
        let mut done = plan_with(&[
            PlanItemStatus::Completed,
            PlanItemStatus::Skipped,
            PlanItemStatus::Failed,
        ]);
        assert_eq!(take_plan_finish_reminder(true, Some(&mut done)), None);
        assert!(!done.reflection_reminded);

        let mut empty = plan_with(&[]);
        assert_eq!(take_plan_finish_reminder(true, Some(&mut empty)), None);
        assert!(!empty.reflection_reminded);

        // has_plan=false（没接线时的恒态）→ 不提醒：有计划的路径才走这套
        let mut pending = plan_with(&[PlanItemStatus::InProgress]);
        assert_eq!(take_plan_finish_reminder(false, Some(&mut pending)), None);
        assert!(!pending.reflection_reminded);

        assert_eq!(take_plan_finish_reminder(true, None), None);
    }

    /// 提醒标记是「本任务已提醒过」的共享语义：反思拦截已经置位时，收尾提醒
    /// 不再重复打扰（同一任务只提醒一次）。
    #[test]
    fn finish_reminder_respects_the_shared_reminded_flag() {
        let mut plan = plan_with(&[PlanItemStatus::Pending]);
        plan.reflection_reminded = true;
        assert_eq!(take_plan_finish_reminder(true, Some(&mut plan)), None);
    }

    /// 注入判据：前缀 + system/user 角色（历史版本用 User 注入过）。
    /// 每轮开头的清理与压缩选保留尾部共用这一份判据。
    #[test]
    fn plan_context_message_predicate() {
        assert!(is_plan_context_message(&LlmMessage::system(format!(
            "{PLAN_CONTEXT_PREFIX} 1. 步骤"
        ))));
        assert!(is_plan_context_message(&LlmMessage::user(format!(
            "{PLAN_CONTEXT_PREFIX} 1. 步骤"
        ))));
        assert!(!is_plan_context_message(&LlmMessage::assistant(format!(
            "{PLAN_CONTEXT_PREFIX} 1. 步骤"
        ))));
        assert!(!is_plan_context_message(&LlmMessage::system(
            "普通系统提示"
        )));
        assert!(!is_plan_context_message(&LlmMessage::user("普通用户消息")));
        let mut user = LlmMessage::user("当前计划: 修改服务");
        user.db_id = Some("user-row".into());
        assert!(!is_plan_context_message(&user));
    }
}
