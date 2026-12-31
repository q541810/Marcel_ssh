//! 内置复盘进度随对话同步。插件的进度单独记录在本机，同步表结构保持不变。
use std::collections::HashMap;

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::{now_rfc3339, MemoryStore, StoreError, StoreResult};

/// 复盘进度：本会话已复盘到哪条消息（含）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReflectionProgress {
    pub anchor_message_id: String,
    pub anchor_created_at: String,
}

impl ReflectionProgress {
    pub(super) fn forked(self, id_map: &HashMap<String, String>, last: (&str, &str)) -> Self {
        match id_map.get(&self.anchor_message_id) {
            Some(id) => Self {
                anchor_message_id: id.clone(),
                ..self
            },
            None => Self {
                anchor_message_id: last.0.to_owned(),
                anchor_created_at: last.1.to_owned(),
            },
        }
    }
}

pub(super) fn plugin_progress_key(cid: &str) -> String {
    format!("plugin_reflection:{cid}")
}

fn progress_json(progress: &ReflectionProgress) -> StoreResult<String> {
    serde_json::to_string(progress).map_err(|_| StoreError::Invalid("插件复盘进度编码失败".into()))
}

impl MemoryStore {
    pub fn progress(&self, conversation_id: &str) -> StoreResult<Option<ReflectionProgress>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT anchor_message_id, anchor_created_at FROM reflection_progress \
                 WHERE conversation_id = ?1",
                [conversation_id],
                |row| {
                    Ok(ReflectionProgress {
                        anchor_message_id: row.get(0)?,
                        anchor_created_at: row.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn set_progress(&self, conversation_id: &str, p: &ReflectionProgress) -> StoreResult<()> {
        self.lock().execute(
            "INSERT INTO reflection_progress (conversation_id, anchor_message_id, anchor_created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT(conversation_id) DO UPDATE SET \
             anchor_message_id = excluded.anchor_message_id, \
             anchor_created_at = excluded.anchor_created_at, updated_at = excluded.updated_at",
            params![conversation_id, p.anchor_message_id, p.anchor_created_at, now_rfc3339()],
        )?;
        Ok(())
    }

    /// 插件选择、授权和数据在本机，同步的内置游标不能替它跳过消息，反之亦然。
    /// 一次只选一个记忆服务。换库、换账号时还由服务的切换时间限制转写下界。
    pub(in crate::memory) fn plugin_progress(
        &self,
        cid: &str,
    ) -> StoreResult<Option<ReflectionProgress>> {
        self.meta(&plugin_progress_key(cid))?
            .map(|raw| {
                serde_json::from_str(&raw)
                    .map_err(|_| StoreError::Invalid("插件复盘进度损坏".into()))
            })
            .transpose()
    }

    /// 仅认领自读取后未被别的进程处理过的段。不能拿着数据库锁等待插件。
    pub(in crate::memory) fn claim_plugin_progress(
        &self,
        cid: &str,
        previous: Option<&ReflectionProgress>,
        next: &ReflectionProgress,
    ) -> StoreResult<bool> {
        let key = plugin_progress_key(cid);
        let value = progress_json(next)?;
        let conn = self.lock();
        let changed = match previous {
            Some(previous) => conn.execute(
                "UPDATE meta SET value=?2 WHERE key=?1 AND value=?3",
                params![key, value, progress_json(previous)?],
            )?,
            None => conn.execute(
                "INSERT OR IGNORE INTO meta (key, value) VALUES (?1, ?2)",
                params![key, value],
            )?,
        };
        Ok(changed == 1)
    }
}
