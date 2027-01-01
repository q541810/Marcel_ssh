use super::{
    make_match_snippet, search_content, snippet_lowercase, Conversation, ConversationDb,
    ConversationSearchResult,
};
use rusqlite::{named_params, OptionalExtension, Result};
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub struct HistoryConversation {
    #[serde(flatten)]
    conversation: Conversation,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HistorySearch {
    /// 同一次搜索的连续翻页共享一个临时标记。旧调用方可省略。
    pub request_id: Option<String>,
    pub conversation_id: Option<String>,
    pub from: Option<String>,
    pub until: Option<String>,
    pub offset: usize,
    pub limit: Option<usize>,
}

pub(super) const CHAT_SCOPE: &str = "(:host IS NULL OR c.connection_id=:host)
         AND (:conv IS NULL OR c.id=:conv)
         AND c.parent_conversation_id IS NULL
         AND (:archived OR c.archived_at IS NULL)";
pub(super) const TITLE_DATE: &str = "(:start IS NULL OR julianday(c.updated_at)>=julianday(:start))
         AND (:end IS NULL OR julianday(c.updated_at)<julianday(:end))";
pub(super) const CHAT_FIELDS: &str = "c.id, c.title, c.connection_id, c.updated_at, c.archived_at";

pub(super) fn terms(query: &str, words: &[&str]) -> String {
    if words.len() <= 1 {
        query.to_ascii_lowercase()
    } else {
        serde_json::to_string(words)
            .expect("strings")
            .to_ascii_lowercase()
    }
}

pub(super) fn chat_predicates(word_count: usize) -> (String, String) {
    // 所有输入都走绑定参数，% / _ / 路径分隔符按字面匹配。
    let matches = |column: &str| match word_count {
        0 => ":terms=''".to_owned(),
        1 => format!("instr(lower({column}), :terms)>0"),
        _ => format!(
            "NOT EXISTS(SELECT 1 FROM json_each(:terms) t WHERE instr(lower({column}),t.value)=0)"
        ),
    };
    let title = matches("c.title");
    let body = matches("m.content");
    let title_hit = format!("(:query!='' AND :conv IS NULL AND {title}) AS title_hit");
    let message = format!(
        "m.conversation_id=c.id
         AND (:start IS NULL OR julianday(m.created_at)>=julianday(:start))
         AND (:end IS NULL OR julianday(m.created_at)<julianday(:end))
         AND {body}"
    );
    (title_hit, message)
}

fn chat_page_sql(word_count: usize) -> String {
    let (title_hit, message) = chat_predicates(word_count);
    let fields = CHAT_FIELDS;
    let scope = CHAT_SCOPE;
    let hit = format!("latest IS NOT NULL OR (title_hit AND {TITLE_DATE})");
    let order = "ORDER BY title_hit DESC, phrase DESC, coalesce(latest,c.updated_at) DESC, c.id";

    // 多词排序还要看历史中是否曾整句命中，不能在最新一条分词命中处停下。
    if word_count > 1 {
        return format!(
            "SELECT {fields}, {title_hit},
                    json_group_array(m.id ORDER BY m.created_at,m.rowid) FILTER (WHERE m.id IS NOT NULL) AS ids,
                    max(m.created_at) AS latest, max(instr(lower(m.content),:query)>0) AS phrase
             FROM conversations c LEFT JOIN messages m ON {message}
             WHERE {scope}
             GROUP BY c.id HAVING {hit}
             {order} LIMIT :limit OFFSET :offset"
        );
    }

    // 单词正文命中即整句命中。按时间索引倒查到首个命中即可给会话排序。
    // 只对当页按同一条件正序收集全部 id，止于上面找到的位置，避免再扫未命中的尾部。
    format!(
        "WITH page AS MATERIALIZED (
             SELECT {fields}, {title_hit}, m.rowid AS anchor, m.created_at AS latest,
                    (:query!='' AND m.created_at IS NOT NULL) AS phrase
             FROM conversations c LEFT JOIN messages m ON m.rowid=(
                 SELECT m.rowid FROM messages m WHERE {message}
                 ORDER BY m.created_at DESC,m.rowid DESC LIMIT 1
             )
             WHERE {scope} AND ({hit})
             {order} LIMIT :limit OFFSET :offset
         )
         SELECT {fields}, c.title_hit,
                (SELECT json_group_array(id) FROM (
                     SELECT m.id FROM messages m WHERE {message}
                       AND (m.created_at,m.rowid)<=(c.latest,c.anchor) AND m.id IS NOT NULL
                     ORDER BY m.created_at,m.rowid
                )) AS ids, c.latest
         FROM page c {order}"
    )
}

