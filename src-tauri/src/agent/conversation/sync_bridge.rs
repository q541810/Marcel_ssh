//! 会话库接入跨设备同步的薄适配：把 `ConversationDb` 包成 `sync::streams::ConvDbHandle`。
//!
//! 为什么实现放在 agent 这一侧：同步驱动只认 `ConvDbHandle` 接口，由上层把具体库接进来；
//! 反过来让 `sync::streams` 认识会话库，就是下层依赖上层。接线在 `lib.rs`。

use std::sync::Arc;

use crate::error::AppError;
use crate::sync::core::hlc::HlcClock;
use crate::sync::rows::{
    AliasMap, CaptureOptions, CapturedRows, RowApplied, RowOp, DEFAULT_MAX_SEGMENT_BYTES,
};
use crate::sync::streams::ConvDbHandle;

use super::ConversationDb;

type OnDeleted = Box<dyn Fn(&str) + Send + Sync>;

/// 把 [`ConversationDb`] 包成 [`ConvDbHandle`]。
///
/// 单独一个包装类型而不是直接 `impl ConvDbHandle for ConversationDb`：驱动只认接口，
/// 具体库由上层接线（`lib.rs`）塞进来；T4 也可以照这个形状给自己的 `MemoryStore`
/// 写一个同样薄的包装。
pub struct ConversationHandle {
    db: Arc<ConversationDb>,
    on_deleted: Option<OnDeleted>,
}

impl ConversationHandle {
    pub fn new(db: Arc<ConversationDb>) -> Self {
        Self {
            db,
            on_deleted: None,
        }
    }

    /// 本机授权不进入同步流。仅在数据库确认会话确实消失后通知宿主清理。
    pub(crate) fn on_deleted(mut self, callback: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.on_deleted = Some(Box::new(callback));
        self
    }
}

impl ConvDbHandle for ConversationHandle {
    fn capture(
        &self,
        clock: &mut HlcClock,
        device: &str,
        wall_ms: u64,
        aliases: &AliasMap,
        options: CaptureOptions,
    ) -> Result<CapturedRows, AppError> {
        self.db
            .sync_capture_with_options(clock, device, wall_ms, aliases, options)
    }

    fn ack(&self, watermark: i64) -> Result<(), AppError> {
        self.db.sync_ack(watermark)
    }

    fn prepare_join(
        &self,
        upload_local: bool,
        device: &str,
    ) -> Result<crate::sync::rows::RestoreSources, AppError> {
        use crate::sync::rows;
        let conn = self.db.conn.lock().unwrap();
        rows::in_savepoint(&conn, "prepare_conv_join", || {
            rows::with_capture_suppressed(&conn, || {
                // 图片有独立的待传队列。空引用表示保留本机图片，但跳过上传。
                let sql = if upload_local {
                    "UPDATE messages SET synced_images_json = NULL
                     WHERE synced_images_json = '[]' AND image_paths_json != '[]'"
                } else {
                    "UPDATE messages SET synced_images_json = '[]'
                     WHERE synced_images_json IS NULL AND image_paths_json != '[]'"
                };
                conn.execute(sql, [])
                    .map_err(|e| AppError::Other(format!("初始化图片同步失败：{e}")))?;
                if upload_local {
                    Ok(Default::default())
                } else {
                    rows::prepare_cloud_join(&conn, crate::sync::streams::CONV_TABLES, device)
                }
            })
        })
    }

    fn apply(&self, ops: &[u8], aliases: &AliasMap) -> Result<RowApplied, AppError> {
        self.db.sync_apply(ops, aliases)
    }

    fn apply_ops(
        &self,
        ops: &[RowOp],
        aliases: &AliasMap,
        rejoining: bool,
    ) -> Result<RowApplied, AppError> {
        self.db.sync_apply_checkpoint(ops, aliases, rejoining)
    }

    fn export_all(&self, device: &str, aliases: &AliasMap) -> Result<Vec<Vec<u8>>, AppError> {
        self.db
            .sync_export_all(device, aliases, DEFAULT_MAX_SEGMENT_BYTES)
    }

    fn pending_count(&self) -> Result<usize, AppError> {
        self.db.sync_pending_count()
    }

    fn for_each_checkpoint_op(
        &self,
        device: &str,
        aliases: &AliasMap,
        sink: &mut dyn FnMut(RowOp) -> Result<(), AppError>,
    ) -> Result<(), AppError> {
        self.db.sync_for_each_checkpoint_op(device, aliases, sink)
    }

    fn row_conversation(&self, table: &str, row_id: &str) -> Option<String> {
        self.db.sync_row_conversation(table, row_id)
    }

    fn row_exists(&self, table: &str, row_id: &str) -> bool {
        self.db.sync_row_exists(table, row_id)
    }

    fn ack_rows(&self, rows: &[(String, String)]) -> Result<(), AppError> {
        self.db.sync_ack_rows(rows)
    }

    fn pending_synced_images(&self) -> Result<Vec<(String, Vec<String>)>, AppError> {
        self.db.sync_pending_images()
    }

    fn set_synced_images(&self, message_id: &str, json: &str) -> Result<(), AppError> {
        self.db.sync_set_images(message_id, json)
    }

    fn purge_conversation(&self, conversation_id: &str) -> Result<(), AppError> {
        self.db.sync_purge_conversation(conversation_id)?;
        if let Some(notify) = &self.on_deleted {
            if self
                .db
                .get_conversation(conversation_id)
                .map_err(|error| AppError::Agent(format!("核对已删除对话失败：{error}")))?
                .is_none()
            {
                notify(conversation_id);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::conversation::test_support::create_test_db;
    use std::sync::Mutex;

    #[test]
    fn remote_tombstone_only_removes_local_choices_for_a_missing_conversation() {
        let db = Arc::new(create_test_db());
        let id = db.create_conversation("connection", "保留组合").unwrap().id;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let output = Arc::clone(&seen);
        let handle = ConversationHandle::new(Arc::clone(&db))
            .on_deleted(move |deleted| output.lock().unwrap().push(deleted.to_owned()));
        handle.purge_conversation(&id).unwrap();
        db.archive_conversation(&id).unwrap();
        handle.purge_conversation(&id).unwrap();
        assert!(seen.lock().unwrap().is_empty());
        db.delete_conversation(&id).unwrap();
        handle.purge_conversation(&id).unwrap();
        assert_eq!(*seen.lock().unwrap(), [id]);
    }
}
