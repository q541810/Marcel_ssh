// 会话表的 CRUD：创建（含子对话）、列表、全文搜索、改名、touch、置顶、
// 会话级模型/档位记忆、级联删除与跨设备同步的 upsert。
use chrono::Utc;
use rusqlite::OptionalExtension;
use rusqlite::Result as RusqliteResult;
use uuid::Uuid;

use super::model::{Conversation, ConversationSearchResult, ConversationWithMessages};
use super::usage::ConversationUsage;
use super::{escape_like, make_match_snippet};

use super::ConversationDb;

/// 会话表的列清单（顺序必须与 [`conversation_from_row`] 一致）。
/// 列表 / 详情 / 归档列表共用这一份，新增列时只改这里。
const CONVERSATION_COLUMNS: &str = "id, connection_id, title, created_at, updated_at, \
     parent_conversation_id, model_id, pinned, usage_json, forked_from_id, archived_at";

/// 子 agent 对话的派发参数：`continue_id` 续派时据此还原「在哪、什么权限」。
///
/// 为什么落在会话行上而不是从历史里推：任务表只在内存、重启即空；父会话里的工具结果
/// 元数据可能已被压缩归档。会话行与子对话同生共死（级联删除、分叉深拷贝都带着走）。
/// 不放进 `CONVERSATION_COLUMNS`：只有续派路径读它，列表/详情不需要。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SubDispatch {
    /// `"remote"`（`subagent`）| `"local"`（`local_subagent`）。
    pub side: String,
    /// `"plan"`（只读）| `"agent"`（读写）。
    pub mode: String,
    /// 远端多机派发时的目标机器可读名（`host` 参数解析后的 label）；`None` = 派发时
    /// 的当前会话机器。续派时重新按它解析成当前存活的会话 id（会话 id 重连即变）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

fn conversation_from_row(row: &rusqlite::Row<'_>) -> RusqliteResult<Conversation> {
    Ok(Conversation {
        id: row.get(0)?,
        connection_id: row.get(1)?,
        title: row.get(2)?,
        created_at: row
            .get::<_, String>(3)?
            .parse()
            .unwrap_or(chrono::DateTime::<Utc>::MIN_UTC),
        updated_at: row
            .get::<_, String>(4)?
            .parse()
            .unwrap_or(chrono::DateTime::<Utc>::MIN_UTC),
        parent_conversation_id: row.get(5).ok(),
        forked_from_id: row.get(9).ok(),
        model_id: row.get(6).ok(),
        reasoning_effort: None,
        pinned: row.get(7)?,
        usage: ConversationUsage::from_json_column(row.get(8).ok()),
        context_window: None,
        archived_at: row
            .get::<_, Option<String>>(10)?
            .and_then(|s| s.parse().ok()),
    })
}

impl ConversationDb {
    pub fn create_conversation(
        &self,
        connection_id: &str,
        title: &str,
    ) -> RusqliteResult<Conversation> {
        self.insert_conversation(connection_id, title, None)
    }

    /// 创建子agent对话（subagent 工具派发的子 agent 专属）。
    /// parent_conversation_id 记录主对话 id：会话列表据此隐藏子对话，
    /// 子对话内提供"返回主对话"，删除主对话时级联删除子对话。
    pub fn create_sub_conversation(
        &self,
        connection_id: &str,
        title: &str,
        parent_conversation_id: &str,
    ) -> RusqliteResult<Conversation> {
        let conv = self.insert_conversation(connection_id, title, Some(parent_conversation_id))?;
        // 派发子对话让父会话的 `has_readable_history` 单调翻真（`tools_for_round`
        // 的状态门控判据），直接置缓存真，下一轮请求不必再全行扫一遍。
        self.mark_readable_history(parent_conversation_id);
        Ok(conv)
    }

    fn insert_conversation(
        &self,
        connection_id: &str,
        title: &str,
        parent_conversation_id: Option<&str>,
    ) -> RusqliteResult<Conversation> {
        let now = Utc::now();
        let id = Uuid::new_v4().to_string();
        let now_str = now.to_rfc3339();
        let conn = self.conn.lock().unwrap();

        conn.execute(
            "INSERT INTO conversations (id, connection_id, title, created_at, updated_at, parent_conversation_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            (
                &id,
                connection_id,
                title,
                &now_str,
                &now_str,
                parent_conversation_id,
            ),
        )?;

