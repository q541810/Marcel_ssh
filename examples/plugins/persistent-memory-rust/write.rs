//! 普通工具和结构化管理共用同一条修改路径。entries 是本次调用独享的副本，
//! 整批都成功后外层才向宿主发一次 storage.set，中途失败直接丢弃副本。
use super::*;

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Source {
    #[default]
    Agent,
    User,
    Assistant,
    Reflection,
    Mcp,
}

impl Source {
    pub(super) fn permission(self) -> Option<&'static str> {
        match self {
            Self::User | Self::Assistant => Some("memory.manage"),
            Self::Mcp => Some("memory.external"),
            Self::Reflection => Some("memory.reflect"),
            Self::Agent => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(
    tag = "op",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(super) enum Mutation {
    Add {
        scope: Scope,
        kind: Kind,
        title: String,
        content: String,
        inject: Inject,
        pinned: bool,
    },
    Update {
        id: String,
        expected_version: Option<i64>,
        scope: Option<Scope>,
        kind: Option<Kind>,
        title: Option<String>,
        content: Option<String>,
        inject: Option<Inject>,
        pinned: Option<bool>,
    },
    Delete {
        id: String,
        expected_version: Option<i64>,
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

// 在范围校验通过前不透露编号是否存在，更不能让版本冲突暴露另一台机器的记忆。
fn take(
    entries: &mut Vec<Entry>,
    scopes: &[Scope],
    id: &str,
    expected: Option<i64>,
) -> Result<Entry, String> {
    let index = entries
        .iter()
        .position(|e| e.id == id && scopes.contains(&e.scope))
        .ok_or(MISSING)?;
    if expected.is_some_and(|version| entries[index].version != version) {
        return Err("记忆已更改，请刷新后重试。".into());
    }
    Ok(entries.remove(index))
}

struct Change {
    id: String,
    outcome: Outcome,
}

enum Outcome {
    Added(&'static str),
    Updated(&'static str),
    Deleted,
    // 已存在相同条目的批量新增无需写入，重试时保留原版本和来源。
    Unchanged,
}

fn edit(
    entries: &mut Vec<Entry>,
    scopes: &[Scope],
    source: Source,
    now: Option<&str>,
    op: Mutation,
) -> Result<Change, String> {
    let adding = matches!(op, Mutation::Add { .. });
    let mut entry = match op {
        Mutation::Delete {
            id,
            expected_version,
        } => {
            take(entries, scopes, &id, expected_version)?;
            return Ok(Change {
                id,
                outcome: Outcome::Deleted,
            });
        }
        Mutation::Add {
            scope,
            kind,
            title,
            content,
            pinned,
            inject,
        } => Entry {
            id: new_id(entries)?,
            scope,
            kind,
            title,
            content,
            pinned,
            inject,
            source,
            version: 1,
            created_at: now.map(str::to_owned),
            updated_at: now.map(str::to_owned),
        },
        Mutation::Update {
            id,
            expected_version,
            scope,
            kind,
            title,
            content,
            pinned,
            inject,
        } => {
            let old = take(entries, scopes, &id, expected_version)?;
            // 与宿主的 demotion_withheld 保持一致，用户亲手记下的全文不能被自动降档。
            let locked = inject == Some(Inject::Title)
                && old.inject == Inject::Full
                && old.source == Source::User
                && matches!(source, Source::Agent | Source::Reflection);
            if scope.is_none()
                && kind.is_none()
                && title.is_none()
                && content.is_none()
                && pinned.is_none()
            {
                if locked {
                    return Err("用户记下的全文不能自动改为仅标题，请在记忆管理中修改。".into());
                }
                if inject.is_none() {
                    return Err("请至少提供一个要修改的字段。".into());
                }
            }
            Entry {
                id,
                scope: scope.unwrap_or(old.scope),
                kind: kind.unwrap_or(old.kind),
                title: title.unwrap_or(old.title),
                content: content.unwrap_or(old.content),
                pinned: pinned.unwrap_or(old.pinned),
                inject: if locked {
                    old.inject
                } else {
                    inject.unwrap_or(old.inject)
                },
                source,
                version: old.version.checked_add(1).ok_or("记忆版本超出范围。")?,
                created_at: old.created_at,
                updated_at: now.map(str::to_owned),
            }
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
        if adding
            && existing.kind == entry.kind
            && existing.content == entry.content
            && existing.pinned == entry.pinned
            && existing.inject == entry.inject
        {
            return Ok(Change {
                id: existing.id.clone(),
                outcome: Outcome::Unchanged,
            });
        }
        return Err(format!(
            "此范围已有同名记忆 [{}]，请按编号更新。",
            existing.id
        ));
    }
    let change = Change {
        id: entry.id.clone(),
        outcome: if adding {
            Outcome::Added(entry.scope.label())
        } else {
            Outcome::Updated(entry.scope.label())
        },
    };
    entries.push(entry);
    Ok(change)
}

pub(super) fn agent(
    entries: &mut Vec<Entry>,
    scopes: &[Scope],
    op: Mutation,
) -> Result<Reply, String> {
    let Change { id, outcome } = edit(entries, scopes, Source::Agent, None, op)?;
    let text = match outcome {
        Outcome::Added(label) => format!("已新增{label}记忆 [{id}]。"),
        Outcome::Updated(label) => format!("已更新{label}记忆 [{id}]。"),
        Outcome::Deleted => format!("已删除 [{id}]。"),
        Outcome::Unchanged => return Err(format!("此范围已有同名记忆 [{id}]，请按编号更新。")),
    };
    Ok(Reply::Save(json!({"text":text})))
}

pub(super) fn batch(
    entries: &mut Vec<Entry>,
    scopes: &[Scope],
    source: Source,
    now: &str,
    ops: Vec<Mutation>,
) -> Result<Reply, String> {
    let mut ids = Vec::with_capacity(ops.len());
    let mut changed = false;
    for op in ops {
        let result = edit(entries, scopes, source, Some(now), op)?;
        ids.push(result.id);
        changed |= !matches!(result.outcome, Outcome::Unchanged);
    }
    let result = json!({"ids":ids});
    Ok(if changed {
        Reply::Save(result)
    } else {
        Reply::Read(result)
    })
}
