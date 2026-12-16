//! 段明文的编码与解码。格式与契约第 6 节逐字一致：
//!
//! ```json
//! {"format":1,"stream":"conv","kind":"rows","device":"<本机 id>",
//!  "db":"conversations",
//!  "ops":[{"t":"messages","id":"...","hlc":{"ms":0,"counter":0,"device":"..."},
//!          "cols":{"role":"user"},"extra":{}},
//!         {"t":"messages","id":"...","hlc":{...},"del":true}]}
//! ```
//!
//! **段里不写 `seq`**：序号由引擎在封包时分配，并且已经进了文件名与 AAD；段内再抄一份只会
//! 制造「两份对不上」的隐患（同一轮里落地后还会再捕获一次，驱动拿到的起点序号会过期）。
//! 需要排查时看文件名即可。
//!
//! 行段的所有入口都经 [`ParsedSegment::parse`] 校验版本与类型。正常段只解析一次；
//! 结构读不懂时仍先判版本，以免把需要升级的新格式报成损坏。

use serde::{Deserialize, Serialize};

use super::super::super::error::AppError;
use super::super::core::format::{self, FORMAT_VERSION};
use super::{RowOp, SegmentMeta, SEGMENT_KIND};

/// 段头的可序列化形状。`ops` 用切片，`capture` / `export_all` 建段时按批填。
#[derive(Serialize)]
struct SegmentRef<'a> {
    format: u32,
    stream: &'a str,
    kind: &'a str,
    device: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    db: Option<&'a str>,
    ops: &'a [RowOp],
}

/// 与 [`SegmentRef`] 的线上形状相同。版本和行一并解析，不改变公开的行段结构。
#[derive(Deserialize)]
struct VersionedSegment {
    format: u64,
    #[serde(flatten)]
    segment: ParsedSegment,
}

/// 读段时的形状。`ops` 必填；旧设备没有 `db` 等可选字段。
#[derive(Deserialize)]
pub struct ParsedSegment {
    #[serde(default)]
    pub stream: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub device: Option<String>,
    /// conv 流专有：这个段里的行属于哪个库（`"conversations"` / `"memory"`）。
    /// 缺省 = `"conversations"`（T2 先落地时的兼容约定）。
    #[serde(default)]
    pub db: Option<String>,
    pub ops: Vec<RowOp>,
}

impl ParsedSegment {
    /// 库里没有 `db` 字段时的默认值。
    pub const DEFAULT_DB: &'static str = "conversations";

    /// 这个段属于哪个库（缺省 `conversations`）。
    pub fn db_or_default(&self) -> &str {
        self.db.as_deref().unwrap_or(Self::DEFAULT_DB)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, AppError> {
        let seg = match serde_json::from_slice::<VersionedSegment>(bytes) {
            Ok(seg) if seg.format <= u64::from(FORMAT_VERSION) => seg.segment,
            _ => {
                // 未来版本的 ops 可能完全变形，甚至出现在 format 之前。沿用原检查顺序
                // 和报错，保留旧段的缺省字段与未知字段处理。
                format::check_format(bytes)?;
                serde_json::from_slice(bytes)
                    .map_err(|e| AppError::Other(format!("同步段不是有效的 JSON：{e}")))?
            }
        };
        if let Some(kind) = &seg.kind {
            if kind != SEGMENT_KIND {
                return Err(AppError::Other(format!(
                    "同步段类型不对：期望「{SEGMENT_KIND}」，实际是「{kind}」"
                )));
            }
        }
        Ok(seg)
    }
}

/// 解析一段明文（`format` 过新 → 带「请升级应用」的 `AppError`）。
pub fn parse_segment(bytes: &[u8]) -> Result<ParsedSegment, AppError> {
    ParsedSegment::parse(bytes)
}

/// 编码一段。返回的字节数与 [`encoded_len`] 的估算口径一致（同一个函数算出来）。
pub fn encode_segment(meta: SegmentMeta, device: &str, ops: &[RowOp]) -> Result<Vec<u8>, AppError> {
    serde_json::to_vec(&SegmentRef {
        format: FORMAT_VERSION,
        stream: meta.stream,
        kind: SEGMENT_KIND,
        device,
        db: meta.db,
        ops,
    })
    .map_err(|e| AppError::Other(format!("序列化同步段失败：{e}")))
}

pub(super) fn encode(meta: SegmentMeta, device: &str, ops: &[RowOp]) -> Result<Vec<u8>, AppError> {
    encode_segment(meta, device, ops)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versioned_rows_accept_legacy_headers_and_keep_unknown_columns() {
        let plain = br#"{"ops":[{"t":"messages","id":"one",
            "hlc":{"ms":5,"counter":2,"device":"old"},
            "extra":{"future":{"n":18446744073709551615,"values":[null,"x"]}}
        }],"unknownHeader":{"future":true},"format":1}"#;
        let parsed = parse_segment(plain).unwrap();
        assert_eq!(parsed.db_or_default(), "conversations");
        assert_eq!(parsed.kind, None);
        let future = &parsed.ops[0].extra.as_ref().unwrap()["future"];
        assert_eq!(future["n"].as_u64(), Some(u64::MAX));
        assert_eq!(future["values"], serde_json::json!([null, "x"]));
    }

    #[test]
    fn standalone_row_parser_preserves_format_errors_before_checking_shape() {
        for plain in [
            br#"{"ops":[]}"#.as_slice(),
            br#"{"format":"1","ops":[]}"#,
            br#"{"format":-1,"ops":[]}"#,
            br#"{"format":1,"ops":[],"future":1e999}"#,
            br#"{"format":1,"ops":[],"#,
            br#"{"ops":[],"format":4294967297}"#,
            br#"{"ops":{"future":true},"format":18446744073709551615}"#,
        ] {
            let expected = format::check_format(plain).unwrap_err().to_string();
            let Err(AppError::Other(message)) = ParsedSegment::parse(plain) else {
                panic!("问题段必须被拒绝");
            };
            assert_eq!(message, expected);
        }
        assert!(parse_segment(br#"{"format":1,"ops":[],"ops":[]}"#).is_err());
        assert!(parse_segment(br#"{"format":1,"ops":[],"kind":"other"}"#).is_err());
    }
}
