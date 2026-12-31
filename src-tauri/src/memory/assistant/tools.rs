//! 整理助手的工具。查找和提交只经本次选择，历史三项只经本机对话库。
use std::collections::HashMap;

use super::{
    read_ids, render_items, resolve_scope, str_arg, to_write_op, usize_arg, AppError, Ctx, Library,
    Machines, Scope, ScopeRef, Source, ToolCall, Value, HISTORY_PAGE_CHARS, LIST_DEFAULT, LIST_MAX,
};
use crate::memory::{reflect::emit_changed, store::search_items};
use crate::plugins::PluginError;

/// 先在本机解析范围，再让插件分页。只查一台机器时，无须读完整个记忆库。
enum Filter {
    All,
    Scope(Scope),
    One(ScopeRef),
}

impl Filter {
    fn parse(args: &Value, machines: &Machines) -> Result<Self, String> {
        let Some(name) = str_arg(args, "scope").filter(|name| *name != "all") else {
            return Ok(Self::All);
        };
        let scope =
            Scope::parse(name).ok_or("scope=all / user / group / host，请选择有效的记忆范围")?;
        if matches!(scope, Scope::Host | Scope::Group) && str_arg(args, scope.as_str()).is_some() {
            resolve_scope(scope, args, machines).map(Self::One)
        } else {
            Ok(Self::Scope(scope))
        }
    }

    fn matches(&self, scope: Scope, key: &str) -> bool {
        match self {
            Self::All => true,
            Self::Scope(target) => scope == *target,
            Self::One(target) => scope == target.scope && key == target.key,
        }
    }
}