impl ConversationDb {
    // 只给历史页面取末条可读消息，避免把工具输出、内部指令当成聊天预览。
    pub fn history_previews(
        &self,
        conversations: Vec<Conversation>,
        with_preview: bool,
    ) -> Result<Vec<HistoryConversation>> {
        if !with_preview {
            return Ok(conversations
                .into_iter()
                .map(|conversation| HistoryConversation {
                    conversation,
                    preview: None,
                })
                .collect());
        }
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT substr(content,1,140) FROM messages
             WHERE conversation_id=?1 AND role IN ('user','assistant') AND content!=''
             ORDER BY created_at DESC, rowid DESC LIMIT 1",
        )?;
        conversations
            .into_iter()
            .map(|conversation| {
                let preview = stmt
                    .query_row([&conversation.id], |row| row.get(0))
                    .optional()?;
                Ok(HistoryConversation {
                    conversation,
                    preview,
                })
            })
            .collect()
    }

    #[cfg(test)]
    pub fn search_conversations(
        &self,
        keyword: &str,
        connection_id: Option<&str>,
        archived: bool,
    ) -> Result<Vec<ConversationSearchResult>> {
        self.search_chat_page(keyword, connection_id, archived, &HistorySearch::default())
    }

    pub fn search_chat_page(
        &self,
        keyword: &str,
        connection_id: Option<&str>,
        archived: bool,
        filter: &HistorySearch,
    ) -> Result<Vec<ConversationSearchResult>> {
        let query = keyword.trim();
        if query.is_empty() && filter.from.is_none() && filter.until.is_none() {
            return Ok(vec![]);
        }
        let words: Vec<&str> = query.split_whitespace().collect();
        let terms = terms(query, &words);
        let sql = chat_page_sql(words.len());
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query(named_params! {
            ":terms": terms,
            ":query": query.to_ascii_lowercase(),
            ":conv": filter.conversation_id,
            ":start": filter.from,
            ":end": filter.until,
            ":host": connection_id,
            ":archived": archived,
            ":limit": filter.limit.unwrap_or(41),
            ":offset": filter.offset,
        })?;
        read_hits(&conn, rows, query)
    }
}

