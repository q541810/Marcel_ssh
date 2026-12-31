// 会话分叉：把某个回合边界之前的历史整份复制成一条**独立**的新会话。
//
// 要解决的问题：做到一半想去验证另一条路线，又不想让试验污染当前会话的上下文，
// 也不想丢掉任何一边的记录。分叉出来的会话与来源完全独立 —— 各自的消息、图片、
// 子对话、计划、之后的用量都是自己的，删掉任何一边不会波及另一边。
//
// 复制的范围与撤回（`delete_messages_from_timestamp`）同一口径：取到锚点所在回合的
// 末尾（下一条 user/notice 之前）。压缩卡落在范围内就跟着复制，落在范围外就不复制
// （等于「解压」，与撤回到卡前的语义一致），所以归档边界规则不需要为分叉特殊处理。
//
// 这里只管**库里的东西**。内存里的会话级模型/思考档位、记忆快照、复盘进度由命令层
// （`commands::agent_conversation::agent_fork_conversation`）在拿到 [`ForkOutcome`] 后补上 ——
// 它们不归会话库管，也需要 `AppState`。
use std::collections::HashMap;

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use uuid::Uuid;

use super::messages::{synced_images, StoredMessage, MESSAGES_COLUMNS};
use super::model::Conversation;
use super::usage::ConversationUsage;
use super::ConversationDb;
use crate::agent::task::TurnState;

