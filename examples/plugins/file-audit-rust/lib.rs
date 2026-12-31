#![cfg(any(target_arch = "wasm32", test))]

#[path = "../exchange_wasm.rs"]
mod wasm;

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};

const SAMPLE: u32 = 1;
const TOOL: u32 = 2;
const SERVICE: &str = "text.line-endings";

fn step(op: u32, message: &Value) -> Option<Value> {
    if let Some(input) = message.get("input") {
        return match op {
            SAMPLE => {
                let mut text = input.as_str()?;
                if text.is_empty() {
                    text = "第一行\r\n第二行\n第三行\r";
                }
                Some(json!({"file":{
                    "op":"create", "name":"sample.txt", "mime":"text/plain", "base64":STANDARD.encode(text)
                }}))
            }
            TOOL if input["arguments"].as_object()?.is_empty() => {
                Some(json!({"file":{"op":"pick"}}))
            }
            _ => None,
        };
    }

    // 文件不进业务参数。服务只借到这个句柄对应的文件，不能访问本机路径。
    if let Some(file) = message.get("file") {
        if !matches!(op, SAMPLE | TOOL) {
            return None;
        }
        return Some(json!({"call":{"id":SERVICE,"input":{},"files":[file["id"].as_str()?]}}));
    }
    let reply = &message["response"];
    if reply["id"] != SERVICE {
        return None;
    }
    let summary = reply["result"]["summary"].as_str()?;
    let [report] = reply["files"].as_array()?.as_slice() else {
        return None;
    };
    let id = report["id"].as_str()?;
    // 手动操作仅显示文字。工具只交付服务返回的报告，不附加原始文件。
    match op {
        SAMPLE => Some(json!({"result":summary})),
        TOOL => Some(json!({"result":{"text":summary,"files":[id]}})),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_selects_a_file_and_receives_only_the_returned_report() {
        assert_eq!(
            step(TOOL, &json!({"input":{"arguments":{}}})).unwrap(),
            json!({"file":{"op":"pick"}})
        );
        assert!(step(TOOL, &json!({"input":{"arguments":{"path":"private"}}})).is_none());
        let relay = step(TOOL, &json!({"file":{"id":"source","name":"private"}})).unwrap();
        assert_eq!(
            relay,
            json!({"call":{"id":SERVICE,"input":{},"files":["source"]}})
        );
        let response = json!({"response":{
            "id":SERVICE, "result":{"summary":"LF"}, "files":[{"id":"report"}]
        }});
        assert_eq!(
            step(TOOL, &response).unwrap(),
            json!({"result":{"text":"LF","files":["report"]}})
        );
        assert_eq!(step(SAMPLE, &response).unwrap(), json!({"result":"LF"}));
        assert!(step(
            TOOL,
            &json!({"response":{"id":SERVICE,"result":{"summary":"LF"}}})
        )
        .is_none());
    }

    #[test]
    fn create_fixture_or_preserve_original_text() {
        for (input, want) in [("", "第一行\r\n第二行\n第三行\r"), ("a\rb", "a\rb")] {
            let sample = step(SAMPLE, &json!({"input":input})).unwrap();
            assert_eq!(sample["file"]["op"], "create");
            assert_eq!(sample["file"]["base64"], STANDARD.encode(want));
        }
    }
}
