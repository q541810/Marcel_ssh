// 消息行的存取：`MESSAGES_COLUMNS` 是 messages 表全部列的唯一清单（SELECT / INSERT /
// UPSERT 都由它拼出），save / load / 归档翻页 / 回合收尾状态都在这里。
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Result as RusqliteResult};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::ConversationDb;
pub use crate::conversation_rows::StoredMessage;
use crate::agent::conversation_persister::COMPACTION_CARD_PREFIX;
use crate::agent::task::TurnState;

/// `messages` 表的**全部列**，顺序 = `map_stored_message` 里 `row.get(N)` 的顺序。
///
/// 这里是唯一的列清单：SELECT 列、INSERT 列与占位符、UPSERT 的 SET 子句都由它拼
/// 出来。此前这份清单在 SELECT 里抄了 4 遍、INSERT 里 3 遍、UPSERT SET 里 1 遍
/// —— 加一列要改约 10 处，而漏一处是**静默**的：
/// - 漏在某个 SELECT → 那条路径列数少一 → `row.get(N)` 返 `Err` → 被 `.ok()`
///   吞掉 → 字段静默变 `None`（例如图片附件在某条读取路径上消失）；
/// - 列插在**中间**而不是末尾 → 位置整体错位 → 静默读错字段，SQLite 不报错。
///
/// 注意：加列时除了这里，还要在建表语句或迁移块里 `ALTER TABLE ... ADD COLUMN`。
/// `messages_columns_const_matches_the_live_schema` 会盯着两边是否一致。
pub(super) const MESSAGES_COLUMNS: &[&str] = &[
    "id",
    "conversation_id",
    "role",
    "content",
    "timestamp",
    "created_at",
    "tool_calls_json",
    "reasoning_content",
    "image_paths_json",
    "turn_state",
    "user_input_json",
    // 跨设备同步来的图片引用（blob 名 / 来源设备，T3 写入）。必须留在末尾：新列只能
    // 往后加，插在中间会让 `map_stored_message` 的位置下标整体错位。
    "synced_images_json",
    // Responses 协议的「回程票」：模型这一轮返回的原始输出条目（加密思考条目等），
    // 下一轮请求带回接口。同样只能往后加。
    "provider_output_json",
];

/// `SELECT <全部列> FROM messages` 用的列清单（拼一次复用，别每处各写一遍）。
pub(super) fn messages_select_columns() -> &'static str {
    static CACHE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| MESSAGES_COLUMNS.join(", "))
}

/// 界面翻页无需读取仅供模型续聊的回程票。保留列位，避免错读后面的游标。
pub(super) fn display_message_columns() -> &'static str {
    static CACHE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        MESSAGES_COLUMNS
            .iter()
            .map(|&column| match column {
                "provider_output_json" => "NULL AS provider_output_json",
                other => other,
            })
            .collect::<Vec<_>>()
            .join(", ")
    })
}

/// 查询多取一行判定后续是否还有内容。探针只看存在性，不复制其正文、附件或工具参数。
pub(super) fn read_message_page<T>(
    mut rows: rusqlite::Rows<'_>,
    limit: usize,
    map: impl Fn(&rusqlite::Row<'_>) -> RusqliteResult<T>,
) -> RusqliteResult<(Vec<T>, bool)> {
    let mut page = Vec::new();
    while page.len() < limit {
        let Some(row) = rows.next()? else {
            return Ok((page, false));
        };
        page.push(map(row)?);
    }
    Ok((page, rows.next()?.is_some()))
}

/// `INSERT INTO messages <这一段>`：列清单 + `VALUES (?1 … ?N)` 占位符。
/// 占位符编号由列数生成，不会与列序错配。
pub(super) fn messages_insert_clause() -> &'static str {
    static CACHE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        let cols = MESSAGES_COLUMNS.join(", ");
        let placeholders = (1..=MESSAGES_COLUMNS.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("({cols}) VALUES ({placeholders})")
    })
}

/// UPSERT 的 `DO UPDATE SET` 子句：除主键 `id` 外的每一列都取 `excluded.*`。
/// 同样由列清单生成 —— 手写这份清单的下场是「加了列却忘了同步 SET，于是更新
/// 时那一列永远保留旧值」。
pub(super) fn messages_upsert_set_clause() -> &'static str {
    static CACHE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        MESSAGES_COLUMNS
            .iter()
            .filter(|c| **c != "id")
            .map(|c| format!("{c} = excluded.{c}"))
            .collect::<Vec<_>>()
            .join(", ")
    })
}

/// 活跃消息段加载结果（用于首次加载会话时从最新 Compaction Checkpoint 开始切片）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveMessagesResult {
    /// 活跃消息列表（包含最新的 Checkpoint 卡片及之后的消息，若无卡片则为全量）
    pub messages: Vec<StoredMessage>,
    /// 在该活跃切片之前是否还有更早的归档历史消息
    pub has_earlier: bool,
    /// 截断锚点的 Checkpoint 消息 ID（若无压缩卡片则为 None）
    pub checkpoint_id: Option<String>,
    /// 仅为界面显示截尾时成立：活跃段自身仍有未返回的前缀。
    /// 与 has_earlier 分开；后者也可能只表示压缩卡之前存在归档。
    #[serde(default)]
    pub active_truncated: bool,
}

/// 历史浏览与搜索定位共用的双向消息窗口。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageWindowResult {
    pub messages: Vec<StoredMessage>,
    pub has_earlier: bool,
    pub has_later: bool,
}

/// 归档翻页一页的加载结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EarlierMessagesResult {
    /// 本页消息（按时间升序，紧跟在请求锚点之前）。
    pub messages: Vec<StoredMessage>,
    /// 本页之前是否还有更早的归档（调用方据此决定能不能继续翻）。
    pub has_more: bool,
}

/// 仅信任当前会话桶里由 image_store 生成的相对文件名。同步引用不落到本机待上传列。
pub(super) fn synced_images<'a>(
    conversation: &'a str,
    refs: &'a str,
) -> impl Iterator<Item = (&'a str, &'a str, &'a str)> {
    #[derive(Deserialize)]
    struct Entry<'a> {
        rel: &'a str,
        device: &'a str,
        blob: &'a str,
    }
    fn valid_part(s: &str) -> bool {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    }
    serde_json::from_str::<Vec<Entry>>(refs)
        .unwrap_or_default()
        .into_iter()
        .filter_map(move |entry| {
            let (owner, file) = entry.rel.split_once('/')?;
            (owner == conversation
                && valid_part(owner)
                && valid_part(file.strip_suffix(".webp")?)
                && !entry.device.is_empty()
                && !entry.blob.is_empty())
            .then_some((entry.rel, entry.device, entry.blob))
        })
}

fn synced_image_paths(conversation: &str, refs: &str) -> Option<String> {
    let paths: Vec<_> = synced_images(conversation, refs)
        .map(|(path, _, _)| path)
        .collect();
    if paths.is_empty() {
        None
    } else {
        serde_json::to_string(&paths).ok()
    }
}

/// 取图前的撤回范围。同步允许在忙碌的会话上新增消息，不能只靠会话占用。
pub(crate) struct RollbackImages {
    pub(crate) paths: Vec<String>,
    message_ids: Vec<String>,
}

impl ConversationDb {
    pub fn load_messages(&self, conversation_id: &str) -> RusqliteResult<Vec<StoredMessage>> {
        let conn = self.conn.lock().unwrap();
        Self::query_stored_messages(&conn, conversation_id, None)
    }

