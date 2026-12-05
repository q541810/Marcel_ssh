// 消息历史的分页读取：界面首屏只取活跃段末尾一页、只读历史向前 / 向后翻页、
// 搜索命中附近的双向窗口。都是「从某个游标取一页」的查询，与 `messages.rs` 的
// 行存取共用同一份列清单与行映射（列序错位是静默的，不能有第二份）。
//
// 模型历史不走这里：它需要完整活跃段，见 `messages.rs::load_active_messages`。

use rusqlite::{Connection, OptionalExtension, Result as RusqliteResult};

use super::messages::{
    messages_select_columns, ActiveMessagesResult, MessageWindowResult, MESSAGES_COLUMNS,
};
use super::ConversationDb;

type MessagePosition = (String, i64);

impl ConversationDb {
    fn message_position(
        conn: &Connection,
        conversation_id: &str,
        message_id: &str,
    ) -> RusqliteResult<Option<MessagePosition>> {
        conn.query_row(
            "SELECT created_at, rowid FROM messages WHERE conversation_id = ?1 AND id = ?2",
            [conversation_id, message_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
    }

    /// 从某条消息向后取页；探针一条用于 has_later，返回值仍严格不超过 limit。
    pub(crate) fn load_messages_after(
        &self,
        conversation_id: &str,
        after_message_id: &str,
        limit: usize,
    ) -> RusqliteResult<MessageWindowResult> {
        let conn = self.conn.lock().unwrap();
        let Some((created_at, rowid)) =
            Self::message_position(&conn, conversation_id, after_message_id)?
        else {
            return Ok(MessageWindowResult { messages: vec![], has_earlier: false, has_later: false });
        };
        let mut stmt = conn.prepare(&format!(
            "SELECT {} FROM messages
             WHERE conversation_id = ?1
               AND (created_at > ?2 OR (created_at = ?2 AND rowid > ?3))
             ORDER BY created_at ASC, rowid ASC
             LIMIT ?4",
            messages_select_columns()
        ))?;
        let mut messages = stmt
            .query_map(
                rusqlite::params![conversation_id, created_at, rowid, limit as i64 + 1],
                Self::map_stored_message,
            )?
            .collect::<RusqliteResult<Vec<_>>>()?;
        let has_later = messages.len() > limit;
        if has_later {
            messages.truncate(limit);
        }
        let has_earlier = true; // 当前结果一定在 after_message_id 之后。
        Ok(MessageWindowResult { messages, has_earlier, has_later })
    }

    /// 搜索定位：以命中行为锚点，取其之前 `before_limit` 行与之后 `after_limit` 行。
    /// 命中行自身总是返回，因而前后两页各 50 条也能覆盖窗口，不需要整会话扫描。
    pub fn load_message_window_around(
        &self,
        conversation_id: &str,
        anchor_message_id: &str,
        before_limit: usize,
        after_limit: usize,
    ) -> RusqliteResult<MessageWindowResult> {
        let conn = self.conn.lock().unwrap();
        let Some((created_at, rowid)) =
            Self::message_position(&conn, conversation_id, anchor_message_id)?
        else {
            return Ok(MessageWindowResult { messages: vec![], has_earlier: false, has_later: false });
        };

        let mut before_stmt = conn.prepare(&format!(
            "SELECT {} FROM messages
             WHERE conversation_id = ?1
               AND (created_at < ?2 OR (created_at = ?2 AND rowid < ?3))
             ORDER BY created_at DESC, rowid DESC
             LIMIT ?4",
            messages_select_columns()
        ))?;
        let mut before = before_stmt
            .query_map(
                rusqlite::params![conversation_id, created_at, rowid, before_limit as i64 + 1],
                Self::map_stored_message,
            )?
            .collect::<RusqliteResult<Vec<_>>>()?;
        let has_earlier = before.len() > before_limit;
        if has_earlier {
            before.truncate(before_limit);
        }
        before.reverse();

        let anchor = conn.query_row(
            &format!(
                "SELECT {} FROM messages WHERE conversation_id = ?1 AND id = ?2",
                messages_select_columns()
            ),
            [conversation_id, anchor_message_id],
            Self::map_stored_message,
        )?;

        let mut after_stmt = conn.prepare(&format!(
            "SELECT {} FROM messages
             WHERE conversation_id = ?1
               AND (created_at > ?2 OR (created_at = ?2 AND rowid > ?3))
             ORDER BY created_at ASC, rowid ASC
             LIMIT ?4",
            messages_select_columns()
        ))?;
        let mut after = after_stmt
            .query_map(
                rusqlite::params![conversation_id, created_at, rowid, after_limit as i64 + 1],
                Self::map_stored_message,
            )?
            .collect::<RusqliteResult<Vec<_>>>()?;
        let has_later = after.len() > after_limit;
        if has_later {
            after.truncate(after_limit);
        }
        let mut messages = before;
        messages.push(anchor);
        messages.extend(after);
        Ok(MessageWindowResult { messages, has_earlier, has_later })
    }

    /// 界面首次展示专用：只取活跃段的末尾一页，探针多取一条判断活跃段是否截尾。
    /// `has_earlier` 仍表示整条会话在已返回窗口之前是否还有内容，供向上翻页使用。
    /// 模型历史不得走这里；它需要 [`Self::load_active_messages`] 的完整活跃段。
    pub fn load_active_display_messages(
        &self,
        conversation_id: &str,
        limit: usize,
    ) -> RusqliteResult<ActiveMessagesResult> {
        let conn = self.conn.lock().unwrap();
        let checkpoint = Self::latest_checkpoint(&conn, conversation_id)?;
        let limit = limit.max(1);
        let probe_limit = (limit as i64).saturating_add(1);
        let columns = messages_select_columns();

        let mut positioned = if let Some((_, cp_created_at, cp_rowid)) = &checkpoint {
            conn.prepare(&format!(
                "SELECT {columns}, rowid, created_at
                 FROM messages
                 WHERE conversation_id = ?1
                   AND (created_at > ?2 OR (created_at = ?2 AND rowid >= ?3))
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT ?4"
            ))?
            .query_map(
                rusqlite::params![conversation_id, cp_created_at, cp_rowid, probe_limit],
                |row| {
                    Ok((
                        row.get::<_, i64>(MESSAGES_COLUMNS.len())?,
                        row.get::<_, String>(MESSAGES_COLUMNS.len() + 1)?,
                        Self::map_stored_message(row)?,
                    ))
                },
            )?
            .collect::<RusqliteResult<Vec<_>>>()?
        } else {
            conn.prepare(&format!(
                "SELECT {columns}, rowid, created_at
                 FROM messages
                 WHERE conversation_id = ?1
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT ?2"
            ))?
            .query_map(rusqlite::params![conversation_id, probe_limit], |row| {
                Ok((
                    row.get::<_, i64>(MESSAGES_COLUMNS.len())?,
                    row.get::<_, String>(MESSAGES_COLUMNS.len() + 1)?,
                    Self::map_stored_message(row)?,
                ))
            })?
            .collect::<RusqliteResult<Vec<_>>>()?
        };

        let active_truncated = positioned.len() > limit;
        if active_truncated {
            positioned.truncate(limit);
        }
        positioned.reverse();

        let has_earlier = if let Some((first_rowid, first_created_at, _)) = positioned.first() {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages
                 WHERE conversation_id = ?1
                   AND (created_at < ?2 OR (created_at = ?2 AND rowid < ?3)))",
                rusqlite::params![conversation_id, first_created_at, first_rowid],
                |row| row.get(0),
            )?
        } else {
            false
        };
        let messages = positioned
            .into_iter()
            .map(|(_, _, message)| message)
            .collect();
        Ok(ActiveMessagesResult {
            messages,
            has_earlier,
            checkpoint_id: checkpoint.map(|(id, _, _)| id),
            active_truncated,
        })
    }
}
