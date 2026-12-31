//! Rust 协作示例的共用入口。每个包都有独立的缓冲区和 step 实现。
use std::cell::RefCell;

thread_local! {
    static IO: RefCell<Box<[u8]>> = RefCell::new(vec![0; 1 << 20].into_boxed_slice());
}

#[no_mangle]
pub extern "C" fn buf() -> *mut u8 {
    IO.with(|io| io.borrow_mut().as_mut_ptr())
}

fn exchange(op: u32, n: usize, buffer: &mut [u8]) -> Option<i32> {
    let input = serde_json::from_slice(buffer.get(..n)?).ok()?;
    let output = super::step(op, &input)?;
    let capacity = buffer.len();
    let mut remaining = buffer;
    serde_json::to_writer(&mut remaining, &output).ok()?;
    Some((capacity - remaining.len()) as i32)
}

#[no_mangle]
pub extern "C" fn run(op: u32, n: usize) -> i32 {
    IO.with(|io| exchange(op, n, &mut io.borrow_mut()).unwrap_or(-1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_and_manifest_match() {
        let manifest: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/manifest.in.json"
        )))
        .unwrap();
        IO.with(|io| assert_eq!(manifest["bufferBytes"], io.borrow().len()));
        assert!(exchange(1, 2, &mut [0]).is_none());
        assert!(exchange(1, 1, &mut [0xff]).is_none());
        let mut empty = *b"{}";
        assert!(exchange(99, 2, &mut empty).is_none());
    }
}
