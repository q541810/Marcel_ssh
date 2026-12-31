// 只解释 POSIX 文件模式的低九位，不检查实际文件或额外的 ACL。
fn explain(input: &str) -> String {
    let mode = input.trim();
    if mode.len() != 3 || !mode.bytes().all(|b| matches!(b, b'0'..=b'7')) {
        return "请输入三位八进制权限，例如 644。".into();
    }
    let mut symbols = String::new();
    let mut detail = String::new();
    for (who, byte) in ["所有者", "用户组", "其他人"].into_iter().zip(mode.bytes()) {
        let bits = byte - b'0';
        for (mask, symbol) in [(4, 'r'), (2, 'w'), (1, 'x')] {
            symbols.push(if bits & mask != 0 { symbol } else { '-' });
        }
        let description = match bits {
            0 => "无权限",
            1 => "仅可执行",
            2 => "只写",
            3 => "可写、可执行",
            4 => "只读",
            5 => "可读、可执行",
            6 => "可读、可写",
            _ => "可读、可写、可执行",
        };
        detail.push_str(&format!("\n{who}{description}"));
    }
    format!("{mode} · {symbols}{detail}")
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::cell::RefCell;

    thread_local! {
        static IO: RefCell<Box<[u8]>> = RefCell::new(vec![0; 65_536].into_boxed_slice());
    }

    #[no_mangle]
    pub extern "C" fn buf() -> *mut u8 {
        IO.with(|io| io.borrow_mut().as_mut_ptr())
    }

    #[no_mangle]
    pub extern "C" fn run(op: u32, n: usize) -> i32 {
        IO.with(|io| {
            let mut bytes = io.borrow_mut();
            if op != 1 || n > bytes.len() {
                return -1;
            }
            let Ok(text) = std::str::from_utf8(&bytes[..n]) else {
                return -1;
            };
            let result = super::explain(text);
            bytes[..result.len()].copy_from_slice(result.as_bytes());
            result.len() as i32
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_mixed_permissions_and_leading_zero() {
        assert_eq!(
            explain("744"),
            "744 · rwxr--r--\n所有者可读、可写、可执行\n用户组只读\n其他人只读"
        );
        assert!(explain(" 035 ").starts_with("035 · ----wxr-x\n所有者无权限"));
        assert!(explain("000").starts_with("000 · ---------"));
    }

    #[test]
    fn rejects_special_bits_and_malformed_input() {
        for invalid in ["", "64", "0644", "+75", "5.5", "888", "七", "777\n755"] {
            assert!(explain(invalid).starts_with("请输入"));
        }
    }
}
