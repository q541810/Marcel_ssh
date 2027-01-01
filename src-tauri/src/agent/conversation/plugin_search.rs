//! 聊天历史页的搜索服务。候选按范围和游标分批取，插件可命中关键词以外的标题。
//! 对话、消息及其跳转信息始终由宿主装配。跨页只缓存这一轮的排序和校验摘要。

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use rusqlite::{named_params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::search::{chat_predicates, read_hits, terms, CHAT_FIELDS, CHAT_SCOPE, TITLE_DATE};
use super::{ConversationDb, ConversationSearchResult, HistorySearch};
use crate::agent::hooks::visible::shareable;
use crate::cancel::CancellationRegistry;
use crate::error::AppError;
use crate::plugins::{
    ExtensionCall, ExtensionContext, ExtensionTarget, PluginError, PluginManager, ProviderKind,
};

const SERVICE: ProviderKind = ProviderKind::HistorySearch;
const CALL: ExtensionCall<'static> = ExtensionCall::Provider(SERVICE);
const BATCH: usize = 128;

#[cfg(test)]
#[path = "plugin_search_tests.rs"]
mod tests;

#[derive(Default)]
pub(super) struct Searches {
    active: CancellationRegistry,
    // 历史面板在每个进程只保留一次搜索，面板关闭或刷新后不再复用。
    page: Mutex<Option<Session>>,
}

struct Session {
    request: String,
    scope: [u8; 32],
    ranking: Option<Arc<Vec<Key>>>,
}

struct Query {
    keyword: String,
    host: Option<String>,
    archived: bool,
    filter: HistorySearch,
}

#[derive(Clone, PartialEq, Eq)]
struct Key {
    id: String,
    fingerprint: [u8; 32],
}

fn digest(value: impl Serialize) -> [u8; 32] {
    Sha256::digest(serde_json::to_vec(&value).expect("search fields")).into()
}

struct Candidate {
    key: Key,
    title: String,
    title_matched: bool,
    match_count: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    matches: Vec<Hit>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hit {
    index: usize,
    score: i32,
}

fn invalid() -> AppError {
    AppError::Agent("搜索插件返回了无效的匹配项，请检查插件后重试".into())
}

fn changed() -> AppError {
    AppError::PluginConflict("聊天记录或搜索服务已变化，请重新搜索".into())
}

fn db_error(_: rusqlite::Error) -> AppError {
    AppError::Agent("无法读取聊天记录，请重试".into())
}

async fn background<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    tokio::task::spawn_blocking(task)
        .await
        .map_err(|_| AppError::Agent("搜索任务中断，请重试".into()))?
}

// 一个斜杠也可以是术语或比例。只接受两侧为普通字母数字的写法，另外保留
// HTTP/1.1 这类版本号。绝对路径、隐藏文件、多级目录和常见目录下的文件不外发。
fn path_like(word: &str) -> bool {
    let Some((left, right)) = word.split_once('/') else {
        return false;
    };
    let left = left.trim_start_matches(|c: char| !c.is_ascii());
    let right = right.trim_end_matches(|c: char| !c.is_ascii() || c == '.');
    let term = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric());
    let version = right
        .split('.')
        .all(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()));
    !term(left)
        || !(term(right) || version)
        || matches!(
            left.to_ascii_lowercase().as_str(),
            "etc" | "bin" | "home" | "users" | "config" | "logs" | "src" | "scripts" | "keys"
        )
}

// 除了不序列化宿主字段，搜索词和手写标题中可识别的凭据、文件路径也不交付。
fn public_text(text: &str) -> bool {
    shareable(text)
        && !text.contains('\\')
        && !text
            .split(|c: char| {
                c.is_whitespace() || "\"'\u{60}()[]<>{},;:=!?，。；：！？（）、「」“”".contains(c)
            })
            .any(path_like)
}

type Version = (u64, i64);

fn version(conn: &Connection) -> Result<Version, AppError> {
    // 同连接写入看 total_changes，同库其他进程的写入看 data_version。
    Ok((
        conn.total_changes(),
        conn.query_row("PRAGMA data_version", [], |r| r.get(0))
            .map_err(db_error)?,
    ))
}

