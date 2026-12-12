//! 同一会话一次只允许一轮任务或一次手动压缩。占用从读历史前开始，直到最后
//! 一次写入结束。任务表只记录已经组装好的任务，取消通道只能表示是否还能发信号，
//! 两者都不足以判定这个区间。

use crate::cancel::{CancellationRegistry, Registration};
use crate::error::AppError;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Default)]
pub(crate) struct ConversationActivity {
    active: Arc<Mutex<HashMap<String, Operation>>>,
    compactions: CancellationRegistry,
}

#[derive(Clone, Copy)]
enum Operation {
    Turn,
    Compact,
}

#[must_use]
pub(crate) struct TurnPermit {
    id: String,
    owner: ConversationActivity,
}

impl TurnPermit {
    pub(crate) fn covers(&self, activity: &ConversationActivity, id: &str) -> bool {
        self.id == id && Arc::ptr_eq(&self.owner.active, &activity.active)
    }
}

impl Drop for TurnPermit {
    fn drop(&mut self) {
        self.owner.active.lock().remove(&self.id);
    }
}

#[must_use]
pub(crate) struct CompactionPermit {
    // 字段按声明顺序析构，先注销旧通道，再放行同一会话的下一次操作。
    registration: Registration,
    _permit: TurnPermit,
}

impl CompactionPermit {
    pub(crate) fn receiver(&self) -> tokio::sync::watch::Receiver<bool> {
        self.registration.receiver()
    }
}

impl ConversationActivity {
    fn acquire(&self, id: &str, operation: Operation) -> Result<TurnPermit, AppError> {
        let mut active = self.active.lock();
        if let Some(current) = active.get(id) {
            return Err(AppError::ConversationBusy(match current {
                Operation::Turn => "会话正在处理任务，请等本轮结束后再试".into(),
                Operation::Compact => "会话正在压缩上下文，请等待完成或取消后再试".into(),
            }));
        }
        active.insert(id.to_owned(), operation);
        Ok(TurnPermit {
            id: id.to_owned(),
            owner: self.clone(),
        })
    }

    pub(crate) fn try_turn(&self, id: &str) -> Result<TurnPermit, AppError> {
        self.acquire(id, Operation::Turn)
    }

    pub(crate) fn try_compact(&self, id: &str) -> Result<CompactionPermit, AppError> {
        let permit = self.acquire(id, Operation::Compact)?;
        Ok(CompactionPermit {
            registration: self.compactions.register(id),
            _permit: permit,
        })
    }

    pub(crate) fn cancel_compaction(&self, id: &str) -> bool {
        self.compactions.cancel(id)
    }

    pub(crate) fn is_busy(&self, id: &str) -> bool {
        self.active.lock().contains_key(id)
    }

    pub(crate) fn is_any_busy(&self, ids: &[String]) -> bool {
        let active = self.active.lock();
        ids.iter().any(|id| active.contains_key(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_excludes_other_writers_only_in_its_conversation() {
        let activity = ConversationActivity::default();
        let entry = activity.clone();
        let turn = activity.try_turn("a").unwrap();
        assert!(matches!(
            entry.try_turn("a"),
            Err(AppError::ConversationBusy(_))
        ));
        assert!(matches!(
            entry.try_compact("a"),
            Err(AppError::ConversationBusy(_))
        ));
        assert!(!entry.cancel_compaction("a"));
        let _other = entry.try_compact("b").unwrap();
        drop(turn);
        let _next = entry.try_turn("a").unwrap();
    }

    #[test]
    fn cancelling_compaction_keeps_exclusion_until_command_returns() {
        let activity = ConversationActivity::default();
        let compact = activity.try_compact("a").unwrap();
        let rx = compact.receiver();
        assert!(activity.cancel_compaction("a"));
        assert!(*rx.borrow());
        assert!(!activity.cancel_compaction("a"));
        assert!(activity.try_turn("a").is_err());
        assert!(activity.try_compact("a").is_err());
        drop(compact);
        let next = activity.try_compact("a").unwrap();
        assert!(!*next.receiver().borrow());
        drop(next);
        assert!(!activity.cancel_compaction("a"));
        assert!(!activity.is_busy("a"));
    }

    #[test]
    fn archive_checks_the_whole_subtree_and_ignores_unrelated_writers() {
        let activity = ConversationActivity::default();
        let ids = ["main".to_string(), "sub".to_string()];
        let _other = activity.try_turn("unrelated").unwrap();
        let child = activity.try_turn("sub").unwrap();
        assert!(activity.is_any_busy(&ids));
        drop(child);
        assert!(!activity.is_any_busy(&ids));
        let _compact = activity.try_compact("sub").unwrap();
        assert!(activity.is_any_busy(&ids));
    }
}