pub(super) fn read_hits(
    conn: &rusqlite::Connection,
    mut rows: rusqlite::Rows<'_>,
    query: &str,
) -> Result<Vec<ConversationSearchResult>> {
    let snippet_key = query.split_whitespace().next().map(snippet_lowercase);
    let mut snippet = conn.prepare("SELECT content FROM messages WHERE id=?1")?;
    let mut results = Vec::new();
    while let Some(row) = rows.next()? {
        let ids: Vec<String> = serde_json::from_str(row.get_ref(6)?.as_str()?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(6, rusqlite::types::Type::Text, Box::new(e))
        })?;
        let matched_snippet = if let Some(id) = ids.last() {
            snippet.query_row([id], |r| {
                let content = search_content(r, 0)?;
                Ok(match &snippet_key {
                    Some(key) => make_match_snippet(content, key),
                    None => content.chars().take(110).collect(),
                })
            })?
        } else {
            String::new()
        };
        results.push(ConversationSearchResult {
            conversation_id: row.get(0)?,
            title: row.get(1)?,
            connection_id: row.get(2)?,
            updated_at: row
                .get::<_, String>(3)?
                .parse()
                .unwrap_or(chrono::DateTime::<chrono::Utc>::MIN_UTC),
            archived_at: row.get(4)?,
            title_matched: row.get(5)?,
            matched_at: row.get(7)?,
            matched_snippet,
            match_count: ids.len() as i64,
            snippet_index: ids.len().saturating_sub(1),
            matched_message_ids: ids,
        });
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::conversation::test_support::create_test_db;

    #[test]
    fn snippets_keep_original_unicode_offsets_and_ellipsis() {
        let snippet = |text: &str, key: &str| make_match_snippet(text, &snippet_lowercase(key));
        let left = "🚀".repeat(50);
        let right = "界".repeat(50);
        let exact = format!("{left}ΟΣ {right}");
        assert_eq!(snippet(&exact, "οσ "), exact);
        assert_eq!(
            snippet(&format!("前{exact}后"), "οσ "),
            format!("…{exact}…")
        );
        // İ 小写展开为两字符。旧版用展开后的位置和长度在原文取片段。
        let expanded = format!("İ{left}Hi{right}后尾");
        assert_eq!(
            snippet(&expanded, "HI"),
            format!("…{}Hi{right}后…", "🚀".repeat(49))
        );
        assert_eq!(
            snippet(&format!("İ{right}后尾"), "İ"),
            format!("İ{right}后…")
        );
        assert_eq!(snippet(&format!("{}x", "İ".repeat(80)), "x"), "…");
        assert_eq!(snippet(&exact, "无"), format!("{left}…"));
        assert_eq!(snippet("", "a"), "");
    }

    #[test]
    fn page_and_tool_keep_snippets_and_hit_order() {
        let db = create_test_db();
        let c = db.create_conversation("srv", "正文").unwrap();
        let save = |text: &str| {
            db.save_message(&c.id, "user", text, "2026-01-01", None, None)
                .unwrap()
                .id
        };
        let old = save("needle other");
        let latest = save(&format!(
            "other{}Needle{}needle",
            "中".repeat(120),
            "a".repeat(60)
        ));
        let page = db
            .search_conversations("NEEDLE other", None, false)
            .unwrap();
        let expected = format!("…{}Needle{}…", "中".repeat(50), "a".repeat(50));
        assert_eq!(page[0].matched_snippet, expected);
        assert_eq!(page[0].snippet_index, 1);
        assert_eq!(page[0].matched_message_ids, [old.clone(), latest.clone()]);
        let hits = db.search_history(&c.id, "needle", None, 2).unwrap();
        assert_eq!(hits[0].id, old);
        assert_eq!(hits[1].id, latest);
        assert_eq!(hits[1].snippet, expected);
        let dates = HistorySearch {
            from: Some("2000-01-01".into()),
            ..Default::default()
        };
        let page = db.search_chat_page("", None, false, &dates).unwrap();
        assert_eq!(
            page[0].matched_snippet,
            format!("other{}", "中".repeat(105))
        );
    }

    #[test]
    fn borrowing_preserves_column_errors() {
        let db = create_test_db();
        let conn = db.conn.lock().unwrap();
        conn.query_row(
            "SELECT x'61' AS content, 1, CAST(x'ff' AS TEXT)",
            [],
            |row| {
                for index in [0, 2] {
                    let original = row.get::<_, String>(index).unwrap_err();
                    let borrowed = search_content(row, index).unwrap_err();
                    assert_eq!(borrowed.to_string(), original.to_string());
                }
                Ok(())
            },
        )
        .unwrap();
    }

    #[test]
    fn titles_words_dates_and_scopes() {
        let db = create_test_db();
        let a = db.create_conversation("srv", "Nginx 的证书").unwrap();
        let b = db.create_conversation("other", "排查问题").unwrap();
        let msg = db
            .save_message(
                &b.id,
                "assistant",
                "证书已经通过 NGINX 配置，100%_OK",
                "2026-01-01",
                None,
                None,
            )
            .unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE messages SET created_at='2026-01-01T16:00:00Z' WHERE id=?1",
                [&msg.id],
            )
            .unwrap();
        let results = db.search_conversations("nginx 证书", None, false).unwrap();
        assert_eq!(results.len(), 2);
        assert!(results[0].title_matched && results[0].matched_message_ids.is_empty());
        assert_eq!(results[1].matched_message_ids, vec![msg.id]);
        assert!(db
            .search_conversations("%_", Some("srv"), false)
            .unwrap()
            .is_empty());
        assert_eq!(db.search_conversations("%_", None, false).unwrap().len(), 1);
        let mut f = HistorySearch {
            conversation_id: Some(a.id),
            ..Default::default()
        };
        assert!(db
            .search_chat_page("nginx", None, false, &f)
            .unwrap()
            .is_empty());
        f.conversation_id = Some(b.id.clone());
        f.until = Some("2026-01-01T16:00:00Z".into());
        assert!(db
            .search_chat_page("证书", None, false, &f)
            .unwrap()
            .is_empty());
        f.from = f.until.take();
        assert_eq!(db.search_chat_page("", None, false, &f).unwrap().len(), 1);
        assert!(db.history_previews(vec![b], true).unwrap()[0]
            .preview
            .as_ref()
            .unwrap()
            .contains("证书"));
    }

    #[test]
    fn ranked_pages_keep_all_hits_and_stable_ties() {
        let db = create_test_db();
        db.conn
            .lock()
            .unwrap()
            .execute_batch(
                "INSERT INTO conversations (id,connection_id,title,created_at,updated_at) VALUES
             ('a','s','needle','2026-01-01','2026-01-10'),
             ('b','s','needle','2026-01-01','2026-01-01'),
             ('c','s','chat','2026-01-01','2026-01-07'),
             ('d','s','chat','2026-01-01','2026-01-08');
             INSERT INTO messages (id,conversation_id,role,content,timestamp,created_at) VALUES
             ('b1','b','user','needle','','2026-01-01'),
             ('c2','c','user','needle case','','2026-01-03'),
             ('c1','c','user','needle old','','2026-01-02'),
             ('c3','c','user','case NEEDLE','','2026-01-03'),
             ('c4','c','user','other','','2026-01-04'),
             ('c5','c','user','needle outside','','2026-01-11'),
             ('d1','d','user','case needle','','2026-01-03');",
            )
            .unwrap();
        let mut f = HistorySearch {
            until: Some("2026-01-11".into()),
            limit: Some(2),
            ..Default::default()
        };
        let titles = db.search_chat_page("needle", None, false, &f).unwrap();
        assert_eq!(titles[0].conversation_id, "b"); // 同为标题命中，正文也命中的优先。
        assert_eq!(titles[1].conversation_id, "a");
        assert!(titles[1].matched_message_ids.is_empty());
        f.offset = 2;
        let hits = db.search_chat_page("needle", None, false, &f).unwrap();
        assert_eq!(hits[0].matched_message_ids, ["c1", "c2", "c3"]);
        assert_eq!(hits[0].matched_snippet, "case NEEDLE");
        assert_eq!(hits[0].matched_at.as_deref(), Some("2026-01-03"));
        assert_eq!(hits[1].conversation_id, "d");
        f.offset = 0;
        f.from = Some("2026-01-03".into());
        let dates = db.search_chat_page("", None, false, &f).unwrap();
        assert_eq!(dates[0].matched_message_ids, ["c2", "c3", "c4"]);
        assert_eq!(dates[1].matched_message_ids, ["d1"]);
        db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE messages SET created_at='2026-01-08' WHERE id='d1'",
                [],
            )
            .unwrap();
        let phrase = db.search_chat_page("needle case", None, false, &f).unwrap();
        assert_eq!(phrase[0].matched_message_ids, ["c2", "c3"]);
    }

    #[test]
    fn common_term_skips_older_messages_off_page() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let db = create_test_db();
        for _ in 0..8 {
            let c = db.create_conversation("srv", "chat").unwrap();
            for _ in 0..20 {
                db.save_message(&c.id, "user", "body", "2026-01-01", None, None)
                    .unwrap();
            }
        }
        // 直接数参与正文匹配的行，避免对机器速度和 SQLite 查询计划文案的依赖。
        let reads = Arc::new(AtomicUsize::new(0));
        let counter = reads.clone();
        db.conn
            .lock()
            .unwrap()
            .create_scalar_function(
                "lower",
                1,
                rusqlite::functions::FunctionFlags::empty(),
                move |ctx| {
                    let text = ctx.get::<String>(0)?;
                    if text == "body" {
                        counter.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(text.to_ascii_lowercase())
                },
            )
            .unwrap();
        let f = HistorySearch {
            limit: Some(1),
            ..Default::default()
        };
        let page = db.search_chat_page("body", None, false, &f).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].matched_message_ids.len(), 20);
        assert!(reads.load(Ordering::Relaxed) < 8 * 20);
    }

    #[test]
    fn paging_and_navigation_past_old_limits() {
        let db = create_test_db();
        for _ in 0..105 {
            db.create_conversation("s", "匹配").unwrap();
        }
        let f = HistorySearch {
            offset: 100,
            limit: Some(40),
            ..Default::default()
        };
        assert_eq!(
            db.search_chat_page("匹配", None, false, &f).unwrap().len(),
            5
        );
        let c = db.create_conversation("s", "正文").unwrap();
        for _ in 0..205 {
            db.save_message(&c.id, "user", "旧内容", "2026-01-01", None, None)
                .unwrap();
        }
        let r = db.search_conversations("旧内容", None, false).unwrap();
        assert_eq!(r[0].matched_message_ids.len(), 205);
        assert_eq!(r[0].snippet_index, 204);
    }
}
