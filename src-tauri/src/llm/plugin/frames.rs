//! 只切分获准地址的响应。所有格式都要经相同的凭据检查和 eventOp 明确确认完成。
use super::{LlmError, ModelStreamFormat};
use crate::llm::transport::take_plugin_sse_lines;
use crate::plugins::MAX_BUFFER_BYTES;
use zeroize::Zeroizing;

pub(super) struct Frames {
    format: ModelStreamFormat,
    pending: Zeroizing<Vec<u8>>,
}

impl Frames {
    pub(super) fn new(format: ModelStreamFormat) -> Self {
        Self {
            format,
            pending: Zeroizing::default(),
        }
    }

    /// None 只表示正常 EOF。断网或读超时不能当成完整 JSON 交给插件。
    pub(super) fn read(&mut self, part: Option<&[u8]>) -> Result<Vec<String>, LlmError> {
        use ModelStreamFormat::*;
        match (self.format, part) {
            (Sse | Ndjson, Some(chunk)) => take_plugin_sse_lines(&mut self.pending, chunk),
            (Sse, None) => Ok(vec![]),
            (Ndjson, None) => take_plugin_sse_lines(&mut self.pending, b"\n"),
            (Json, Some(chunk)) => {
                if self.pending.len().saturating_add(chunk.len()) > MAX_BUFFER_BYTES {
                    return Err(too_long());
                }
                self.pending.extend_from_slice(chunk);
                Ok(vec![])
            }
            (Json, None) => {
                let body =
                    String::from_utf8(std::mem::take(&mut *self.pending)).map_err(|_| invalid())?;
                Ok(vec![body])
            }
        }
    }

    pub(super) fn payload<'a>(&self, line: &'a str) -> Result<Option<&'a str>, LlmError> {
        if self.format == ModelStreamFormat::Sse {
            // 保持旧协议。仅移除一个空格，[DONE] 等控制行照常交给 eventOp。
            return Ok(line
                .strip_prefix("data:")
                .map(|s| s.strip_prefix(' ').unwrap_or(s)));
        }
        if self.format == ModelStreamFormat::Ndjson
            && line.trim_matches([' ', '\t', '\r']).is_empty()
        {
            return Ok(None);
        }
        if line.len() > MAX_BUFFER_BYTES {
            return Err(too_long());
        }
        serde_json::from_str::<&serde_json::value::RawValue>(line).map_err(|_| invalid())?;
        Ok(Some(line))
    }
}

fn invalid() -> LlmError {
    LlmError::ParseError("模型供应商的响应不是完整的 UTF-8 JSON，请核对响应格式".into())
}

fn too_long() -> LlmError {
    LlmError::ParseError("模型插件收到的单条 JSON 超过 1 MiB".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(
        format: ModelStreamFormat,
        bytes: &[u8],
        split: usize,
    ) -> Result<Vec<String>, LlmError> {
        let mut frames = Frames::new(format);
        let mut payloads = vec![];
        for part in [Some(&bytes[..split]), Some(&bytes[split..]), None] {
            for line in frames.read(part)? {
                if let Some(body) = frames.payload(&line)? {
                    payloads.push(body.to_owned());
                }
            }
        }
        Ok(payloads)
    }

    #[test]
    fn utf8_crlf_and_final_record_are_independent_of_chunk_boundaries() {
        let a = r#"{"text":"中文🎉"}"#;
        let b = r#"{"end":true}"#;
        for (format, body, expected) in [
            (
                ModelStreamFormat::Ndjson,
                format!("{a}\r\n \n{b}"),
                vec![a.to_string(), b.to_string()],
            ),
            (
                ModelStreamFormat::Json,
                format!("[{a},\n{b}]"),
                vec![format!("[{a},\n{b}]")],
            ),
            (
                ModelStreamFormat::Sse,
                format!(":ok\ndata: {a}\r\ndata:  [DONE]\ndata: leftovers"),
                vec![a.to_string(), " [DONE]".into()],
            ),
        ] {
            for split in 0..=body.len() {
                assert_eq!(decode(format, body.as_bytes(), split).unwrap(), expected);
            }
        }
    }

    #[test]
    fn never_silently_accepts_bad_json_or_switches_format() {
        for format in [ModelStreamFormat::Json, ModelStreamFormat::Ndjson] {
            for bytes in [
                &b"data: {}"[..],
                b"{",
                b"{}{}",
                b"[DONE]",
                b"{\"private\":\"\xff\"}",
            ] {
                let err = decode(format, bytes, 1).unwrap_err();
                assert!(!err.to_string().contains("private"));
            }
            assert!(decode(format, &vec![b'1'; MAX_BUFFER_BYTES + 1], 256).is_err());
        }
        assert!(decode(ModelStreamFormat::Json, b"", 0).is_err());
        assert!(decode(ModelStreamFormat::Json, b"{}\n{}", 2).is_err());
    }
}
