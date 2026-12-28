// 演示只保留能完整返回的临时记忆，容量与清单的 bufferBytes 对齐。
const CAP: usize = 256 * 1024;

#[derive(Default)]
struct Notes {
    rows: Vec<String>,
    bytes: usize,
}

impl Notes {
    fn remember(&mut self, text: &str) -> &'static str {
        if text.trim().is_empty() {
            return "请输入要记住的内容。";
        }
        let next = self.bytes + text.len() + usize::from(!self.rows.is_empty());
        if next > CAP {
            return "临时记忆已满，这一条没有写入。";
        }
        self.rows.push(text.to_owned());
        self.bytes = next;
        "已记住。切换到检索操作，输入关键词即可查找。"
    }

    fn search(&self, keyword: &str) -> String {
        let mut result = String::new();
        for row in self.rows.iter().filter(|row| row.contains(keyword)) {
            if !result.is_empty() {
                result.push('\n');
            }
            result.push_str(row);
        }
        if result.is_empty() {
            return "没有找到匹配的临时记忆。".into();
        }
        result
    }
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use std::cell::RefCell;

    #[link(wasm_import_module = "marcel_v1")]
    extern "C" {
        fn host_info(ptr: *mut u8, cap: usize) -> i32;
    }

    // 缓冲区从不改变大小。每个实例有自己的缓冲区和临时记忆。
    thread_local! {
        static IO: RefCell<Box<[u8]>> = RefCell::new(vec![0; CAP].into_boxed_slice());
        static NOTES: RefCell<Notes> = RefCell::new(Notes::default());
    }

    #[no_mangle]
    pub extern "C" fn buf() -> *mut u8 {
        IO.with(|io| io.borrow_mut().as_mut_ptr())
    }

    #[no_mangle]
    pub extern "C" fn run(op: u32, n: usize) -> i32 {
        if n > CAP {
            return -1;
        }
        IO.with(|io| {
            let mut buffer = io.borrow_mut();
            let text = match op {
                1 | 2 => {
                    let Ok(input) = std::str::from_utf8(&buffer[..n]) else {
                        return -1;
                    };
                    NOTES.with(|notes| match op {
                        1 => notes.borrow_mut().remember(input).to_owned(),
                        _ => notes.borrow().search(input),
                    })
                }
                3 => {
                    // SAFETY: 缓冲区由当前调用独占，宿主最多写入 CAP 字节。
                    match unsafe { host_info(buffer.as_mut_ptr(), CAP) } {
                        -1 => "未授权读取运行环境。仍可写入和检索临时记忆。".to_owned(),
                        len if (0..=CAP as i32).contains(&len) => return len,
                        _ => return -1,
                    }
                }
                _ => return -1,
            };
            if text.len() > CAP {
                return -1;
            }
            buffer[..text.len()].copy_from_slice(text.as_bytes());
            text.len() as i32
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_is_local_to_one_instance() {
        let mut notes = Notes::default();
        notes.remember("会议在周三 📅");
        notes.remember("午后有雨");
        assert_eq!(notes.search("📅"), "会议在周三 📅");
        assert_eq!(notes.search(""), "会议在周三 📅\n午后有雨");
        assert_ne!(Notes::default().search("雨"), "午后有雨");
    }

    #[test]
    fn can_always_read_back_whole_entries() {
        let mut notes = Notes::default();
        notes.remember("  ");
        notes.remember(&"a".repeat(CAP - 4));
        notes.remember("字");
        notes.remember("x");
        assert_eq!(notes.search("").len(), CAP);
        assert_eq!(notes.search("字"), "字");
        assert_eq!(notes.rows.len(), 2);
    }
}
