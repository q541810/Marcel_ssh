#![cfg(any(target_arch = "wasm32", test))]

#[path = "../exchange_wasm.rs"]
mod wasm;

use serde_json::{json, Value};

const PREVIEW: u32 = 1;
const PROVIDE: u32 = 2;
const UNIQUE: &str = "text.unique";

fn output(op: u32, text: &str) -> Option<Value> {
    match op {
        PREVIEW => Some(json!({"result":text})),
        PROVIDE => Some(json!({"result":{"text":text}})),
        _ => None,
    }
}

fn step(op: u32, message: &Value) -> Option<Value> {
    if let Some(reply) = message.get("response") {
        if reply["id"] != UNIQUE {
            return None;
        }
        return output(op, reply["result"]["text"].as_str()?);
    }
    let input = &message["input"];
    let raw = match op {
        PREVIEW => input.as_str()?,
        PROVIDE if input["id"] == "text.lines" => input["arguments"]["text"].as_str()?,
        _ => return None,
    };
    let mut text = String::new();
    for line in raw
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(line);
    }
    // 只在本次快照中已启用去重时才转交文字。既不猜包名也不遍历其他提供方。
    let available = message["available"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == UNIQUE));
    if available && !text.is_empty() {
        return Some(json!({"call":{"id":UNIQUE,"input":{"text":text}}}));
    }
    output(op, &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW: &str = "  苹果  \r\n\n苹果\r  梨 🍐 ";
    const CLEAN: &str = "苹果\n苹果\n梨 🍐";

    #[test]
    fn no_optional_service_still_supports_manual_and_public_use() {
        let manual = step(PREVIEW, &json!({"input":RAW})).unwrap();
        assert_eq!(manual, json!({"result":CLEAN}));
        let result = step(
            PROVIDE,
            &json!({
                "input":{"id":"text.lines","arguments":{"text":RAW}}, "available":[]
            }),
        )
        .unwrap();
        assert_eq!(result, json!({"result":{"text":CLEAN}}));
    }

    #[test]
    fn only_pass_the_prepared_text_to_an_available_dependency() {
        let request = step(
            PROVIDE,
            &json!({
                "input":{"id":"text.lines","arguments":{"text":RAW}}, "available":[UNIQUE]
            }),
        )
        .unwrap();
        assert_eq!(
            request,
            json!({"call":{"id":UNIQUE,"input":{"text":CLEAN}}})
        );
        let message = json!({"response":{"id":UNIQUE,"result":{"text":"苹果\n梨 🍐"}}});
        assert_eq!(
            step(PREVIEW, &message).unwrap(),
            json!({"result":"苹果\n梨 🍐"})
        );
        assert_eq!(
            step(PROVIDE, &message).unwrap(),
            json!({"result":{"text":"苹果\n梨 🍐"}})
        );
        assert!(step(PROVIDE, &json!({"response":{"id":UNIQUE,"result":{}}})).is_none());
        assert!(step(
            PROVIDE,
            &json!({"input":{"id":"other","arguments":{"text":RAW}}})
        )
        .is_none());
    }
}
