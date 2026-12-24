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
    pub conversation_id: Option<String>,
    pub from: Option<String>,
    pub until: Option<String>,
    pub offset: usize,
    pub limit: Option<usize>,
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
        let snippet_key = words.first().map(|word| snippet_lowercase(word));
        // 单词查询无需展开 JSON。所有输入都走绑定参数，% / _ / 路径分隔符按字面匹配。
        let matches = |column: &str| {
            match words.len() {
            0 => ":terms=''".to_owned(),
            1 => format!("instr(lower({column}), :terms)>0"),
            _ => format!(
                "NOT EXISTS(SELECT 1 FROM json_each(:terms) t WHERE instr(lower({column}),t.value)=0)"
            ),
        }
        };
        let terms = if words.len() <= 1 {
            query.to_ascii_lowercase()
        } else {
            serde_json::to_string(&words)
                .expect("strings")
                .to_ascii_lowercase()
        };
        let title = matches("c.title");
        let body = matches("m.content");
        // 先按会话分页，只对当页取一条摘要正文。相同时间用稳定次序，跨页不截断同一会话。
        let sql = format!(
            "SELECT c.id, c.title, c.connection_id, c.updated_at, c.archived_at,
                    (:query!='' AND :conv IS NULL AND {title}) AS title_hit,
                    json_group_array(m.id ORDER BY m.created_at,m.rowid) FILTER (WHERE m.id IS NOT NULL) AS ids,
                    max(m.created_at) AS latest,
                    max(CASE WHEN :query!='' THEN instr(lower(m.content),:query)>0 END) AS phrase
             FROM conversations c LEFT JOIN messages m ON m.conversation_id=c.id
               AND (:start IS NULL OR julianday(m.created_at)>=julianday(:start))
               AND (:end IS NULL OR julianday(m.created_at)<julianday(:end))
               AND {body}
             WHERE (:host IS NULL OR c.connection_id=:host)
               AND (:conv IS NULL OR c.id=:conv)
               AND c.parent_conversation_id IS NULL
               AND (:archived OR c.archived_at IS NULL)
             GROUP BY c.id
             HAVING latest IS NOT NULL OR (title_hit AND
               (:start IS NULL OR julianday(c.updated_at)>=julianday(:start)) AND
               (:end IS NULL OR julianday(c.updated_at)<julianday(:end)))
             ORDER BY title_hit DESC, phrase DESC, coalesce(latest,c.updated_at) DESC, c.id
             LIMIT :limit OFFSET :offset");
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&sql)?;
        let mut snippet = conn.prepare("SELECT content FROM messages WHERE id=?1")?;
        let mut rows = stmt.query(named_params! {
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
        let mut results = Vec::new();
        while let Some(row) = rows.next()? {
            let ids: Vec<String> =
                serde_json::from_str(row.get_ref(6)?.as_str()?).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        6,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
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
