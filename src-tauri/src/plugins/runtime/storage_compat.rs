//! js.compat 的存储、系统信息和内存压缩。仅压缩进入 Rust 回调，文件操作
//! 仍必须由 Workflow 和 Registry 在每一次读写时核验授权、修订及当前账号。
use std::io::{self, Read};

use flate2::{
    read::{DeflateEncoder, GzEncoder, MultiGzDecoder, ZlibEncoder},
    Compression, Decompress, FlushDecompress, Status,
};
use rquickjs::{Ctx, Exception, Function, Result, TypedArray};

use super::{imports::granted_info, javascript::NativeBudget, JS_MAX_HEAP_BYTES};
use crate::plugins::package::STORAGE_LOCAL;

/// 这些是包内可用的受限接口。未提供的具名导入在模块链接时失败。
pub(super) const MODULES: &[(&str, &str)] = &[
    (
        "node:fs/promises",
        r#"
        const fs = globalThis[Symbol.for("marcel.compat.local")].fs;
        export const { readFile, writeFile, access, exists, unlink, rm, constants } = fs;
        export default fs;
    "#,
    ),
    (
        "node:fs",
        r#"
        export const { fs: promises } = globalThis[Symbol.for("marcel.compat.local")];
        export const { constants } = promises;
        export default Object.freeze({ promises, constants });
    "#,
    ),
    (
        "node:os",
        r#"
        const os = globalThis[Symbol.for("marcel.compat.local")].os;
        export const { platform, arch } = os;
        export default os;
    "#,
    ),
    (
        "node:path",
        r#"
        const path = globalThis[Symbol.for("marcel.compat.local")].path;
        export const { join, normalize, dirname, basename, extname, isAbsolute, sep, delimiter } = path;
        export default path;
    "#,
    ),
    (
        "node:zlib",
        r#"
        const zlib = globalThis[Symbol.for("marcel.compat.local")].zlib;
        export const { gzipSync, gunzipSync, deflateSync, inflateSync, deflateRawSync, inflateRawSync } = zlib;
        export default zlib;
    "#,
    ),
];

// 独立限制本次原生压缩的输入与输出。解压按块计数，不按不受信任的文件头分配。
// 限额各取 JS 堆的 1/8，为客体输入、返回副本和应用逻辑保留空间。
const LIMIT: usize = JS_MAX_HEAP_BYTES / 8;
const CHUNK: usize = 16 * 1024;

pub(super) fn install<'js>(
    ctx: &Ctx<'js>,
    grants: &[String],
    budget: NativeBudget,
) -> Result<Function<'js>> {
    let codec = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, op: u32, input: TypedArray<'js, u8>, level: i32, limit: u32| {
            // SAFETY: 只在当前独占的 QuickJS 调用中借用，判断长度后立即复制。
            // 借用期间不回调 JS，不持有可能被 resize 或 detach 的客体指针。
            let source = unsafe { input.as_bytes() }
                .filter(|b| b.len() <= LIMIT)
                .map(<[u8]>::to_vec)
                .ok_or_else(|| Exception::throw_range(&ctx, "Invalid or oversized input"))?;
            let bytes = transform(op, &source, level, limit as usize, &|| budget.interrupted())
                .map_err(|e| match e {
                    Failure::Invalid => {
                        Exception::throw_type(&ctx, "Invalid compressed data or options")
                    }
                    Failure::Limit => {
                        Exception::throw_range(&ctx, "Compression output exceeds limit")
                    }
                    Failure::Cancelled => Exception::throw_message(&ctx, "Compression interrupted"),
                })?;
            // 由 QuickJS 自行分配，使插件反复保留返回数据也计入它的 JS 堆预算。
            TypedArray::<u8>::new_copy(ctx, bytes)
        },
    )?;
    let setup: Function = ctx.eval(include_str!("storage_compat.js"))?;
    let storage = grants.iter().any(|g| g == STORAGE_LOCAL);
    setup.call((codec, LIMIT as u32, storage, granted_info(grants)))
}

#[derive(Debug, PartialEq, Eq)]
enum Failure {
    Invalid,
    Limit,
    Cancelled,
}

type Data = std::result::Result<Vec<u8>, Failure>;

// 压缩率极高的输入可能只产生一小段输出，仅读输出时检查取消并不够。
struct Input<'a> {
    bytes: &'a [u8],
    cancelled: &'a dyn Fn() -> bool,
}

