//! 只按操作收集必要字段。模型指定的机器先在宿主解析，插件收不到连接信息或历史引用。
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::super::{id_list, str_arg, Inject, Kind, Scope, ScopeContext, ScopeRef, GET_MAX_IDS};
use crate::memory::model::{content_limit, effective_inject, normalize_text, TITLE_MAX_CHARS};

/// 不同插件、同名分组与机器的键互不通用。版本和选择令牌不能参与，否则升级会丢记忆。
fn scopes(plugin_id: &str, target: &ScopeContext) -> Vec<ScopeRef> {
    let mut refs = target.scopes();
    for item in &mut refs {
        if item.scope != Scope::User {
            let hash = Sha256::new()
                .chain_update(b"marcel.memory\0")
                .chain_update(plugin_id)
                .chain_update([0])
                .chain_update(item.scope.as_str())
                .chain_update([0])
                .chain_update(&item.key)
                .finalize();
            item.key = format!("{hash:x}");
        }
    }
    refs
}

pub(super) fn injection(plugin_id: &str, target: &ScopeContext, sub: bool) -> Value {
    json!({"action":"inject","scopes":scopes(plugin_id,target),"readOnly":sub})
}

#[derive(Debug)]
pub(super) enum Request {
    LocalHistory,
    Provider {
        fields: Value,
        destination: Option<Scope>,
    },
}

fn optional<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    if args.get(key).is_none_or(Value::is_null) {
        return Ok(None);
    }
    str_arg(args, key)
        .map(Some)
        .ok_or_else(|| format!("{key} 需要非空字符串"))
}

fn required<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    str_arg(args, key).ok_or_else(|| format!("缺少 {key}"))
}

fn edit(args: &Value, add: bool) -> Result<Request, String> {
    let destination = optional(args, "scope")?
        .map(|s| Scope::parse(s).ok_or("scope 只能是 user / group / host"))
        .transpose()?;
    let inject = optional(args, "inject")?
        .map(|s| Inject::parse(s).ok_or("inject 只能是 full / title"))
        .transpose()?;
    let kind = optional(args, "kind")?
        .map(|s| Kind::parse(s).ok_or("kind 只能是 preference / fact / lesson / change"))
        .transpose()?;
    let title = optional(args, "title")?;
    let content = optional(args, "content")?;
    if add {
        let kind = kind.unwrap_or(Kind::Fact);
        let inject = effective_inject(inject.unwrap_or_default(), false, kind);
        let (title, content) = normalize_text(
            title.unwrap_or_default(),
            content.unwrap_or_default(),
            inject,
        )?;
        return Ok(Request::Provider {
            fields: json!({
                "action":"add", "kind":kind, "title":title, "content":content, "inject":inject
            }),
            destination: Some(destination.unwrap_or(Scope::Host)),
        });
    }

    // 未指定的字段必须保持不变。只有提供者知道原条目的档位，最终组合由它校验。
    let id = required(args, "id")?;
    let mut fields = json!({"action":"update","id":id});
    if let Some(title) = title {
        if title.chars().count() > TITLE_MAX_CHARS {
            return Err(format!("标题最多 {TITLE_MAX_CHARS} 字"));
        }
        fields["title"] = json!(title);
    }
    if let Some(content) = content {
        let tier = effective_inject(
            inject.unwrap_or(Inject::Title),
            false,
            kind.unwrap_or(Kind::Fact),
        );
        let limit = content_limit(tier);
        if content.chars().count() > limit {
            return Err(format!("这条记忆的正文最多 {limit} 字"));
        }
        fields["content"] = json!(content);
    }
    if let Some(kind) = kind {
        fields["kind"] = json!(kind);
    }
    if let Some(inject) = inject {
        fields["inject"] = json!(effective_inject(inject, false, kind.unwrap_or(Kind::Fact)));
    }
    if destination.is_none()
        && title.is_none()
        && content.is_none()
        && kind.is_none()
        && inject.is_none()
    {
        return Err("update 至少需要一个要修改的字段".into());
    }
    Ok(Request::Provider {
        fields,
        destination,
    })
}

/// 写工具和读工具分开校验，子任务不能把写操作塞进 memory_recall。
pub(super) fn parse(write: bool, args: &Value) -> Result<Request, String> {
    optional(args, "host")?;
    let action = optional(args, "action")?.unwrap_or("search");
    let fields = match (write, action) {
        (true, "add" | "update") => return edit(args, action == "add"),
        (true, "delete") => {
            let mut fields = json!({"action":"delete","id":required(args, "id")?});
            if let Some(reason) = optional(args, "reason")? {
                fields["reason"] = json!(reason);
            }
            fields
        }
        (false, "search") => json!({"action":"search","query":required(args, "query")?}),
        (false, "get") => {
            let ids = id_list(args).ok_or("get 需要 ids")?;
            if ids.len() > GET_MAX_IDS {
                return Err(format!("一次最多取 {GET_MAX_IDS} 条，请分批取回"));
            }
            json!({"action":"get","ids":ids})
        }
        (false, "read") => {
            required(args, "conversation_id")?;
            required(args, "message_id")?;
            return Ok(Request::LocalHistory);
        }
        (false, _) => return Err("memory_recall 仅支持 search / get / read".into()),
        (true, _) => return Err("memory 仅支持 add / update / delete".into()),
    };
    Ok(Request::Provider {
        fields,
        destination: None,
    })
}

pub(super) fn bind(
    plugin_id: &str,
    target: &ScopeContext,
    mut fields: Value,
    destination: Option<Scope>,
) -> Result<Value, String> {
    let allowed = scopes(plugin_id, target);
    if let Some(scope) = destination {
        let destination = allowed
            .iter()
            .find(|sr| sr.scope == scope)
            .ok_or(match scope {
                Scope::Group => "这台机器没有分组，请指定 scope=host 或 user。",
                _ => "当前不在已保存的机器上，请指定 scope=user。",
            })?;
        fields["scope"] = json!(destination);
    }
    fields["scopes"] = json!(allowed);
    Ok(fields)
}
