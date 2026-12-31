#![cfg(any(target_arch = "wasm32", test))]

#[path = "../exchange_wasm.rs"]
mod wasm;

use serde_json::{json, Value};

const SERVICE: &str = "text.lines";
const EVENT: &str = "text.checklist";

// 既有的勾选状态原样保留，再次整理不会给同一行重复加标记。
fn checklist(text: &str) -> (String, usize) {
    let mut output = String::new();
    let mut count = 0;
    for line in text
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if count != 0 {
            output.push('\n');
        }
        if !["- [ ] ", "- [x] ", "- [X] "]
            .iter()
            .any(|prefix| line.starts_with(prefix))
        {
            output.push_str("- [ ] ");
        }
        output.push_str(line);
        count += 1;
    }
    (output, count)
}

fn step(op: u32, message: &Value) -> Option<Value> {
    if op != 1 {
        return None;
    }
    if let Some(text) = message["input"].as_str() {
        let publish = message["grants"]
            .as_array()?
            .iter()
            .any(|p| p == "publish:text.checklist");
        // 只依赖接口，具体插件由用户在本设备选择。让出当前实例，手机也能继续嵌套调用。
        return Some(json!({"call": {
            "id": SERVICE, "input": {"text": text}, "resume": {"publish": publish}
        }}));
    }
    if message["response"]["id"] == SERVICE {
        let publish = message["resume"]["publish"].as_bool()?;
        let (markdown, count) = checklist(message["response"]["result"]["text"].as_str()?);
        if publish && count > 0 {
            // 订阅者只能看到项数。resume 随回执返回给本插件，不会混入事件正文。
            return Some(json!({"emit": {
                "id": EVENT, "input": {"count": count}, "resume": {"markdown": markdown}
            }}));
        }
        return Some(json!({"result": markdown}));
    }
    if message["emitted"]["id"] == EVENT {
        message["emitted"]["delivered"].as_u64()?;
        return Some(json!({"result": message["resume"]["markdown"].as_str()?}));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegated_steps_resume_without_instance_state() {
        let text = "苹果\n梨 🍐";
        let request = step(
            1,
            &json!({"input":text,"grants":["publish:text.checklist"]}),
        )
        .unwrap();
        assert_eq!(request["call"]["id"], SERVICE);
        assert_eq!(request["call"]["input"], json!({"text":text}));
        let event = step(
            1,
            &json!({
                "response": {"id":SERVICE,"result":{"text":text}},
                "resume":request["call"]["resume"]
            }),
        )
        .unwrap();
        assert_eq!(event["emit"]["id"], EVENT);
        assert_eq!(event["emit"]["input"], json!({"count":2}));
        for n in [0, 1] {
            let done = step(
                1,
                &json!({
                    "emitted":{"id":EVENT, "delivered":n},
                    "resume":event["emit"]["resume"]
                }),
            )
            .unwrap();
            assert_eq!(done, json!({"result":"- [ ] 苹果\n- [ ] 梨 🍐"}));
        }
    }

    #[test]
    fn no_publication_without_permission_or_content() {
        for (text, publish, expected) in [
            ("- [x] a\r\nb", false, "- [x] a\n- [ ] b"),
            ("  \t\r\n", true, ""),
        ] {
            let output = step(
                1,
                &json!({
                    "response":{"id":SERVICE,"result":{"text":text}}, "resume":{"publish":publish}
                }),
            )
            .unwrap();
            assert_eq!(output, json!({"result":expected}));
        }
        let draft = "  换灯 \n- [X] 关窗\n- [ ] 核对";
        let (list, count) = checklist(draft);
        assert_eq!(checklist(&list), (list, count));
    }

    #[test]
    fn rejects_wrong_replies() {
        assert!(step(1, &json!({"response":{"id":SERVICE,"result":{"text":"x"}}})).is_none());
        assert!(step(1, &json!({"emitted":{"id":EVENT,"delivered":1}})).is_none());
        assert!(step(
            1,
            &json!({"response":{"id":"bad"},"resume":{"publish":true}})
        )
        .is_none());
    }
}