impl Read for Input<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.cancelled)() {
            return Err(io::Error::other("interrupted"));
        }
        let size = buf.len().min(CHUNK);
        self.bytes.read(&mut buf[..size])
    }
}

fn transform(
    op: u32,
    bytes: &[u8],
    level: i32,
    limit: usize,
    cancelled: &dyn Fn() -> bool,
) -> Data {
    if bytes.len() > LIMIT || limit > LIMIT || !(-1..=9).contains(&level) {
        return Err(Failure::Invalid);
    }
    if cancelled() {
        return Err(Failure::Cancelled);
    }
    let mut block = vec![0; CHUNK];
    let mut result = Vec::new();
    let mut append = |chunk: &[u8]| {
        if cancelled() {
            return Err(Failure::Cancelled);
        }
        if result.len() + chunk.len() > limit {
            return Err(Failure::Limit);
        }
        result.extend_from_slice(chunk);
        Ok(())
    };
    if matches!(op, 3 | 5) {
        // 只读到 EOF 不代表完整的 deflate 流。必须取得 StreamEnd，避免把截断
        // 或校验和不完整的输入当成可用的文件交回插件。
        let mut decoder = Decompress::new(op == 3);
        loop {
            let start = decoder.total_in() as usize;
            let before = decoder.total_out();
            let end = (start + CHUNK).min(bytes.len());
            let status = decoder
                .decompress(&bytes[start..end], &mut block, FlushDecompress::None)
                .map_err(|_| Failure::Invalid)?;
            let written = (decoder.total_out() - before) as usize;
            append(&block[..written])?;
            let next = decoder.total_in() as usize;
            if status == Status::StreamEnd {
                return if next == bytes.len() {
                    Ok(result)
                } else {
                    Err(Failure::Invalid)
                };
            }
            if written == 0 && next == start {
                return Err(Failure::Invalid);
            }
        }
    }
    let level = if level < 0 {
        Compression::default()
    } else {
        Compression::new(level as u32)
    };
    let source = Input { bytes, cancelled };
    let mut reader: Box<dyn Read + '_> = match op {
        0 => Box::new(GzEncoder::new(source, level)),
        1 => Box::new(MultiGzDecoder::new(source)),
        2 => Box::new(ZlibEncoder::new(source, level)),
        4 => Box::new(DeflateEncoder::new(source, level)),
        _ => return Err(Failure::Invalid),
    };
    loop {
        let n = reader.read(&mut block).map_err(|_| {
            if cancelled() {
                Failure::Cancelled
            } else {
                Failure::Invalid
            }
        })?;
        append(&block[..n])?;
        if n == 0 {
            return Ok(result);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn limits_include_all_gzip_members_and_validate_the_crc() {
        let piece = vec![7; CHUNK * 2];
        let member = transform(0, &piece, -1, LIMIT, &|| false).unwrap();
        let mut archive = member.repeat(2);
        assert_eq!(
            transform(1, &archive, -1, piece.len() * 2, &|| false).unwrap(),
            piece.repeat(2)
        );
        assert_eq!(
            transform(1, &archive, -1, piece.len() * 2 - 1, &|| false),
            Err(Failure::Limit)
        );
        let crc = archive.len() - 8;
        archive[crc] ^= 1;
        assert_eq!(
            transform(1, &archive, -1, LIMIT, &|| false),
            Err(Failure::Invalid)
        );
    }

    #[test]
    fn compression_and_decompression_both_observe_cancellation_during_work() {
        let source = vec![0; CHUNK * 20];
        for op in [0, 2, 4] {
            let packed = transform(op, &source, -1, LIMIT, &|| false).unwrap();
            for (mode, data) in [(op, &source), (op + 1, &packed)] {
                let checks = Cell::new(0);
                let result = transform(mode, data, -1, LIMIT, &|| {
                    checks.set(checks.get() + 1);
                    checks.get() >= 4
                });
                assert_eq!(result, Err(Failure::Cancelled), "mode {mode}");
            }
        }
    }

    #[test]
    fn decompressors_reject_truncation_and_expansion_beyond_the_native_limit() {
        let source = vec![1; LIMIT];
        for op in [0, 2, 4] {
            let packed = transform(op, &source, 1, LIMIT, &|| false).unwrap();
            assert_eq!(
                transform(op + 1, &packed, -1, LIMIT - 1, &|| false),
                Err(Failure::Limit)
            );
            let short = &packed[..packed.len() - 1];
            assert_eq!(
                transform(op + 1, short, -1, LIMIT, &|| false),
                Err(Failure::Invalid)
            );
        }
    }
}