impl Query {
    // 稳定游标遍历范围内全部主对话。只在用户指定的单个对话中查找时，和
    // 内置 Ctrl+F 一样必须有正文命中。仅按日期浏览时，日期也严格落到消息。
    fn sql(&self, hydrate: bool, by_id: bool) -> String {
        let (title, body) = chat_predicates(self.keyword.split_whitespace().count());
        let extra = if hydrate {
            "json_group_array(m.id ORDER BY m.created_at,m.rowid)
                 FILTER (WHERE m.id IS NOT NULL) AS ids, max(m.created_at) AS latest"
        } else {
            "count(m.id)"
        };
        let restrict = if by_id {
            "c.id IN (SELECT value FROM json_each(:keys))"
        } else {
            "c.id > :keys"
        };
        format!(
            "SELECT {CHAT_FIELDS}, {title}, {extra}
             FROM conversations c LEFT JOIN messages m ON m.role IN ('user','assistant')
               AND {body}
             WHERE {CHAT_SCOPE} AND {restrict}
             GROUP BY c.id
             HAVING count(m.id)>0 OR (:query!='' AND :conv IS NULL AND {TITLE_DATE})
             ORDER BY c.id LIMIT :limit"
        )
    }

    fn rows<T>(
        &self,
        conn: &Connection,
        sql: &str,
        keys: &str,
        limit: usize,
        read: impl FnOnce(rusqlite::Rows<'_>) -> rusqlite::Result<T>,
    ) -> Result<T, AppError> {
        let words: Vec<_> = self.keyword.split_whitespace().collect();
        let mut stmt = conn.prepare(sql).map_err(db_error)?;
        let rows = stmt
            .query(named_params! {
                ":terms": terms(&self.keyword, &words),
                ":query": self.keyword.to_ascii_lowercase(),
                ":conv": self.filter.conversation_id,
                ":start": self.filter.from,
                ":end": self.filter.until,
                ":host": self.host,
                ":archived": self.archived,
                ":keys": keys,
                ":limit": limit,
            })
            .map_err(db_error)?;
        read(rows).map_err(db_error)
    }

    fn candidates(
        &self,
        conn: &Connection,
        cursor: &str,
        by_id: bool,
    ) -> Result<Vec<Candidate>, AppError> {
        self.rows(
            conn,
            &self.sql(false, by_id),
            cursor,
            BATCH + 1,
            |mut rows| {
                let mut candidates = Vec::new();
                while let Some(row) = rows.next()? {
                    let title: String = row.get(1)?;
                    let host: String = row.get(2)?;
                    let updated = row
                        .get::<_, String>(3)?
                        .parse::<chrono::DateTime<chrono::Utc>>()
                        .unwrap_or(chrono::DateTime::<chrono::Utc>::MIN_UTC);
                    let archived: Option<String> = row.get(4)?;
                    let match_count: i64 = row.get(6)?;
                    candidates.push(Candidate {
                        key: Key {
                            id: row.get(0)?,
                            fingerprint: digest((&title, host, updated, archived, match_count)),
                        },
                        title,
                        title_matched: row.get(5)?,
                        match_count,
                    });
                }
                Ok(candidates)
            },
        )
    }

    fn check(&self, conn: &Connection, seen: Version, expected: &[Key]) -> Result<(), AppError> {
        if seen != version(conn)? {
            let current = self.candidates(conn, &ids(expected), true)?;
            if current.iter().map(|entry| &entry.key).ne(expected.iter()) {
                return Err(changed());
            }
        }
        Ok(())
    }

    fn hydrate(
        &self,
        conn: &Connection,
        keys: &[Key],
    ) -> Result<Vec<ConversationSearchResult>, AppError> {
        if keys.is_empty() {
            return Ok(vec![]);
        }
        // 仅为返回的这一页读取正文片段和跳转 ID，并按相同范围复查。
        let hits = self.rows(
            conn,
            &self.sql(true, true),
            &ids(keys),
            keys.len(),
            |rows| read_hits(conn, rows, &self.keyword),
        )?;
        let mut hits: HashMap<_, _> = hits
            .into_iter()
            .map(|hit| (hit.conversation_id.clone(), hit))
            .collect();
        keys.iter()
            .map(|key| {
                let mut hit = hits.remove(&key.id).ok_or_else(changed)?;
                if key.fingerprint
                    != digest((
                        &hit.title,
                        &hit.connection_id,
                        hit.updated_at,
                        &hit.archived_at,
                        hit.match_count,
                    ))
                {
                    return Err(changed());
                }
                // 无正文命中的入选项由插件按标题匹配。标题和正文都不由插件填写。
                hit.title_matched |= hit.match_count == 0;
                Ok(hit)
            })
            .collect()
    }
}

fn ids(keys: &[Key]) -> String {
    serde_json::to_string(&keys.iter().map(|k| &k.id).collect::<Vec<_>>()).expect("ids")
}

/// 候选下标只在这次查询中有效，跨批亦不重用。未知字段、重复项或越界均拒绝整单。
fn selections(value: Value, start: usize, keys: &[Key]) -> Result<Vec<(i32, Key)>, AppError> {
    let reply: Reply = serde_json::from_value(value).map_err(|_| invalid())?;
    let mut used = vec![false; keys.len()];
    reply
        .matches
        .into_iter()
        .map(|hit| {
            let i = hit.index.checked_sub(start).ok_or_else(invalid)?;
            let key = keys.get(i).ok_or_else(invalid)?;
            if std::mem::replace(&mut used[i], true) {
                return Err(invalid());
            }
            Ok((hit.score, key.clone()))
        })
        .collect()
}

fn batch_input(
    keyword: &str,
    candidates: &[Candidate],
    batch: usize,
    start: usize,
    final_page: bool,
    capacity: usize,
) -> Result<(Value, Vec<Key>), AppError> {
    let mut input = json!({"query":keyword, "batch":batch, "last":final_page && candidates.is_empty(), "candidates":[]});
    let mut size = input.to_string().len();
    let mut keys = Vec::new();
    let items = input["candidates"].as_array_mut().expect("array");
    for (i, entry) in candidates.iter().enumerate() {
        let item = json!({
            "index":start + items.len(), "title":entry.title,
            "titleMatched":entry.title_matched, "matchCount":entry.match_count,
        });
        size += item.to_string().len() + usize::from(!items.is_empty());
        // 最后一项恰好能塞满时，JSON 的 true 比 false 少一个字节。
        let last = final_page && i + 1 == candidates.len();
        if size - usize::from(last) > capacity {
            break;
        }
        items.push(item);
        keys.push(entry.key.clone());
    }
    if keys.is_empty() && (size > capacity || !candidates.is_empty()) {
        return Err(AppError::Agent(
            "搜索词或单条标题超过插件缓冲区，请缩短内容或更换插件".into(),
        ));
    }
    input["last"] = Value::Bool(final_page && keys.len() == candidates.len());
    Ok((input, keys))
}

impl ConversationDb {
    pub(crate) fn cancel_chat_search(&self, id: &str) -> bool {
        let mut page = self.searches.page.lock();
        let cancelled = self.searches.active.cancel(id);
        if page.as_ref().is_some_and(|p| p.request == id) {
            *page = None;
            return true;
        }
        cancelled
    }

