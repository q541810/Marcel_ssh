// 手动试运行与表单共用同一文本入口，例如 100 MiB 20 Mbps。
fn estimate(input: &str) -> String {
    let mut fields = input.split_whitespace();
    let size = fields.next().and_then(|v| v.parse::<f64>().ok());
    let unit = fields.next();
    let rate = fields.next().and_then(|v| v.parse::<f64>().ok());
    let speed = fields.next();

    let Some(size) = size.filter(|n| n.is_finite() && *n >= 0.0) else {
        return "请填写非负的文件大小，例如 100 MiB 20 Mbps。".into();
    };
    let Some(rate) = rate.filter(|n| n.is_finite() && *n > 0.0) else {
        return "传输速率须大于 0，例如 100 MiB 20 Mbps。".into();
    };
    let bytes = match unit {
        Some("B") => 1.0,
        Some("MiB") => 1_048_576.0,
        Some("GiB") => 1_073_741_824.0,
        Some("MB") => 1_000_000.0,
        Some("GB") => 1_000_000_000.0,
        _ => return "大小单位可用 B、MiB、GiB、MB 或 GB。".into(),
    };
    let bytes_per_second = match speed {
        Some("Mbps") => 1_000_000.0 / 8.0,
        Some("MiB/s") => 1_048_576.0,
        Some("MB/s") => 1_000_000.0,
        Some("KiB/s") => 1024.0,
        _ => return "速率单位可用 Mbps、MiB/s、MB/s 或 KiB/s。".into(),
    };
    if fields.next().is_some() {
        return "请按「100 MiB 20 Mbps」的格式填写。".into();
    }
    // 先计算比值，避免相同数量级的输入因单位换算溢出。
    let seconds = (size / rate) * (bytes / bytes_per_second);
    if !seconds.is_finite() || seconds >= u64::MAX as f64 {
        return "估算结果过大，请核对数字和单位。".into();
    }
    if seconds < 1.0 && size > 0.0 {
        return "不到 1 秒".into();
    }
    // 如 0.14 / 0.01 会得到 14.000000000000002。舍入误差不应多算一秒。
    let nearest = seconds.round();
    let total = if (seconds - nearest).abs() <= 4.0 * f64::EPSILON * seconds {
        nearest as u64
    } else {
        seconds.ceil() as u64
    };
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours != 0 {
        format!("约 {hours} 小时 {minutes} 分 {seconds} 秒")
    } else if minutes != 0 {
        format!("约 {minutes} 分 {seconds} 秒")
    } else {
        format!("约 {seconds} 秒")
    }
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
            let result = super::estimate(text);
            bytes[..result.len()].copy_from_slice(result.as_bytes());
            result.len() as i32
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_in_bits_or_bytes_and_rounds_up_to_seconds() {
        assert_eq!(estimate("100 MiB 20 Mbps"), "约 42 秒");
        assert_eq!(estimate("100 MB 20 Mbps"), "约 40 秒");
        assert_eq!(estimate("0.14 MB 0.01 MB/s"), "约 14 秒");
        assert_eq!(estimate("4096 B 20 Mbps"), "不到 1 秒");
        assert_eq!(estimate("104857600 B 20 Mbps"), "约 42 秒");
        assert_eq!(estimate(" 1 GiB   10 MiB/s "), "约 1 分 43 秒");
        assert_eq!(estimate("1 GB 0.25 MB/s"), "约 1 小时 6 分 40 秒");
        assert_eq!(estimate("0 MiB 0.1 KiB/s"), "约 0 秒");
    }

    #[test]
    fn rejects_incomplete_or_non_finite_estimates() {
        for bad in [
            "",
            "10 MiB",
            "-1 MiB 1 MB/s",
            "100 MiB 0 Mbps",
            "NaN MB 10 MB/s",
            "1 MB inf MB/s",
            "1e308 GB 0.001 KiB/s",
            "1 KiB 10 MB/s",
            "10 MB 30 B/s",
            "10 MB 20 MB/s extra",
        ] {
            assert!(!estimate(bad).starts_with("约 "), "{bad}");
        }
    }
}
