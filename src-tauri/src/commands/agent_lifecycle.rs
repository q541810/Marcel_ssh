use tauri::{AppHandle, State};
use uuid::Uuid;

use crate::agent::conversation::HistorySnapshot;
use crate::agent::conversation_persister::PromptOrigin;
use crate::agent::manager::{AgentManager, AgentRole, AgentSpec};
use crate::agent::task::AgentMode;
use crate::error::AppError;
use crate::AppState;

#[tauri::command]
pub async fn agent_start_task(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    prompt: Option<String>,
    mode: AgentMode,
    history_snapshot: HistorySnapshot,
    conversation_id: String,
    task_id: Option<String>,
    model_id: Option<String>,
    // 这一轮 prompt 的来源：`None` / 未知值 = 用户自己打的字；
    // `"job_notice"` = 后台作业的结算告知（前端自动继续时带上）。
    // 它决定这条消息在会话里的身份（落库 role）与「算不算用户输入」——
    // 认不出来一律当用户输入，见 `PromptOrigin::from_ipc`。
    origin: Option<String>,
    user_input: Option<serde_json::Value>,
) -> Result<String, AppError> {
    // 先占用再读历史，组装失败时凭据自动释放。成功则交给 manager 持有到写完回合。
    let permit = state.conversation_activity.try_turn(&conversation_id)?;
    // 前端可预生成 task_id 并先挂好事件 listener；旧调用方不传时仍由后端生成。
    let task_id = task_id.unwrap_or_else(|| Uuid::new_v4().to_string());
    // 会话级模型选择（llmRegistry 模型条目 id）；None = 跟随全局默认模型。
    // manager.spawn 的 resolve_override 会按 id 解析，找不到时回落默认。
    let model_override = model_id.filter(|s| !s.trim().is_empty());
    // 快照保留调用时的实时消息与可定位锚点；请求角色、压缩边界和工具协议统一
    // 在后端投影，不把仅落库的内部补问混入此前不可见的实时历史。
    let prompt_origin = PromptOrigin::from_ipc(origin.as_deref());
    if prompt.is_none()
        && (!prompt_origin.is_user_input() || !history_snapshot.has_current_user_prompt())
    {
        return Err(AppError::Agent("未找到本轮用户输入，请重新发送".into()));
    }
    let history = state
        .conversation_db
        .resolve_owned_llm_history(&conversation_id, history_snapshot)
        .map_err(|error| AppError::Agent(format!("读取会话历史失败：{error}")))?;
    let spec = AgentSpec {
        #[cfg(target_os = "android")]
        linux: state.ssh_manager.linux_for(&session_id).await,
        task_id: task_id.clone(),
        mode,
        // 主任务无审批覆盖：命令确认语义跟随自身 mode。
        approval_mode: None,
        role: AgentRole::Main,
        session_id,
        conversation_id,
        prompt,
        history,
        model_override,
        // 主任务的思考强度走会话级选择（`session_efforts`），不经 spec 传。
        reasoning_effort: None,
        prompt_extra: Vec::new(),
        prompt_origin,
        user_input,
    };
    let manager = AgentManager::new(state.inner().clone());
    let handle = manager.spawn_reserved(&app, spec, permit).await?;
    Ok(handle.task_id)
}

/// 只向指定主任务登记，不提前写入消息，也不取消正在进行的操作。
#[tauri::command]
pub async fn agent_request_interjection(
    state: State<'_, AppState>,
    task_id: String,
    conversation_id: String,
    request_id: String,
    prompt: String,
    user_input: Option<serde_json::Value>,
    images_base64: Vec<String>,
) -> Result<bool, AppError> {
    let matches = |task: &crate::agent::task::AgentTask| {
        task.parent_task_id.is_none()
            && task.conversation_id == conversation_id
            && task.status.is_running()
    };
    if !state.agent_tasks.read().get(&task_id).is_some_and(matches) {
        return Ok(false);
    }
    if prompt.trim().is_empty() && images_base64.is_empty() {
        return Err(AppError::Agent("不能插入空消息".into()));
    }
    let image_paths = super::agent_conversation::agent_save_message_images(
        conversation_id.clone(),
        Uuid::new_v4().to_string(),
        images_base64,
    )
    .await?;
    let input = crate::agent::interjection::Pending {
        id: request_id,
        prompt,
        user_input,
        image_paths,
        committed: Default::default(),
    };
    let mut tasks = state.agent_tasks.write();
    let Some(task) = tasks.get_mut(&task_id).filter(|task| matches(task)) else {
        return Ok(false);
    };
    task.interjection.schedule(input)?;
    Ok(true)
}

/// 只有仍待发送的同一次请求可撤销或强制。写入和强制只能有一个拿到它。
#[tauri::command]
pub async fn agent_change_interjection(
    app: AppHandle,
    state: State<'_, AppState>,
    task_id: String,
    request_id: String,
    force: bool,
) -> Result<bool, AppError> {
    let pending = state
        .agent_tasks
        .write()
        .get_mut(&task_id)
        .and_then(|task| {
            crate::agent::interjection::InterjectionSlot::withdraw(task, &request_id, force)
        });
    if pending.is_none() {
        return Ok(false);
    }
    drop(pending);
    if force {
        crate::agent::manager::stop_task_cascade(&app, state.inner(), &task_id).await;
    }
    Ok(true)
}

/// 停止一个任务及其全部子 agent。
///
/// 整段停止语义只有一份实现（[`crate::agent::manager::stop_task_cascade`]）：
/// 「SSH 会话断开 → 级联停止」的观察者走的是同一个函数，两条触发不允许分叉。
#[tauri::command]
pub async fn agent_stop_task(
    app: AppHandle,
    state: State<'_, AppState>,
    task_id: String,
) -> Result<(), AppError> {
    crate::agent::manager::stop_task_cascade(&app, state.inner(), &task_id).await;
    Ok(())
}

#[tauri::command]
pub async fn agent_approve_operation(
    app: AppHandle,
    state: State<'_, AppState>,
    task_id: String,
    operation_id: String,
) -> Result<(), AppError> {
    state
        .agent_interaction
        .respond_approval(&app, &task_id, &operation_id, true, None);
    Ok(())
}

#[tauri::command]
/// 拒绝一次待审批的操作。
///
/// `reason` 可选，会**原样转达给模型** —— 不说理由时模型只知道"被拒了"，于是换个
/// 写法再试，用户被迫反复拒绝。说了理由它才有依据调整方向。
pub async fn agent_reject_operation(
    app: AppHandle,
    state: State<'_, AppState>,
    task_id: String,
    operation_id: String,
    reason: Option<String>,
) -> Result<(), AppError> {
    state
        .agent_interaction
        .respond_approval(&app, &task_id, &operation_id, false, reason);
    Ok(())
}

#[tauri::command]
pub async fn agent_answer_question(
    app: AppHandle,
    state: State<'_, AppState>,
    task_id: String,
    question_id: String,
    answers: Vec<serde_json::Value>,
) -> Result<(), AppError> {
    state
        .agent_interaction
        .respond_question(&app, &task_id, &question_id, answers);
    Ok(())
}
