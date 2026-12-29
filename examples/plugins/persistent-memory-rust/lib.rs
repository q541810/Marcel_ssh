#![cfg(any(target_arch = "wasm32", test))]

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const CAP: usize = 1024 * 1024;
const KEY: &str = "memory.v1";
const MISSING: &str = "在当前范围找不到这条记忆，请先搜索确认编号。";

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Scope {
    scope: Level,
    key: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Level {
    User,
    Group,
    Host,
}

impl Scope {
    fn valid(&self) -> bool {
        match self.scope {
            Level::User => self.key.is_empty(),
            Level::Group | Level::Host => !self.key.trim().is_empty(),
        }
    }

    fn label(&self) -> &'static str {
        match self.scope {
            Level::User => "全局",
            Level::Group => "分组",
            Level::Host => "机器",
        }
    }
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Preference,
    Fact,
    Lesson,
    Change,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Inject {
    Full,
    Title,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    id: String,
    scope: Scope,
    kind: Kind,
    title: String,
    content: String,
    inject: Inject,
}

impl Entry {
    // 和 Agent 的 memory 工具约定一致。更新时也要看合并后的内容和实际注入方式。
    fn normalize(&mut self) -> Result<(), String> {
        self.title = self.title.trim().to_owned();
        self.content = self.content.trim().to_owned();
        if self.kind == Kind::Preference {
            self.inject = Inject::Full;
        }
        if self.title.is_empty() || self.title.chars().count() > 60 {
            return Err("标题需为 1 到 60 字。".into());
        }
        let limit = if self.inject == Inject::Title {
            2000
        } else {
            600
        };
        if self.content.is_empty() || self.content.chars().count() > limit {
            return Err(format!(
                "当前带入方式要求正文为 1 到 {limit} 字。偏好始终带入全文。"
            ));
        }
        Ok(())
    }

    fn render(&self, full_text: bool) -> String {
        let kind = match self.kind {
            Kind::Preference => "偏好",
            Kind::Fact => "事实",
            Kind::Lesson => "经验",
            Kind::Change => "变更",
        };
        let mut line = format!(
            "[{}] {}（{} · {}）",
            self.id,
            self.title.replace(['\n', '\r'], " "),
            self.scope.label(),
            kind
        );
        if full_text {
            line.push('\n');
            line.push_str(&self.content);
        } else {
            line.push_str("（只带标题）");
        }
        line
    }
}

#[derive(Deserialize)]
struct Request {
    scopes: Vec<Scope>,
    #[serde(default, rename = "readOnly")]
    read_only: bool,
    #[serde(flatten)]
    action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum Action {
    Inject,
    Search {
        query: String,
    },
    Get {
        ids: Vec<String>,
    },
    Add {
        scope: Scope,
        kind: Kind,
        title: String,
        content: String,
        inject: Inject,
    },
    Update {
        id: String,
        scope: Option<Scope>,
        kind: Option<Kind>,
        title: Option<String>,
        content: Option<String>,
        inject: Option<Inject>,
    },
    Delete {
        id: String,
    },
}

fn new_id(entries: &[Entry]) -> Result<String, String> {
    // 不向模型暴露作用域键，清空存储后也避免旧编号指向新记录。
    let mut bytes = [0; 8];
    getrandom::getrandom(&mut bytes).map_err(|_| "暂时无法生成编号，请重试。")?;
    let id = format!("m{:016x}", u64::from_le_bytes(bytes));
    if entries.iter().any(|e| e.id == id) {
        return Err("编号冲突，请重试。".into());
    }
    Ok(id)
}

fn search(entries: &[Entry], scopes: &[Scope], query: &str) -> Result<String, String> {
    let mut terms: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
    if terms.is_empty() {
        return Err("请给出要搜索的关键词。".into());
    }
    terms.sort_unstable();
    terms.dedup();
    let mut hits = Vec::new();
    for entry in entries.iter().rev().filter(|e| scopes.contains(&e.scope)) {
        let title = entry.title.to_lowercase();
        let body = entry.content.to_lowercase();
        let score = terms
            .iter()
            .filter(|t| title.contains(*t) || body.contains(*t))
            .count();
        if score != 0 {
            hits.push((score, entry));
        }
    }
    if hits.is_empty() {
        return Ok("当前范围没有匹配的记忆。".into());
    }
    // 按关键词命中数排序，同分时先展示最近修改的条目。正文只在 get 时取回。
    hits.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    let mut lines = vec!["需要正文时请用 memory_recall 的 get，传入方括号内的编号。".to_owned()];
    lines.extend(hits.into_iter().take(20).map(|(_, e)| e.render(false)));
    Ok(lines.join("\n"))
}

enum Reply {
    Text(String),
    Save(String),
}

fn apply(request: Request, entries: &mut Vec<Entry>) -> Result<Reply, String> {
    let Request { scopes, action, .. } = request;
    let locate = |id: &str| {
        entries
            .iter()
            .position(|e| e.id == id && scopes.contains(&e.scope))
            .ok_or(MISSING)
    };
    let (verb, mut entry) = match action {
        Action::Inject => {
            let lines: Vec<_> = entries
                .iter()
                .rev()
                .filter(|e| scopes.contains(&e.scope))
                .map(|e| e.render(e.inject == Inject::Full))
                .collect();
            return Ok(Reply::Text(lines.join("\n")));
        }
        Action::Search { query } => return search(entries, &scopes, &query).map(Reply::Text),
        Action::Get { ids } => {
            if ids.is_empty() || ids.len() > 5 {
                return Err("请一次指定 1 到 5 条记忆的编号。".into());
            }
            let mut lines = Vec::new();
            for id in ids {
                match locate(&id) {
                    Ok(index) => lines.push(entries[index].render(true)),
                    Err(_) => lines.push(MISSING.to_owned()),
                }
            }
            return Ok(Reply::Text(lines.join("\n")));
        }
        Action::Delete { id } => {
            let index = locate(&id)?;
            entries.remove(index);
            return Ok(Reply::Save(format!("已删除 [{id}]。")));
        }
        Action::Add {
            scope,
            kind,
            title,
            content,
            inject,
        } => (
            "新增",
            Entry {
                id: new_id(entries)?,
                scope,
                kind,
                title,
                content,
                inject,
            },
        ),
        Action::Update {
            id,
            scope,
            kind,
            title,
            content,
            inject,
        } => {
            let index = locate(&id)?;
            let old = entries.remove(index);
            (
                "更新",
                Entry {
                    id,
                    scope: scope.unwrap_or(old.scope),
                    kind: kind.unwrap_or(old.kind),
                    title: title.unwrap_or(old.title),
                    content: content.unwrap_or(old.content),
                    inject: inject.unwrap_or(old.inject),
                },
            )
        }
    };
    if !scopes.contains(&entry.scope) {
        return Err("目标范围不属于当前机器或分组。".into());
    }
    entry.normalize()?;
    if let Some(existing) = entries
        .iter()
        .find(|e| e.scope == entry.scope && e.title == entry.title)
    {
        return Err(format!(
            "此范围已有同名记忆 [{}]，请按编号更新。",
            existing.id
        ));
    }
    let text = format!("已{verb}{}记忆 [{}]。", entry.scope.label(), entry.id);
    entries.push(entry);
    Ok(Reply::Save(text))
}

// 一次调用独享一个实例，只有宿主存储能跨调用保留。整份小型记忆库用一个键，
// 让跨范围移动也只需要一次写入，取消时不会留下重复副本或只删掉原件。
#[derive(Default)]
enum Stage {
    #[default]
    Start,
    Loading(Request),
    Saving {
        value: String,
        text: String,
    },
}

impl Stage {
    fn step(&mut self, mut message: Value) -> Result<Value, String> {
        let before = std::mem::take(self);
        if matches!(before, Self::Start) {
            let grants = message["grants"].as_array().ok_or("缺少授权信息。")?;
            if !["provider:memory", "storage.local"]
                .iter()
                .all(|p| grants.iter().any(|v| v == p))
            {
                return Err("请授权记忆服务和本机存储。".into());
            }
            let request: Request = serde_json::from_value(message["input"].take())
                .map_err(|_| "请检查记忆操作名称和参数。")?;
            if request.scopes.is_empty() || !request.scopes.iter().all(Scope::valid) {
                return Err("缺少有效的记忆范围。".into());
            }
            if request.read_only
                && matches!(
                    request.action,
                    Action::Add { .. } | Action::Update { .. } | Action::Delete { .. }
                )
            {
                return Err("当前任务对记忆只读。".into());
            }
            *self = Self::Loading(request);
            return Ok(json!({"storage":{"op":"get","key":KEY}}));
        }

        let storage = &message["storage"];
        if storage["key"] != KEY {
            return Err("收到不匹配的记忆存储回复。".into());
        }
        let data = storage.get("value").ok_or("记忆存储回复不完整。")?;
        let text = match before {
            Self::Loading(request) => {
                let mut entries = match data {
                    Value::Null => Vec::new(),
                    Value::String(raw) => {
                        serde_json::from_str(raw).map_err(|_| "无法解析记忆库，原有数据未更改。")?
                    }
                    _ => return Err("记忆存储回复格式错误。".into()),
                };
                match apply(request, &mut entries)? {
                    Reply::Text(text) => text,
                    Reply::Save(text) => {
                        let value =
                            serde_json::to_string(&entries).map_err(|_| "无法保存记忆。")?;
                        let write = json!({"storage":{"op":"set","key":KEY,"value":value}});
                        *self = Self::Saving { value, text };
                        return Ok(write);
                    }
                }
            }
            Self::Saving { value, text } if data == &value => text,
            _ => return Err("未能确认写入，请重新查询。".into()),
        };
        Ok(json!({"result":{"text":text}}))
    }
}

fn exchange(stage: &mut Stage, op: u32, n: usize, buffer: &mut [u8]) -> Option<i32> {
    if op != 1 {
        return None;
    }
    let message = serde_json::from_slice(buffer.get(..n)?).ok()?;
    let reply = stage
        .step(message)
        .unwrap_or_else(|error| json!({"result":{"error":error}}));
    let size = buffer.len();
    let mut remaining = &mut buffer[..];
    if serde_json::to_writer(&mut remaining, &reply).is_err() {
        *stage = Stage::Start;
        remaining = buffer;
        serde_json::to_writer(
            &mut remaining,
            &json!({
                "result":{"error":"记忆库超出单次缓冲容量，请先精简或删除不需要的条目。"}
            }),
        )
        .ok()?;
    }
    Some((size - remaining.len()) as i32)
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use std::cell::RefCell;

    thread_local! {
        static IO: RefCell<Box<[u8]>> = RefCell::new(vec![0; CAP].into_boxed_slice());
        static STAGE: RefCell<Stage> = const { RefCell::new(Stage::Start) };
    }

    #[no_mangle]
    pub extern "C" fn buf() -> *mut u8 {
        IO.with(|io| io.borrow_mut().as_mut_ptr())
    }

    #[no_mangle]
    pub extern "C" fn run(op: u32, n: usize) -> i32 {
        IO.with(|io| {
            STAGE.with(|stage| {
                exchange(&mut stage.borrow_mut(), op, n, &mut io.borrow_mut()).unwrap_or(-1)
            })
        })
    }
}

#[cfg(test)]
mod tests;