    async fn rank(
        self: &Arc<Self>,
        manager: &PluginManager,
        target: &ExtensionTarget,
        query: Arc<Query>,
    ) -> Result<Vec<Key>, AppError> {
        if !public_text(&query.keyword) {
            return Err(AppError::Agent(
                "搜索词可能包含路径或凭据，未交给插件。请调整搜索词或在本机插件设置中选择内置搜索"
                    .into(),
            ));
        }
        let manager = manager.clone().pin_exchange();
        let capacity = manager.extension_input_capacity(target, CALL).await?;
        let mut after = String::new();
        let mut ranked = Vec::new();
        let mut batch = 0;
        let mut start = 0;
        loop {
            let db = self.clone();
            let current = query.clone();
            let (seen, mut page) = background(move || {
                let conn = db.conn.lock().unwrap();
                Ok((version(&conn)?, current.candidates(&conn, &after, false)?))
            })
            .await?;
            let last = page.len() <= BATCH;
            page.truncate(BATCH);
            after = page
                .last()
                .map(|row| row.key.id.clone())
                .unwrap_or_default();
            page.retain_mut(|entry| {
                if !public_text(&entry.title) {
                    entry.title.clear();
                    entry.title_matched = false;
                    return entry.match_count > 0;
                }
                true
            });
            let mut rest = page.as_slice();
            while !rest.is_empty() || last {
                let (input, keys) =
                    batch_input(&query.keyword, rest, batch, start, last, capacity)?;
                let db = self.clone();
                let current = query.clone();
                let expected = keys.clone();
                let check = Box::pin(async move {
                    background(move || current.check(&db.conn.lock().unwrap(), seen, &expected))
                        .await
                        .map_err(|_| PluginError::Conflict)
                });
                let output = manager
                    .invoke_extension_checked(
                        target,
                        CALL,
                        input,
                        ExtensionContext::default(),
                        Some(check),
                    )
                    .await?;
                ranked.extend(selections(output.result, start, &keys)?);
                batch += 1;
                start += keys.len();
                rest = &rest[keys.len()..];
                if rest.is_empty() {
                    break;
                }
            }
            if last {
                break;
            }
        }
        ranked.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        Ok(ranked.into_iter().map(|(_, key)| key).collect())
    }

