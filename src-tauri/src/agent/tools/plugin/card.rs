//! 宿主验证展示内容并绑定真正的来源，不从插件接受任何卡片元数据、句柄或操作。
//! 只有 metadata 进入宿主的会话记录。模型只收到原来的 text。
use serde_json::{json, Value};

use crate::agent::hooks::{tool::execution::public_text, visible::shareable};
use crate::plugins::{valid_label, valid_plugin_id, ExtensionTarget, PluginError, Result};

fn invalid() -> PluginError {
    PluginError::Invalid("请检查插件卡片和共享正文的格式，只能提供可公开的显示内容".into())
}

fn visible_field((key, value): (&String, &Value)) -> bool {
    if !valid_plugin_id(key)
        || !public_text(key)
        || !shareable(&format!("{key}:"))
        || matches!(
            key.as_str(),
            "path"
                | "uri"
                | "handle"
                | "base64"
                | "files"
                | "file"
                | "bytes"
                | "output"
                | "reasoning"
                | "metadata"
                | "session"
                | "account"
                | "prototype"
                | "constructor"
        )
    {
        return false;
    }
    visible_value(value)
}

// 组合图表、表格和树只读展示数据，每一级字段都重新验证。
fn visible_value(value: &Value) -> bool {
    match value {
        Value::String(text) => text.is_empty() || public_text(text),
        Value::Bool(_) | Value::Number(_) => true,
        Value::Array(items) => items.iter().all(visible_value),
        Value::Object(fields) => fields.iter().all(visible_field),
        Value::Null => false,
    }
}

fn display_card(value: Value, target: &ExtensionTarget, tool: &str) -> Result<Value> {
    let Value::Object(mut card) = value else {
        return Err(invalid());
    };
    if card
        .keys()
        .any(|k| !matches!(k.as_str(), "type" | "title" | "text" | "fields" | "ref"))
    {
        return Err(invalid());
    }
    let kind = card
        .get("type")
        .and_then(Value::as_str)
        .filter(|s| valid_plugin_id(s))
        .ok_or_else(invalid)?;
    if !public_text(kind)
        || card.get("ref").is_some_and(|v| {
            !v.as_str()
                .is_some_and(|s| valid_plugin_id(s) && public_text(s))
        })
        || !card
            .get("title")
            .and_then(Value::as_str)
            .is_some_and(|s| valid_label(s) && public_text(s))
        || !card
            .get("text")
            .and_then(Value::as_str)
            .is_some_and(public_text)
        || card.get("fields").is_some_and(|fields| {
            !fields
                .as_object()
                .is_some_and(|v| v.iter().all(visible_field))
        })
    {
        return Err(invalid());
    }
    let renderer = target.card_renderer(kind);
    card.insert("renderer".into(), json!(renderer));
    card.insert("pluginId".into(), json!(target.id));
    card.insert(
        "toolName".into(),
        json!(super::plugin_tool_name(&target.id, tool)),
    );
    Ok(Value::Object(card))
}

/// 先由插件管理器按当前修订核对 ui:<id> 与 output.share，随后在工具层
/// 把数据限制为受支持的显示类型。下游路径不接受客体自造的 metadata 或来源。
pub(super) fn extract(
    result: &mut Value,
    origin: Option<(&ExtensionTarget, &str)>,
    has_files: bool,
) -> Result<Option<Value>> {
    let fields = result.as_object_mut().ok_or_else(invalid)?;
    if !fields.contains_key("card") && !fields.contains_key("publicText") {
        return Ok(None);
    }
    let (target, tool) = origin.ok_or_else(invalid)?;
    let mut metadata = json!({});
    if let Some(card) = fields.remove("card") {
        metadata["kind"] = json!("pluginCard");
        metadata["card"] = display_card(card, target, tool)?;
    }
    if let Some(text) = fields.remove("publicText") {
        if has_files || !text.as_str().is_some_and(public_text) {
            return Err(invalid());
        }
        metadata["publicText"] = text;
    }
    Ok(Some(metadata))
}

#[cfg(test)]
mod tests {
    use super::super::{output::deliver, plugin_tool_name};
    use super::*;
    use crate::plugins::{ExtensionOutput, PluginManager};

    fn target() -> ExtensionTarget {
        ExtensionTarget {
            id: "example.plugin".into(),
            revision: "private-revision".into(),
            selection: None,
        }
    }

    fn response() -> ExtensionOutput {
        ExtensionOutput {
            result: json!({"text":"仅此正文送给模型","publicText":"可供加工","card":{
                "type":"report","ref":"week-3","title":"巡检报告","text":"正常\n共有 2 台设备",
                "fields":{"load":42,"healthy":true,"trend":[{"label":"昨天","value":2}]}
            }}),
            files: vec![],
            receipt: None,
        }
    }

    #[tokio::test]
    async fn tool_text_display_data_and_processing_text_are_delivered_separately() {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let target = target();
        let origin = Some((&target, "inspect"));
        let result = deliver(
            &host,
            response(),
            "查询",
            origin,
            std::future::ready(Ok(())),
        )
        .await
        .unwrap();
        assert_eq!(result.output, "仅此正文送给模型");
        let meta = result.metadata.unwrap();
        assert_eq!(meta["publicText"], "可供加工");
        assert_eq!(meta["kind"], "pluginCard");
        assert_eq!(meta["card"]["fields"]["trend"][0]["value"], 2);
        assert_eq!(meta["card"]["renderer"], target.card_renderer("report"));
        assert_eq!(meta["card"]["pluginId"], target.id);
        assert_eq!(
            meta["card"]["toolName"],
            plugin_tool_name(&target.id, "inspect")
        );
        assert!(!meta.to_string().contains(&target.revision));
        assert!(matches!(
            deliver(
                &host,
                response(),
                "查询",
                origin,
                std::future::ready(Err(PluginError::Conflict))
            )
            .await,
            Err(PluginError::Conflict)
        ));
    }

    #[test]
    fn rejects_impersonation_nested_private_data_and_file_or_image_sharing() {
        let target = target();
        let origin = Some((&target, "inspect"));
        assert!(extract(&mut response().result, None, false).is_err());
        assert!(extract(&mut response().result, origin, true).is_err());
        for (key, value) in [
            ("pluginId", json!("other")),
            ("renderer", json!("forged")),
            ("toolName", json!("bash")),
            ("action", json!("run")),
            ("type", json!("plugin:other:report")),
            ("ref", json!("../report")),
            ("title", json!("冒\u{202e}名")),
            ("text", json!(" ")),
            ("text", json!("正常\n\u{000b}")),
            ("text", json!("路径 C:\\private\\data")),
            ("text", json!("file:///tmp/report")),
            ("text", json!("data:image/png;base64,AA==")),
            ("text", json!("标识 5ab6f2de-753a-4b1c-a0ab-234543678abc")),
            ("fields", json!({"api_key":"test"})),
            ("fields", json!({"data":[{"handle":"private"}]})),
            ("fields", json!({"rows":[{"data":{"bytes":[1,2]}}]})),
            ("fields", json!({"file":"private"})),
            ("fields", json!({"data":null})),
            ("fields", json!({"label":"Authorization: Bearer test"})),
        ] {
            let mut body = response().result;
            body["card"][key] = value;
            assert!(extract(&mut body, origin, false).is_err(), "{key}");
        }
        for text in [
            json!(42),
            json!(""),
            json!("password=test"),
            json!("/tmp/report"),
        ] {
            let mut body = json!({"text":"ok","publicText":text});
            assert!(extract(&mut body, origin, false).is_err());
        }
    }
}