impl Ctx<'_> {
    pub(super) async fn exec(&mut self, call: &ToolCall) -> Result<String, AppError> {
        self.library.check_scopes(self.state).await?;
        match call.name.as_str() {
            "memory_list" => self.list(&call.arguments).await,
            "memory_apply" => self.apply(&call.arguments).await,
            _ => Ok(self.history(call)),
        }
    }

    async fn list(&self, args: &Value) -> Result<String, AppError> {
        let ids = read_ids(args);
        let filter = if ids.is_some() {
            Filter::All
        } else {
            match Filter::parse(args, &self.machines) {
                Ok(filter) => filter,
                Err(error) => return Ok(error),
            }
        };
        let mut items = match self.library {
            Library::Plugin {
                service, scopes, ..
            } => {
                let selected: Vec<_> = scopes
                    .iter()
                    .filter(|s| filter.matches(s.scope, &s.key))
                    .cloned()
                    .collect();
                let items = service.list(&selected).await?;
                self.library.check_scopes(self.state).await?;
                items
            }
            Library::Builtin(_) => {
                let store = &self.state.memory.store;
                let loaded = match &ids {
                    Some(ids) => ids
                        .iter()
                        .map(|id| store.get(id))
                        .filter_map(Result::transpose)
                        .collect(),
                    None => store.list_all(),
                };
                match loaded {
                    Ok(mut items) => {
                        items.retain(|item| filter.matches(item.scope, &item.scope_key));
                        items
                    }
                    Err(e) => return Ok(format!("读取失败：{e}")),
                }
            }
        };
        // 按 id 取回完整正文，顺序以请求为准。筛选和匹配均在宿主本机进行。
        if let Some(ids) = ids {
            let mut index: HashMap<_, _> = items.into_iter().map(|m| (m.id.clone(), m)).collect();
            let mut found = Vec::new();
            let mut missing = Vec::new();
            for id in ids {
                match index.remove(&id) {
                    Some(item) => found.push(item),
                    None => missing.push(id),
                }
            }
            let mut out = if found.is_empty() {
                "（没有找到这些 id 对应的记忆）".to_string()
            } else {
                render_items(&found, &self.machines, false)
            };
            if !missing.is_empty() {
                out.push_str(&format!("\n找不到：{}", missing.join("、")));
            }
            return Ok(out);
        }
        let query = str_arg(args, "query").unwrap_or_default();
        items = search_items(items, query, usize::MAX);
        let total = items.len();
        items.truncate(usize_arg(args, "limit", LIST_DEFAULT, LIST_MAX));
        let mut out = render_items(&items, &self.machines, true);
        if total > items.len() {
            out.push_str(&format!("\n……共 {total} 条，只列出前 {}", items.len()));
        }
        Ok(out)
    }

    async fn apply(&mut self, args: &Value) -> Result<String, AppError> {
        let Some(raw_ops) = args.get("ops").and_then(Value::as_array) else {
            return Ok("缺少 ops 数组".into());
        };
        let mut ops = Vec::with_capacity(raw_ops.len());
        for (i, raw) in raw_ops.iter().enumerate() {
            match to_write_op(raw, &self.machines) {
                Ok(op) => ops.push(op),
                Err(e) => return Ok(format!("第 {} 条操作有误，整批未提交：{e}", i + 1)),
            }
        }
        if ops.is_empty() {
            return Ok("ops 是空的，没有提交任何修改".into());
        }
        let n = match self.library {
            Library::Builtin(selection) => {
                let apply = || self.state.memory.store.apply(&self.batch, &ops);
                let records = match selection {
                    Some((host, binding)) => host.commit_builtin(binding, apply)?,
                    None => apply(),
                };
                let records = match records {
                    Ok(records) => records,
                    Err(e) => return Ok(format!("整批未提交：{e}")),
                };
                let n = records.len();
                self.ops.extend(records);
                n
            }
            Library::Plugin {
                service, scopes, ..
            } => {
                // 更新和删除可能先等待多页的版本校验。真正交出修改前再核对一次，
                // 已交出去的写入结果不明时结束本轮，不能让模型自动重发。
                let mut submitted = false;
                let result = service
                    .apply_checked(scopes, Source::Assistant, &ops, async {
                        self.library.check_scopes(self.state).await?;
                        submitted = true;
                        Ok(())
                    })
                    .await;
                let ids = result.map_err(|err| match err {
                    PluginError::Cancelled | PluginError::Conflict => {
                        AppError::PluginConflict("记忆库或授权已变更，请核对已提交的修改".into())
                    }
                    other if !submitted => AppError::from(other),
                    other => AppError::Other(format!(
                        "插件记忆写入未完成确认，请先核对记忆库再重试。{other}"
                    )),
                })?;
                ids.len()
            }
        };
        emit_changed(self.state, Source::Assistant, None);
        Ok(format!("已提交 {n} 条修改"))
    }

    fn history(&self, call: &ToolCall) -> String {
        let args = &call.arguments;
        match call.name.as_str() {
            "history_list" | "history_search" => {
                let Some(h) = str_arg(args, "host") else {
                    return "必须给 host".into();
                };
                let Some(conn) = self.machines.by_label(h) else {
                    return format!("找不到机器「{h}」");
                };
                let db = &self.state.conversation_db;
                if call.name == "history_list" {
                    let limit = usize_arg(args, "limit", 30, 100);
                    let epoch = chrono::DateTime::<chrono::Utc>::MIN_UTC;
                    match db.recent_root_conversations(
                        epoch,
                        Some(std::slice::from_ref(&conn.id)),
                        limit,
                    ) {
                        Ok(list) if list.is_empty() => "这台机器没有历史会话".into(),
                        Ok(list) => list
                            .iter()
                            .map(|c| {
                                format!(
                                    "- conversation_id={} 「{}」（最后活动 {}）",
                                    c.id,
                                    c.title,
                                    c.updated_at.get(..10).unwrap_or(&c.updated_at)
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n"),
                        Err(e) => format!("读取失败：{e}"),
                    }
                } else {
                    let Some(q) = str_arg(args, "query") else {
                        return "必须给 query".into();
                    };
                    let terms: Vec<String> = q.split_whitespace().map(String::from).collect();
                    let limit = usize_arg(args, "limit", 20, 50);
                    match db.search_connections_history(
                        std::slice::from_ref(&conn.id),
                        &terms,
                        None,
                        limit,
                    ) {
                        Ok(hits) if hits.is_empty() => "没有命中".into(),
                        Ok(hits) => hits
                            .iter()
                            .map(|h| {
                                format!(
                                    "- conversation_id={} 「{}」 {} [{}] {}",
                                    h.conversation_id,
                                    h.conversation_title,
                                    h.created_at.get(..10).unwrap_or(&h.created_at),
                                    h.role,
                                    h.snippet
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n"),
                        Err(e) => format!("检索失败：{e}"),
                    }
                }
            }
            "history_read" => {
                let Some(cid) = str_arg(args, "conversation_id") else {
                    return "必须给 conversation_id".into();
                };
                let page = args.get("page").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let db = &self.state.conversation_db;
                match db.get_conversation(cid) {
                    Ok(Some(c)) if c.parent_conversation_id.is_none() => {}
                    Ok(_) => return "找不到这个会话（或它是子对话）".into(),
                    Err(e) => return format!("读取失败：{e}"),
                }
                let text = match db.read_assistant_transcript(cid) {
                    Ok(transcript) => transcript.finish().0,
                    Err(e) => return format!("读取失败：{e}"),
                };
                let mut chars = text.chars().skip(page.saturating_mul(HISTORY_PAGE_CHARS));
                let mut out: String = chars.by_ref().take(HISTORY_PAGE_CHARS).collect();
                if out.is_empty() {
                    return "没有更多内容了".into();
                }
                if chars.next().is_some() {
                    out.push_str(&format!("\n\n（未完，next_page={}）", page + 1));
                }
                out
            }
            other => format!("没有工具 {other}"),
        }
    }
}
