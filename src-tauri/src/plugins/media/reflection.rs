//! 授权服务偶尔会把请求头误写入文件或流式消息。按原始字节和 JSON 反转义后的
//! ASCII 同步检查。只保留匹配位置和转义进度，不缓存已交付的内容。
use zeroize::Zeroizing;

use super::Result;
use crate::plugins::AccountCredential;

pub(in crate::plugins) struct EchoGuard(Option<Scan>);

struct Scan {
    needle: Needle,
    sequence: Sequence,
    sse_data: Option<Box<Sequence>>,
}

#[derive(Default)]
struct Sequence {
    raw: Cursor,
    unescaped: Cursor,
    escape: Escape,
}

// 令牌的最长后缀匹配表。即使文件中有大量重复前缀也只需线性扫描。
struct Needle {
    bytes: Zeroizing<Vec<u8>>,
    fallback: Zeroizing<Vec<usize>>,
    header_len: usize,
}

#[derive(Default)]
struct Cursor {
    matched: usize,
    // 短占位密钥无方案前缀时，只拒绝完整值、JSON 字段或带头名的回显。
    json: Option<bool>,
    standalone: Option<usize>,
}

#[derive(Default)]
enum Escape {
    #[default]
    Plain,
    Slash,
    Unicode(u16, u8),
}

impl EchoGuard {
    pub(in crate::plugins) fn new(credential: Option<&AccountCredential>) -> Self {
        Self(credential.map(|credential| {
            let mut bytes = Zeroizing::new(Vec::new());
            let mut header_len = 0;
            if let Some(value) = credential.prefixed_placeholder() {
                bytes.extend_from_slice(value.as_bytes());
            } else {
                if credential.short_placeholder() {
                    header_len = credential.header.len();
                    bytes.extend_from_slice(credential.header.to_ascii_lowercase().as_bytes());
                    bytes.push(b':');
                }
                bytes.extend_from_slice(credential.secret.as_bytes());
            }
            let mut fallback = Zeroizing::new(vec![0; bytes.len()]);
            let mut n = 0;
            for i in 1..bytes.len() {
                while n > 0 && bytes[i] != bytes[n] {
                    n = fallback[n - 1];
                }
                if bytes[i] == bytes[n] {
                    n += 1;
                }
                fallback[i] = n;
            }
            Scan {
                needle: Needle {
                    bytes,
                    fallback,
                    header_len,
                },
                sequence: Sequence::default(),
                sse_data: None,
            }
        }))
    }

    pub(super) fn check(&mut self, chunk: &[u8]) -> Result<()> {
        let Some(scan) = &mut self.0 else {
            return Ok(());
        };
        scan.sequence.check(&scan.needle, chunk)
    }

    pub(super) fn finish(self) -> Result<()> {
        if let Some(scan) = self.0 {
            if scan.sequence.raw.complete(&scan.needle)
                || scan.sequence.unescaped.complete(&scan.needle)
            {
                return Err(AccountCredential::reflected());
            }
        }
        Ok(())
    }

    pub(in crate::plugins) fn check_message(&mut self, text: &str) -> Result<()> {
        let Some(scan) = &mut self.0 else {
            return Ok(());
        };
        scan.sequence.check_text(&scan.needle, text)
    }

    pub(in crate::plugins) fn check_lines(&mut self, text: &str) -> Result<()> {
        let Some(scan) = &mut self.0 else {
            return Ok(());
        };
        for line in text.lines() {
            scan.sequence.check_text(&scan.needle, line)?;
            if let Some(data) = line.strip_prefix("data:") {
                // 只在发现 SSE 数据时额外跟踪它。事件名、注释和心跳不打断数据匹配，
                // 原文仍逐行检查并原样交付。
                scan.sse_data
                    .get_or_insert_with(Default::default)
                    .check_text(&scan.needle, data.strip_prefix(' ').unwrap_or(data))?;
            }
        }
        Ok(())
    }
}