#[derive(Debug, thiserror::Error)]
pub enum ForkError {
    #[error("会话不存在")]
    NotFound,
    #[error("子 agent 对话不能单独分叉，请回到主对话再分叉")]
    SubConversation,
    #[error("要分叉的位置不在这个会话里")]
    AnchorNotFound,
    #[error("这个回合还在运行，等它结束后再分叉")]
    TailBusy,
    #[error("这个位置之前没有可以复制的消息")]
    Empty,
    #[error("分叉未完成。{timestamp} 的第 {number} 张图片无法复制，也没有完整的同步副本。请检查图片和存储空间，或从更早的回合分叉。")]
    ImageUnavailable { timestamp: String, number: usize },
    #[error("分叉未完成。{timestamp} 的第 {number} 张图片复制失败，请检查存储空间后重试。")]
    ImageCopy { timestamp: String, number: usize },
    #[error("分叉失败：{0}")]
    Db(#[from] rusqlite::Error),
}

/// 锚点的两种定位方式：
/// - [`ById`]：库内消息行 id（会话重载后前端消息的 id 就是它）；
/// - [`ByTurnStart`]：锚点所在回合**首条 user/notice 消息的发送时间**。live
///   回合的前端消息 id 是前端临时 UUID、库内不存在，但时间戳两个域通用
///   （与撤回同一条思路）。取「第一条 `created_at >= ts` 的 user/notice 行」
///   ——该回合的 user 行落库必然晚于前端发送时刻，之前回合的行必然早于它。
pub enum AnchorRef<'a> {
    ById(&'a str),
    ByTurnStart(DateTime<Utc>),
}

/// 一次分叉的结果。
pub struct ForkOutcome {
    /// 新会话的元数据（`forked_from_id` 已指向来源）。
    pub conversation: Conversation,
    /// 来源消息 id → 新会话里对应消息 id（只含主会话的消息，不含子对话）。
    pub id_map: HashMap<String, String>,
    /// 新会话里最后一条被复制的消息（命令层据此把复盘进度接在它后面）。
    pub last_message: (String, DateTime<Utc>),
}

/// 分叉复制到哪里（不含）：锚点所在回合的末尾。`None` = 整个会话。
///
/// 回合边界 = 下一条 `user` / `notice`。**不含 `system`**：压缩卡可能在回合中途
/// 落库（自动压缩），按它切会把一个回合劈成两半。
fn fork_end_index(
    messages: &[StoredMessage],
    anchor: Option<&AnchorRef>,
) -> Result<usize, ForkError> {
    let at = match anchor {
        None => return Ok(messages.len()),
        Some(AnchorRef::ById(id)) => messages
            .iter()
            .position(|m| m.id == *id)
            .ok_or(ForkError::AnchorNotFound)?,
        Some(AnchorRef::ByTurnStart(ts)) => messages
            .iter()
            .position(|m| matches!(m.role.as_str(), "user" | "notice") && m.created_at >= *ts)
            .ok_or(ForkError::AnchorNotFound)?,
    };
    Ok(messages[at + 1..]
        .iter()
        .position(|m| matches!(m.role.as_str(), "user" | "notice"))
        .map(|off| at + 1 + off)
        .unwrap_or(messages.len()))
}

/// 把 plan JSON 里自带的 task id 改成新会话自己的（读取时以行上的 task_id 为准，
/// 这里只是不留一份指向来源的陈旧值）。
fn retarget_plan_json(plan_json: &str, new_task_id: &str) -> String {
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(plan_json) else {
        return plan_json.to_string();
    };
    if let Some(obj) = value.as_object_mut() {
        for key in ["taskId", "task_id"] {
            if obj.contains_key(key) {
                obj.insert(key.into(), serde_json::Value::String(new_task_id.into()));
            }
        }
    }
    serde_json::to_string(&value).unwrap_or_else(|_| plan_json.to_string())
}

/// 这里只为定位回合、图片和子对话引用读行。大字段由 copy_rows 在库内原样复制，
/// 子对话本身不再查引用。保留列位和两种图片列，沿用 map_stored_message 的同步图片回退。
fn load_fork_rows(
    conn: &Connection,
    conversation_id: &str,
    need_child_refs: bool,
) -> rusqlite::Result<Vec<StoredMessage>> {
    let columns = MESSAGES_COLUMNS
        .iter()
        .map(|&column| match column {
            "reasoning_content" | "user_input_json" | "provider_output_json" => "NULL",
            "content" if !need_child_refs => "''",
            "tool_calls_json" if !need_child_refs => "NULL",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut stmt = conn.prepare(&format!(
        "SELECT {columns} FROM messages WHERE conversation_id = ?1
         ORDER BY created_at ASC, rowid ASC"
    ))?;
    let rows = stmt.query_map([conversation_id], ConversationDb::map_stored_message)?;
    rows.collect()
}

fn references_child(row: &StoredMessage, id: &str) -> bool {
    row.content.contains(id)
        || row
            .tool_calls_json
            .as_deref()
            .is_some_and(|j| j.contains(id))
}

/// 有缓存的图片真复制。整条消息都复制成功时按本机新消息上传。
/// 否则保留整组下载引用，只改分支的桶和文件名。不能把缺图过滤掉再给下一张补号。
fn copy_row_images(
    conn: &Connection,
    row: &StoredMessage,
    conversation: &str,
    message: &str,
    copied_dirs: &mut Vec<String>,
) -> Result<(Option<String>, Option<String>), ForkError> {
    let Some(paths) = row
        .image_paths_json
        .as_deref()
        .and_then(|j| serde_json::from_str::<Vec<String>>(j).ok())
        .filter(|paths| !paths.is_empty())
    else {
        return Ok((None, None));
    };
    if !copied_dirs.iter().any(|dir| dir == conversation) {
        copied_dirs.push(conversation.to_owned());
    }
    let mut destinations = Vec::with_capacity(paths.len());
    let mut missing = None;
    for (index, path) in paths.iter().enumerate() {
        // 只有源文件未缓存才能退回同步引用。复制一旦开始，写入失败必须回滚整桶。
        let copy_error = |_| ForkError::ImageCopy {
            timestamp: row.timestamp.clone(),
            number: index + 1,
        };
        let rel = if crate::image_store::absolute_path(path)
            .map_err(copy_error)?
            .is_file()
        {
            crate::image_store::copy_image(path, conversation, message, index)
                .map_err(copy_error)?
        } else {
            missing.get_or_insert(index);
            crate::image_store::relative_path(conversation, message, index)
        };
        destinations.push(rel);
    }
    let Some(index) = missing else {
        return Ok((Some(serde_json::json!(destinations).to_string()), None));
    };
    let refs: Option<String> = conn
        .prepare_cached("SELECT synced_images_json FROM messages WHERE id = ?1")?
        .query_row([&row.id], |r| r.get(0))?;
    let refs: HashMap<_, _> = synced_images(&row.conversation_id, refs.as_deref().unwrap_or(""))
        .map(|(path, device, blob)| (path, (device, blob)))
        .collect();
    let mut rewritten = Vec::with_capacity(paths.len());
    for (path, rel) in paths.iter().zip(destinations) {
        let Some((device, blob)) = refs.get(path.as_str()) else {
            // 本地文件丢失且没有可独立恢复的整组引用。事务回滚，不留下错位的分支。
            return Err(ForkError::ImageUnavailable {
                timestamp: row.timestamp.clone(),
                number: index + 1,
            });
        };
        rewritten.push(serde_json::json!({"rel": rel, "device": device, "blob": blob}));
    }
    Ok((None, Some(serde_json::Value::Array(rewritten).to_string())))
}

/// 逐行复制消息到新会话，返回 旧 id → 新 id。
///
/// 用 `INSERT … SELECT` 在库内搬运，created_at / timestamp 等原样保留（与写库同源的
/// 原始文本，不经 `DateTime` 往返）；列清单来自 [`MESSAGES_COLUMNS`]，将来加列自动跟着走。
/// 重建 id、会话、图片引用和回合状态，主会话里引用到子对话的行随即改指新 ID。
fn copy_rows(
    conn: &Connection,
    new_conversation_id: &str,
    rows: &[StoredMessage],
    child_ids: &[(&str, String)],
    copied_image_dirs: &mut Vec<String>,
) -> Result<HashMap<String, String>, ForkError> {
    let select_list = MESSAGES_COLUMNS
        .iter()
        .map(|c| match *c {
            "id" => "?1",
            "conversation_id" => "?2",
            "image_paths_json" => "?3",
            "synced_images_json" => "?6",
            "turn_state" => "?4",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut stmt = conn.prepare(&format!(
        "INSERT INTO messages ({}) SELECT {} FROM messages WHERE id = ?5",
        MESSAGES_COLUMNS.join(", "),
        select_list
    ))?;

    let mut id_map = HashMap::with_capacity(rows.len());
    for m in rows {
        let new_id = Uuid::new_v4().to_string();

        let (new_images_json, synced_images_json) =
            copy_row_images(conn, m, new_conversation_id, &new_id, copied_image_dirs)?;

        // 没有任务在跑这条副本：`running` 只可能是来源遗留的崩溃痕迹，按「中断」带过来。
        let turn_state = match m.turn_state.as_deref() {
            Some(s) if s == TurnState::Running.as_str() => Some(TurnState::Interrupted.as_str()),
            other => other,
        };

        stmt.execute(params![
            new_id,
            new_conversation_id,
            new_images_json,
            turn_state,
            m.id,
            synced_images_json
        ])?;
        // 同步按每行最后一次变更排序。必须在插下一行前改完当前行，否则被压末行
        // 与压缩卡的 created_at 相同，另一台设备会把末行排在卡后，重新送入上下文。
        if let Some(first) = child_ids.iter().position(|(id, _)| references_child(m, id)) {
            let mut relink = conn.prepare_cached(
                "UPDATE messages
                 SET tool_calls_json = REPLACE(tool_calls_json, ?1, ?2),
                     content = REPLACE(content, ?1, ?2)
                 WHERE id = ?3 AND conversation_id = ?4
                   AND (instr(content, ?1) > 0 OR instr(tool_calls_json, ?1) > 0)",
            )?;
            // 第一次替换后可能新增或消除其他 ID 的匹配，余下的按副本当前值判断。
            for (old, new) in &child_ids[first..] {
                if !old.is_empty() && !old.starts_with('\0') {
                    relink.execute(params![old, new, new_id, new_conversation_id])?;
                }
            }
        }
        id_map.insert(m.id.clone(), new_id);
    }
    Ok(id_map)
}

impl ConversationDb {
    /// 把 `source_id` 的历史（到锚点所在回合末尾，缺省 = 全部）复制成一条
    /// 新会话。`anchor` 的两种定位方式见 [`AnchorRef`]；id 解析不到时由
    /// 调用方决定是否换时间戳重试（这里不串联，两条路的错误口径相同）。
    /// `tail_busy`：来源当前有任务在跑 —— 复制范围到达会话末尾时拒绝，免得拷到
    /// 写了一半的回合；范围在更早的位置则不受影响。
    ///
    /// 整个过程在一个事务里；图片文件是事务外的副作用，失败时会清掉新建的图片目录。
    pub fn fork_conversation(
        &self,
        source_id: &str,
        anchor: Option<&AnchorRef<'_>>,
        title: &str,
        tail_busy: bool,
    ) -> Result<ForkOutcome, ForkError> {
        self.fork_with_id(source_id, anchor, title, tail_busy, Uuid::new_v4())
    }

    /// 让命令层在分叉对外可见之前就固定本机组合和复盘下界。ID 由宿主生成。
    pub(crate) fn fork_with_id(
        &self,
        source_id: &str,
        anchor: Option<&AnchorRef<'_>>,
        title: &str,
        tail_busy: bool,
        fork_id: Uuid,
    ) -> Result<ForkOutcome, ForkError> {
        let mut conn = self.conn.lock().unwrap();

        let (connection_id, source_parent): (String, Option<String>) = conn
            .query_row(
                "SELECT connection_id, parent_conversation_id FROM conversations WHERE id = ?1",
                [source_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => ForkError::NotFound,
                other => ForkError::Db(other),
            })?;
        if source_parent.is_some() {
            return Err(ForkError::SubConversation);
        }

        let tx = conn.transaction()?;
        let mut children: Vec<(String, String, String, String, Option<String>)> = {
            let mut stmt = tx.prepare(
                "SELECT id, title, created_at, updated_at, sub_dispatch_json FROM conversations
                 WHERE parent_conversation_id = ?1",
            )?;
            let rows = stmt
                .query_map([source_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        // 没有子对话时，主会话也无需把正文和工具参数搬进内存。
        let messages = load_fork_rows(&tx, source_id, !children.is_empty())?;
        let end = fork_end_index(&messages, anchor)?;
        if end == 0 {
            return Err(ForkError::Empty);
        }
        if end == messages.len() && tail_busy {
            return Err(ForkError::TailBusy);
        }
        let copied = &messages[..end];
        // 排除区的第一行：计划快照只取它之前产生的（之后的是「未来」）。
        let bound = messages.get(end).map(|m| m.created_at.to_rfc3339());

        let new_id = fork_id.to_string();
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let mut image_dirs: Vec<String> = Vec::new();

        let result = (|| -> Result<HashMap<String, String>, ForkError> {
            tx.execute(
                "INSERT INTO conversations
                    (id, connection_id, title, created_at, updated_at, parent_conversation_id, forked_from_id)
                 VALUES (?1, ?2, ?3, ?4, ?4, NULL, ?5)",
                params![new_id, connection_id, title, now_str, source_id],
            )?;
            // 子对话：被复制的消息里引用到的才复制。必须深拷贝 —— 删来源会级联删掉它的
            // 子对话，共用的话分叉里的子 agent 卡片就全打不开了。
            children.retain(|(id, ..)| copied.iter().any(|m| references_child(m, id)));
            let child_ids: Vec<_> = children
                .iter()
                .map(|(id, ..)| (id.as_str(), Uuid::new_v4().to_string()))
                .collect();
            let id_map = copy_rows(&tx, &new_id, copied, &child_ids, &mut image_dirs)?;
            for (
                (child_id, child_title, child_created, child_updated, child_dispatch),
                (_, new_child_id),
            ) in children.iter().zip(&child_ids)
            {
                tx.execute(
                    "INSERT INTO conversations
                        (id, connection_id, title, created_at, updated_at, parent_conversation_id, sub_dispatch_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        new_child_id,
                        connection_id,
                        child_title,
                        child_created,
                        child_updated,
                        new_id,
                        child_dispatch
                    ],
                )?;
                let child_rows = load_fork_rows(&tx, child_id, false)?;
                copy_rows(&tx, new_child_id, &child_rows, &[], &mut image_dirs)?;
            }

            // 计划：截止到分叉点的快照整串带过来（任务 id 重新发，plans 以 task_id 为主键），
            // 最后一条同时作为当前计划。这样在分叉里再撤回，也能按快照恢复。
            let snapshots: Vec<(String, String, String)> = {
                let sql = match &bound {
                    Some(_) => {
                        "SELECT task_id, plan_json, created_at FROM plan_snapshots
                         WHERE conversation_id = ?1 AND created_at < ?2
                         ORDER BY created_at ASC, id ASC"
                    }
                    None => {
                        "SELECT task_id, plan_json, created_at FROM plan_snapshots
                         WHERE conversation_id = ?1 AND ?2 IS NULL
                         ORDER BY created_at ASC, id ASC"
                    }
                };
                let mut stmt = tx.prepare(sql)?;
                let rows = stmt
                    .query_map(params![source_id, bound], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            let mut task_ids: HashMap<String, String> = HashMap::new();
            let mut latest_plan: Option<(String, String, String)> = None;
            for (task_id, plan_json, created_at) in snapshots {
                let new_task_id = task_ids
                    .entry(task_id)
                    .or_insert_with(|| Uuid::new_v4().to_string())
                    .clone();
                let plan_json = retarget_plan_json(&plan_json, &new_task_id);
                tx.execute(
                    // 分叉出来的快照是**新行**：uid 在这里生成，不能沿用来源行的 uid
                    // （那是另一行；理由见 `insert_plan_snapshot`）。
                    "INSERT INTO plan_snapshots (uid, conversation_id, task_id, plan_json, created_at)
                     VALUES (lower(hex(randomblob(16))), ?1, ?2, ?3, ?4)",
                    params![new_id, new_task_id, plan_json, created_at],
                )?;
                latest_plan = Some((new_task_id, plan_json, created_at));
            }
            if latest_plan.is_none() && bound.is_none() {
                // 没有快照体系的旧数据：整份复制时把当前计划带上，局部分叉不碰。
                let current: Option<(String, String)> = tx
                    .query_row(
                        "SELECT plan_json, updated_at FROM plans WHERE conversation_id = ?1
                         ORDER BY updated_at DESC LIMIT 1",
                        [source_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .ok();
                if let Some((plan_json, updated_at)) = current {
                    let new_task_id = Uuid::new_v4().to_string();
                    latest_plan = Some((
                        new_task_id.clone(),
                        retarget_plan_json(&plan_json, &new_task_id),
                        updated_at,
                    ));
                }
            }
            if let Some((task_id, plan_json, updated_at)) = latest_plan {
                tx.execute(
                    "INSERT INTO plans (task_id, conversation_id, plan_json, updated_at)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![task_id, new_id, plan_json, updated_at],
                )?;
            }

            tx.commit()?;
            Ok(id_map)
        })();

        let id_map = match result {
            Ok(map) => map,
            Err(e) => {
                drop(conn);
                for dir in image_dirs {
                    crate::image_store::delete_conversation_images(&dir);
                }
                return Err(e);
            }
        };

        let last = copied.last().expect("end > 0");
        let last_new_id = id_map
            .get(&last.id)
            .cloned()
            .expect("每条被复制的消息都有映射");
        Ok(ForkOutcome {
            conversation: Conversation {
                id: new_id,
                connection_id,
                title: title.to_string(),
                created_at: now,
                updated_at: now,
                parent_conversation_id: None,
                forked_from_id: Some(source_id.to_string()),
                model_id: None,
                reasoning_effort: None,
                pinned: false,
                usage: ConversationUsage::default(),
                context_window: None,
                archived_at: None,
            },
            id_map,
            last_message: (last_new_id, last.created_at),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::conversation::test_support::create_test_db;

    /// 造 u1 a1 t1 a1b | u2 a2 两个回合，返回 (会话 id, 全部消息)。
    fn seed_two_turns(db: &ConversationDb) -> (String, Vec<StoredMessage>) {
        let conv = db.create_conversation("conn_1", "原会话").expect("conv");
        for (i, (role, content)) in [
            ("user", "第一个需求"),
            ("assistant", "先查一下"),
            ("tool", "查询结果"),
            ("assistant", "第一个需求完成"),
            ("user", "第二个需求"),
            ("assistant", "第二个需求完成"),
        ]
        .iter()
        .enumerate()
        {
            db.save_message(
                &conv.id,
                role,
                content,
                &format!("2026-01-01T00:0{i}:00Z"),
                None,
                None,
            )
            .expect("msg");
        }
        let rows = db.load_messages(&conv.id).expect("rows");
        (conv.id, rows)
    }

    #[test]
    fn end_index_snaps_to_turn_end_and_ignores_system_rows() {
        let db = create_test_db();
        let (_, rows) = seed_two_turns(&db);
        assert_eq!(fork_end_index(&rows, None).unwrap(), 6);
        // 锚点在第一个回合中间（tool）→ 取到该回合末尾（第二个 user 之前）
        assert_eq!(
            fork_end_index(&rows, Some(&AnchorRef::ById(&rows[2].id))).unwrap(),
            4
        );
        // 锚点就是回合首条 user → 同样取整个回合
        assert_eq!(
            fork_end_index(&rows, Some(&AnchorRef::ById(&rows[0].id))).unwrap(),
            4
        );
        // 最后一个回合 → 到末尾
        assert_eq!(
            fork_end_index(&rows, Some(&AnchorRef::ById(&rows[4].id))).unwrap(),
            6
        );
        assert!(matches!(
            fork_end_index(&rows, Some(&AnchorRef::ById("ghost"))),
            Err(ForkError::AnchorNotFound)
        ));

        // 回合中途的压缩卡（system）不算回合边界
        let mut with_card = rows.clone();
        let mut card = rows[2].clone();
        card.id = "card".into();
        card.role = "system".into();
        with_card.insert(3, card);
        assert_eq!(
            fork_end_index(&with_card, Some(&AnchorRef::ById(&rows[0].id))).unwrap(),
            5
        );
    }

    #[test]
    fn fork_copies_up_to_turn_end_with_fresh_ids_and_leaves_source_alone() {
        let db = create_test_db();
        let (src, rows) = seed_two_turns(&db);

        let out = db
            .fork_conversation(
                &src,
                Some(&AnchorRef::ById(&rows[3].id)),
                "原会话 · 分支",
                true,
            )
            .expect("fork");
        assert_eq!(
            out.conversation.forked_from_id.as_deref(),
            Some(src.as_str())
        );
        assert!(out.conversation.parent_conversation_id.is_none());

        let forked = db.load_messages(&out.conversation.id).expect("load fork");
        assert_eq!(forked.len(), 4);
        for (orig, copy) in rows.iter().zip(&forked) {
            assert_ne!(orig.id, copy.id);
            assert_eq!(orig.role, copy.role);
            assert_eq!(orig.content, copy.content);
            assert_eq!(orig.timestamp, copy.timestamp);
            assert_eq!(orig.created_at, copy.created_at);
            assert_eq!(out.id_map.get(&orig.id), Some(&copy.id));
        }
        assert_eq!(out.last_message.0, forked[3].id);

        // 来源原封不动
        assert_eq!(db.load_messages(&src).unwrap().len(), 6);

        // 会话库里有它，且能读回分叉来源
        let meta = db.get_conversation(&out.conversation.id).unwrap().unwrap();
        assert_eq!(meta.forked_from_id.as_deref(), Some(src.as_str()));
        assert_eq!(meta.title, "原会话 · 分支");
    }

    #[test]
    fn tail_busy_only_blocks_forks_that_reach_the_end() {
        let db = create_test_db();
        let (src, rows) = seed_two_turns(&db);
        assert!(matches!(
            db.fork_conversation(&src, None, "t", true),
            Err(ForkError::TailBusy)
        ));
        assert!(matches!(
            db.fork_conversation(&src, Some(&AnchorRef::ById(&rows[4].id)), "t", true),
            Err(ForkError::TailBusy)
        ));
        // 更早的回合不受影响（尾巴在跑，但复制范围到不了它）
        assert!(db
            .fork_conversation(&src, Some(&AnchorRef::ById(&rows[0].id)), "t", true)
            .is_ok());
        // 没在跑就都能分
        assert!(db.fork_conversation(&src, None, "t", false).is_ok());
    }

    /// 时间戳锚点：live 回合的前端消息 id 在库里不存在，拿「回合首条 user 消息
    /// 的发送时刻」定位。第一条 `created_at >= ts` 的 user/notice 行就是那个
    /// 回合的锚点行——它落库必然晚于发送时刻，之前回合的行必然早于它。
    #[test]
    fn by_turn_start_resolves_the_turn_and_snaps_to_its_end() {
        let db = create_test_db();
        let (src, rows) = seed_two_turns(&db);

        // 锚点在第一个回合：ts = 该回合首条 user 行的 created_at（前端发送时刻
        // 早于等于它，取等值同样命中该行）
        let t1 = rows[0].created_at;
        let out = db
            .fork_conversation(&src, Some(&AnchorRef::ByTurnStart(t1)), "t", false)
            .expect("fork turn 1");
        assert_eq!(db.load_messages(&out.conversation.id).unwrap().len(), 4);

        // 锚点在第二个回合：ts 落在第一回合 assistant 行之后（用户还没发第二条
        // 之前的任意时刻都能把解析带到第二回合的 user 行）
        let t2 = rows[4].created_at;
        let out = db
            .fork_conversation(&src, Some(&AnchorRef::ByTurnStart(t2)), "t", false)
            .expect("fork turn 2");
        assert_eq!(db.load_messages(&out.conversation.id).unwrap().len(), 6);

        // 复制范围与 id 锚点同口径：都吸附到回合末尾
        let by_id = db
            .fork_conversation(&src, Some(&AnchorRef::ById(&rows[2].id)), "t", false)
            .unwrap();
        assert_eq!(
            db.load_messages(&by_id.conversation.id).unwrap().len(),
            db.load_messages(
                &db.fork_conversation(&src, Some(&AnchorRef::ByTurnStart(t1)), "t", false)
                    .unwrap()
                    .conversation
                    .id
            )
            .unwrap()
            .len()
        );

        // ts 晚于所有行：解析不到 → AnchorNotFound（不是静默分出整个会话）
        let beyond = t2 + chrono::Duration::hours(1);
        assert!(matches!(
            db.fork_conversation(&src, Some(&AnchorRef::ByTurnStart(beyond)), "t", false),
            Err(ForkError::AnchorNotFound)
        ));
    }

    #[test]
    fn sub_conversations_and_unknown_sources_are_rejected() {
        let db = create_test_db();
        assert!(matches!(
            db.fork_conversation("ghost", None, "t", false),
            Err(ForkError::NotFound)
        ));
        let (src, _) = seed_two_turns(&db);
        let sub = db
            .create_sub_conversation("conn_1", "sub", &src)
            .expect("sub");
        assert!(matches!(
            db.fork_conversation(&sub.id, None, "t", false),
            Err(ForkError::SubConversation)
        ));
        let empty = db.create_conversation("conn_1", "空").unwrap();
        assert!(matches!(
            db.fork_conversation(&empty.id, None, "t", false),
            Err(ForkError::Empty)
        ));
    }

    #[test]
    fn running_turn_state_is_carried_as_interrupted() {
        let db = create_test_db();
        let (src, rows) = seed_two_turns(&db);
        db.set_message_turn_state(&rows[0].id, TurnState::Completed)
            .unwrap();
        db.set_message_turn_state(&rows[4].id, TurnState::Running)
            .unwrap();
        let out = db.fork_conversation(&src, None, "t", false).unwrap();
        let forked = db.load_messages(&out.conversation.id).unwrap();
        assert_eq!(forked[0].turn_state.as_deref(), Some("completed"));
        assert_eq!(forked[4].turn_state.as_deref(), Some("interrupted"));
    }

    #[test]
    fn fork_lookup_skips_large_fields_without_losing_them_in_the_copy() {
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "投影").unwrap();
        let calls = r#"[{"name":"write_file","arguments":{"content":"payload"}}]"#;
        let ticket = r#"{"items":["opaque"]}"#;
        let input = r#"{"textAttachments":[{"content":"payload"}]}"#;
        let row = db
            .save_message_with_user_input(
                &conv.id,
                "assistant",
                "正文",
                "2026-01-01T00:00:00Z",
                Some(calls),
                Some("推理"),
                None,
                Some(input),
            )
            .unwrap();
        db.set_message_provider_output(&row.id, ticket).unwrap();
        for need_refs in [false, true] {
            let conn = db.conn.lock().unwrap();
            let rows = load_fork_rows(&conn, &conv.id, need_refs).unwrap();
            assert_eq!(rows[0].content, if need_refs { "正文" } else { "" });
            assert_eq!(
                rows[0].tool_calls_json.as_deref(),
                need_refs.then_some(calls)
            );
            assert!(rows[0].reasoning_content.is_none());
            assert!(rows[0].user_input_json.is_none());
            assert!(rows[0].provider_output_json.is_none());
        }
        let out = db.fork_conversation(&conv.id, None, "分叉", false).unwrap();
        let copied = db.load_messages(&out.conversation.id).unwrap();
        assert_eq!(copied[0].content, row.content);
        assert_eq!(copied[0].tool_calls_json, row.tool_calls_json);
        assert_eq!(copied[0].reasoning_content, row.reasoning_content);
        assert_eq!(copied[0].user_input_json, row.user_input_json);
        assert_eq!(copied[0].provider_output_json.as_deref(), Some(ticket));
    }

    #[test]
    fn synced_history_images_missing_local_file_rolls_back_only_the_incomplete_branch() {
        use crate::image_store;

        let _guard = image_store::test_lock();
        let dir = tempfile::tempdir().unwrap();
        image_store::init(dir.path());
        let db = create_test_db();
        let id = db.create_conversation("conn", "原会话").unwrap().id;
        let anchor = db
            .save_message(&id, "user", "开始", "2026-01-01T00:00:00Z", None, None)
            .unwrap();
        let missing = image_store::relative_path(&id, "user", 0);
        let second = image_store::save_image_bytes(&id, "user", 1, b"second").unwrap();
        let pictures = serde_json::json!([missing, second]);
        let row = db
            .save_message_with_images(
                &id,
                "user",
                "第 2 张",
                "2026-01-01T00:01:00Z",
                None,
                None,
                Some(&pictures.to_string()),
            )
            .unwrap();
        assert!(matches!(
            db.fork_conversation(&id, None, "缺图", false),
            Err(ForkError::ImageUnavailable { number: 1, .. })
        ));
        // 有完整的远端引用，但已缓存文件为空导致复制失败。不能当作未下载而提交。
        let refs = serde_json::json!([
            {"rel": missing, "device": "peer", "blob": "a".repeat(64)},
            {"rel": second, "device": "peer", "blob": "b".repeat(64)},
        ]);
        db.sync_set_images(&row.id, &refs.to_string()).unwrap();
        std::fs::write(image_store::absolute_path(&missing).unwrap(), b"").unwrap();
        assert!(matches!(
            db.fork_conversation(&id, None, "复制失败", false),
            Err(ForkError::ImageCopy { number: 1, .. })
        ));
        assert_eq!(db.list_all_conversation_ids().unwrap(), [id.clone()]);
        assert_eq!(image_store::read_image_bytes(&second).unwrap(), b"second");
        let ok = db
            .fork_conversation(&id, Some(&AnchorRef::ById(&anchor.id)), "更早", false)
            .unwrap();
        assert_eq!(db.load_messages(&ok.conversation.id).unwrap().len(), 1);
        db.delete_conversation(&id).unwrap();
    }

    #[test]
    fn images_are_copied_so_deleting_the_source_keeps_the_fork_intact() {
        let _guard = crate::image_store::test_lock();
        let dir = tempfile::tempdir().unwrap();
        crate::image_store::init(dir.path());
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "带图").unwrap();
        let rel = crate::image_store::save_image_bytes(&conv.id, "m1", 0, b"fake-webp").unwrap();
        db.save_message_with_images(
            &conv.id,
            "user",
            "看图",
            "2026-01-01T00:00:00Z",
            None,
            None,
            Some(&serde_json::to_string(&vec![rel.clone()]).unwrap()),
        )
        .unwrap();
        let synced = db
            .save_message(
                &conv.id,
                "assistant",
                "看到了",
                "2026-01-01T00:01:00Z",
                None,
                None,
            )
            .unwrap();
        let refs = serde_json::json!([{"rel": rel, "device": "A", "blob": "B"}]);
        db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE messages SET synced_images_json = ?1 WHERE id = ?2",
                params![refs.to_string(), synced.id],
            )
            .unwrap();

        let out = db.fork_conversation(&conv.id, None, "t", false).unwrap();
        let forked = db.load_messages(&out.conversation.id).unwrap();
        let paths: Vec<String> =
            serde_json::from_str(forked[0].image_paths_json.as_deref().unwrap()).unwrap();
        assert_eq!(paths.len(), 1);
        assert_ne!(paths[0], rel);
        assert!(paths[0].starts_with(&out.conversation.id));
        let synced_paths: Vec<String> =
            serde_json::from_str(forked[1].image_paths_json.as_deref().unwrap()).unwrap();
        assert_eq!(synced_paths.len(), 1);
        assert!(synced_paths[0].starts_with(&out.conversation.id));
        assert_ne!(paths, synced_paths);

        db.delete_conversation_cascade(&conv.id).unwrap();
        assert!(crate::image_store::read_image_data_url(&paths[0]).is_ok());
        assert!(crate::image_store::read_image_data_url(&synced_paths[0]).is_ok());
        assert!(crate::image_store::read_image_data_url(&rel).is_err());
    }

    #[test]
    fn referenced_sub_conversations_are_deep_copied_and_relinked() {
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "主").unwrap();
        let sub = db
            .create_sub_conversation("conn_1", "调研", &conv.id)
            .unwrap();
        let unrelated = db
            .create_sub_conversation("conn_1", "没引用", &conv.id)
            .unwrap();
        db.save_message(
            &sub.id,
            "assistant",
            "子对话里的结论",
            "2026-01-01T00:00:30Z",
            None,
            None,
        )
        .unwrap();
        db.save_message(
            &conv.id,
            "user",
            "去调研",
            "2026-01-01T00:00:00Z",
            None,
            None,
        )
        .unwrap();
        db.save_message(
            &conv.id,
            "assistant",
            "派发了",
            "2026-01-01T00:01:00Z",
            Some(&format!(
                r#"[{{"metadata":{{"subConversationId":"{}"}}}}]"#,
                sub.id
            )),
            None,
        )
        .unwrap();

        let out = db.fork_conversation(&conv.id, None, "t", false).unwrap();
        let forked = db.load_messages(&out.conversation.id).unwrap();
        let tool_json = forked[1].tool_calls_json.clone().unwrap();
        assert!(
            !tool_json.contains(&sub.id),
            "引用必须改指向分叉自己的子对话"
        );
        let new_sub_id = db
            .list_conversations("conn_1")
            .unwrap()
            .into_iter()
            .find(|c| c.parent_conversation_id.as_deref() == Some(out.conversation.id.as_str()))
            .expect("子对话已复制")
            .id;
        assert!(tool_json.contains(&new_sub_id));
        assert_eq!(db.load_messages(&new_sub_id).unwrap().len(), 1);

        // 没被引用的子对话不复制
        let copied_subs = db
            .list_conversations("conn_1")
            .unwrap()
            .into_iter()
            .filter(|c| c.parent_conversation_id.as_deref() == Some(out.conversation.id.as_str()))
            .count();
        assert_eq!(copied_subs, 1);
        let _ = unrelated;

        // 删来源（级联删子对话）后，分叉的子对话还在
        db.delete_conversation_cascade(&conv.id).unwrap();
        assert_eq!(db.load_messages(&new_sub_id).unwrap().len(), 1);
    }

    #[test]
    fn relinking_only_updates_matching_rows_inside_the_fork() {
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "主").unwrap();
        // 历史 ID 不依赖 UUID 格式，% 和 _ 也必须按字面匹配。
        for id in ["sub%a", "sub_b", "after"] {
            let sub = db.create_sub_conversation("conn_1", id, &conv.id).unwrap();
            db.conn
                .lock()
                .unwrap()
                .execute(
                    "UPDATE conversations SET id = ?1 WHERE id = ?2",
                    params![id, sub.id],
                )
                .unwrap();
        }
        let save = |role, content, calls| {
            db.save_message(&conv.id, role, content, "2026-01-01T00:00:00Z", calls, None)
                .unwrap()
        };
        let anchor = save("user", "subXa subXb", None);
        save("assistant", "sub%a / sub%a", Some(r#"{"id":"sub_b"}"#));
        save("tool", "sub_b", None);
        save("user", "after", None);

        let out = db
            .fork_conversation(&conv.id, Some(&AnchorRef::ById(&anchor.id)), "t", false)
            .unwrap();
        let children: HashMap<_, _> = db
            .list_conversations("conn_1")
            .unwrap()
            .into_iter()
            .filter(|c| c.parent_conversation_id.as_deref() == Some(out.conversation.id.as_str()))
            .map(|c| (c.title, c.id))
            .collect();
        assert_eq!(children.len(), 2);
        let a = &children["sub%a"];
        let b = &children["sub_b"];
        let rows = db.load_messages(&out.conversation.id).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].content, "subXa subXb");
        assert_eq!(rows[1].content, format!("{a} / {a}"));
        assert_eq!(rows[1].tool_calls_json, Some(format!(r#"{{"id":"{b}"}}"#)));
        assert_eq!(&rows[2].content, b);
        assert_eq!(
            db.load_messages(&conv.id).unwrap()[1].content,
            "sub%a / sub%a"
        );

        let conn = db.conn.lock().unwrap();
        let updates = |id: &str| {
            conn.query_row(
                "SELECT COUNT(*) FROM sync_changelog WHERE tbl = 'messages' AND row_id = ?1 AND op = 'u'",
                [id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        };
        assert_eq!(updates(&rows[0].id), 0);
        assert_eq!(updates(&rows[1].id), 2);
        assert_eq!(updates(&rows[2].id), 1);
    }

    #[test]
    fn synced_fork_keeps_relinked_tool_before_its_compaction_card() {
        use crate::agent::conversation_persister::COMPACTION_CARD_PREFIX;
        use crate::sync::{core::hlc::HlcClock, rows::AliasMap};

        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "主").unwrap();
        let sub = db
            .create_sub_conversation("conn_1", "子", &conv.id)
            .unwrap();
        let tail = db
            .save_message(
                &conv.id,
                "tool",
                &sub.id,
                "2026-01-01T00:00:00Z",
                None,
                None,
            )
            .unwrap();
        let card = format!("{COMPACTION_CARD_PREFIX}摘要");
        db.commit_compaction(
            &conv.id,
            &[],
            &card,
            &tail.created_at.to_rfc3339(),
            &tail.timestamp,
        )
        .unwrap();
        let fork = db.fork_conversation(&conv.id, None, "分叉", false).unwrap();
        let id = &fork.conversation.id;
        let local = db.load_messages(id).unwrap();
        assert_ne!(local[0].content, sub.id);
        assert_eq!(local[0].created_at, local[1].created_at);

        let peer = create_test_db();
        let aliases = AliasMap::default();
        let mut clock = HlcClock::new("A");
        let captured = db
            .sync_capture(&mut clock, "A", 1000, &aliases, false)
            .unwrap();
        for segment in captured.segments {
            peer.sync_apply(&segment, &aliases).unwrap();
        }
        let synced = peer.load_messages(id).unwrap();
        assert_eq!(synced.len(), 2);
        assert_eq!(synced[0].id, local[0].id);
        assert_eq!(synced[1].id, local[1].id);
        let active = peer.load_active_messages(id).unwrap();
        assert_eq!(active.messages.len(), 1);
        assert_eq!(active.messages[0].content, card);
    }

    #[test]
    fn plan_snapshots_before_the_cut_are_copied_with_new_task_ids() {
        let db = create_test_db();
        let (src, rows) = seed_two_turns(&db);
        // 快照时间要夹在两个回合之间才有区分度：直接按行时间造
        let t_in = rows[1].created_at.to_rfc3339();
        let t_out = rows[5].created_at.to_rfc3339();
        {
            let conn = db.conn.lock().unwrap();
            for (task, json, at) in [
                ("task-a", r#"{"taskId":"task-a","items":["第一版"]}"#, &t_in),
                (
                    "task-b",
                    r#"{"taskId":"task-b","items":["第二版"]}"#,
                    &t_out,
                ),
            ] {
                conn.execute(
                    "INSERT INTO plan_snapshots (conversation_id, task_id, plan_json, created_at)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![src, task, json, at],
                )
                .unwrap();
            }
        }
        let out = db
            .fork_conversation(&src, Some(&AnchorRef::ById(&rows[0].id)), "t", false)
            .unwrap();
        let snaps = db
            .load_plan_snapshot_before(&out.conversation.id, "9999")
            .unwrap();
        let (task_id, plan_json) = snaps.expect("快照已复制");
        assert_ne!(task_id, "task-a");
        assert!(plan_json.contains("第一版"));
        assert!(plan_json.contains(&task_id));
        // 分叉点之后的快照不带
        assert!(!plan_json.contains("第二版"));
        let plans = db.load_plans_by_conversation(&out.conversation.id).unwrap();
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].0, task_id);
    }

    #[test]
    fn deleting_the_source_clears_the_fork_link_but_keeps_the_fork() {
        let db = create_test_db();
        let (src, _) = seed_two_turns(&db);
        let out = db.fork_conversation(&src, None, "t", false).unwrap();
        db.delete_conversation_cascade(&src).unwrap();
        let meta = db.get_conversation(&out.conversation.id).unwrap().unwrap();
        assert!(meta.forked_from_id.is_none());
        assert_eq!(db.load_messages(&out.conversation.id).unwrap().len(), 6);
    }

    /// 分叉深拷贝一个以 `hand_back` 交回收尾的子对话：副本里这一轮仍然是「已交回」
    /// （回合锚点状态、交回的内容都按原样带过去），分叉里的主 agent 可以接着续派。
    #[test]
    fn a_handed_back_sub_conversation_stays_resumable_after_fork() {
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "主").unwrap();
        let sub = db
            .create_sub_conversation("conn_1", "调研", &conv.id)
            .unwrap();
        let anchor = db
            .save_message(
                &sub.id,
                "user",
                "查配置",
                "2026-01-01T00:00:00Z",
                None,
                None,
            )
            .unwrap();
        db.save_message(
            &sub.id,
            "assistant",
            "缺依赖装不上，需要你决定用哪个源。",
            "2026-01-01T00:00:01Z",
            None,
            None,
        )
        .unwrap();
        db.begin_turn_state(&sub.id, &anchor.id).unwrap();
        db.set_message_turn_state(&anchor.id, TurnState::AwaitingParent)
            .unwrap();
        db.save_message(
            &conv.id,
            "user",
            "去调研",
            "2026-01-01T00:00:00Z",
            None,
            None,
        )
        .unwrap();
        db.save_message(
            &conv.id,
            "assistant",
            "派发了",
            "2026-01-01T00:01:00Z",
            Some(&format!(
                r#"[{{"metadata":{{"kind":"subagentHandBack","subConversationId":"{}"}}}}]"#,
                sub.id
            )),
            None,
        )
        .unwrap();

        let out = db.fork_conversation(&conv.id, None, "t", false).unwrap();
        let new_sub_id = db
            .list_conversations("conn_1")
            .unwrap()
            .into_iter()
            .find(|c| c.parent_conversation_id.as_deref() == Some(out.conversation.id.as_str()))
            .expect("子对话已复制")
            .id;
        // 分叉会给副本里的消息分配新的行 id：按角色与内容找，不按原 id。
        let rows = db.load_messages(&new_sub_id).unwrap();
        let anchor_row = rows
            .iter()
            .find(|m| m.role == "user" && m.content == "查配置")
            .expect("副本里有回合锚点");
        assert_eq!(
            anchor_row.turn_state.as_deref(),
            Some("awaiting_parent"),
            "副本里的回合锚点仍是已交回"
        );
        assert!(
            rows.iter()
                .any(|m| m.role == "assistant" && m.content.contains("缺依赖装不上")),
            "交回的内容按原样带过去"
        );
    }
}
