//! 主任务的一次插话。只在操作之间消费，和停止、撤销、强制插入共用任务表的写锁。
//! 内容仍由原队列保管，收到落库回执才出队。任务克隆不复制附件正文。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::completion::LoopOutcome;
use super::conversation_persister::{image_paths_only_this_turn, ConversationPersister};
use super::task::{AgentStatus, AgentTask, TurnState};
use crate::error::AppError;
use crate::llm::provider::LlmMessage;
use crate::llm::streaming::StreamEvent;
use crate::{emit_event, AppState};

#[derive(Clone, Debug, Default)]
pub(crate) struct InterjectionSlot {
    vision: bool,
    pending: Option<Arc<Pending>>,
    // 已经为这条消息让过路，不能再撤销并让未执行的调用无故消失。
    reserved: bool,
    forced_id: Option<String>,
}

#[derive(Debug)]
pub(crate) struct Pending {
    pub id: String,
    pub prompt: String,
    pub user_input: Option<serde_json::Value>,
    pub image_paths: Vec<String>,
    pub committed: AtomicBool,
}

impl Drop for Pending {
    fn drop(&mut self) {
        // 新建的缓存只在插话成功写入后交给历史。原草稿的图片始终归前端队列。
        if self.committed.load(Ordering::Relaxed) {
            return;
        }
        for path in &self.image_paths {
            let _ = crate::image_store::delete_image(path);
        }
    }
}

impl InterjectionSlot {
    pub fn new(vision: bool) -> Self {
        Self {
            vision,
            ..Self::default()
        }
    }

    pub fn schedule(&mut self, input: Pending) -> Result<(), AppError> {
        if self.pending.is_some() {
            return Err(AppError::Agent("已有消息等待插入".into()));
        }
        if !input.image_paths.is_empty()
            && (!self.vision || image_paths_only_this_turn(input.user_input.as_ref()))
        {
            let paths = input
                .user_input
                .as_ref()
                .and_then(|v| v["imageOriginalPaths"].as_array());
            if !paths.is_some_and(|paths| {
                paths.len() == input.image_paths.len()
                    && paths
                        .iter()
                        .all(|p| p.as_str().is_some_and(|s| !s.is_empty()))
            }) {
                return Err(AppError::Agent(
                    "本次插入只能发送路径，部分图片没有本机路径，可取回消息后重新选择模型".into(),
                ));
            }
        }
        self.pending = Some(Arc::new(input));
        self.reserved = false;
        Ok(())
    }

    /// 返回待回收的内容，调用者在释放任务锁后丢弃。已在写库时即使点强制也不能停任务。
    pub fn withdraw(task: &mut AgentTask, id: &str, force: bool) -> Option<Arc<Pending>> {
        let slot = &mut task.interjection;
        if !task.status.is_running() || slot.pending.as_ref()?.id != id || (slot.reserved && !force)
        {
            return None;
        }
        let pending = slot.pending.take();
        if force {
            slot.forced_id = Some(id.to_owned());
            task.transition_to(AgentStatus::Cancelled);
        }
        pending
    }

    pub fn finish(&mut self) -> Option<String> {
        self.pending = None;
        self.forced_id.take()
    }
}

/// 因插话决定跳过新工具或继续请求模型时，同步锁定这条输入。
/// 此后若撤回，就会留下没有原因的跳过记录，或让模型凭空多回答一次。
pub(super) fn reserve(state: &AppState, task_id: &str) -> bool {
    let mut tasks = state.agent_tasks.write();
    let Some(task) = tasks.get_mut(task_id) else {
        return false;
    };
    if task.interjection.pending.is_none() {
        return false;
    }
    task.interjection.reserved = true;
    true
}

/// 下一次模型请求前在原任务中开启新一轮，保留工具历史、计划、审批策略和后台作业。
pub(super) async fn deliver(
    state: &AppState,
    app: &tauri::AppHandle,
    event_name: &str,
    task_id: &str,
    messages: &mut Vec<LlmMessage>,
    hooks: &super::hooks::PluginHooks,
    cancel: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<bool, LoopOutcome> {
    let (pending, conversation_id) = {
        let mut tasks = state.agent_tasks.write();
        let Some(task) = tasks.get_mut(task_id) else {
            return Ok(false);
        };
        if !task.status.is_running() {
            return Err(LoopOutcome::Cancelled);
        }
        let Some(pending) = task.interjection.pending.take() else {
            return Ok(false);
        };
        (pending, task.conversation_id.clone())
    };
    let mut input = pending;
    let (prompt, mut metadata) = match Arc::get_mut(&mut input) {
        Some(input) => (std::mem::take(&mut input.prompt), input.user_input.take()),
        None => (input.prompt.clone(), input.user_input.clone()),
    };
    let mut msg = LlmMessage::user(prompt);
    let now = chrono::Utc::now();
    msg.sent_at = Some(now);
    if !input.image_paths.is_empty() {
        msg.image_paths = Some(input.image_paths.clone());
    }
    // 任务锁已释放。失败时不广播出队回执，原稿和原图仍由前端队列保管。
    let checked = hooks
        .user_message(std::slice::from_mut(&mut msg), &mut metadata, cancel)
        .await?;
    let persister =
        ConversationPersister::new(state.conversation_db.clone(), conversation_id.clone());
    let Some(db_id) = persister.begin_turn(std::slice::from_mut(&mut msg), metadata.as_ref())
    else {
        return Err(LoopOutcome::failed(
            "插话未能写入对话，消息已保留在队列中".into(),
        ));
    };
    input.committed.store(true, Ordering::Relaxed);
    let rewritten = hooks.accept(checked);
    state.memory.reflector.on_user_accepted(&conversation_id);
    msg.db_id_known = true;
    messages.push(msg);
    let previous = state
        .agent_tasks
        .write()
        .get_mut(task_id)
        .and_then(|task| task.turn_anchor_id.replace(db_id.clone()));
    if let Some(anchor) = previous {
        persister.end_turn(&anchor, TurnState::Completed);
    }
    if let Some(text) = rewritten {
        super::hooks::emit_change(
            app,
            event_name,
            &conversation_id,
            Some(&input.id),
            Some(&text),
        );
    }
    emit_event(
        app,
        event_name,
        StreamEvent::InterjectionApplied {
            request_id: input.id.clone(),
            db_id,
            timestamp: now.to_rfc3339(),
            image_paths: input.image_paths.clone(),
        },
    );
    Ok(true)
}
