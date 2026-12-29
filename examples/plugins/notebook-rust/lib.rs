#![cfg(any(target_arch = "wasm32", test))]

use serde_json::{json, Value};

const CAP: usize = 1024 * 1024;

fn step(op: u32, message: &Value) -> Option<Value> {
    // 宿主完成存储操作后，用同一编号回传页名和数据。此时才能报告成功。
    if let Some(storage) = message.get("storage") {
        let page = storage.get("key")?.as_str()?;
        let result = match (op, storage.get("value")?) {
            (1, Value::String(_)) => format!("已保存「{page}」便签。"),
            (2, Value::String(note)) => return Some(json!({"result": note})),
            (2, Value::Null) => format!("「{page}」暂无便签。"),
            (3, Value::Null) => format!("已清空「{page}」便签。"),
            _ => return None,
        };
        return Some(json!({"result": result}));
    }

    // 首次调用。宿主已按清单补齐设置并检查选项，直接用页名区分便签。
    let page = message["settings"]["page"].as_str()?;
    let input = message["input"].as_str()?;
    let request = match op {
        1 => {
            if input.trim().is_empty() {
                return Some(json!({"result": "请输入便签正文，本页内容未更改。"}));
            }
            let title = message["settings"]["title"].as_str()?;
            let note = if title.is_empty() {
                input.to_owned()
            } else {
                format!("{title}\n{input}")
            };
            json!({"op": "set", "key": page, "value": note})
        }
        2 => json!({"op": "get", "key": page}),
        3 => json!({"op": "delete", "key": page}),
        _ => return None,
    };
    Some(json!({"storage": request}))
}

fn exchange(op: u32, n: usize, buffer: &mut [u8]) -> Option<i32> {
    let message = serde_json::from_slice(buffer.get(..n)?).ok()?;
    let response = step(op, &message)?;
    let size = buffer.len();
    let mut remaining = buffer;
    serde_json::to_writer(&mut remaining, &response).ok()?;
    Some((size - remaining.len()) as i32)
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use std::cell::RefCell;

    thread_local! {
        static IO: RefCell<Box<[u8]>> = RefCell::new(vec![0; CAP].into_boxed_slice());
    }

    #[no_mangle]
    pub extern "C" fn buf() -> *mut u8 {
        IO.with(|io| io.borrow_mut().as_mut_ptr())
    }

    #[no_mangle]
    pub extern "C" fn run(op: u32, n: usize) -> i32 {
        IO.with(|io| exchange(op, n, &mut io.borrow_mut()).unwrap_or(-1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(op: u32, message: Value) -> Value {
        let mut buffer = serde_json::to_vec(&message).unwrap();
        let n = buffer.len();
        buffer.resize(CAP, 0);
        let len = exchange(op, n, &mut buffer).unwrap();
        serde_json::from_slice(&buffer[..len as usize]).unwrap()
    }

    fn input(page: &str, title: &str, body: &str) -> Value {
        json!({
            "input": body, "settings": {"page": page, "title": title},
            "accountId": null, "grants": ["storage.local"]
        })
    }

    #[test]
    fn title_and_text_survive_both_json_round_trips() {
        let body = "  周三 📅\r\n\"会议\"\tC:\\工作\\会议\n ";
        let write = call(1, input("工作", "日程 📝", body));
        let expected = format!("日程 📝\n{body}");
        assert_eq!(
            write,
            json!({"storage":{"op":"set","key":"工作","value":expected}})
        );
        let reply = json!({"storage":{"key":"工作","value":expected}});
        assert_eq!(
            call(1, reply.clone()),
            json!({"result":"已保存「工作」便签。"})
        );
        assert_eq!(
            call(2, input("工作", "新标题", "")),
            json!({"storage":{"op":"get","key":"工作"}})
        );
        assert_eq!(call(2, reply), json!({"result":expected}));
    }

    #[test]
    fn separate_pages_and_empty_notes() {
        assert_eq!(
            call(1, input("生活", "", "买牛奶")),
            json!({"storage":{"op":"set","key":"生活","value":"买牛奶"}})
        );
        assert!(call(1, input("生活", "标题", "  \n"))
            .get("storage")
            .is_none());
        assert_eq!(
            call(3, input("工作", "", "")),
            json!({"storage":{"op":"delete","key":"工作"}})
        );
        let empty = json!({"storage":{"key":"工作","value":null}});
        assert_eq!(
            call(3, empty.clone()),
            json!({"result":"已清空「工作」便签。"})
        );
        assert!(step(1, &empty).is_none());
        assert_eq!(call(2, empty), json!({"result":"「工作」暂无便签。"}));
    }

    #[test]
    fn invalid_messages_never_emit_storage_operations() {
        assert!(exchange(1, 2, &mut [0]).is_none());
        assert!(exchange(1, 1, &mut [0xff]).is_none());
        assert!(step(3, &json!({"input":""})).is_none());
        assert!(step(99, &input("工作", "", "正文")).is_none());
    }
}
