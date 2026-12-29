#![cfg(any(target_arch = "wasm32", test))]

mod landscape;
#[cfg(test)]
mod tests;

use base64::{engine::general_purpose::STANDARD, Engine};
use landscape::Landscape;
use serde_json::{json, Value};

const CAP: usize = 1024 * 1024;
const TEXT_STATS: u32 = 1;
const IMAGE: u32 = 2;
const FILE_REPORT: u32 = 3;

fn text(message: &str) -> Value {
    json!({"result": {"text": message}})
}

fn stats(body: &str) -> Value {
    let (mut chars, mut han, mut words) = (0, 0_u32, 0_u32);
    let mut in_word = false;
    for ch in body.chars() {
        if !ch.is_whitespace() {
            chars += 1;
        }
        if matches!(ch as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff |
            0x20000..=0x2a6df | 0x2a700..=0x2ee5f | 0x2f800..=0x2fa1f | 0x30000..=0x3347f)
        {
            han += 1;
            in_word = false;
        } else if ch.is_alphanumeric() {
            if !in_word {
                words += 1;
            }
            in_word = true;
        } else {
            in_word = false;
        }
    }
    // 只是阅读时长估计。每分钟按 300 个汉字或 200 组连续字母/数字计。
    let seconds = (han * 2 + words * 3).div_ceil(10);
    let duration = if seconds >= 60 {
        format!("{} 分 {} 秒", seconds / 60, seconds % 60)
    } else {
        format!("{seconds} 秒")
    };
    text(&format!(
        "共 {chars} 个非空白字符，含 {han} 个汉字、{words} 个其他词（连续字母或数字）。阅读约需 {duration}。"
    ))
}

fn progress(message: &str, percent: u8) -> Value {
    json!({"progress": {"message": message, "percent": percent}})
}

fn create(name: &str, mime: &str, data: &[u8]) -> Value {
    json!({"file": {"op": "create", "name": name, "mime": mime, "base64": STANDARD.encode(data)}})
}

// 宿主每次调用工具都创建独立实例。进度、文件操作使用同一个 op 继续。
enum Stage {
    Start,
    Draw(Landscape),
    Export(Landscape),
    Pick,
    Selected,
    Report { name: String, size: u64 },
    Saving { op: u32, summary: String },
    Done,
}

impl Stage {
    fn start(&mut self, op: u32, request: &Value) -> Option<Value> {
        let grants = request["grants"].as_array()?;
        let has = |key: &str| grants.iter().any(|item| item == key);
        let input = request["input"].as_object()?;
        match op {
            TEXT_STATS if has("tool:text-stats") => {
                Some(stats(input.get("arguments")?.get("text")?.as_str()?))
            }
            IMAGE if has("provider:imageGeneration") => {
                if !has("files.write") {
                    return Some(text(
                        "绘图需要生成文件权限（files.write），请在本机插件中授权后重试。",
                    ));
                }
                let prompt = input.get("prompt")?.as_str()?.trim();
                if prompt.is_empty() {
                    return Some(text("请描述喜欢的山湖风景，例如“星夜的湖面”。"));
                }
                let size = input.get("size").and_then(Value::as_str);
                *self = Self::Draw(Landscape::new(prompt, size));
                Some(progress("正在本机绘制山湖风景", 10))
            }
            FILE_REPORT if has("tool:file-report") => {
                if !input.get("arguments")?.as_object()?.is_empty() {
                    return Some(text(
                        "请直接调用文件大小报告，从系统选择器手选文件，无需输入路径。",
                    ));
                }
                let missing = match (has("files.read"), has("files.write")) {
                    (false, false) => "手选文件（files.read）和生成文件（files.write）",
                    (false, true) => "手选文件（files.read）",
                    (true, false) => "生成文件（files.write）",
                    (true, true) => "",
                };
                if !missing.is_empty() {
                    return Some(text(&format!(
                        "报告还需要{missing}权限，请在本机插件中授权后重试。"
                    )));
                }
                *self = Self::Pick;
                Some(progress("请选择文件，只统计文件名和大小", 10))
            }
            _ => None,
        }
    }

    fn step(&mut self, op: u32, request: &Value) -> Option<Value> {
        let ack = request["progress"] == true;
        match std::mem::replace(self, Self::Done) {
            Self::Start => self.start(op, request),
            Self::Draw(mut picture) if op == IMAGE && ack => {
                picture.paint();
                *self = Self::Export(picture);
                Some(progress("正在生成 PNG", 75))
            }
            Self::Export(picture) if op == IMAGE && ack => {
                let bytes = picture.png()?;
                *self = Self::Saving {
                    op,
                    summary: format!(
                        "已在本机用程序绘制 {} 山湖风景 PNG，未使用 AI。",
                        picture.size()
                    ),
                };
                Some(create("landscape.png", "image/png", &bytes))
            }
            Self::Pick if op == FILE_REPORT && ack => {
                *self = Self::Selected;
                Some(json!({"file": {"op": "pick"}}))
            }
            Self::Selected if op == FILE_REPORT => {
                // 只使用选择器返回的显示名和大小，不读文件内容，也不接受路径。
                let file = &request["file"];
                let name = file["name"].as_str()?;
                if name.trim().is_empty()
                    || name.contains(['/', '\\'])
                    || name.chars().any(char::is_control)
                {
                    return None;
                }
                *self = Self::Report {
                    name: name.to_owned(),
                    size: file["size"].as_u64()?,
                };
                Some(progress("正在生成文件大小报告", 75))
            }
            Self::Report { name, size } if op == FILE_REPORT && ack => {
                let report = format!(
                    "文件大小报告\n\n文件名　{name}\n字节数　{size}\n大小　　{:.2} KiB\n\n1 KiB = 1024 字节。只统计文件信息，未读取文件正文。\n",
                    size as f64 / 1024.0,
                );
                *self = Self::Saving {
                    op,
                    summary: format!("文件「{name}」共 {size} 字节，已生成大小报告。"),
                };
                Some(create("report.txt", "text/plain", report.as_bytes()))
            }
            Self::Saving {
                op: expected,
                summary,
            } if op == expected => {
                // 只有宿主确认创建成功后，才把这份新文件的句柄交回去。
                let id = request["file"]["id"].as_str().filter(|id| !id.is_empty())?;
                Some(json!({"result": {"text": summary, "files": [id]}}))
            }
            _ => None,
        }
    }
}

fn exchange(stage: &mut Stage, op: u32, n: usize, buffer: &mut [u8]) -> Option<i32> {
    let message = serde_json::from_slice(buffer.get(..n)?).ok()?;
    let response = stage.step(op, &message)?;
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