    /// 定位最新压缩卡。这里只认与写卡处共享的前缀；`history.rs::boundary_card`
    /// 是回读侧的同一规则，改判定必须同步，不能让模型历史与界面归档分叉。
    pub(super) fn latest_checkpoint(
        conn: &Connection,
        conversation_id: &str,
    ) -> RusqliteResult<Option<(String, String, i64)>> {
        conn.prepare(
            "SELECT id, created_at, rowid FROM messages
             WHERE conversation_id = ?1
               AND role = 'system'
               AND content LIKE ?2 ESCAPE '\\'
             ORDER BY created_at DESC, rowid DESC
             LIMIT 1",
        )?
        .query_row(
            rusqlite::params![conversation_id, format!("{COMPACTION_CARD_PREFIX}%")],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()
    }

    /// 从最新的 Compaction Checkpoint（若存在）开始加载完整活跃消息段。
    /// 这是模型历史与「发任务 / 压缩前补齐」的权威来源，不做显示分页。
    pub fn load_active_messages(
        &self,
        conversation_id: &str,
    ) -> RusqliteResult<ActiveMessagesResult> {
        let conn = self.conn.lock().unwrap();
        let checkpoint = Self::latest_checkpoint(&conn, conversation_id)?;

        match checkpoint {
            Some((cp_id, cp_created_at, cp_rowid)) => {
                let mut count_stmt = conn.prepare(
                    "SELECT COUNT(*) FROM messages
                     WHERE conversation_id = ?1
                       AND (created_at < ?2 OR (created_at = ?2 AND rowid < ?3))",
                )?;
                let earlier_count: i64 = count_stmt.query_row(
                    rusqlite::params![conversation_id, cp_created_at, cp_rowid],
                    |r| r.get(0),
                )?;

                let mut msg_stmt = conn.prepare(&format!(
                    "SELECT {}
                        FROM messages
                        WHERE conversation_id = ?1
                        AND (created_at > ?2 OR (created_at = ?2 AND rowid >= ?3))
                        ORDER BY created_at ASC, rowid ASC",
                    messages_select_columns()
                ))?;
                let messages = msg_stmt
                    .query_map(
                        rusqlite::params![conversation_id, cp_created_at, cp_rowid],
                        Self::map_stored_message,
                    )?
                    .collect::<RusqliteResult<Vec<_>>>()?;

                Ok(ActiveMessagesResult {
                    messages,
                    has_earlier: earlier_count > 0,
                    checkpoint_id: Some(cp_id),
                    active_truncated: false,
                })
            }
            None => {
                let messages = Self::query_stored_messages(&conn, conversation_id, None)?;
                Ok(ActiveMessagesResult {
                    messages,
                    has_earlier: false,
                    checkpoint_id: None,
                    active_truncated: false,
                })
            }
        }
    }

    /// 页缝安全角色：`user`/`notice` 是回合开头（前端 `agentTurnFold` 的
    /// `isTurnStart` 同口径），`system` 是永显锚点（lone 分支）。页首落在
    /// assistant/tool = 有个回合被切成了两半。
    fn is_turn_start_role(role: &str) -> bool {
        matches!(role, "user" | "notice" | "system")
    }

    /// 加载指定消息之前的更早归档历史消息（按需翻页）。
    ///
    /// 只取锚点前**最近的 `limit` 条**（与 `fetch_side` 同构：DESC 取
    /// `limit+1` 条当探针判断还有没有更多，再反转成升序），不再一次读出
    /// 全部归档——UI 每次只展示一页，全量读取是 Θ(B) 的重复搬运与锁占用。
    /// 返回 `(升序消息, 是否还有更早的)`；锚点不存在返回空且 `has_more=false`
    ///（调用方按「没有更早历史」处理，与旧行为一致）。
    ///
    /// 普通回合优先落在「安全缝」上（[`Self::is_turn_start_role`]），避免回合头
    /// 到达时默认折叠正在阅读的过程。判据是**回合自身长度**：超过 `4 * limit`
    /// 的回合每一页都严格限量（直到真正抵达回合头那一页），由前端继承半截回合的
    /// 展开状态；不能用「剩余长度」判断，否则翻到接近回合头时会突变。
    /// 归档里没有任何回合头时同样严格分页，不再一次读出整段残片。
    pub fn load_earlier_messages(
        &self,
        conversation_id: &str,
        before_message_id: &str,
        limit: usize,
    ) -> RusqliteResult<(Vec<StoredMessage>, bool)> {
        self.earlier_page(
            conversation_id,
            before_message_id,
            limit,
            messages_select_columns(),
        )
    }

    /// 界面与完整读取共用翻页边界，只跳过不会发给界面的回程票。
    pub(crate) fn load_earlier_display_messages(
        &self,
        conversation_id: &str,
        before_message_id: &str,
        limit: usize,
    ) -> RusqliteResult<(Vec<StoredMessage>, bool)> {
        self.earlier_page(
            conversation_id,
            before_message_id,
            limit,
            display_message_columns(),
        )
    }

    fn earlier_page(
        &self,
        conversation_id: &str,
        before_message_id: &str,
        limit: usize,
        columns: &'static str,
    ) -> RusqliteResult<(Vec<StoredMessage>, bool)> {
        let conn = self.conn.lock().unwrap();

        // 获取 before_message 的 created_at 与 rowid 作为切分点
        let point: Option<(String, i64)> = conn
            .query_row(
                "SELECT created_at, rowid FROM messages WHERE conversation_id = ?1 AND id = ?2",
                [conversation_id, before_message_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        let Some((created_at, rowid)) = point else {
            return Ok((vec![], false));
        };

        // 探针页追加 rowid 与原始 created_at 两列（缀在常规列之后，不打乱
        // map_stored_message 的按位读取）。缝对齐的比较必须用与写库同源的
        // 原始 TEXT，不经过 DateTime 往返（同 locate_compaction_tail 的顾虑）。
        let mut stmt = conn.prepare(&format!(
            "SELECT {}, rowid, created_at
                FROM messages
                WHERE conversation_id = ?1
                AND (created_at < ?2 OR (created_at = ?2 AND rowid < ?3))
                ORDER BY created_at DESC, rowid DESC
                LIMIT ?4",
            columns
        ))?;

        let (mut desc, has_more_beyond_limit) = read_message_page(
            stmt.query(rusqlite::params![
                conversation_id,
                created_at,
                rowid,
                (limit as i64) + 1
            ])?,
            limit,
            |row| {
                let msg = Self::map_stored_message(row)?;
                let rowid: i64 = row.get(MESSAGES_COLUMNS.len())?;
                let raw_created_at: String = row.get(MESSAGES_COLUMNS.len() + 1)?;
                Ok((rowid, raw_created_at, msg))
            },
        )?;
        let Some(&(oldest_rowid, ref oldest_created_at, ref oldest_msg)) = desc.last() else {
            return Ok((vec![], has_more_beyond_limit));
        };
        if Self::is_turn_start_role(&oldest_msg.role) {
            let mut messages: Vec<StoredMessage> = desc.drain(..).map(|(_, _, msg)| msg).collect();
            messages.reverse();
            return Ok((messages, has_more_beyond_limit));
        }

        // 页缝切在回合中间：向前找最近一条安全缝（含），只补缺少的前缀。
        let seam: Option<(String, i64)> = conn
            .query_row(
                "SELECT created_at, rowid FROM messages
                    WHERE conversation_id = ?1
                    AND role IN ('user', 'notice', 'system')
                    AND (created_at < ?2 OR (created_at = ?2 AND rowid < ?3))
                    ORDER BY created_at DESC, rowid DESC
                    LIMIT 1",
                rusqlite::params![conversation_id, oldest_created_at, oldest_rowid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((seam_created_at, seam_rowid)) = seam else {
            // 纯 assistant/tool 残段没有回合头可补，严格分页不会引入折叠跳变。
            let mut messages: Vec<StoredMessage> = desc.drain(..).map(|(_, _, msg)| msg).collect();
            messages.reverse();
            return Ok((messages, has_more_beyond_limit));
        };

        // 判据是**这个回合自身有多长**，而不是「还剩多少没对齐」。同一个巨大回合
        // 必须每一页都严格限量：若按剩余长度判断，翻到接近回合头时会突然扩成
        // 一大段并拼齐回合头——用户正看着的过程当场折叠/跳变（见 turnFoldStore）。
        let aligned_cap = limit.saturating_mul(4);
        let turn_len: i64 = conn.query_row(
            "SELECT COUNT(*) FROM messages
             WHERE conversation_id = ?1
               AND (created_at > ?2 OR (created_at = ?2 AND rowid >= ?3))
               AND (created_at < ?4 OR (created_at = ?4 AND rowid < ?5))",
            rusqlite::params![
                conversation_id, seam_created_at, seam_rowid, created_at, rowid
            ],
            |r| r.get(0),
        )?;
        // 回合头到当前锚点之前恰好装下：说明这一页能原子到达回合头，对齐是安全的
        // （页首就是回合头，不存在「拼齐」突变）。
        if turn_len > aligned_cap as i64 {
            // 巨大回合：严格页。前端把这种半截回合保持展开，拼齐时继承展开状态。
            let mut strict: Vec<StoredMessage> = desc.drain(..).map(|(_, _, msg)| msg).collect();
            strict.reverse();
            return Ok((strict, has_more_beyond_limit));
        }

        let mut messages = Self::fetch_message_range(
            &conn,
            conversation_id,
            &(seam_created_at.clone(), seam_rowid),
            &(oldest_created_at.clone(), oldest_rowid),
            aligned_cap.saturating_sub(desc.len()),
            columns,
        )?;
        messages.extend(desc.into_iter().rev().map(|(_, _, msg)| msg));
        debug_assert!(
            messages.len() <= aligned_cap,
            "turn_len 已确认装得下，对齐页不得超预算"
        );

        // 扩页后「还有没有更早」以缝为界重新判定——探针多出的行已经在页里了。
        let has_more: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages
                WHERE conversation_id = ?1
                AND (created_at < ?2 OR (created_at = ?2 AND rowid < ?3)))",
            rusqlite::params![conversation_id, seam_created_at, seam_rowid],
            |r| r.get(0),
        )?;
        Ok((messages, has_more))
    }

    /// 取 `[start, end)` 的升序区间，最多读取 `limit` 行。调用方已扣除本页已有的行数。
    fn fetch_message_range(
        conn: &Connection,
        conversation_id: &str,
        start: &(String, i64),
        end: &(String, i64),
        limit: usize,
        columns: &'static str,
    ) -> RusqliteResult<Vec<StoredMessage>> {
        let sql = format!(
            "SELECT {}
                FROM messages
                WHERE conversation_id = ?1
                AND (created_at > ?2 OR (created_at = ?2 AND rowid >= ?3))
                AND (created_at < ?4 OR (created_at = ?4 AND rowid < ?5))
                ORDER BY created_at ASC, rowid ASC
                LIMIT ?6",
            columns
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(rusqlite::params![
            conversation_id,
            start.0,
            start.1,
            end.0,
            end.1,
            limit as i64
        ])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(Self::map_stored_message(row)?);
        }
        Ok(out)
    }

    pub(super) fn map_stored_message(row: &rusqlite::Row<'_>) -> RusqliteResult<StoredMessage> {
        let conversation_id: String = row.get(1)?;
        let image_paths_json = row.get(8).ok().or_else(|| {
            synced_image_paths(&conversation_id, &row.get::<_, String>(11).ok()?)
        });
        Ok(StoredMessage {
            id: row.get(0)?,
            conversation_id,
            role: row.get(2)?,
            content: row.get(3)?,
            timestamp: row.get(4)?,
            created_at: row
                .get::<_, String>(5)?
                .parse()
                .unwrap_or(chrono::DateTime::<Utc>::MIN_UTC),
            tool_calls_json: row.get(6).ok(),
            reasoning_content: row.get(7).ok(),
            image_paths_json,
            // 未知串 → None（降级运行读到未来版本写的值时不冒充正常结束）
            turn_state: row
                .get::<_, Option<String>>(9)
                .ok()
                .flatten()
                .filter(|raw| TurnState::from_db_str(raw).is_some()),
            user_input_json: row.get(10).ok(),
            provider_output_json: row.get(12).ok(),
        })
    }

    pub(super) fn query_stored_messages(
        conn: &Connection,
        conversation_id: &str,
        limit: Option<usize>,
    ) -> RusqliteResult<Vec<StoredMessage>> {
        let sql = match limit {
            Some(_) => &format!(
                "SELECT {}
                    FROM messages
                    WHERE conversation_id = ?1
                    ORDER BY created_at ASC, rowid ASC
                    LIMIT ?2",
                messages_select_columns()
            ),
            None => &format!(
                "SELECT {}
                    FROM messages
                    WHERE conversation_id = ?1
                    ORDER BY created_at ASC, rowid ASC",
                messages_select_columns()
            ),
        };

        let mut stmt = conn.prepare(sql)?;
        let mut rows = match limit {
            Some(lim) => stmt.query(rusqlite::params![conversation_id, lim as i64])?,
            None => stmt.query(rusqlite::params![conversation_id])?,
        };

        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(Self::map_stored_message(row)?);
        }
        Ok(out)
    }

    pub fn save_message(
        &self,
        conversation_id: &str,
        role: &str,
        content: &str,
        timestamp: &str,
        tool_calls_json: Option<&str>,
        reasoning_content: Option<&str>,
    ) -> RusqliteResult<StoredMessage> {
        self.save_message_with_images(
            conversation_id,
            role,
            content,
            timestamp,
            tool_calls_json,
            reasoning_content,
            None,
        )
    }

    pub fn save_message_with_images(
        &self,
        conversation_id: &str,
        role: &str,
        content: &str,
        timestamp: &str,
        tool_calls_json: Option<&str>,
        reasoning_content: Option<&str>,
        image_paths_json: Option<&str>,
    ) -> RusqliteResult<StoredMessage> {
        self.save_message_with_user_input(
            conversation_id,
            role,
            content,
            timestamp,
            tool_calls_json,
            reasoning_content,
            image_paths_json,
            None,
        )
    }

    /// 需要完整消息行时才构造返回值。
    #[allow(clippy::too_many_arguments)]
    pub fn save_message_with_user_input(
        &self,
        conversation_id: &str,
        role: &str,
        content: &str,
        timestamp: &str,
        tool_calls_json: Option<&str>,
        reasoning_content: Option<&str>,
        image_paths_json: Option<&str>,
        user_input_json: Option<&str>,
    ) -> RusqliteResult<StoredMessage> {
        let (id, now) = self.insert_message(
            conversation_id,
            role,
            content,
            timestamp,
            tool_calls_json,
            reasoning_content,
            image_paths_json,
            user_input_json,
        )?;
        Ok(StoredMessage {
            id,
            conversation_id: conversation_id.to_string(),
            role: role.to_string(),
            content: content.to_string(),
            timestamp: timestamp.to_string(),
            created_at: now,
            tool_calls_json: tool_calls_json.map(String::from),
            reasoning_content: reasoning_content.map(String::from),
            image_paths_json: image_paths_json.map(String::from),
            turn_state: None,
            user_input_json: user_input_json.map(String::from),
            provider_output_json: None,
        })
    }

    /// 写入和更新会话时间共用同一事务。运行中的任务只取 id，不复制正文和附件。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_message(
        &self,
        conversation_id: &str,
        role: &str,
        content: &str,
        timestamp: &str,
        tool_calls_json: Option<&str>,
        reasoning_content: Option<&str>,
        image_paths_json: Option<&str>,
        user_input_json: Option<&str>,
    ) -> RusqliteResult<(String, chrono::DateTime<Utc>)> {
        let now = Utc::now();
        let id = Uuid::new_v4().to_string();
        let now_str = now.to_rfc3339();
        let mut conn = self.conn.lock().unwrap();

        // 插消息与顶会话同事务：要么都落、要么都不落（见 `touch_at`）。
        let tx = conn.transaction()?;
        tx.execute(
            &format!("INSERT INTO messages {}", messages_insert_clause()),
            (
                &id,
                conversation_id,
                role,
                content,
                timestamp,
                &now_str,
                tool_calls_json,
                reasoning_content,
                image_paths_json,
                // 回合收尾状态不在这里写：只有回合首条 user 行需要，由
                // `begin_turn_state` / `set_message_turn_state` 事后 UPDATE。
                None::<&str>,
                user_input_json,
                // 同步来的图片引用由 T3 落地；本机新建的消息没有。
                None::<&str>,
                // 回程票由 agent loop 在这一行落库后单独写（见 `set_message_provider_output`）。
                None::<&str>,
            ),
        )?;
        Self::touch_at(&tx, conversation_id, &now_str)?;
        tx.commit()?;

        Ok((id, now))
    }

    /// 把 Responses 协议的「回程票」写到一条已落库的助手消息上。
    ///
    /// 与插行分开两步是刻意的：插行走的是 `MESSAGES_COLUMNS` 拼出的统一语句、被很多
    /// 调用方共用，而回程票只有 agent loop 的两个助手落库点需要。中间崩溃顶多丢一张
    /// 票（下一轮照常请求，只是模型接不上那一步的思考），不会留下坏数据。
    pub fn set_message_provider_output(
        &self,
        message_id: &str,
        provider_output_json: &str,
    ) -> RusqliteResult<usize> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE messages SET provider_output_json = ?1 WHERE id = ?2",
            rusqlite::params![provider_output_json, message_id],
        )
    }

    /// 作废回程票：把这些行上的票清掉（密文被服务端拒绝后调用，票留着只会让之后
    /// 每个请求都先被拒一次）。行不存在、本来就没有票都是无操作。
    pub fn clear_provider_outputs(&self, message_ids: &[String]) -> RusqliteResult<usize> {
        if message_ids.is_empty() {
            return Ok(0);
        }
        let placeholders = std::iter::repeat("?")
            .take(message_ids.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql =
            format!("UPDATE messages SET provider_output_json = NULL WHERE id IN ({placeholders})");
        let params: Vec<&str> = message_ids.iter().map(String::as_str).collect();
        let conn = self.conn.lock().unwrap();
        conn.execute(&sql, rusqlite::params_from_iter(params))
    }

    /// 回合开始：把锚点行（回合首条 user 消息）标成 `running`。
    ///
    /// 为什么必须**在回合开始时**先写一笔：进程崩溃 / 被强杀时没有任何机会跑
    /// 收尾写入，行上留在 `running` 就是「这一轮没有正常收尾」的持久证据；
    /// 只在收尾时才写的话，崩溃与「旧版本留下的、压根没有记录的行」无法区分。
    ///
    /// 同一次调用顺手把本会话里**别的** `running` 行收敛成 `interrupted`：
    /// 这个会话既然还能开出新回合，那些行早已不属于任何在跑的任务 —— 只可能
    /// 是上次进程异常退出留下的。收敛放在这里而不是启动时全库扫一遍，是为了
    /// 不跟「另一个实例正在跑同一会话」互踩：作用域限定在本会话、本回合之外。
    pub fn begin_turn_state(&self, conversation_id: &str, message_id: &str) -> RusqliteResult<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE messages SET turn_state = ?1
             WHERE conversation_id = ?2 AND turn_state = ?3 AND id <> ?4",
            (
                TurnState::Interrupted.as_str(),
                conversation_id,
                TurnState::Running.as_str(),
                message_id,
            ),
        )?;
        tx.execute(
            "UPDATE messages SET turn_state = ?1 WHERE id = ?2",
            (TurnState::Running.as_str(), message_id),
        )?;
        tx.commit()
    }

    /// 回合收尾：把终态写到锚点行上。返回是否命中了行 —— 锚点可能已被回滚
    /// 删除（回合本身都没了），那就不写、也不报错。
    pub fn set_message_turn_state(
        &self,
        message_id: &str,
        state: TurnState,
    ) -> RusqliteResult<bool> {
        let conn = self.conn.lock().unwrap();
        let rows = conn.execute(
            "UPDATE messages SET turn_state = ?1 WHERE id = ?2",
            (state.as_str(), message_id),
        )?;
        Ok(rows > 0)
    }

    /// 与截断时保留图片的目标一致，只看第一条 user。必须先定位再判断来源，
    /// 否则撤回纯文字时也会去下载后面即将丢弃的图片。本机行沿用原有的草稿逐项恢复。
    pub(crate) fn rollback_synced_images(
        &self,
        conversation_id: &str,
        from_timestamp: &str,
    ) -> RusqliteResult<Option<RollbackImages>> {
        let conn = self.conn.lock().unwrap();
        let refs = conn
            .query_row(
                "SELECT CASE WHEN image_paths_json IS NULL THEN synced_images_json END
                 FROM messages WHERE conversation_id = ?1 AND timestamp >= ?2 AND role = 'user'
                 ORDER BY timestamp ASC, rowid ASC LIMIT 1",
                (conversation_id, from_timestamp),
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        let Some(refs) = refs else {
            return Ok(None);
        };
        let paths: Vec<_> = synced_images(conversation_id, &refs)
            .map(|(path, _, _)| path.to_owned())
            .collect();
        if paths.is_empty() {
            return Ok(None);
        }
        let mut stmt = conn.prepare(
            "SELECT id FROM messages WHERE conversation_id = ?1 AND timestamp >= ?2
             ORDER BY timestamp ASC, rowid ASC",
        )?;
        let message_ids = stmt
            .query_map((conversation_id, from_timestamp), |row| row.get(0))?
            .collect::<RusqliteResult<_>>()?;
        Ok(Some(RollbackImages { paths, message_ids }))
    }

    pub fn delete_messages_from_timestamp(
        &self,
        conversation_id: &str,
        from_timestamp: &str,
    ) -> RusqliteResult<usize> {
        self.truncate_if_unchanged(conversation_id, from_timestamp, None)?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)
    }

    /// 与删消息同一事务核对取图前的范围。返回 None 表示等待期间消息有变化，未做任何删除。
    pub(crate) fn truncate_if_unchanged(
        &self,
        conversation_id: &str,
        from_timestamp: &str,
        pending: Option<&RollbackImages>,
    ) -> RusqliteResult<Option<usize>> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut paths_to_delete = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT id, role, image_paths_json, synced_images_json FROM messages
                 WHERE conversation_id = ?1 AND timestamp >= ?2
                 ORDER BY timestamp ASC, rowid ASC",
            )?;
            let mut rows = stmt.query((conversation_id, from_timestamp))?;
            let mut expected = pending.map(|batch| batch.message_ids.iter());
            let mut keep_first_user_images = true;
            while let Some(row) = rows.next()? {
                if let Some(ids) = &mut expected {
                    if ids.next() != Some(&row.get::<_, String>(0)?) {
                        return Ok(None);
                    }
                }
                // 首条 user 的图片留给草稿，其余被删消息的图在事务提交后回收。
                if keep_first_user_images && row.get::<_, String>(1)? == "user" {
                    keep_first_user_images = false;
                    continue;
                }
                let image_json = row.get::<_, Option<String>>(2)?.or_else(|| {
                    synced_image_paths(conversation_id, &row.get::<_, String>(3).ok()?)
                });
                if let Some(json) = image_json {
                    if let Ok(paths) = serde_json::from_str::<Vec<String>>(&json) {
                        paths_to_delete.extend(paths);
                    }
                }
            }
            if expected.is_some_and(|ids| ids.len() != 0) {
                return Ok(None);
            }
        }
        let deleted = tx.execute(
            "DELETE FROM messages WHERE conversation_id = ?1 AND timestamp >= ?2",
            (conversation_id, from_timestamp),
        )?;
        Self::touch_at(&tx, conversation_id, &Utc::now().to_rfc3339())?;
        tx.commit()?;
        drop(conn);

        // 撤回语义（原文全保留，无归档）：
        // 目标在压缩卡之前 → 卡片（timestamp = span 末行 ≥ 目标）被截断删除 = 解压；
        // 目标在卡后（保留尾部）→ 卡片幸存 = 压缩保留。无额外逻辑。

        for path in paths_to_delete {
            let _ = crate::image_store::delete_image(&path);
        }

        Ok(Some(deleted))
    }

    /// 替换会话的全部消息（删除旧的 + 插入新的）。
    /// 用于跨设备同步 pull 时整体覆盖会话消息。
    pub fn replace_messages(
        &self,
        conversation_id: &str,
        messages: &[StoredMessage],
    ) -> RusqliteResult<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        // 旧客户端快照不认识新字段。整体替换前先保留同 id 的附件快照与回程票，
        // 避免「缺失」被 DELETE + INSERT 解释成清空；正文仍以传入快照为准。
        let mut existing_inputs: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        let mut existing_outputs: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        if messages
            .iter()
            .any(|m| m.user_input_json.is_none() || m.provider_output_json.is_none())
        {
            let mut stmt = tx.prepare(
                "SELECT id, user_input_json, provider_output_json FROM messages
                 WHERE conversation_id = ?1
                   AND (user_input_json IS NOT NULL OR provider_output_json IS NOT NULL)",
            )?;
            let rows = stmt.query_map([conversation_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?;
            for row in rows {
                let (id, user_input, provider_output) = row?;
                if let Some(value) = user_input {
                    existing_inputs.insert(id.clone(), value);
                }
                if let Some(value) = provider_output {
                    existing_outputs.insert(id, value);
                }
            }
        }
        tx.execute(
            "DELETE FROM messages WHERE conversation_id = ?1",
            [conversation_id],
        )?;
        for m in messages {
            tx.execute(
                &format!(
                    "INSERT INTO messages {} ON CONFLICT(id) DO UPDATE SET {}",
                    messages_insert_clause(),
                    messages_upsert_set_clause()
                ),
                (
                    &m.id,
                    &m.conversation_id,
                    &m.role,
                    &m.content,
                    &m.timestamp,
                    m.created_at.to_rfc3339(),
                    &m.tool_calls_json,
                    &m.reasoning_content,
                    &m.image_paths_json,
                    // 跨设备同步的回合收尾状态照搬（同一台设备上被判定过的
                    // 回合，同步到别处不能突然变成「可以折叠」）
                    &m.turn_state,
                    m.user_input_json
                        .as_ref()
                        .or_else(|| existing_inputs.get(&m.id)),
                    // synced_images_json：T3 写这一列。整体替换时传进来的快照里没有这个字段
                    // （`StoredMessage` 未暴露），保留本机已有的值——与 user_input_json
                    // 同口径：旧客户端的快照不能把新字段清空。
                    Option::<String>::None,
                    // 回程票同口径：快照里有就照搬，没有就保留本机已有的值。
                    m.provider_output_json
                        .clone()
                        .or_else(|| existing_outputs.get(&m.id).cloned()),
                ),
            )?;
        }
        tx.commit()?;
        drop(conn);
        // 整体替换可能增删压缩卡，`has_readable_history` 的缓存跟着失效重查。
        self.invalidate_readable_history(conversation_id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::conversation::test_support::create_test_db;

    #[test]
    fn page_probe_checks_presence_without_materializing_the_extra_row() {
        let conn = Connection::open_in_memory().unwrap();
        let mut stmt = conn.prepare("SELECT 1 UNION ALL SELECT 2").unwrap();
        for limit in 0..=3 {
            let (page, more) = read_message_page(stmt.query([]).unwrap(), limit, |row| {
                let value = row.get::<_, usize>(0)?;
                assert!(value <= limit, "探针行不应进入 Rust 消息映射");
                Ok(value)
            })
            .unwrap();
            assert_eq!(page.len(), limit.min(2));
            assert_eq!(more, limit < 2);
        }
    }

    #[test]
    fn display_active_page_is_bounded_and_can_page_back_without_loss() {
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "display").expect("create");
        for index in 0..120 {
            let role = if index % 2 == 0 { "user" } else { "assistant" };
            db.save_message(
                &conv.id,
                role,
                &format!("m{index}"),
                &format!("2026-01-01T00:00:{index:03}Z"),
                None,
                None,
            )
            .expect("message");
        }
        let first = db
            .load_active_display_messages(&conv.id, 50)
            .expect("display page");
        assert_eq!(first.messages.len(), 50);
        assert_eq!(first.messages.first().unwrap().content, "m70");
        assert!(first.active_truncated);
        assert!(first.has_earlier);

        let (earlier, has_more) = db
            .load_earlier_messages(&conv.id, &first.messages[0].id, 50)
            .expect("earlier");
        assert!(earlier.len() <= 50);
        assert!(has_more);
        assert_eq!(earlier.last().unwrap().content, "m69");
        assert_eq!(
            db.load_active_messages(&conv.id).unwrap().messages.len(),
            120,
            "完整模型历史不受显示分页影响"
        );
    }

    /// 单个回合自身超过 `4 * limit`：向前对齐回合头会读出无界数据，必须退回严格页。
    /// 同时钉住同 created_at 的行靠 rowid 决胜，严格分页不丢不重。
    #[test]
    fn giant_turn_falls_back_to_strict_pages_instead_of_unbounded_alignment() {
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "giant").expect("create");
        // 30 行只有一个回合头（row-0）；其余全是过程行，全部同 created_at。
        for index in 0..30 {
            db.save_message(
                &conv.id,
                if index == 0 { "user" } else { "assistant" },
                &format!("row-{index}"),
                "2026-01-01T00:00:00Z",
                None,
                None,
            )
            .expect("message");
        }
        let page = db.load_active_display_messages(&conv.id, 4).unwrap();
        assert_eq!(page.messages.len(), 4);
        assert_eq!(page.messages.last().unwrap().content, "row-29");
        assert!(page.active_truncated);
        assert!(page.has_earlier);

        // 首屏最旧一条是 row-26（assistant）→ 页缝切在巨大回合中间。
        // 对齐到 row-0 需要 26 行 > 4*4=16 ⇒ 必须退回严格页，而不是整段读出。
        let (strict, has_more) = db
            .load_earlier_messages(&conv.id, &page.messages[0].id, 4)
            .expect("strict page");
        assert_eq!(
            strict.len(),
            4,
            "巨大回合对齐超过 4*limit 时必须退回严格页，实际返回 {} 条",
            strict.len()
        );
        assert_eq!(strict.first().unwrap().content, "row-22");
        assert_eq!(strict.last().unwrap().content, "row-25");
        assert!(has_more, "严格页之前仍有 row-0..row-21");

        // 严格页一路翻到底：不丢不重。巨大回合里除「真正抵达回合头」那一页外，
        // 每页都严格不超过 limit（不会翻到接近回合头时突然扩成一大段）。
        let mut collected: Vec<StoredMessage> = Vec::new();
        let mut anchor = page.messages[0].id.clone();
        let mut pages = 0;
        let mut page_sizes: Vec<usize> = Vec::new();
        loop {
            let (before, more) = db.load_earlier_messages(&conv.id, &anchor, 4).unwrap();
            assert!(!before.is_empty(), "还有更早却返回空页，游标没有前进");
            page_sizes.push(before.len());
            let reaches_turn_head = before[0].content == "row-0";
            if !reaches_turn_head {
                assert!(
                    before.len() <= 4,
                    "巨大回合未抵达回合头的页必须严格 ≤limit，实际 {} 条（各页：{:?}）",
                    before.len(),
                    page_sizes
                );
            }
            let mut merged = before;
            merged.extend(collected);
            collected = merged;
            pages += 1;
            assert!(pages < 10, "翻页没有收敛");
            anchor = collected[0].id.clone();
            if !more {
                break;
            }
        }
        assert_eq!(
            collected[0].content, "row-0",
            "最后一页应原子抵达回合头"
        );
        let mut all = collected;
        all.extend(page.messages);
        let contents: Vec<&str> = all.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(
            contents,
            (0..30).map(|i| format!("row-{i}")).collect::<Vec<_>>(),
            "跨严格页拼接必须与原始顺序完全一致"
        );
    }

    /// 普通小回合不受「严格页」影响：页缝切在回合中间时仍向前对齐到回合头，
    /// 整回合原子进入（原有契约，防止上面那条优化的上限误伤正常回合）。
    #[test]
    fn small_turn_still_arrives_atomically_when_the_seam_splits_it() {
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "small").expect("create");
        // 两个回合各 5 行：user + 3 过程 + 答案。
        let rows: Vec<(&str, &str)> = vec![
            ("user", "u1"),
            ("assistant", "a1"),
            ("tool", "t1"),
            ("tool", "t2"),
            ("assistant", "a2"),
            ("user", "u2"),
            ("assistant", "a3"),
            ("tool", "t3"),
            ("tool", "t4"),
            ("assistant", "a4"),
        ];
        for (role, content) in &rows {
            db.save_message(&conv.id, role, content, "2026-01-01T00:00:00Z", None, None)
                .expect("row");
        }
        let all = db.load_messages(&conv.id).unwrap();
        let anchor = all[4].id.clone(); // a2：它之前是 t1/t2/a1 → 切在回合 1 中间
        let (page, has_more) = db
            .load_earlier_messages(&conv.id, &anchor, 2)
            .expect("page");
        assert_eq!(
            page.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(),
            vec!["u1", "a1", "t1", "t2"],
            "小回合应向前对齐到 u1，整段进入（可超过 limit）"
        );
        assert!(!has_more);
    }

    #[test]
    fn search_window_pages_in_both_directions_without_full_read() {
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "window").expect("create");
        for index in 0..12 {
            db.save_message(
                &conv.id,
                "assistant",
                &format!("row-{index}"),
                "2026-01-01T00:00:00Z",
                None,
                None,
            )
            .expect("message");
        }
        let all = db.load_messages(&conv.id).unwrap();
        let window = db
            .load_message_window_around(&conv.id, &all[5].id, 2, 2)
            .unwrap();
        assert_eq!(window.messages.len(), 5);
        assert_eq!(window.messages[2].content, "row-5");
        assert!(window.has_earlier);
        assert!(window.has_later);

        let before = db
            .load_earlier_messages(&conv.id, &window.messages[0].id, 2)
            .unwrap();
        assert_eq!(before.0.len(), 2);
        assert_eq!(before.0[0].content, "row-1");
        let after = db
            .load_messages_after(&conv.id, &window.messages[4].id, 2)
            .unwrap();
        assert_eq!(after.messages.len(), 2);
        assert_eq!(after.messages[0].content, "row-8");
        assert!(after.has_later);
    }

    /// 性能探针（默认 `#[ignore]`，不进常规 CI）：同一份一万条消息的会话，
    /// 对比「旧的整条活跃段读取」与「新的显示分页首屏」的耗时与传输量。
    /// 运行：`cargo test --lib message_paging_benchmark -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn message_paging_benchmark() {
        use std::time::Instant;
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "bench").expect("create");
        // 每条带一段接近真实工具输出的正文，让传输量对比有意义（不是空串）。
        let body = "x".repeat(400);
        for index in 0..10_000 {
            db.save_message(
                &conv.id,
                if index % 6 == 0 { "user" } else { "assistant" },
                &format!("m{index} {body}"),
                &format!("2026-01-01T{:02}:{:02}:{:02}Z", index / 3600 % 24, index / 60 % 60, index % 60),
                None,
                None,
            )
            .expect("message");
        }

        let started = Instant::now();
        let full = db.load_active_messages(&conv.id).expect("full");
        let full_elapsed = started.elapsed();
        let full_bytes: usize = full.messages.iter().map(|m| m.content.len()).sum();

        let started = Instant::now();
        let paged = db
            .load_active_display_messages(&conv.id, 50)
            .expect("paged");
        let paged_elapsed = started.elapsed();
        let paged_bytes: usize = paged.messages.iter().map(|m| m.content.len()).sum();

        assert_eq!(full.messages.len(), 10_000, "模型历史的完整读取必须仍是全量");
        assert!(paged.messages.len() <= 50, "显示分页首屏不得超过一页");
        assert!(paged.active_truncated);
        println!(
            "message paging benchmark (10_000 rows, ~400B each)\n  \
             full active read : {:>9.3?} | {:>9} rows | {:>10} bytes\n  \
             display first page: {:>9.3?} | {:>9} rows | {:>10} bytes\n  \
             ratio            : {:.1}x faster, {:.0}x fewer bytes",
            full_elapsed,
            full.messages.len(),
            full_bytes,
            paged_elapsed,
            paged.messages.len(),
            paged_bytes,
            full_elapsed.as_secs_f64() / paged_elapsed.as_secs_f64().max(1e-9),
            full_bytes as f64 / paged_bytes.max(1) as f64,
        );
    }

    #[test]
    fn test_save_and_load_messages() {
        let db = create_test_db();

        let conversation = db
            .create_conversation("conn_1", "Test")
            .expect("Failed to create conversation");

        let msg = db
            .save_message(
                &conversation.id,
                "user",
                "Hello",
                "2024-01-01T00:00:00Z",
                None,
                None,
            )
            .expect("Failed to save message");
        assert!(!msg.id.is_empty());
        assert_eq!(msg.role, "user");
        assert_eq!(msg.content, "Hello");
        assert!(msg.tool_calls_json.is_none());

        let messages = db
            .load_messages(&conversation.id)
            .expect("Failed to load messages");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content, "Hello");
    }

    #[test]
    fn test_delete_messages_from_timestamp() {
        let db = create_test_db();

        let conversation = db
            .create_conversation("conn_1", "Rollback")
            .expect("Failed to create conversation");

        db.save_message(
            &conversation.id,
            "user",
            "keep",
            "2026-01-01T00:00:00Z",
            None,
            None,
        )
        .expect("Failed to save message");
        db.save_message(
            &conversation.id,
            "user",
            "rewrite",
            "2026-01-01T00:01:00Z",
            None,
            None,
        )
        .expect("Failed to save message");
        db.save_message(
            &conversation.id,
            "assistant",
            "answer",
            "2026-01-01T00:02:00Z",
            None,
            None,
        )
        .expect("Failed to save message");
        db.save_message(
            &conversation.id,
            "tool",
            "tool output",
            "2026-01-01T00:03:00Z",
            None,
            None,
        )
        .expect("Failed to save message");

        let deleted = db
            .delete_messages_from_timestamp(&conversation.id, "2026-01-01T00:01:00Z")
            .expect("Failed to delete messages");

        assert_eq!(deleted, 3);
        let messages = db
            .load_messages(&conversation.id)
            .expect("Failed to load messages");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content, "keep");
    }

    #[test]
    fn view_image_synced_snapshot_is_projected_without_reupload_and_forks_independently() {
        let _guard = crate::image_store::test_lock();
        let dir = tempfile::tempdir().unwrap();
        crate::image_store::init(dir.path());
        let db = create_test_db();
        let conv = db.create_conversation("server", "image").unwrap();
        let row = db
            .save_message(
                &conv.id,
                "tool",
                "image",
                "2026-01-01T00:00:00Z",
                None,
                None,
            )
            .unwrap();
        let rel = crate::image_store::relative_path(&conv.id, "image", 0);
        let refs = serde_json::json!([
            {"rel":rel, "device":"peer", "blob":"a".repeat(64)},
            {"rel":"foreign/other.webp", "device":"peer", "blob":"b".repeat(64)},
            {"rel":format!("{}/../other.webp", conv.id), "device":"peer", "blob":"c".repeat(64)},
        ]);
        db.sync_set_images(&row.id, &refs.to_string()).unwrap();
        let rows = db.load_messages(&conv.id).unwrap();
        assert_eq!(
            rows[0].image_paths_json,
            Some(serde_json::json!([rel]).to_string())
        );
        assert!(db.sync_pending_images().unwrap().is_empty());
        assert_eq!(
            db.sync_blob_ref_for(&rel).unwrap(),
            Some(("peer".into(), "a".repeat(64)))
        );
        crate::image_store::save_bytes_from_sync(&rel, b"snapshot").unwrap();
        let fork = db.fork_conversation(&conv.id, None, "fork", false).unwrap();
        let copied = db.load_messages(&fork.conversation.id).unwrap();
        let paths: Vec<String> =
            serde_json::from_str(copied[0].image_paths_json.as_deref().unwrap()).unwrap();
        assert_eq!(
            db.sync_pending_images().unwrap(),
            vec![(copied[0].id.clone(), paths.clone())]
        );
        db.delete_messages_from_timestamp(&conv.id, &row.timestamp)
            .unwrap();
        assert!(crate::image_store::read_image_bytes(&rel).is_err());
        assert_eq!(
            crate::image_store::read_image_bytes(&paths[0]).unwrap(),
            b"snapshot"
        );
        db.delete_conversation(&fork.conversation.id).unwrap();
    }

    #[test]
    fn truncate_deletes_later_images_keeps_rollback_target() {
        use crate::image_store;
        use tempfile::tempdir;

        // image_store 的 IMAGES_ROOT 是进程级全局（OnceLock），必须与其它
        // image 测试串行，否则 tempdir drop 竞态导致随机失败。
        let _guard = image_store::test_lock();
        let dir = tempdir().unwrap();
        image_store::init(dir.path());
        let db = create_test_db();
        let conversation = db
            .create_conversation("conn_1", "ImgRollback")
            .expect("create");

        let keep_path =
            image_store::save_image_bytes(&conversation.id, "m0", 0, b"keep-bytes").unwrap();
        let target_path =
            image_store::save_image_bytes(&conversation.id, "m1", 0, b"target-bytes").unwrap();
        let later_path =
            image_store::save_image_bytes(&conversation.id, "m2", 0, b"later-bytes").unwrap();

        db.save_message_with_images(
            &conversation.id,
            "user",
            "keep",
            "2026-01-01T00:00:00Z",
            None,
            None,
            Some(&format!(r#"["{}"]"#, keep_path)),
        )
        .expect("save keep");
        db.save_message_with_images(
            &conversation.id,
            "user",
            "rewrite",
            "2026-01-01T00:01:00Z",
            None,
            None,
            Some(&format!(r#"["{}"]"#, target_path)),
        )
        .expect("save target");
        db.save_message_with_images(
            &conversation.id,
            "user",
            "later",
            "2026-01-01T00:02:00Z",
            None,
            None,
            Some(&format!(r#"["{}"]"#, later_path)),
        )
        .expect("save later");

        let deleted = db
            .delete_messages_from_timestamp(&conversation.id, "2026-01-01T00:01:00Z")
            .expect("truncate");
        assert_eq!(deleted, 2);

        let exists = |rel: &str| {
            image_store::absolute_path(rel)
                .map(|p| p.exists())
                .unwrap_or(false)
        };
        // 回撤目标图保留（前端恢复预览），之后轮次图删除
        assert!(exists(&keep_path), "pre-truncate image should remain");
        assert!(exists(&target_path), "rollback target image should remain");
        assert!(!exists(&later_path), "later-turn image should be deleted");
    }

    #[test]
    fn test_load_active_and_earlier_messages_with_compaction() {
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "Test").expect("create");

        // 1. 无压缩卡片时：load_active_messages 返回全量且 has_earlier 为 false
        db.save_message(&conv.id, "user", "u1", "2026-01-01T00:00:00Z", None, None)
            .expect("m1");
        db.save_message(
            &conv.id,
            "assistant",
            "a1",
            "2026-01-01T00:00:01Z",
            None,
            None,
        )
        .expect("m2");

        let active1 = db.load_active_messages(&conv.id).expect("active1");
        assert_eq!(active1.messages.len(), 2);
        assert!(!active1.has_earlier);
        assert_eq!(active1.checkpoint_id, None);

        // 2. 增加消息并执行一次压缩
        db.save_message(&conv.id, "tool", "t1", "2026-01-01T00:00:02Z", None, None)
            .expect("m3");
        db.save_message(&conv.id, "user", "u2", "2026-01-01T00:00:03Z", None, None)
            .expect("m4");
        let rows = db.load_messages(&conv.id).expect("load");
        let span_end = rows[2].clone(); // t1 作为压缩末尾

        db.commit_compaction(
            &conv.id,
            &[],
            "【上下文已压缩】已整理 3 条历史消息（约 100 tokens）\n\nsummary",
            &span_end.created_at.to_rfc3339(),
            &span_end.timestamp,
        )
        .expect("commit");

        db.save_message(
            &conv.id,
            "assistant",
            "a2",
            "2026-01-01T00:00:04Z",
            None,
            None,
        )
        .expect("m5");

        // 此时物理消息顺序：[u1, a1, t1, <card>, u2, a2]
        let active2 = db.load_active_messages(&conv.id).expect("active2");
        assert_eq!(active2.messages.len(), 3); // <card>, u2, a2
        assert!(active2.has_earlier);
        assert!(active2.messages[0].content.starts_with("【上下文已压缩】"));
        assert_eq!(active2.messages[1].content, "u2");
        assert_eq!(active2.messages[2].content, "a2");

        let cp_id = active2.checkpoint_id.expect("checkpoint_id exists");
        assert_eq!(cp_id, active2.messages[0].id);

        // 3. 测试 load_earlier_messages 从卡片开始向前拉取归档历史
        let (earlier, has_more) = db
            .load_earlier_messages(&conv.id, &cp_id, 50)
            .expect("earlier");
        assert_eq!(earlier.len(), 3); // u1, a1, t1
        assert!(!has_more);
        assert_eq!(earlier[0].content, "u1");
        assert_eq!(earlier[1].content, "a1");
        assert_eq!(earlier[2].content, "t1");
    }

    /// 归档翻页必须真分页：跨页无重复无缺失、页序升序接续锚点；且**页缝
    /// 必须落在回合边界**（页面最旧一条是 user/notice/system）——缝切在
    /// 回合中间时向前扩页，单页可超过 limit。旧实现一次读出全部归档
    /// （无 LIMIT），这条测试在旧代码上直接失败。
    #[test]
    fn earlier_messages_page_through_the_archive_without_loss() {
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "paging").expect("create");

        // 8 条归档（含相同 created_at 不同 rowid、中文/emoji 正文）+ 一张压缩卡
        let archived: Vec<(&str, &str, &str)> = vec![
            ("user", "第 1 条", "2026-01-01T00:00:00Z"),
            ("assistant", "第 2 条 🎉", "2026-01-01T00:00:01Z"),
            ("assistant", "第 3 条（同秒前段）", "2026-01-01T00:00:02Z"),
            ("assistant", "第 4 条（同秒后段）", "2026-01-01T00:00:02Z"),
            ("tool", "第 5 条", "2026-01-01T00:00:03Z"),
            ("user", "第 6 条", "2026-01-01T00:00:04Z"),
            ("assistant", "第 7 条", "2026-01-01T00:00:05Z"),
            ("user", "第 8 条", "2026-01-01T00:00:06Z"),
        ];
        for (role, content, ts) in &archived {
            db.save_message(&conv.id, role, content, ts, None, None)
                .expect("archive row");
        }
        let rows = db.load_messages(&conv.id).expect("load");
        let span_end = rows[7].clone();
        db.commit_compaction(
            &conv.id,
            &[],
            "【上下文已压缩】summary",
            &span_end.created_at.to_rfc3339(),
            &span_end.timestamp,
        )
        .expect("commit");
        let active = db.load_active_messages(&conv.id).expect("active");
        let cp_id = active.checkpoint_id.expect("checkpoint");

        // 每页 3 条翻到底；翻页游标 = 已收集内容中最早一条（loadEarlierHistory
        // 是前插语义，新页到达后 first 就是下一页锚点）
        let mut collected: Vec<StoredMessage> = Vec::new();
        let mut anchor = cp_id;
        let mut pages = 0;
        loop {
            let (page, has_more) = db
                .load_earlier_messages(&conv.id, &anchor, 3)
                .expect("page");
            pages += 1;
            // 页缝必须落在回合边界：页面最旧一条是 user/notice/system。
            // 缝不安全时实现会向前扩页（第 2 页扩到 [1..6) 共 5 条 > limit）。
            assert!(
                ConversationDb::is_turn_start_role(page.first().expect("非空页").role.as_str()),
                "页面最旧一条必须是回合开头/永显锚点：{:?}",
                page.first().map(|m| &m.role)
            );
            if !page.is_empty() {
                let mut merged: Vec<StoredMessage> = page;
                merged.extend(collected);
                collected = merged;
            }
            if !has_more {
                break;
            }
            assert!(pages < 10, "翻页没有收敛：游标没有前进");
            anchor = collected
                .first()
                .expect("游标必须用本页最早一条")
                .id
                .clone();
        }

        assert_eq!(
            pages, 2,
            "8 条归档按 3 条一页翻页：第 2 页缝不安全扩到 5 条，共 2 页"
        );
        assert_eq!(collected.len(), 8, "跨页不能丢消息");
        let expected: Vec<&str> = archived.iter().map(|(_, c, _)| *c).collect();
        let got: Vec<&str> = collected.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(got, expected, "跨页拼接应与原始顺序完全一致");
    }

    /// 页缝绝不允许切在回合中间：页面最旧一条必须是「安全缝」
    /// （role ∈ user/notice/system —— 与前端 `isTurnStart` 回合边界 + lone
    /// 锚点同口径）。缝切在回合中间时，前端把先到的后半段当「半截回合」
    /// 按设计展开渲染；下一页把回合头补进来后回合变完整、满足折叠条件，
    /// 而 `turnFoldStore` 缺省收起 —— 用户正看着的过程当场折叠（回归）。
    #[test]
    fn earlier_messages_pages_never_split_a_turn() {
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "seam").expect("create");

        // 三个回合：T1/T2 各 5 行（user + 过程 + 答案），T3 两行。
        // 逻辑顺序即插入顺序（created_at 同批递增、rowid 决胜）。
        let rows: Vec<(&str, &str)> = vec![
            ("user", "u1"),
            ("assistant", "a1"),
            ("tool", "t1"),
            ("tool", "t2"),
            ("assistant", "a2"),
            ("user", "u2"),
            ("assistant", "a3"),
            ("tool", "t3"),
            ("tool", "t4"),
            ("assistant", "a4"),
            ("user", "u3"),
            ("assistant", "a5"),
        ];
        for (role, content) in &rows {
            db.save_message(&conv.id, role, content, "2026-01-01T00:00:00Z", None, None)
                .expect("row");
        }
        let all = db.load_messages(&conv.id).expect("load");
        assert_eq!(all.len(), 12);
        // 锚点 = 内存里最旧一条（a5），页取它**之前**的行——锚点本身不进页。
        let anchor = all.last().unwrap().id.clone();

        // limit=4：探针页 [t3, t4, a4, u3] 的最旧一条是 tool —— 正好切在 T2 中间。
        let (page, has_more) = db
            .load_earlier_messages(&conv.id, &anchor, 4)
            .expect("page1");
        assert_eq!(
            page.first().map(|m| m.role.as_str()),
            Some("user"),
            "页面最旧一条必须是回合开头（页缝对齐）"
        );
        assert_eq!(
            page.first().map(|m| m.content.as_str()),
            Some("u2"),
            "缝切在 T2 中间 → 向前扩到 T2 的 user，T2 整段原子进入"
        );
        assert_eq!(page.len(), 6, "扩页 = u2..u3 六行一页拿全");
        assert!(has_more, "u2 之前还有 T1 → 还有更早的");

        // 第二页：锚点 u2，剩 [u1..a2] 5 行，limit=4 → 探针页最旧 a1（assistant，
        // 不安全）→ 扩到 u1，T1 整段一页拿全。
        let (page2, has_more2) = db
            .load_earlier_messages(&conv.id, page.first().unwrap().id.as_str(), 4)
            .expect("page2");
        assert_eq!(page2.first().map(|m| m.role.as_str()), Some("user"));
        assert_eq!(page2.first().map(|m| m.content.as_str()), Some("u1"));
        assert_eq!(page2.len(), 5, "T1 整段 5 行一页拿全");
        assert!(!has_more2, "u1 之前没有更多");
    }

    /// 页缝本来就落在回合边界（最旧一条是 user）→ 不扩页，页大小恒为 limit。
    #[test]
    fn earlier_messages_page_on_a_turn_boundary_is_not_extended() {
        let db = create_test_db();
        let conv = db
            .create_conversation("conn_1", "boundary")
            .expect("create");
        let rows: Vec<(&str, &str)> = vec![
            ("user", "u1"),
            ("assistant", "a1"),
            ("tool", "t1"),
            ("tool", "t2"),
            ("assistant", "a2"),
            ("user", "u2"),
            ("assistant", "a3"),
            ("tool", "t3"),
            ("tool", "t4"),
            ("assistant", "a4"),
            ("user", "u3"),
            ("assistant", "a5"),
        ];
        for (role, content) in &rows {
            db.save_message(&conv.id, role, content, "2026-01-01T00:00:00Z", None, None)
                .expect("row");
        }
        let all = db.load_messages(&conv.id).expect("load");
        // 锚点 = t3：页取它之前的 2 行 [u2, a3]，最旧一条恰是 user —— 边界缝。
        let anchor = all
            .iter()
            .find(|m| m.content == "t3")
            .expect("t3")
            .id
            .clone();

        let (page, has_more) = db
            .load_earlier_messages(&conv.id, &anchor, 2)
            .expect("page");
        assert_eq!(
            page.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(),
            vec!["u2", "a3"],
            "缝正好落在 u2（回合边界）→ 原样返回，不扩页"
        );
        assert_eq!(page.len(), 2, "边界缝不扩页：页大小恒为 limit");
        assert!(has_more);
    }

    /// 翻页 SELECT 必须命中 (conversation_id, created_at) 复合索引，
    /// 不允许全表 SCAN 或 TEMP B-TREE 排序（深归档下每次翻页都是全表排序）。
    #[test]
    fn earlier_messages_query_uses_the_composite_index() {
        let db = create_test_db();
        let conn = db.conn.lock().unwrap();
        let plan: Vec<String> = conn
            .prepare("EXPLAIN QUERY PLAN SELECT id FROM messages WHERE conversation_id = 'c' AND (created_at < ?1 OR (created_at = ?1 AND rowid < ?2)) ORDER BY created_at DESC, rowid DESC LIMIT 4")
            .expect("prepare")
            .query_map(["2026-01-01T00:00:00Z", "1"], |r| r.get::<_, String>(3))
            .expect("query plan")
            .filter_map(|r| r.ok())
            .collect();
        let joined = plan.join(" | ");
        assert!(
            joined.contains("idx_messages_conv_time"),
            "翻页查询应命中复合索引，实际计划：{joined}"
        );
        assert!(
            !joined.to_uppercase().contains("SCAN"),
            "翻页查询不允许全表扫描，实际计划：{joined}"
        );
        assert!(
            !joined.to_uppercase().contains("TEMP B-TREE"),
            "翻页查询不允许临时排序，实际计划：{joined}"
        );
    }

    #[test]
    fn display_pages_skip_tickets_but_keep_all_visible_fields_and_model_history() {
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "pages").unwrap();
        let ticket = "x".repeat(128 * 1024);
        for role in ["user", "assistant", "tool", "user"] {
            let msg = db
                .save_message(
                    &conv.id,
                    role,
                    "完整输出🙂",
                    "2026-01-01T00:00:00Z",
                    None,
                    None,
                )
                .unwrap();
            if role == "assistant" {
                db.set_message_provider_output(&msg.id, &ticket).unwrap();
            }
        }
        let full = db.load_active_messages(&conv.id).unwrap().messages;
        assert_eq!(
            full[1].provider_output_json.as_deref(),
            Some(ticket.as_str())
        );
        let check = |page: Vec<StoredMessage>, expected: &[StoredMessage]| {
            assert!(page.iter().all(|row| row.provider_output_json.is_none()));
            assert_eq!(
                serde_json::to_value(&page).unwrap(),
                serde_json::to_value(expected).unwrap()
            );
        };
        check(
            db.load_active_display_messages(&conv.id, 4)
                .unwrap()
                .messages,
            &full,
        );
        check(
            db.load_messages_after(&conv.id, &full[0].id, 3)
                .unwrap()
                .messages,
            &full[1..],
        );
        check(
            db.load_message_window_around(&conv.id, &full[1].id, 1, 1)
                .unwrap()
                .messages,
            &full[..3],
        );
        // 限一条时先读到工具消息，再补这一回合的 user 和 assistant。
        for limit in [1, 3] {
            check(
                db.load_earlier_display_messages(&conv.id, &full[3].id, limit)
                    .unwrap()
                    .0,
                &full[..3],
            );
        }
        let after = db.load_active_messages(&conv.id).unwrap().messages;
        assert_eq!(
            after[1].provider_output_json.as_deref(),
            Some(ticket.as_str())
        );
    }

    /// 回程票（Responses 协议）：`StoredMessage` **永不把它序列化出去**（这个结构会被
    /// 命令直接回给前端）；旧客户端的整体替换快照里没有票时保留本机已有的值；作废
    /// 就是清成 NULL，对不存在的行是无操作。
    #[test]
    fn provider_output_stays_backend_only_and_survives_snapshot_replace() {
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "ticket").expect("conv");
        let saved = db
            .save_message(
                &conv.id,
                "assistant",
                "好",
                "2026-01-01T00:00:00Z",
                None,
                None,
            )
            .expect("save");
        assert!(saved.provider_output_json.is_none(), "普通保存不带票");

        let ticket = r#"{"model":"m","base_url":"https://x/v1","items":[]}"#;
        db.set_message_provider_output(&saved.id, ticket)
            .expect("set");
        let row = db.load_messages(&conv.id).expect("load").remove(0);
        assert_eq!(row.provider_output_json.as_deref(), Some(ticket));
        let json = serde_json::to_string(&row).unwrap();
        assert!(
            !json.contains("providerOutput") && !json.contains("base_url"),
            "回程票不进序列化: {json}"
        );

        // 旧客户端的整体替换快照：同一行、没有票 → 本机已有的票不能被清空
        let mut stale = row.clone();
        stale.provider_output_json = None;
        db.replace_messages(&conv.id, &[stale]).expect("replace");
        let kept = db.load_messages(&conv.id).expect("load").remove(0);
        assert_eq!(kept.provider_output_json.as_deref(), Some(ticket));

        // 作废：清成 NULL；不存在的 id 是无操作
        let cleared = db
            .clear_provider_outputs(&[saved.id.clone(), "missing".into()])
            .expect("clear");
        assert_eq!(cleared, 1);
        let gone = db.load_messages(&conv.id).expect("load").remove(0);
        assert!(gone.provider_output_json.is_none());
        assert_eq!(db.clear_provider_outputs(&[]).expect("noop"), 0);
    }

    /// `MESSAGES_COLUMNS` 必须与**实际 schema**（建表 + 迁移跑完后的表）逐列一致、且顺序相同。
    ///
    /// 这条守的是「加了列却忘了更新列清单」：`MESSAGES_COLUMNS` 是 SELECT/INSERT 的
    /// 唯一来源，它少一列 → 每条读取路径都少一列 → `row.get(N)` 返 `Err` → 被
    /// `.ok()` 吞掉 → 字段静默变 `None`。顺序也要管：`map_stored_message` 用的是
    /// 位置下标，顺序错了就是静默读错字段。
    #[test]
    fn messages_columns_const_matches_the_live_schema() {
        let db = create_test_db();
        let conn = db.conn.lock().unwrap();
        let live: Vec<String> = conn
            .prepare("PRAGMA table_info(messages)")
            .expect("prepare table_info")
            .query_map([], |row| row.get::<_, String>(1))
            .expect("query table_info")
            .filter_map(|r| r.ok())
            .collect();

        let expected: Vec<String> = MESSAGES_COLUMNS.iter().map(|c| c.to_string()).collect();
        assert_eq!(
            live, expected,
            "messages 表列与 MESSAGES_COLUMNS 不一致（加列时两边都要改）"
        );
    }

    /// 同一条消息里的每个可选字段都用**互不相同**的值写进去，再把每条读取路径都读
    /// 一遍 —— 任一路径**漏了列**（列数少一 → `row.get(N)` 返 `Err` → 被 `.ok()`
    /// 吞掉 → 字段静默变 `None`），这里的断言就会失败。
    ///
    /// 注意它**拦不住列序错位**：读写共用同一份 `MESSAGES_COLUMNS`，顺序错了也是一致地
    /// 错（值被写进"错"的库列，读回来却对得上），两个错误互相抵消。顺序由
    /// `messages_columns_const_matches_the_live_schema` 与真实 schema 比对来守 ——
    /// 实测：把 `reasoning_content` 挪到 `tool_calls_json` 前面，只有那条会红。
    /// 一遍 —— 任一路径漏了列或列序错位，这里的断言就会失败。
    ///
    /// 覆盖的读取路径（4 处 SELECT 各一条）：
    /// - `query_stored_messages`（全量 / 带 limit 两个分支）
    /// - `load_active_messages`：有压缩卡片 → 只取卡片之后的消息（内联 SELECT）
    /// - `load_active_messages`：无卡片 → 回落到 `query_stored_messages`
    /// - `load_earlier_messages`：翻页取更早的消息（内联 SELECT）
    #[test]
    fn every_optional_message_field_survives_all_read_paths() {
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "roundtrip").expect("conv");
        let tools = r#"[{"id":"call_1","name":"bash"}]"#;
        let reasoning = "先看目录再看文件";
        let images = r#"["/tmp/one.png","/tmp/two.png"]"#;
        let user_input = r#"{"version":1,"text":"提问","textAttachments":[]}"#;

        let early = db
            .save_message_with_user_input(
                &conv.id,
                "assistant",
                "早的消息",
                "2026-01-01T00:00:00Z",
                Some(tools),
                Some(reasoning),
                Some(images),
                Some(user_input),
            )
            .expect("early");

        // 压缩卡片：触发 load_active_messages 的 checkpoint 分支
        db.save_message(
            &conv.id,
            "system",
            "【上下文已压缩】测试卡片",
            "2026-01-01T00:00:30Z",
            None,
            None,
        )
        .expect("checkpoint");

        let late = db
            .save_message_with_user_input(
                &conv.id,
                "assistant",
                "晚的消息",
                "2026-01-01T00:01:00Z",
                Some(tools),
                Some(reasoning),
                Some(images),
                Some(user_input),
            )
            .expect("late");

        // 回程票：落库后单独写（agent loop 的做法）
        let ticket = r#"{"model":"m","base_url":"https://x/v1","items":[]}"#;
        db.set_message_provider_output(&early.id, ticket)
            .expect("set early ticket");
        db.set_message_provider_output(&late.id, ticket)
            .expect("set late ticket");

        let assert_rich = |m: &StoredMessage, what: &str| {
            assert_eq!(
                m.provider_output_json.as_deref(),
                Some(ticket),
                "{what}: provider output"
            );
            assert_eq!(
                m.tool_calls_json.as_deref(),
                Some(tools),
                "{what}: tool_calls"
            );
            assert_eq!(
                m.reasoning_content.as_deref(),
                Some(reasoning),
                "{what}: reasoning"
            );
            assert_eq!(
                m.image_paths_json.as_deref(),
                Some(images),
                "{what}: images"
            );
            assert_eq!(
                m.user_input_json.as_deref(),
                Some(user_input),
                "{what}: user input"
            );
            assert!(
                m.content == "早的消息" || m.content == "晚的消息" || m.content == "唯一一条",
                "{what}: content 被别的列顶掉了（列序错位？）: {}",
                m.content
            );
        };

        // ① 全量（query_stored_messages 无 limit 分支）
        {
            let conn = db.conn.lock().unwrap();
            let all = ConversationDb::query_stored_messages(&conn, &conv.id, None).expect("all");
            assert_eq!(all.len(), 3);
            assert_rich(&all[0], "query_stored_messages(无 limit)");
            assert_rich(&all[2], "query_stored_messages(无 limit)");
        }
        // ② 带 limit（query_stored_messages 的另一个分支）
        {
            let conn = db.conn.lock().unwrap();
            let limited =
                ConversationDb::query_stored_messages(&conn, &conv.id, Some(1)).expect("limited");
            assert_eq!(limited.len(), 1, "limit 分支应只取最后一条");
            assert_rich(&limited[0], "query_stored_messages(limit)");
        }
        // ③ 压缩卡片之后（load_active_messages 的 checkpoint 内联 SELECT）
        {
            let active = db.load_active_messages(&conv.id).expect("active");
            // 该分支的 SQL 是 `rowid >= 卡片 rowid` —— 卡片本身也在返回集里
            assert_eq!(active.messages.len(), 2, "卡片 + 卡片之后的消息");
            assert_eq!(active.messages[1].id, late.id);
            assert_rich(
                active.messages.last().expect("last"),
                "load_active_messages(checkpoint)",
            );
        }
        // ④ 翻页取更早（load_earlier_messages 的内联 SELECT）
        {
            let (earlier, _) = db
                .load_earlier_messages(&conv.id, &late.id, 50)
                .expect("earlier");
            let first = earlier.first().expect("应取到更早的消息");
            assert_eq!(first.id, early.id);
            assert_rich(first, "load_earlier_messages");
        }
        // ⑤ 没有卡片时回落到全量路径
        {
            let plain = db
                .create_conversation("conn_2", "no-checkpoint")
                .expect("conv2");
            let plain_msg = db
                .save_message_with_user_input(
                    &plain.id,
                    "assistant",
                    "唯一一条",
                    "2026-01-01T00:00:00Z",
                    Some(tools),
                    Some(reasoning),
                    Some(images),
                    Some(user_input),
                )
                .expect("plain msg");
            db.set_message_provider_output(&plain_msg.id, ticket)
                .expect("set plain ticket");
            let active = db.load_active_messages(&plain.id).expect("active plain");
            assert_eq!(active.messages.len(), 1);
            assert_rich(&active.messages[0], "load_active_messages(无卡片)");
        }
    }

    #[test]
    fn user_input_metadata_upserts_without_erasing_it_for_legacy_snapshots() {
        let db = create_test_db();
        let conv = db.create_conversation("conn_1", "附件同步").unwrap();
        let metadata = r#"{"version":1,"text":"分析","textAttachments":[{"id":"f1","name":"app.log","content":"完整日志\n"}]}"#;
        let content = "分析\n\n===== 文件名: app.log =====\n完整日志\n";
        let original = db
            .save_message_with_user_input(
                &conv.id,
                "user",
                content,
                "2026-01-01T00:00:00Z",
                None,
                None,
                None,
                Some(metadata),
            )
            .unwrap();

        // 插入另一个同步目标，再更新已有 id：INSERT/UPSERT 都要携带元数据。
        let mut synced = original.clone();
        synced.id = "synced-user".into();
        db.replace_messages(&conv.id, &[synced.clone()]).unwrap();
        synced.timestamp = "2026-01-01T00:00:01Z".into();
        db.replace_messages(&conv.id, &[synced.clone()]).unwrap();
        let rows = db.load_messages(&conv.id).unwrap();
        let saved = rows.iter().find(|m| m.id == synced.id).unwrap();
        assert_eq!(saved.user_input_json.as_deref(), Some(metadata));
        assert_eq!(saved.content, content);
        assert_eq!(saved.timestamp, synced.timestamp);

        // 旧版本同步来的字段缺失不能清掉已经存在的新元数据。
        let mut legacy_json = serde_json::to_value(&synced).unwrap();
        legacy_json.as_object_mut().unwrap().remove("userInputJson");
        let legacy: StoredMessage = serde_json::from_value(legacy_json).unwrap();
        assert!(legacy.user_input_json.is_none());
        db.replace_messages(&conv.id, &[legacy]).unwrap();
        let rows = db.load_messages(&conv.id).unwrap();
        assert_eq!(
            rows.iter()
                .find(|m| m.id == synced.id)
                .unwrap()
                .user_input_json
                .as_deref(),
            Some(metadata)
        );

        // 损坏元数据不影响原文读取，展示层负责退回全文。
        synced.user_input_json = Some("{broken".into());
        db.replace_messages(&conv.id, &[synced.clone()]).unwrap();
        let rows = db.load_messages(&conv.id).unwrap();
        let damaged = rows.iter().find(|m| m.id == synced.id).unwrap();
        assert_eq!(damaged.content, content);
        assert_eq!(damaged.user_input_json.as_deref(), Some("{broken"));
    }

    /// 回合收尾状态：写进锚点行后，每条读取路径都要能读到（漏列 = 静默变 None
    /// —— 前端会把它当成「没有记录」而按形态折叠，正是本次要修的那个问题在
    /// 另一个层面的复现）。同时钉住两件默认行为：普通 INSERT 的行没有收尾状态、
    /// 未知字符串读回来是 None（不冒充「正常结束」）。
    #[test]
    fn turn_state_roundtrips_through_every_read_path() {
        let db = create_test_db();
        let conv = db
            .create_conversation("conn_1", "turn-state")
            .expect("conv");
        let anchor = db
            .save_message(
                &conv.id,
                "user",
                "跑一下",
                "2026-01-01T00:00:00Z",
                None,
                None,
            )
            .expect("anchor");
        // 普通 INSERT 的行没有回合收尾状态
        assert!(anchor.turn_state.is_none());
        let later = db
            .save_message(
                &conv.id,
                "assistant",
                "好的",
                "2026-01-01T00:00:01Z",
                None,
                None,
            )
            .expect("later");
        db.save_message(
            &conv.id,
            "system",
            "【上下文已压缩】测试卡片",
            "2026-01-01T00:00:02Z",
            None,
            None,
        )
        .expect("card");

        db.begin_turn_state(&conv.id, &anchor.id).expect("begin");
        db.set_message_turn_state(&anchor.id, TurnState::Cancelled)
            .expect("end");

        // ① 全量 + ② limit 分支 + ③ 卡片之后的切片 + ④ 翻页取更早
        let all = db.load_messages(&conv.id).expect("load");
        assert_eq!(all[0].turn_state.as_deref(), Some("cancelled"));
        assert!(all[1].turn_state.is_none(), "状态只写在锚点行上");
        let active = db.load_active_messages(&conv.id).expect("active");
        assert_eq!(
            active
                .messages
                .iter()
                .find(|m| m.id == anchor.id)
                .and_then(|m| m.turn_state.clone())
                .as_deref(),
            None,
            "锚点在压缩卡之前 → 该切片里本就不含锚点行"
        );
        let (earlier, _) = db
            .load_earlier_messages(&conv.id, &later.id, 50)
            .expect("earlier");
        assert_eq!(
            earlier.first().and_then(|m| m.turn_state.as_deref()),
            Some("cancelled"),
            "翻页路径漏列会让这里变成 None"
        );

        // 未知字符串不冒充正常结束
        db.set_message_turn_state(&anchor.id, TurnState::Completed)
            .expect("set completed");
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "UPDATE messages SET turn_state = 'whatever' WHERE id = ?1",
                [&anchor.id],
            )
            .expect("inject unknown");
        }
        assert!(
            db.load_messages(&conv.id).expect("load")[0]
                .turn_state
                .is_none(),
            "不认识的收尾状态读回来必须是 None"
        );
        // 不存在的行：不写也不报错（锚点被回滚删除的情形）
        assert!(!db
            .set_message_turn_state("ghost-row", TurnState::Failed)
            .expect("ghost"));
    }

    /// 崩溃的持久证据：回合开始时行上写 `running`，收尾才被终态覆盖。
    /// 下一次在同一会话开新回合时，遗留的 `running` 收敛成 `interrupted`
    /// （崩溃没有机会自己来写），并且**只动本会话**。
    #[test]
    fn begin_turn_state_resolves_stale_running_within_the_conversation() {
        let db = create_test_db();
        let a = db.create_conversation("conn_1", "A").expect("conv a");
        let b = db.create_conversation("conn_1", "B").expect("conv b");
        let save = |conv: &str, text: &str| {
            db.save_message(conv, "user", text, "2026-01-01T00:00:00Z", None, None)
                .expect("msg")
                .id
        };
        let a1 = save(&a.id, "第一轮");
        let b1 = save(&b.id, "另一个会话");
        let state_of = |conv: &str, id: &str| {
            db.load_messages(conv)
                .expect("load")
                .into_iter()
                .find(|m| m.id == id)
                .and_then(|m| m.turn_state)
        };

        db.begin_turn_state(&a.id, &a1).expect("begin a1");
        db.begin_turn_state(&b.id, &b1).expect("begin b1");
        assert_eq!(state_of(&a.id, &a1).as_deref(), Some("running"));

        // A 会话里又开了一轮（上一轮的 running 是上次进程死掉留下的）
        let a2 = save(&a.id, "第二轮");
        db.begin_turn_state(&a.id, &a2).expect("begin a2");
        assert_eq!(
            state_of(&a.id, &a1).as_deref(),
            Some("interrupted"),
            "上一轮的 running 收敛成 interrupted"
        );
        assert_eq!(state_of(&a.id, &a2).as_deref(), Some("running"));
        assert_eq!(
            state_of(&b.id, &b1).as_deref(),
            Some("running"),
            "别的会话的在跑回合不受影响"
        );

        // 收尾覆盖掉 running
        db.set_message_turn_state(&a2, TurnState::Failed)
            .expect("end a2");
        assert_eq!(state_of(&a.id, &a2).as_deref(), Some("failed"));
    }
    /// 列清单不许再被**整份抄回** SQL 字面量里。
    ///
    /// `MESSAGES_COLUMNS` 的意义是「一份清单」：SELECT 列、INSERT 列与占位符、UPSERT
    /// 的 SET 子句都由它拼出来。有人把完整清单粘回某条语句，就等于又开了第二份 ——
    /// 它当下仍是对的，但下一次加列必然漏掉那一处，而且是静默的。
    ///
    /// 实现是**整份源码的裸子串检查**，不是逐行扫：本模块的 SQL 都是多行字面量
    /// （`SELECT` 的列清单与 `FROM messages` 不在同一行），逐行看会恰好漏掉它要拦的
    /// 那种写法 —— 上一版就是逐行的，探针实测全绿。要匹配的模式由 `MESSAGES_COLUMNS`
    /// **派生**（拼一份手写清单来对比，等于又在维护第二份）。
    ///
    /// conversation.rs 拆成目录模块后，生产代码分散在多个文件里，扫描对象改为
    /// 本目录全部文件各自「首个 `#[cfg(test)]` 之前」的部分。测试代码不扫：里面
    /// 有一处 fixture 故意手建旧 schema 表、并插一条只有 7 列的旧版行，那不是
    /// "抄清单"而是"造旧数据"，拿它当违规会把这条护栏变成误报机器。
    ///
    /// **它拦不住什么**（别当万能）：手写的**子集**列清单不报 —— 那可能是合法的
    /// （history.rs 就有 `SELECT id, created_at, rowid FROM messages`），探针实测
    /// 注入前 6 列不会变红。「某条路径漏了列」由
    /// `every_optional_message_field_survives_all_read_paths` 守，不靠这条。
    #[test]
    fn no_literal_message_column_list_in_sql() {
        // 换行归一化：`include_str!` 读的是**文件原始字节**，而 Windows 工作区
        // （`core.autocrlf=true`）检出的是 CRLF，下面这个用 LF 写的切分点就永远匹配
        // 不上 —— 后果不是"少切一段"，而是 production 变成整份文件、测试 fixture 里
        // 那行旧 schema INSERT 被当成违规，护栏固定报红（实测：LF 工作区通过、CRLF 失败）。
        const SOURCES: &[&str] = &[
            include_str!("mod.rs"),
            include_str!("model.rs"),
            include_str!("usage.rs"),
            include_str!("messages.rs"),
            include_str!("history.rs"),
            include_str!("compaction.rs"),
            include_str!("conversations.rs"),
            include_str!("plans.rs"),
            include_str!("test_support.rs"),
        ];
        let production = SOURCES
            .iter()
            .map(|src| {
                src.replace(
                    "
", "
",
                )
                .split(
                    "
#[cfg(test)]",
                )
                .next()
                .expect("include_str 至少有一段")
                .to_string()
            })
            .collect::<Vec<_>>()
            .join(
                "
",
            );

        // 空白归一化后再比对：否则「把清单换行排版」就能绕过（实测放行过）。
        // 归一化不会误伤本文件的 const 定义 —— 那里每个列名带引号，归一化后是
        // `"id", "conversation_id"`，与不带引号的清单串不同。
        fn squeeze(text: &str) -> String {
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        }
        let haystack = squeeze(&production);

        let literal_columns = MESSAGES_COLUMNS.join(", ");
        assert!(
            !haystack.contains(&squeeze(&literal_columns)),
            "源码里出现了 messages 列清单的字面量拷贝（应改用 messages_select_columns()              或 messages_insert_clause() 插值）：{literal_columns}"
        );

        let literal_placeholders = (1..=MESSAGES_COLUMNS.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        assert!(
            !haystack.contains(&squeeze(&format!("VALUES ({literal_placeholders})"))),
            "源码里出现了手写的占位符清单（应由 messages_insert_clause() 生成）"
        );

        // needle 在运行时拼出来：`include_str!` 会把**本测试自己**也扫进去，把字面量
        // 直接写在这条断言里，它就会命中自己。
        let insert_needle = format!(
            "INSERT INTO messages ({}, conversation_id",
            MESSAGES_COLUMNS[0]
        );
        assert!(
            !haystack.contains(&squeeze(&insert_needle)),
            "源码里出现了手写的 INSERT 列清单（应由 messages_insert_clause() 生成）"
        );
    }

    // ── 子 agent 交回后的 `awaiting_parent` 回合状态 ──

    /// 种一个以交回收尾的子对话：user 锚点 + assistant（交回的内容就是这一轮的
    /// 最终回复）；锚点按 loop 收尾的样子标成 `awaiting_parent`。
    fn seed_handed_back_sub(db: &ConversationDb) -> (String, String) {
        let main = db.create_conversation("conn_1", "主").unwrap();
        let sub = db
            .create_sub_conversation("conn_1", "查配置", &main.id)
            .unwrap();
        let anchor = db
            .save_message(
                &sub.id,
                "user",
                "查一下配置",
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
        (sub.id, anchor.id)
    }

    /// 交回的回合不能被「收敛 running → interrupted」改写：同会话再开新回合时，
    /// 只有 `running` 会被收敛。
    #[test]
    fn awaiting_parent_is_not_converged_to_interrupted() {
        let db = create_test_db();
        let (sub, anchor) = seed_handed_back_sub(&db);
        let newer = db
            .save_message(&sub, "user", "用阿里源", "2026-01-01T00:05:00Z", None, None)
            .unwrap();
        db.begin_turn_state(&sub, &newer.id).unwrap();
        let rows = db.load_messages(&sub).unwrap();
        let state_of = |id: &str| rows.iter().find(|m| m.id == id).unwrap().turn_state.clone();
        assert_eq!(state_of(&anchor).as_deref(), Some("awaiting_parent"));
        assert_eq!(state_of(&newer.id).as_deref(), Some("running"));
    }

    /// 交回之后用普通续派接上：历史投影就是「user → assistant（交回的内容）→ user
    /// （主 agent 的指令）」，没有 `hand_back` 调用残留。
    #[test]
    fn a_handed_back_turn_resumes_as_an_ordinary_follow_up() {
        use crate::llm::provider::LlmRole;
        let db = create_test_db();
        let (sub, _) = seed_handed_back_sub(&db);
        db.save_message(
            &sub,
            "user",
            "用阿里源，继续",
            "2026-01-01T00:09:00Z",
            None,
            None,
        )
        .unwrap();

        let history = db.load_llm_history_for_resume(&sub).unwrap();
        let roles: Vec<_> = history.iter().map(|m| m.role.clone()).collect();
        assert_eq!(
            roles,
            vec![LlmRole::User, LlmRole::Assistant, LlmRole::User]
        );
        assert!(history.iter().all(|m| m.tool_calls.is_none()));
        assert_eq!(history[1].content, "缺依赖装不上，需要你决定用哪个源。");
        assert_eq!(history[2].content, "用阿里源，继续");
    }

    /// 老版本停在 `ask_parent` 上的子对话（那次调用没有结果）：续派时历史投影仍
    /// 是合法的——没有结果的调用会被通用协议修补裁掉，主 agent 续派的指令照常接上。
    #[test]
    fn a_legacy_unanswered_ask_is_pruned_from_history() {
        use crate::llm::provider::LlmRole;
        let db = create_test_db();
        let main = db.create_conversation("conn_1", "主").unwrap();
        let sub = db
            .create_sub_conversation("conn_1", "查配置", &main.id)
            .unwrap();
        let anchor = db
            .save_message(
                &sub.id,
                "user",
                "查一下配置",
                "2026-01-01T00:00:00Z",
                None,
                None,
            )
            .unwrap();
        db.save_message(
            &sub.id,
            "assistant",
            "",
            "2026-01-01T00:00:01Z",
            Some(
                r#"[{"id":"ask-1","name":"ask_parent","arguments":{"question":"要改端口吗？","context":"现在是 80"}}]"#,
            ),
            None,
        )
        .unwrap();
        db.begin_turn_state(&sub.id, &anchor.id).unwrap();
        db.set_message_turn_state(&anchor.id, TurnState::AwaitingParent)
            .unwrap();
        db.save_message(
            &sub.id,
            "user",
            "改成 8080",
            "2026-01-01T00:09:00Z",
            None,
            None,
        )
        .unwrap();

        let history = db.load_llm_history_for_resume(&sub.id).unwrap();
        // 没有结果的旧提问不进请求；带工具调用的 assistant 后面都跟着结果。
        assert!(history.iter().all(|m| m
            .tool_calls
            .iter()
            .flatten()
            .all(|c| c.name != "ask_parent")));
        let mut open = false;
        for message in &history {
            let carries_calls = message.tool_calls.as_ref().is_some_and(|c| !c.is_empty());
            match message.role {
                LlmRole::Assistant if carries_calls => open = true,
                LlmRole::Tool => assert!(open, "工具结果前面没有对应的调用"),
                LlmRole::Assistant => open = false,
                _ => {}
            }
        }
        assert!(!open, "最后一条带调用的 assistant 没有结果");
        assert_eq!(history.last().map(|m| m.role.clone()), Some(LlmRole::User));
        assert_eq!(
            history.last().map(|m| m.content.as_str()),
            Some("改成 8080")
        );
    }
}
