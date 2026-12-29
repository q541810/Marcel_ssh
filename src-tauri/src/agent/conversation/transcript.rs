//! 复盘和整理助手只读转写所需的列。按消息索引倒序借用行内文本，
//! 不为已复盘的历史、推理、附件和模型原始响应构造 StoredMessage。

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Result};

use super::ConversationDb;
use crate::conversation_rows::COMPACTION_CARD_PREFIX;
use crate::memory::{reflect::Transcript, store::ReflectionProgress};

fn parse_created_at(s: &str) -> DateTime<Utc> {
    // 和 map_stored_message 一致。索引定位则始终使用库里的原始时间串。
    s.parse().unwrap_or(DateTime::<Utc>::MIN_UTC)
}

fn resume_after(
    conn: &Connection,
    cid: &str,
    p: &ReflectionProgress,
) -> Result<Option<(String, i64)>> {
    let anchor = conn
        .query_row(
            "SELECT created_at, rowid FROM messages WHERE conversation_id = ?1 AND id = ?2",
            params![cid, p.anchor_message_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if anchor.is_some() {
        return Ok(anchor);
    }

    // 回滚删掉了锚点。沿覆盖索引找第一条转成 UTC 后超过锚点时间的消息，
    // 从它的前一条之后继续。兼容历史库里不同的时区、秒精度和同刻消息。
    let mut stmt = conn.prepare(
        "SELECT created_at, rowid FROM messages WHERE conversation_id = ?1
         ORDER BY created_at, rowid",
    )?;
    let mut rows = stmt.query([cid])?;
    let mut last = None;
    while let Some(row) = rows.next()? {
        let raw = row.get_ref(0)?.as_str()?;
        if parse_created_at(raw).to_rfc3339() > p.anchor_created_at {
            break;
        }
        last = Some((raw.to_owned(), row.get(1)?));
    }
    Ok(last)
}

/// 切回内置时，上一轮的工具结果、助手答复可能还在生成。只认新一轮的
/// user / notice 锚点，不能从晚到的输出或落在回合中间的压缩卡开始。
fn first_turn_since(
    conn: &Connection,
    cid: &str,
    since: DateTime<Utc>,
) -> Result<Option<(String, i64)>> {
    // 用日期下界走 idx_messages_conv_time。为历史库的 RFC3339 时区偏移
    // 多留一天，精确时刻仍在统一转成 UTC 后比较。
    let earliest = since
        .date_naive()
        .pred_opt()
        .map(|d| d.to_string())
        .unwrap_or_default();
    let mut stmt = conn.prepare(
        "SELECT created_at, rowid FROM messages
         WHERE conversation_id = ?1 AND created_at >= ?2 AND role IN ('user', 'notice')
         ORDER BY created_at, rowid",
    )?;
    let mut rows = stmt.query(params![cid, earliest])?;
    while let Some(row) = rows.next()? {
        let raw = row.get_ref(0)?.as_str()?;
        if parse_created_at(raw) >= since {
            return Ok(Some((raw.to_owned(), row.get(1)?)));
        }
    }
    Ok(None)
}

impl ConversationDb {
    /// 进度推进到本段最后一条非压缩卡，即使尚未建立记忆库或复盘开关关闭。
    /// 本机切换服务的边界同时限制正文和进度，不能替其他设备跳过旧回合。
    pub(crate) fn read_pending_transcript(
        &self,
        cid: &str,
        progress: Option<&ReflectionProgress>,
        store_created_at: Option<&str>,
        builtin_since: Option<DateTime<Utc>>,
        up_to_latest_card: bool,
        enabled: bool,
    ) -> Result<Option<(ReflectionProgress, Transcript)>> {
        let floor = store_created_at
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc));
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let mut after = match progress {
            Some(p) => resume_after(&tx, cid, p)?,
            None => None,
        };
        let mut bound = if after.is_some() {
            "AND (created_at, rowid) > (?2, ?3)"
        } else {
            ""
        };
        if let Some(since) = builtin_since {
            let Some(first) = first_turn_since(&tx, cid, since)? else {
                return Ok(None);
            };
            // 正常增量仍从进度的下一行开始。进度已越过首个锚点时保留本轮
            // 尚未复盘的后半段（例如压缩完成后），也不重复读那条锚点。
            if after.as_ref().is_none_or(|prior| prior < &first) {
                after = Some(first);
                bound = "AND (created_at, rowid) >= (?2, ?3)";
            }
        }
        let fields = if enabled {
            ", role, tool_calls_json"
        } else {
            ""
        };
        let mut stmt = tx.prepare(&format!(
            "SELECT id, created_at, content{fields} FROM messages WHERE conversation_id = ?1
             {bound} ORDER BY created_at DESC, rowid DESC"
        ))?;
        let mut rows = match &after {
            Some((t, rowid)) => stmt.query(params![cid, t, rowid])?,
            None => stmt.query([cid])?,
        };
        let mut transcript = Transcript::default();
        let mut tail = None;
        let mut wait_for_card = up_to_latest_card;
        while let Some(row) = rows.next()? {
            let content = row.get_ref(2)?.as_str()?;
            // 复盘一直只按内容前缀排除卡片，不额外限定 role。
            if content.starts_with(COMPACTION_CARD_PREFIX) {
                wait_for_card = false;
                continue;
            }
            if wait_for_card {
                continue;
            }

            let created = parse_created_at(row.get_ref(1)?.as_str()?);
            // 混合时区的历史库里，索引里的顺序可能与 UTC 先后不同。
            if builtin_since.is_some_and(|since| created < since) {
                continue;
            }
            if tail.is_none() {
                tail = Some(ReflectionProgress {
                    anchor_message_id: row.get(0)?,
                    anchor_created_at: created.to_rfc3339(),
                });
                if !enabled {
                    break;
                }
            }
            if floor.is_some_and(|f| created < f) {
                continue;
            }
            // 即使转写已满，仍需收集更早的主机和用户发言标记。
            transcript.push_earlier(
                row.get_ref(3)?.as_str()?,
                content,
                row.get_ref(4)?.as_str().ok(),
            );
        }
        Ok(tail.map(|p| (p, transcript)))
    }

    /// 整理助手不使用主机列表和进度，越过原来的转写上限即可停止。
    pub(crate) fn read_assistant_transcript(&self, cid: &str) -> Result<Transcript> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT role, content, tool_calls_json FROM messages WHERE conversation_id = ?1
             ORDER BY created_at DESC, rowid DESC",
        )?;
        let mut rows = stmt.query([cid])?;
        let mut transcript = Transcript::default();
        while !transcript.is_full() {
            let Some(row) = rows.next()? else { break };
            transcript.push_earlier(
                row.get_ref(0)?.as_str()?,
                row.get_ref(1)?.as_str()?,
                row.get_ref(2)?.as_str().ok(),
            );
        }
        Ok(transcript)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::conversation::test_support::{create_test_db, seed_compacted_conversation};

    #[test]
    fn progress_and_latest_card_bound_the_window_in_rowid_order() {
        let db = create_test_db();
        let (cid, archived, _, active) = seed_compacted_conversation(&db);
        let (p, prior) = db
            .read_pending_transcript(&cid, None, None, None, true, true)
            .unwrap()
            .unwrap();
        assert_eq!(p.anchor_message_id, archived[2]);
        let prior = prior.finish().0;
        assert!(prior.contains("原始需求"));
        assert!(!prior.contains("配置如下"));
        assert!(!prior.contains(COMPACTION_CARD_PREFIX));
        assert!(db
            .read_pending_transcript(&cid, Some(&p), None, None, true, true)
            .unwrap()
            .is_none());
        let (end, rest) = db
            .read_pending_transcript(&cid, Some(&p), None, None, false, true)
            .unwrap()
            .unwrap();
        assert_eq!(end.anchor_message_id, active[1]);
        assert_eq!(
            rest.finish().0,
            "[用户] 现在看一下 caddy 的配置\n[agent] 配置如下……"
        );
        assert!(db
            .read_pending_transcript(&cid, Some(&end), None, None, false, true)
            .unwrap()
            .is_none());
        let (skipped, empty) = db
            .read_pending_transcript(&cid, None, None, None, false, false)
            .unwrap()
            .unwrap();
        assert_eq!(skipped, end);
        assert!(empty.finish().0.is_empty());
    }

    #[test]
    fn deleted_anchor_uses_normalized_time_and_creation_floor_only_filters_text() {
        let db = create_test_db();
        let cid = db.create_conversation("s", "test").unwrap().id;
        for (id, time) in [
            ("old", "2026-01-01T08:00:00+08:00"),
            ("same", "2026-01-01T08:00:00+08:00"),
            ("new", "2026-01-01T08:00:01+08:00"),
        ] {
            db.conn.lock().unwrap().execute(
                "INSERT INTO messages (id, conversation_id, role, content, timestamp, created_at)
                 VALUES (?1, ?2, 'user', ?1, ?3, ?3)", params![id, cid, time],
            ).unwrap();
        }
        let mut p = ReflectionProgress {
            anchor_message_id: "old".into(),
            anchor_created_at: "2026-01-01T00:00:00+00:00".into(),
        };
        let read = |p: &ReflectionProgress, floor: Option<&str>| {
            let (end, segment) = db
                .read_pending_transcript(&cid, Some(p), floor, None, false, true)
                .unwrap()
                .unwrap();
            assert_eq!(end.anchor_message_id, "new");
            assert_eq!(end.anchor_created_at, "2026-01-01T00:00:01+00:00");
            segment.finish().0
        };
        assert_eq!(read(&p, None), "[用户] same\n[用户] new");
        assert_eq!(read(&p, Some("2026-01-01T00:00:01Z")), "[用户] new");
        assert!(read(&p, Some("2026-01-01T00:00:02Z")).is_empty());
        p.anchor_message_id = "gone".into();
        assert_eq!(read(&p, None), "[用户] new");
        assert!(db
            .read_pending_transcript(&cid, None, None, None, true, true)
            .unwrap()
            .is_none());
    }

    #[test]
    fn switch_excludes_late_outputs_and_preserves_incremental_compaction() {
        let db = create_test_db();
        let cid = db.create_conversation("s", "switch").unwrap().id;
        let since = "2026-01-01T00:00:00.001Z".parse::<DateTime<Utc>>().unwrap();
        let old = "2025-12-31T23:00:00.000-01:00";
        let now = "2025-12-31T23:00:00.001-01:00";
        let insert = |id: &str, role: &str, text: &str, time: &str, calls: Option<&str>| {
            db.conn.lock().unwrap().execute(
                "INSERT INTO messages (id, conversation_id, role, content, timestamp, created_at, tool_calls_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
                params![id, cid, role, text, time, calls],
            ).unwrap();
        };
        insert("before", "user", "旧轮", old, None);
        // 原始字符串排在新轮之后，换算成 UTC 则早于切换，不能成为尾部进度。
        insert(
            "offset",
            "user",
            "另一时区的旧轮",
            "2026-01-01T08:00:00.000999+08:00",
            None,
        );
        insert(
            "late",
            "assistant",
            "迟到的旧轮答复",
            now,
            Some(r#"[{"name":"bash","arguments":{"host":"old-host"}}]"#),
        );
        insert("result", "tool", "旧结果", now, None);
        for enabled in [false, true] {
            assert!(
                db.read_pending_transcript(&cid, None, None, Some(since), false, enabled)
                    .unwrap()
                    .is_none(),
                "切换后的悬空输出不能推进进度"
            );
        }
        // 同刻的旧输出与新锚点按 rowid 区分。notice 和 user 都能独立开轮。
        insert("notice", "notice", "新告知", now, None);
        insert("card", "system", COMPACTION_CARD_PREFIX, now, None);
        insert("rest", "assistant", "压缩后的正常续答", now, None);
        insert("new", "user", "新用户", now, None);
        let (progress, before_card) = db
            .read_pending_transcript(&cid, None, None, Some(since), true, true)
            .unwrap()
            .unwrap();
        assert_eq!(progress.anchor_message_id, "notice");
        assert_eq!(before_card.finish(), ("[系统告知] 新告知".into(), vec![]));
        let (tail, rest) = db
            .read_pending_transcript(&cid, Some(&progress), None, Some(since), false, true)
            .unwrap()
            .unwrap();
        assert_eq!(tail.anchor_message_id, "new");
        assert_eq!(rest.finish().0, "[agent] 压缩后的正常续答\n[用户] 新用户");
        let (_, fresh) = db
            .read_pending_transcript(
                &cid,
                None,
                Some("2026-01-01T00:00:01Z"),
                Some(since),
                false,
                true,
            )
            .unwrap()
            .unwrap();
        assert!(fresh.finish().0.is_empty(), "更晚的建库时间仍然生效");
    }

    #[test]
    fn assistant_stops_at_text_limit_but_reflection_keeps_earlier_hosts() {
        let db = create_test_db();
        let cid = db.create_conversation("s", "long").unwrap().id;
        db.save_message(&cid, "user", "用户开头", "0", None, None)
            .unwrap();
        db.save_message(
            &cid,
            "assistant",
            "开始",
            "1",
            Some(r#"[{"name":"bash","arguments":{"host":"web"}}]"#),
            None,
        )
        .unwrap();
        let body = "中文🦀".repeat(980);
        for _ in 0..24 {
            db.save_message(&cid, "assistant", &body, "2", None, None)
                .unwrap();
        }
        let (_, pending) = db
            .read_pending_transcript(&cid, None, None, None, false, true)
            .unwrap()
            .unwrap();
        let (text, hosts) = pending.finish();
        assert_eq!(hosts, ["web"]);
        assert!(!text.contains("用户开头"));
        assert!(text.starts_with("（前面较早的部分已省略）\n"));
        assert!(text.ends_with(&body));
        assert_eq!(db.read_assistant_transcript(&cid).unwrap().finish().0, text);
    }
}