impl Sequence {
    fn check_text(&mut self, needle: &Needle, text: &str) -> Result<()> {
        if needle.header_len > 0 {
            // 兼容本机服务的短占位值。文字流里的引号可能跟在日志或事件名前面，
            // 完整独立文字也要核对，但不应仅因 data 含有字母 a 就拒绝。
            if text.trim().as_bytes() == &needle.bytes[needle.header_len + 1..] {
                return Err(AccountCredential::reflected());
            }
            if text.contains('"') {
                self.raw.json = Some(true);
                self.unescaped.json = Some(true);
            }
        }
        if !matches!(self.escape, Escape::Plain) && text.contains('\\') {
            // 上条消息末尾也可能只是普通文字里的反斜线。此时仍要独立检查本条
            // 消息中的完整转义，最多额外扫描本条一次，不反复重读未闭合的引号。
            let mut independent = Self::default();
            independent.raw.json = Some(true);
            independent.unescaped.json = Some(true);
            independent.check(needle, text.as_bytes())?;
        }
        self.check(needle, text.as_bytes())?;
        if (self.raw.json == Some(false) && self.raw.complete(needle))
            || (self.unescaped.json == Some(false) && self.unescaped.complete(needle))
        {
            return Err(AccountCredential::reflected());
        }
        Ok(())
    }

    fn check(&mut self, needle: &Needle, chunk: &[u8]) -> Result<()> {
        for &byte in chunk {
            if self.raw.matches(needle, byte)
                || self
                    .escape
                    .feed(byte)
                    .is_some_and(|b| self.unescaped.matches(needle, b))
            {
                return Err(AccountCredential::reflected());
            }
        }
        Ok(())
    }
}

impl Cursor {
    fn complete(&self, needle: &Needle) -> bool {
        needle.header_len > 0 && self.standalone == Some(needle.bytes.len() - needle.header_len - 1)
    }

    fn matches(&mut self, needle: &Needle, byte: u8) -> bool {
        let header = needle.header_len;
        if header > 0 {
            if self.json.is_none() && !byte.is_ascii_whitespace() {
                self.json = Some(matches!(byte, b'{' | b'[' | b'"'));
                self.standalone = Some(0);
            }
            if byte == b'"' && self.json == Some(true) {
                if self.complete(needle) {
                    return true;
                }
                self.standalone = Some(0);
            } else if let Some(pos) = self.standalone {
                let key = &needle.bytes[header + 1..];
                if key.get(pos) == Some(&byte) {
                    self.standalone = Some(pos + 1);
                } else if !byte.is_ascii_whitespace() || (pos != 0 && pos != key.len()) {
                    self.standalone = None;
                }
            }
            if byte.is_ascii_whitespace() && (self.matched == header || self.matched == header + 1)
            {
                return false;
            }
        }
        loop {
            let b = if self.matched < header {
                byte.to_ascii_lowercase()
            } else {
                byte
            };
            if needle.bytes[self.matched] == b {
                self.matched += 1;
                return self.matched == needle.bytes.len();
            }
            if self.matched == 0 {
                return false;
            }
            self.matched = needle.fallback[self.matched - 1];
        }
    }
}

impl Escape {
    // 鉴权值只允许可见 ASCII，其余转义均为分隔符。
    fn feed(&mut self, byte: u8) -> Option<u8> {
        match std::mem::take(self) {
            Self::Plain if byte == b'\\' => *self = Self::Slash,
            Self::Plain => return Some(byte),
            Self::Slash if byte == b'u' => *self = Self::Unicode(0, 0),
            Self::Slash => {
                return Some(match byte {
                    b'"' | b'\\' | b'/' => byte,
                    b'n' | b'r' | b't' => b' ',
                    _ => 0,
                })
            }
            Self::Unicode(value, n) => {
                let Some(digit) = (byte as char).to_digit(16) else {
                    if byte == b'\\' {
                        *self = Self::Slash;
                    }
                    return Some(0);
                };
                let value = (value << 4) | digit as u16;
                if n == 3 {
                    return Some(u8::try_from(value).unwrap_or(0));
                }
                *self = Self::Unicode(value, n + 1);
            }
        }
        None
    }
}