    pub(crate) async fn search_chat_history(
        self: &Arc<Self>,
        manager: &PluginManager,
        keyword: String,
        host: Option<String>,
        archived: bool,
        filter: HistorySearch,
    ) -> Result<Vec<ConversationSearchResult>, AppError> {
        let keyword = keyword.trim().to_owned();
        if keyword.is_empty() && filter.from.is_none() && filter.until.is_none() {
            return Ok(vec![]);
        }
        let persistent = filter.request_id.is_some();
        let request = filter
            .request_id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let registration = self
            .searches
            .active
            .try_register(&request)
            .ok_or_else(changed)?;
        let cancel = registration.receiver();
        let run = async {
            let binding = manager.provider_binding(SERVICE).await?;
            let scope = digest((
                &keyword,
                &host,
                archived,
                &filter.conversation_id,
                &filter.from,
                &filter.until,
                &binding,
            ));
            let offset = filter.offset;
            let limit = filter.limit.unwrap_or(41);
            let saved = if persistent && offset != 0 {
                let page = self.searches.page.lock();
                page.as_ref()
                    .filter(|p| p.request == request && p.scope == scope)
                    .ok_or_else(changed)?
                    .ranking
                    .clone()
            } else {
                None
            };
            let db = self.clone();
            let (results, ranking) = if binding.plugin_id.is_some() {
                let target = binding.target()?;
                let query = Arc::new(Query {
                    keyword,
                    host,
                    archived,
                    filter,
                });
                let ranking = match saved {
                    Some(ranking) => ranking,
                    None => Arc::new(self.rank(manager, &target, query.clone()).await?),
                };
                let keys = ranking.clone();
                let results = background(move || {
                    let page = keys.get(offset..).unwrap_or_default();
                    query.hydrate(&db.conn.lock().unwrap(), &page[..page.len().min(limit)])
                })
                .await?;
                manager.verify_extension_target(&target, CALL).await?;
                (results, Some(ranking))
            } else {
                let results = background(move || {
                    db.search_chat_page(&keyword, host.as_deref(), archived, &filter)
                        .map_err(db_error)
                })
                .await?;
                if manager.provider_binding(SERVICE).await? != binding {
                    return Err(changed());
                }
                (results, None)
            };
            if persistent {
                let mut page = self.searches.page.lock();
                if *cancel.borrow() {
                    return Err(AppError::Cancelled("会话搜索".into()));
                }
                *page = (results.len() >= limit).then(|| Session {
                    request: request.clone(),
                    scope,
                    ranking,
                });
            }
            Ok(results)
        };
        let mut signal = cancel.clone();
        tokio::select! {
            biased;
            _ = signal.changed() => Err(AppError::Cancelled("会话搜索".into())),
            result = run => result,
        }
    }
}