        Ok(Conversation {
            id,
            connection_id: connection_id.to_string(),
            title: title.to_string(),
            created_at: now,
            updated_at: now,
            parent_conversation_id: parent_conversation_id.map(String::from),
            forked_from_id: None,
            model_id: None,
            reasoning_effort: None,
            pinned: false,
            usage: ConversationUsage::default(),
            context_window: None,
            archived_at: None,
        })
    }

    /// 列出某连接下**全部**会话（含归档）。删除/清理/同步等内部路径用它；
    /// 界面列表请用 [`Self::list_active_conversations`]，否则归档项会重新冒出来。
    pub fn list_conversations(&self, connection_id: &str) -> RusqliteResult<Vec<Conversation>> {
        self.query_conversations(
            &format!(
                "SELECT {CONVERSATION_COLUMNS} FROM conversations
                 WHERE connection_id = ?1
                 ORDER BY pinned DESC, updated_at DESC"
            ),
            [connection_id],
        )
    }

    /// 界面默认列表：不含归档项（归档项走 [`Self::list_archived_conversations`]）。
    pub fn list_active_conversations(
        &self,
        connection_id: &str,
    ) -> RusqliteResult<Vec<Conversation>> {
        self.query_conversations(
            &format!(
                "SELECT {CONVERSATION_COLUMNS} FROM conversations
                 WHERE connection_id = ?1 AND archived_at IS NULL
                   AND parent_conversation_id IS NULL
                 ORDER BY pinned DESC, updated_at DESC"
            ),
            [connection_id],
        )
    }

    /// 归档列表：按归档时间从新到旧（与默认列表的时间序分开）。
    pub fn list_archived_conversations(
        &self,
        connection_id: &str,
    ) -> RusqliteResult<Vec<Conversation>> {
        self.query_conversations(
            &format!(
                "SELECT {CONVERSATION_COLUMNS} FROM conversations
                 WHERE connection_id = ?1 AND archived_at IS NOT NULL
                 ORDER BY archived_at DESC"
            ),
            [connection_id],
        )
    }

    fn query_conversations<P: rusqlite::Params>(
        &self,
        sql: &str,
        params: P,
    ) -> RusqliteResult<Vec<Conversation>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(params, conversation_from_row)?;
        let out = rows.collect::<RusqliteResult<Vec<_>>>()?;
        Ok(out)
    }

    /// 全文搜索消息内容，按会话聚合。
    /// - keyword 为空返回空列表
    /// - 每会话最多 200 条匹配 message id（按消息时间升序）
    /// - 最多返回 100 个会话，按 conversations.updated_at 倒序
    pub fn search_conversations(
        &self,
        keyword: &str,
        connection_id: Option<&str>,
        include_archived: bool,
    ) -> RusqliteResult<Vec<ConversationSearchResult>> {
        const MAX_MESSAGE_IDS: usize = 200;
        const MAX_CONVERSATIONS: usize = 100;

        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Ok(vec![]);
        }

        let pattern = format!("%{}%", escape_like(keyword));
        let conn = self.conn.lock().unwrap();

        // 默认只搜未归档会话；归档视图打开「显示已归档」时显式放开。
        let archive_clause = if include_archived {
            ""
        } else {
            "AND c.archived_at IS NULL"
        };

        // 先按会话 updated_at 倒序、消息 created_at 升序取出匹配行，再在内存聚合
        let sql = if connection_id.is_some() {
            format!(
                "SELECT m.id, m.content, m.created_at,
                        c.id, c.title, c.connection_id, c.updated_at
                 FROM messages m
                 INNER JOIN conversations c ON c.id = m.conversation_id
                 WHERE m.content LIKE ?1 ESCAPE '\\' COLLATE NOCASE
                   AND c.connection_id = ?2
                   AND c.parent_conversation_id IS NULL
                   {archive_clause}
                 ORDER BY c.updated_at DESC, m.created_at ASC, m.rowid ASC"
            )
        } else {
            format!(
                "SELECT m.id, m.content, m.created_at,
                        c.id, c.title, c.connection_id, c.updated_at
                 FROM messages m
                 INNER JOIN conversations c ON c.id = m.conversation_id
                 WHERE m.content LIKE ?1 ESCAPE '\\' COLLATE NOCASE
                   AND c.parent_conversation_id IS NULL
                   {archive_clause}
                 ORDER BY c.updated_at DESC, m.created_at ASC, m.rowid ASC"
            )
        };

        let mut stmt = conn.prepare(&sql)?;

        type RowTuple = (String, String, String, String, String, String, String);

        let rows: Vec<RowTuple> = if let Some(cid) = connection_id {
            stmt.query_map(rusqlite::params![pattern, cid], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })?
            .collect::<RusqliteResult<Vec<_>>>()?
        } else {
            stmt.query_map([&pattern], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })?
            .collect::<RusqliteResult<Vec<_>>>()?
        };

        let mut results: Vec<ConversationSearchResult> = Vec::new();
        let mut index_by_conv: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();

        for (msg_id, content, _msg_created, conv_id, title, conn_id, updated_at) in rows {
            if let Some(&idx) = index_by_conv.get(&conv_id) {
                let item = &mut results[idx];
                item.match_count += 1;
                if item.matched_message_ids.len() < MAX_MESSAGE_IDS {
                    item.matched_message_ids.push(msg_id);
                }
            } else {
                if results.len() >= MAX_CONVERSATIONS {
                    // 相同 updated_at 时可能交错，跳过未入选会话即可
                    continue;
                }
                let snippet = make_match_snippet(&content, keyword);
                let updated = updated_at
                    .parse()
                    .unwrap_or(chrono::DateTime::<Utc>::MIN_UTC);
                index_by_conv.insert(conv_id.clone(), results.len());
                results.push(ConversationSearchResult {
                    conversation_id: conv_id,
                    title,
                    connection_id: conn_id,
                    matched_snippet: snippet,
                    match_count: 1,
                    matched_message_ids: vec![msg_id],
                    updated_at: updated,
                });
            }
        }

        // 结果已按首次出现顺序（即 updated_at DESC）构建
        Ok(results)
    }

    pub fn delete_conversation(&self, conversation_id: &str) -> RusqliteResult<()> {
        // 删除的是谁的子对话（删完这行就没了）：父会话的「派发过子对话」判据
        // 可能因此回落，缓存要在删之前拿到 parent 一并失效。
        let parent_id: Option<String> = {
            let conn = self.conn.lock().unwrap();
            conn.query_row(
                "SELECT parent_conversation_id FROM conversations WHERE id = ?1",
                [conversation_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten()
        };
        // 五条语句一个事务（原来逐条自动提交 = 每条一次 fsync；删除整个会话树时
        // 事务数乘以节点数，全在元数据上耗时间）。
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        Self::delete_conversation_rows(&tx, &[conversation_id.to_string()])?;
        tx.commit()?;
        drop(conn);
        self.invalidate_readable_history(conversation_id);
        if let Some(parent) = parent_id.as_deref() {
            self.invalidate_readable_history(parent);
        }
        crate::agent::image_store::delete_conversation_images(conversation_id);
        Ok(())
    }

    /// 级联删除：删除该对话及其全部子agent对话（subagent 工具创建）。
    /// 返回被删除的对话 id 列表（含自身）。
    /// 子agent不能再派发子agent（plan 工具集无 subagent 工具 + 工具内嵌套防御），
    /// 这里用 BFS 遍历防御任何残留的多层结构。
    pub fn delete_conversation_cascade(
        &self,
        conversation_id: &str,
    ) -> RusqliteResult<Vec<String>> {
        let to_delete = self.collect_descendants(conversation_id)?;

        // 树成员的树外 parent（删完就查不到）：其「派发过子对话」判据可能回落，
        // 缓存要在删之前拿到一并失效。树内互为父子的一起删，无需失效。
        let parent_ids: Vec<String> = {
            let conn = self.conn.lock().unwrap();
            let placeholders = to_delete.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT DISTINCT parent_conversation_id FROM conversations
                 WHERE parent_conversation_id IS NOT NULL AND id IN ({placeholders})"
            );
            let mut stmt = conn.prepare(&sql)?;
            let params: Vec<&str> = to_delete.iter().map(|s| s.as_str()).collect();
            let rows: Vec<String> = stmt
                .query_map(rusqlite::params_from_iter(params), |row| {
                    row.get::<_, String>(0)
                })?
                .filter_map(|r| r.ok())
                .collect();
            rows.into_iter()
                .filter(|p| !to_delete.contains(p))
                .collect()
        };

        // 整棵树一个事务（原来每个成员各一个事务 = 节点数 × 5 条自动提交）。
        {
            let mut conn = self.conn.lock().unwrap();
            let tx = conn.transaction()?;
            Self::delete_conversation_rows(&tx, &to_delete)?;
            tx.commit()?;
        }
        for id in &to_delete {
            self.invalidate_readable_history(id);
            // 图片目录在库外（image_store 分桶），逐个删、保持原清理语义。
            crate::agent::image_store::delete_conversation_images(id);
        }
        for parent in &parent_ids {
            self.invalidate_readable_history(parent);
        }
        Ok(to_delete)
    }

    /// 在**调用方事务**里删掉一组会话的全部库内行（消息 / plan 快照 / plan /
    /// 会话行 / 分叉引用置空）。图片目录在库外，由调用方处理。
    ///
    /// **子表的 DELETE 必须在捕获抑制里做**：同步只发一个会话墓碑，不为每条消息各发一个。
    /// 最后一条 `DELETE FROM conversations` 落在抑制范围之外，才是唯一被捕获的那一行
    /// （任务书第一节第 5 条）。抑制装不上（同步触发器没装 / 旧库）时照常删除——同步
    /// 不该成为删除会话的前提，代价只是那一轮多发几个子行墓碑。
    fn delete_conversation_rows(
        tx: &rusqlite::Transaction<'_>,
        ids: &[String],
    ) -> RusqliteResult<()> {
        let placeholders = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        {
            let guard = match crate::sync::rows::suppress_capture(tx) {
                Ok(g) => Some(g),
                Err(e) => {
                    log::warn!("同步：删除会话时无法打开捕获抑制（只影响同步量）: {e}");
                    None
                }
            };
            for table in ["messages", "plan_snapshots", "plans"] {
                let params: Vec<&str> = ids.iter().map(|s| s.as_str()).collect();
                tx.execute(
                    &format!("DELETE FROM {table} WHERE conversation_id IN ({placeholders})"),
                    rusqlite::params_from_iter(params),
                )?;
            }
            drop(guard);
        }
        let params: Vec<&str> = ids.iter().map(|s| s.as_str()).collect();
        tx.execute(
            &format!("DELETE FROM conversations WHERE id IN ({placeholders})"),
            rusqlite::params_from_iter(params),
        )?;
        // 分叉是独立会话：来源没了，分叉照旧可用，只是不再有「返回原会话」可指。
        // 这条 UPDATE 在抑制范围之外：`forked_from_id` 的变化是一处真实改动，该同步出去。
        let params: Vec<&str> = ids.iter().map(|s| s.as_str()).collect();
        tx.execute(
            &format!("UPDATE conversations SET forked_from_id = NULL WHERE forked_from_id IN ({placeholders})"),
            rusqlite::params_from_iter(params),
        )?;
        Ok(())
    }

    /// 该会话 + 全部子agent对话的 id（含自身，BFS 防御多层残结构）。
    fn collect_descendants(&self, conversation_id: &str) -> RusqliteResult<Vec<String>> {
        let mut ids: Vec<String> = vec![conversation_id.to_string()];
        let mut idx = 0;
        while idx < ids.len() {
            let parent = ids[idx].clone();
            let children: Vec<String> = {
                let conn = self.conn.lock().unwrap();
                let mut stmt =
                    conn.prepare("SELECT id FROM conversations WHERE parent_conversation_id = ?1")?;
                let rows: Vec<String> = stmt
                    .query_map([&parent], |row| row.get(0))?
                    .filter_map(|r| r.ok())
                    .collect();
                rows
            };
            for child in children {
                if !ids.contains(&child) {
                    ids.push(child);
                }
            }
            idx += 1;
        }
        Ok(ids)
    }

    /// 归档：写 archived_at、清 pinned，**不动 updated_at**。
    /// 幂等：重复归档不刷新归档时间（保留期从第一次归档算起）。
    pub fn archive_conversation(&self, conversation_id: &str) -> RusqliteResult<bool> {
        let conn = self.conn.lock().unwrap();
        let rows = conn.execute(
            "UPDATE conversations
             SET archived_at = COALESCE(archived_at, ?1), pinned = 0
             WHERE id = ?2",
            (Utc::now().to_rfc3339(), conversation_id),
        )?;
        Ok(rows > 0)
    }

    /// 恢复：清除 archived_at，**不动 updated_at**（回到原日期分组）。
    pub fn unarchive_conversation(&self, conversation_id: &str) -> RusqliteResult<bool> {
        let conn = self.conn.lock().unwrap();
        let rows = conn.execute(
            "UPDATE conversations SET archived_at = NULL WHERE id = ?1",
            [conversation_id],
        )?;
        Ok(rows > 0)
    }

    /// 级联归档：主对话 + 全部子agent对话（与删除同一条 BFS）。
    pub fn archive_conversation_cascade(
        &self,
        conversation_id: &str,
    ) -> RusqliteResult<Vec<String>> {
        let ids = self.collect_descendants(conversation_id)?;
        for id in &ids {
            self.archive_conversation(id)?;
        }
        Ok(ids)
    }

    /// 归档/恢复会覆盖的会话 id 集合（主对话 + 子agent对话）。
    /// 命令层在写库前用它做「正在运行」守卫，保证判定范围与级联范围一致。
    pub fn conversation_subtree_ids(&self, conversation_id: &str) -> RusqliteResult<Vec<String>> {
        self.collect_descendants(conversation_id)
    }

    /// 级联恢复：主对话 + 全部子agent对话。
    pub fn unarchive_conversation_cascade(
        &self,
        conversation_id: &str,
    ) -> RusqliteResult<Vec<String>> {
        let ids = self.collect_descendants(conversation_id)?;
        for id in &ids {
            self.unarchive_conversation(id)?;
        }
        Ok(ids)
    }

    /// 清理归档超过截止时间的会话（含子对话），返回被清理的 id。
    /// 走完整删除逻辑：消息 / plan / 快照 / 图片一并清掉。
    pub fn purge_archived_before(&self, cutoff_rfc3339: &str) -> RusqliteResult<Vec<String>> {
        let ids: Vec<String> = {
            let conn = self.conn.lock().unwrap();
            let mut stmt = conn.prepare(
                "SELECT id FROM conversations
                 WHERE archived_at IS NOT NULL AND archived_at < ?1",
            )?;
            let rows = stmt.query_map([cutoff_rfc3339], |row| row.get(0))?;
            let collected = rows.filter_map(|r| r.ok()).collect();
            collected
        };
        for id in &ids {
            self.delete_conversation(id)?;
        }
        if !ids.is_empty() {
            self.prune_deleted_connection_records()?;
        }
        Ok(ids)
    }

    pub fn delete_conversations_by_connection(&self, connection_id: &str) -> RusqliteResult<()> {
        let ids: Vec<String> = {
            let conn = self.conn.lock().unwrap();
            let mut stmt = conn.prepare("SELECT id FROM conversations WHERE connection_id = ?1")?;
            let rows: Vec<String> = stmt
                .query_map([connection_id], |row| row.get(0))?
                .filter_map(|r| r.ok())
                .collect();
            rows
        };

        for id in ids {
            self.delete_conversation(&id)?;
        }
        self.prune_deleted_connection_records()?;

        Ok(())
    }

    pub fn update_conversation_title(
        &self,
        conversation_id: &str,
        title: &str,
    ) -> RusqliteResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE conversations SET title = ?1, updated_at = ?2 WHERE id = ?3",
            (title, Utc::now().to_rfc3339(), conversation_id),
        )?;
        Ok(())
    }

    pub fn touch_conversation(&self, conversation_id: &str) -> RusqliteResult<()> {
        let conn = self.conn.lock().unwrap();
        Self::touch_at(&conn, conversation_id, &Utc::now().to_rfc3339())
    }

    /// 在**调用方已持有的连接或事务**上刷新 `updated_at`。
    ///
    /// 「写消息 + 顶会话」必须落在同一个事务里：分成两次自动提交时，第二步失败会
    /// 留下「调用方拿到 Err、消息行却已落库」的半成品；也白白多一次提交。
    /// 想在写入路径里顶会话的地方一律走这个，别再在事务外补一句 `touch_conversation`。
    pub(super) fn touch_at(
        conn: &rusqlite::Connection,
        conversation_id: &str,
        now: &str,
    ) -> RusqliteResult<()> {
        conn.execute(
            "UPDATE conversations SET updated_at = ?1 WHERE id = ?2",
            (now, conversation_id),
        )?;
        Ok(())
    }

    /// 读取单个会话的元数据（不含消息）。
    pub fn get_conversation(&self, conversation_id: &str) -> RusqliteResult<Option<Conversation>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT {CONVERSATION_COLUMNS} FROM conversations WHERE id = ?1"
        ))?;
        let mut rows = stmt.query_map([conversation_id], conversation_from_row)?;
        match rows.next() {
            Some(Ok(c)) => Ok(Some(c)),
            Some(Err(e)) => Err(e),
            None => Ok(None),
        }
    }

    /// 记下子 agent 对话的派发参数（建子对话后立刻调用）。
    pub fn set_sub_dispatch(
        &self,
        conversation_id: &str,
        dispatch: &SubDispatch,
    ) -> RusqliteResult<()> {
        let json = serde_json::to_string(dispatch)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE conversations SET sub_dispatch_json = ?1 WHERE id = ?2",
            (json, conversation_id),
        )?;
        Ok(())
    }

    /// 读回子 agent 对话的派发参数；不是子对话 / 旧数据 / 内容读不懂都返回 `None`。
    pub fn get_sub_dispatch(&self, conversation_id: &str) -> RusqliteResult<Option<SubDispatch>> {
        let conn = self.conn.lock().unwrap();
        let raw: Option<String> = conn
            .query_row(
                "SELECT sub_dispatch_json FROM conversations WHERE id = ?1",
                [conversation_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(raw.and_then(|j| serde_json::from_str(&j).ok()))
    }

    /// 设置会话级模型选择（`llmRegistry` 模型条目 id）。
    /// `model_id` 为空串/None = 清除选择，回落全局默认模型。
    /// 返回是否真的有会话被更新。
    pub fn set_conversation_model_id(
        &self,
        conversation_id: &str,
        model_id: Option<&str>,
    ) -> RusqliteResult<bool> {
        let conn = self.conn.lock().unwrap();
        let rows = conn.execute(
            "UPDATE conversations SET model_id = ?1 WHERE id = ?2",
            (model_id, conversation_id),
        )?;
        Ok(rows > 0)
    }

    /// 设置/取消会话置顶。返回是否真的有会话被更新。
    ///
    /// 刻意**不更新 `updated_at`**：置顶是列表视图的元数据，不是内容变更。
    /// 若顺手 touch，取消置顶会把对话打到日期分组最前面，用户的时间序就乱了
    /// （同 `skills::store::apply_user_order` 的口径）。
    pub fn set_conversation_pinned(
        &self,
        conversation_id: &str,
        pinned: bool,
    ) -> RusqliteResult<bool> {
        let conn = self.conn.lock().unwrap();
        let rows = conn.execute(
            "UPDATE conversations SET pinned = ?1 WHERE id = ?2",
            (pinned as i64, conversation_id),
        )?;
        Ok(rows > 0)
    }

    /// 读取会话完整快照（元数据 + 全部消息），用于跨设备同步 push。
    pub fn get_conversation_with_messages(
        &self,
        conversation_id: &str,
    ) -> RusqliteResult<Option<ConversationWithMessages>> {
        let conv = match self.get_conversation(conversation_id)? {
            Some(c) => c,
            None => return Ok(None),
        };
        let messages = self.load_messages(conversation_id)?;
        Ok(Some(ConversationWithMessages {
            conversation: conv,
            messages,
        }))
    }

    /// upsert 会话元数据（用于跨设备同步 pull 应用）。
    /// 注意：不修改 updated_at，保留传入的值（同步语义）。
    /// `model_id` 不再写入——会话级模型已收敛为内存映射（启动时迁移装载），
    /// DB 列仅作旧数据遗留；收到带 model_id 的旧端快照也不落库，避免重新
    /// 固定会话模型（由内存映射的 last-used 语义接管）。
    pub fn upsert_conversation(&self, conv: &Conversation) -> RusqliteResult<()> {
        // 同步可能改挂/摘除 parent（判据第二臂），旧 parent 在覆盖后就查不到了。
        let old_parent: Option<String> = {
            let conn = self.conn.lock().unwrap();
            conn.query_row(
                "SELECT parent_conversation_id FROM conversations WHERE id = ?1",
                [&conv.id],
                |r| r.get(0),
            )
            .optional()?
            .flatten()
        };
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO conversations (id, connection_id, title, created_at, updated_at, parent_conversation_id, pinned, forked_from_id, archived_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                connection_id = excluded.connection_id,
                title = excluded.title,
                created_at = excluded.created_at,
                updated_at = excluded.updated_at,
                parent_conversation_id = excluded.parent_conversation_id,
                pinned = excluded.pinned,
                forked_from_id = excluded.forked_from_id,
                -- 归档状态必须随快照同步：漏掉这一列，另一端 pull 会把归档项
                -- 复活成正常会话，用户会以为归档丢了。
                archived_at = excluded.archived_at",
            (
                &conv.id,
                &conv.connection_id,
                &conv.title,
                conv.created_at.to_rfc3339(),
                conv.updated_at.to_rfc3339(),
                &conv.parent_conversation_id,
                conv.pinned as i64,
                &conv.forked_from_id,
                conv.archived_at.map(|t| t.to_rfc3339()),
            ),
        )?;
        drop(conn);
        // 同步写不经过三个受控翻转点：自身与新旧 parent 的判据缓存一律失效。
        self.invalidate_readable_history(&conv.id);
        if let Some(p) = old_parent.as_deref() {
            self.invalidate_readable_history(p);
        }
        if let Some(p) = conv.parent_conversation_id.as_deref() {
            self.invalidate_readable_history(p);
        }
        Ok(())
    }

    /// 一次性迁移：把旧版持久化的会话级模型选择读入内存映射，并清空 DB 列。
    ///
    /// 旧版 `conversations.model_id` 曾随每个会话落盘（"商鞅分裂"的来源）。
    /// 新架构把「会话 → 模型」收敛为**内存映射**：启动时把存量值搬到调用方
    /// 的内存 map，之后不再落盘。返回 `(conversation_id, model_id)` 列表。
    /// 幂等：列已清空后再调用返回空。
    pub fn take_persisted_model_ids(&self) -> RusqliteResult<Vec<(String, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, model_id FROM conversations WHERE model_id IS NOT NULL AND model_id != ''",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<RusqliteResult<Vec<_>>>()?;
        if rows.is_empty() {
            return Ok(rows);
        }
        conn.execute(
            "UPDATE conversations SET model_id = NULL WHERE model_id IS NOT NULL AND model_id != ''",
            [],
        )?;
        Ok(rows)
    }

    /// 读出全部会话的思考档位映射（`efforts_json` 列），用于启动时装载进
    /// 内存 `session_efforts`。每行 `efforts_json` 为 `{"model_id":"effort"}`
    /// JSON 对象（可能为空对象/损坏——损坏行由调用方容忍跳过）。
    pub fn load_all_conversation_efforts(&self) -> RusqliteResult<Vec<(String, Option<String>)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, efforts_json FROM conversations WHERE efforts_json IS NOT NULL AND efforts_json != ''",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<RusqliteResult<Vec<_>>>()?;
        Ok(rows
            .into_iter()
            .map(|(id, json)| (id, Some(json)))
            .collect())
    }

    /// 写回某个会话的整张 (model → effort) 思考档位映射（JSON 对象串）。
    /// `None` = 清除该会话的档位记忆。会话不存在时静默无操作（返回 false）。
    pub fn save_conversation_efforts(
        &self,
        conversation_id: &str,
        efforts_json: Option<&str>,
    ) -> RusqliteResult<bool> {
        let conn = self.conn.lock().unwrap();
        let rows = conn.execute(
            "UPDATE conversations SET efforts_json = ?1 WHERE id = ?2",
            (efforts_json, conversation_id),
        )?;
        Ok(rows > 0)
    }

    /// 列出所有会话 id（用于跨设备同步比对）。
    pub fn list_all_conversation_ids(&self) -> RusqliteResult<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id FROM conversations")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut ids = Vec::new();
        for r in rows {
            ids.push(r?);
        }
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::conversation::test_support::create_test_db;

    #[test]
    fn test_search_conversations() {
        let db = create_test_db();
        let c1 = db
            .create_conversation("conn_1", "Alpha")
            .expect("create c1");
        let c2 = db.create_conversation("conn_2", "Beta").expect("create c2");

        db.save_message(
            &c1.id,
            "user",
            "hello world",
            "2026-01-01T00:00:00Z",
            None,
            None,
        )
        .expect("msg");
        db.save_message(
            &c1.id,
            "assistant",
            "reply about world peace",
            "2026-01-01T00:01:00Z",
            None,
            None,
        )
        .expect("msg");
        db.save_message(
            &c2.id,
            "user",
            "unrelated topic",
            "2026-01-01T00:02:00Z",
            None,
            None,
        )
        .expect("msg");
        db.save_message(
            &c2.id,
            "user",
            "another world mention",
            "2026-01-01T00:03:00Z",
            None,
            None,
        )
        .expect("msg");

        let empty = db
            .search_conversations("   ", None, false)
            .expect("search empty");
        assert!(empty.is_empty());

        let all = db
            .search_conversations("world", None, false)
            .expect("search");
        assert_eq!(all.len(), 2);
        // c2 was touched later via save_message → higher updated_at
        assert_eq!(all[0].conversation_id, c2.id);
        assert_eq!(all[0].match_count, 1);
        assert_eq!(all[0].matched_message_ids.len(), 1);
        assert!(all[0].matched_snippet.to_lowercase().contains("world"));

        assert_eq!(all[1].conversation_id, c1.id);
        assert_eq!(all[1].match_count, 2);
        assert_eq!(all[1].matched_message_ids.len(), 2);

        let only_c1 = db
            .search_conversations("world", Some("conn_1"), false)
            .expect("filter");
        assert_eq!(only_c1.len(), 1);
        assert_eq!(only_c1[0].conversation_id, c1.id);

        let none = db.search_conversations("zzzzz", None, false).expect("none");
        assert!(none.is_empty());
    }

    #[test]
    fn test_create_and_list_conversations() {
        let db = create_test_db();

        let c1 = db
            .create_conversation("conn_1", "Test Conversation 1")
            .expect("Failed to create conversation");
        assert!(!c1.id.is_empty());
        assert_eq!(c1.connection_id, "conn_1");
        assert_eq!(c1.title, "Test Conversation 1");

        let c2 = db
            .create_conversation("conn_1", "Test Conversation 2")
            .expect("Failed to create conversation");

        let conversations = db
            .list_conversations("conn_1")
            .expect("Failed to list conversations");
        assert_eq!(conversations.len(), 2);
        assert_eq!(conversations[0].id, c2.id);
        assert_eq!(conversations[1].id, c1.id);

        let empty = db
            .list_conversations("nonexistent")
            .expect("Failed to list conversations");
        assert!(empty.is_empty());
    }

    #[test]
    fn test_delete_conversation() {
        let db = create_test_db();

        let conversation = db
            .create_conversation("conn_1", "To Delete")
            .expect("Failed to create conversation");

        db.save_message(
            &conversation.id,
            "user",
            "Hello",
            "2024-01-01T00:00:00Z",
            None,
            None,
        )
        .expect("Failed to save message");

        db.delete_conversation(&conversation.id)
            .expect("Failed to delete conversation");

        let messages = db
            .load_messages(&conversation.id)
            .expect("Failed to load messages");
        assert!(messages.is_empty());

        let conversations = db
            .list_conversations("conn_1")
            .expect("Failed to list conversations");
        assert!(conversations.is_empty());
    }

    /// 归档 = 从默认列表/搜索里消失 + 消息保留 + 清置顶 + 可恢复。
    #[test]
    fn archived_conversations_are_hidden_restorable_and_keep_messages() {
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "A").unwrap();
        db.save_message(
            &conv.id,
            "user",
            "hello archive",
            "2026-01-01T00:00:00Z",
            None,
            None,
        )
        .unwrap();
        db.set_conversation_pinned(&conv.id, true).unwrap();

        let archived = db.archive_conversation_cascade(&conv.id).unwrap();
        assert_eq!(archived, vec![conv.id.clone()]);

        assert!(db.list_active_conversations("conn_1").unwrap().is_empty());
        let archived_list = db.list_archived_conversations("conn_1").unwrap();
        assert_eq!(archived_list.len(), 1);
        assert!(archived_list[0].archived_at.is_some());
        assert!(!archived_list[0].pinned, "归档必须清掉置顶，否则污染置顶组");
        // 内部全量列表仍能看到（删除/同步等路径依赖它）
        assert_eq!(db.list_conversations("conn_1").unwrap().len(), 1);
        assert_eq!(db.load_messages(&conv.id).unwrap().len(), 1, "消息必须保留");

        // 默认搜索看不到，显式 include_archived 才返回
        assert!(db
            .search_conversations("hello", None, false)
            .unwrap()
            .is_empty());
        assert_eq!(
            db.search_conversations("hello", None, true).unwrap().len(),
            1
        );

        db.unarchive_conversation_cascade(&conv.id).unwrap();
        assert_eq!(db.list_active_conversations("conn_1").unwrap().len(), 1);
        assert!(db.list_archived_conversations("conn_1").unwrap().is_empty());
        assert!(db
            .get_conversation(&conv.id)
            .unwrap()
            .unwrap()
            .archived_at
            .is_none());
    }

    #[test]
    fn active_list_excludes_sub_conversations_in_sql() {
        let db = create_test_db();
        let parent = db.create_conversation("conn_1", "parent").unwrap();
        let sub = db
            .create_sub_conversation("conn_1", "sub", &parent.id)
            .unwrap();
        let listed = db.list_active_conversations("conn_1").unwrap();
        assert_eq!(listed.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), [parent.id]);
        assert!(db.get_conversation(&sub.id).unwrap().is_some());
        // 内部全量列表仍含子对话，删除、同步、归档级联的口径不变。
        assert_eq!(db.list_conversations("conn_1").unwrap().len(), 2);
    }

    /// 子agent对话随父会话一起归档/恢复（与删除同一条 BFS）。
    #[test]
    fn archive_cascades_to_sub_conversations() {
        let db = create_test_db();
        let parent = db.create_conversation("conn_1", "parent").unwrap();
        let sub = db
            .create_sub_conversation("conn_1", "sub", &parent.id)
            .unwrap();

        let ids = db.archive_conversation_cascade(&parent.id).unwrap();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&sub.id));
        assert!(db
            .get_conversation(&sub.id)
            .unwrap()
            .unwrap()
            .archived_at
            .is_some());

        db.unarchive_conversation_cascade(&parent.id).unwrap();
        assert!(db
            .get_conversation(&sub.id)
            .unwrap()
            .unwrap()
            .archived_at
            .is_none());
    }

    /// 保留期清理只删「归档且超过截止时间」的会话。
    #[test]
    fn purge_removes_only_expired_archived_conversations() {
        let db = create_test_db();
        let old = db.create_conversation("conn_1", "old").unwrap();
        let fresh = db.create_conversation("conn_1", "fresh").unwrap();
        let active = db.create_conversation("conn_1", "active").unwrap();
        db.archive_conversation(&old.id).unwrap();
        db.archive_conversation(&fresh.id).unwrap();
        // 把 old 的归档时间拨回 2020 年
        db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE conversations SET archived_at = '2020-01-01T00:00:00Z' WHERE id = ?1",
                [&old.id],
            )
            .unwrap();

        let cutoff = (Utc::now() - chrono::Duration::days(30)).to_rfc3339();
        let purged = db.purge_archived_before(&cutoff).unwrap();
        assert_eq!(purged, vec![old.id.clone()]);
        assert!(db.get_conversation(&old.id).unwrap().is_none());
        assert!(db.get_conversation(&fresh.id).unwrap().is_some());
        assert!(db.get_conversation(&active.id).unwrap().is_some());
    }

    #[test]
    fn test_delete_conversations_by_connection() {
        let db = create_test_db();

        db.create_conversation("conn_1", "Conv 1")
            .expect("Failed to create");
        db.create_conversation("conn_1", "Conv 2")
            .expect("Failed to create");
        db.create_conversation("conn_2", "Conv 3")
            .expect("Failed to create");

        db.delete_conversations_by_connection("conn_1")
            .expect("Failed to delete by connection");

        let remaining = db.list_conversations("conn_1").expect("Failed to list");
        assert!(remaining.is_empty());

        let conn2 = db.list_conversations("conn_2").expect("Failed to list");
        assert_eq!(conn2.len(), 1);
    }

    #[test]
    fn test_update_conversation_title() {
        let db = create_test_db();

        let conversation = db
            .create_conversation("conn_1", "Old Title")
            .expect("Failed to create");

        db.update_conversation_title(&conversation.id, "New Title")
            .expect("Failed to update title");

        let conversations = db.list_conversations("conn_1").expect("Failed to list");
        assert_eq!(conversations[0].title, "New Title");
    }

    /// 置顶：切换生效、不产生内容变更（updated_at 不动）、列表里浮到最前。
    #[test]
    fn test_set_conversation_pinned() {
        let db = create_test_db();

        let older = db.create_conversation("conn_1", "Older").expect("c1");
        std::thread::sleep(std::time::Duration::from_millis(10));
        let newer = db.create_conversation("conn_1", "Newer").expect("c2");

        // 默认列表按 updated_at 倒序：新的在前
        let listed = db.list_conversations("conn_1").expect("list");
        assert_eq!(listed[0].id, newer.id);
        assert!(!listed[0].pinned);

        // 置顶旧的那个 → 浮到最前，且 updated_at 保持原值（置顶不是内容变更）
        assert!(db.set_conversation_pinned(&older.id, true).expect("pin"));
        let listed = db.list_conversations("conn_1").expect("list");
        assert_eq!(listed[0].id, older.id);
        assert!(listed[0].pinned);
        assert_eq!(listed[0].updated_at, older.updated_at);
        assert_eq!(listed[1].id, newer.id);

        // 取消置顶 → 回到时间序
        assert!(db.set_conversation_pinned(&older.id, false).expect("unpin"));
        let listed = db.list_conversations("conn_1").expect("list");
        assert_eq!(listed[0].id, newer.id);
        assert!(!listed[0].pinned);

        // 不存在的会话：返回 false，不报错
        assert!(!db.set_conversation_pinned("ghost", true).expect("ghost"));
    }

    /// 置顶要落盘：重开库仍在（否则重启就白置顶了）。
    #[test]
    fn test_conversation_pinned_survives_db_reopen() {
        use tempfile::tempdir;

        let dir = tempdir().unwrap();
        let db_path = dir.path().join("conversations.db");
        let id = {
            let db = ConversationDb::new(&db_path).expect("open");
            let conv = db.create_conversation("conn_1", "Pinned").expect("create");
            db.set_conversation_pinned(&conv.id, true).expect("pin");
            conv.id
        };

        let db = ConversationDb::new(&db_path).expect("reopen");
        let loaded = db.get_conversation(&id).expect("get").expect("exists");
        assert!(loaded.pinned);
        let listed = db.list_conversations("conn_1").expect("list");
        assert_eq!(listed.len(), 1);
        assert!(listed[0].pinned);
    }

    #[test]
    fn test_touch_conversation() {
        let db = create_test_db();

        let conversation = db
            .create_conversation("conn_1", "Test")
            .expect("Failed to create");

        let original_updated_at = conversation.updated_at;

        std::thread::sleep(std::time::Duration::from_millis(10));

        db.touch_conversation(&conversation.id)
            .expect("Failed to touch");

        let conversations = db.list_conversations("conn_1").expect("Failed to list");
        assert!(conversations[0].updated_at > original_updated_at);
    }

    #[test]
    fn test_create_sub_conversation_sets_parent() {
        let db = create_test_db();
        let parent = db
            .create_conversation("conn_1", "Parent")
            .expect("create parent");
        let sub = db
            .create_sub_conversation("conn_1", "explore（子agent）", &parent.id)
            .expect("create sub");

        assert_eq!(
            sub.parent_conversation_id.as_deref(),
            Some(parent.id.as_str())
        );

        // 列表同时返回两者（DB 层不过滤，过滤在命令层）
        let all = db.list_conversations("conn_1").expect("list");
        assert_eq!(all.len(), 2);

        // get_conversation 读回 parent 字段
        let loaded = db.get_conversation(&sub.id).expect("get").expect("exists");
        assert_eq!(
            loaded.parent_conversation_id.as_deref(),
            Some(parent.id.as_str())
        );

        let parent_loaded = db
            .get_conversation(&parent.id)
            .expect("get")
            .expect("exists");
        assert!(parent_loaded.parent_conversation_id.is_none());
    }

    #[test]
    fn test_delete_conversation_cascade_deletes_sub_conversations() {
        let db = create_test_db();
        let parent = db
            .create_conversation("conn_1", "Parent")
            .expect("create parent");
        let sub1 = db
            .create_sub_conversation("conn_1", "Sub1（子agent）", &parent.id)
            .expect("create sub1");
        let sub2 = db
            .create_sub_conversation("conn_1", "Sub2（子agent）", &parent.id)
            .expect("create sub2");

        db.save_message(
            &sub1.id,
            "user",
            "hello",
            "2026-01-01T00:00:00Z",
            None,
            None,
        )
        .expect("save msg");

        let deleted = db
            .delete_conversation_cascade(&parent.id)
            .expect("cascade delete");
        assert_eq!(deleted.len(), 3);
        assert!(deleted.contains(&parent.id));
        assert!(deleted.contains(&sub1.id));
        assert!(deleted.contains(&sub2.id));

        assert!(db.get_conversation(&parent.id).expect("q").is_none());
        assert!(db.get_conversation(&sub1.id).expect("q").is_none());
        assert!(db.get_conversation(&sub2.id).expect("q").is_none());
        // 子对话消息也清理
        assert!(db.load_messages(&sub1.id).expect("q").is_empty());
    }

    #[test]
    fn test_delete_conversation_cascade_keeps_unrelated_conversations() {
        let db = create_test_db();
        let parent = db
            .create_conversation("conn_1", "Parent")
            .expect("create parent");
        db.create_sub_conversation("conn_1", "Sub（子agent）", &parent.id)
            .expect("create sub");
        let other = db
            .create_conversation("conn_1", "Other")
            .expect("create other");

        db.delete_conversation_cascade(&parent.id).expect("cascade");

        assert!(db.get_conversation(&other.id).expect("q").is_some());
    }

    #[test]
    fn test_search_conversations_excludes_sub_conversations() {
        let db = create_test_db();
        let parent = db
            .create_conversation("conn_1", "Parent")
            .expect("create parent");
        let sub = db
            .create_sub_conversation("conn_1", "Sub（子agent）", &parent.id)
            .expect("create sub");

        db.save_message(
            &parent.id,
            "user",
            "needle in parent",
            "2026-01-01T00:00:00Z",
            None,
            None,
        )
        .expect("msg parent");
        db.save_message(
            &sub.id,
            "user",
            "needle in sub",
            "2026-01-01T00:00:00Z",
            None,
            None,
        )
        .expect("msg sub");

        let results = db
            .search_conversations("needle", None, false)
            .expect("search");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].conversation_id, parent.id);
    }

    #[test]
    fn test_take_persisted_model_ids_moves_and_clears() {
        let db = create_test_db();
        let c1 = db.create_conversation("conn_1", "C1").expect("c1");
        let c2 = db.create_conversation("conn_1", "C2").expect("c2");
        // 模拟旧版遗留的持久化会话级模型
        db.set_conversation_model_id(&c1.id, Some("model-a"))
            .unwrap();
        db.set_conversation_model_id(&c2.id, Some("model-b"))
            .unwrap();
        assert_eq!(
            db.get_conversation(&c1.id)
                .unwrap()
                .unwrap()
                .model_id
                .as_deref(),
            Some("model-a")
        );

        let taken = db.take_persisted_model_ids().expect("take");
        assert_eq!(taken.len(), 2);
        let map: std::collections::HashMap<String, String> = taken.into_iter().collect();
        assert_eq!(map.get(&c1.id).map(String::as_str), Some("model-a"));
        assert_eq!(map.get(&c2.id).map(String::as_str), Some("model-b"));

        // DB 列已清空（幂等：再取为空）
        assert!(db
            .get_conversation(&c1.id)
            .unwrap()
            .unwrap()
            .model_id
            .is_none());
        assert!(db.take_persisted_model_ids().unwrap().is_empty());
        // 新插入的会话不再写 model_id
        let c3 = db.create_conversation("conn_1", "C3").expect("c3");
        assert!(db
            .get_conversation(&c3.id)
            .unwrap()
            .unwrap()
            .model_id
            .is_none());
    }

    #[test]
    fn test_conversation_efforts_persist_roundtrip_and_clear() {
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "C1").expect("c1");

        // 初始无持久化档位
        assert!(db.load_all_conversation_efforts().unwrap().is_empty());

        // 写回整张映射
        db.save_conversation_efforts(&conv.id, Some(r#"{"model-x":"high","model-y":"low"}"#))
            .expect("save");
        let rows = db.load_all_conversation_efforts().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, conv.id);
        assert_eq!(
            rows[0].1.as_deref(),
            Some(r#"{"model-x":"high","model-y":"low"}"#)
        );

        // 清空（None → 列置 NULL，重新装载为空）
        db.save_conversation_efforts(&conv.id, None).expect("clear");
        assert!(db.load_all_conversation_efforts().unwrap().is_empty());

        // 删除会话 → 持久化档位随行删除（无悬挂）
        db.save_conversation_efforts(&conv.id, Some(r#"{"model-x":"high"}"#))
            .expect("save2");
        db.delete_conversation(&conv.id).expect("delete");
        assert!(db.load_all_conversation_efforts().unwrap().is_empty());
    }

    #[test]
    fn test_conversation_efforts_survive_db_reopen() {
        let dir = std::env::temp_dir().join(format!(
            "marcel-ssh-efforts-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("conversations.db");

        let conv_id = {
            let db = ConversationDb::new(&db_path).expect("open1");
            let conv = db.create_conversation("conn_1", "C1").expect("c1");
            db.save_conversation_efforts(&conv.id, Some(r#"{"model-x":"max"}"#))
                .expect("save");
            conv.id
        };

        // 模拟重启：重新打开同一 DB 文件
        let db2 = ConversationDb::new(&db_path).expect("open2");
        let rows = db2.load_all_conversation_efforts().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, conv_id);
        assert_eq!(rows[0].1.as_deref(), Some(r#"{"model-x":"max"}"#));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod sub_dispatch_tests {
    use super::*;
    use crate::agent::conversation::test_support::create_test_db;

    #[test]
    fn sub_dispatch_round_trips_and_defaults_to_none() {
        let db = create_test_db();
        let parent = db.create_conversation("c", "p").unwrap();
        let sub = db.create_sub_conversation("c", "s", &parent.id).unwrap();
        assert_eq!(db.get_sub_dispatch(&sub.id).unwrap(), None);
        let d = SubDispatch {
            side: "remote".into(),
            mode: "agent".into(),
            host: Some("web-1".into()),
        };
        db.set_sub_dispatch(&sub.id, &d).unwrap();
        assert_eq!(db.get_sub_dispatch(&sub.id).unwrap(), Some(d));
        assert_eq!(db.get_sub_dispatch("missing").unwrap(), None);
    }
}
