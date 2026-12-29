#![cfg(any(target_arch = "wasm32", test))]

use serde_json::{json, Value};

const CAP: usize = 1024 * 1024;
const GENERATE: u32 = 1;

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

fn transfer(request: &Value) -> Result<Value, &'static str> {
    let required = [
        "provider:imageGeneration",
        "account.use",
        "network:generate",
        "files.write",
    ];
    if !request["grants"]
        .as_array()
        .is_some_and(|grants| required.iter().all(|&key| grants.iter().any(|v| v == key)))
    {
        return Err("请检查在线图片生成插件的权限。");
    }
    nonempty(&request["accountId"]).ok_or("请先在本机插件中添加并选择图片服务账号。")?;
    let settings = &request["settings"];
    let model = nonempty(&settings["model"]).ok_or("请在插件设置中填写图片模型名称。")?;
    let input = &request["input"];
    let prompt = nonempty(&input["prompt"]).ok_or("请描述要生成的图片。")?;

    // 只构造服务需要的字段。账号标识、授权列表和其他设置都留在本机。
    let mut body = json!({"model":model.trim(), "prompt":prompt});
    if let Some(size) = input.get("size") {
        body["size"] = json!(nonempty(size)
            .ok_or("请填写有效的图片尺寸，或省略尺寸。")?
            .trim());
    }
    if settings["explicit-base64"] == true {
        body["response_format"] = json!("b64_json");
    }
    Ok(json!({
        "transfer": {
            "route":"generate",
            "body":body,
            "output":{
                "name":"generated.png",
                "mime":"image/png",
                "base64Path":"/data/0/b64_json"
            }
        }
    }))
}

// 每次生成使用独立实例。发起一次 transfer 后，只接收宿主的文件回执。
enum Stage {
    Start,
    AwaitFile,
    Done,
}

impl Stage {
    fn step(&mut self, message: &Value) -> Option<Value> {
        match std::mem::replace(self, Self::Done) {
            Self::Start => match transfer(message) {
                Ok(step) => {
                    *self = Self::AwaitFile;
                    Some(step)
                }
                Err(text) => Some(json!({"result":{"text":text}})),
            },
            Self::AwaitFile => {
                let file = &message["file"];
                let id = nonempty(&file["id"])?;
                if file["mime"] != "image/png" || file["size"].as_u64()? == 0 {
                    return None;
                }
                Some(json!({"result":{"text":"图片已生成。","files":[id]}}))
            }
            Self::Done => None,
        }
    }
}

fn exchange(stage: &mut Stage, op: u32, n: usize, buffer: &mut [u8]) -> Option<i32> {
    if op != GENERATE {
        return None;
    }
    let message = serde_json::from_slice(buffer.get(..n)?).ok()?;
    let response = stage.step(&message)?;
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
