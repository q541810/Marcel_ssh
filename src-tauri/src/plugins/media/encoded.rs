//! 解析服务返回的 JSON 指针。只遍历目标分支，不把整个响应或每个数组元素展开成 Value。
use std::borrow::Cow;
use std::fmt;
use std::io::{BufWriter, Read, Write};

use base64::{engine::general_purpose::STANDARD, read::DecoderReader};
use serde::de::{DeserializeSeed, Error, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use tokio::sync::watch;
use zeroize::Zeroizing;

use super::{active, bad_base64, bad_step, quota, EchoGuard, PluginError, Result};
use crate::plugins::AccountCredential;

// 手机端限制的是解压后的整个 JSON。二进制响应不需要驻留在内存中，不受此限制。
pub(super) const MAX_JSON: usize = 16 * 1024 * 1024;

pub(super) fn too_large() -> PluginError {
    PluginError::Limit(format!(
        "插件的 Base64 服务响应超过 {} MiB，请改用原始二进制传输",
        MAX_JSON / 1024 / 1024
    ))
}

pub(super) fn check_pointer(path: &str) -> Result<()> {
    if !path.is_empty() && !path.starts_with('/') {
        return Err(bad_step());
    }
    let mut bytes = path.bytes();
    while let Some(ch) = bytes.next() {
        if ch == b'~' && !matches!(bytes.next(), Some(b'0' | b'1')) {
            return Err(bad_step());
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct Text<'a>(#[serde(borrow)] Cow<'a, str>);

struct Pointer<'a>(&'a str);

impl<'de> DeserializeSeed<'de> for Pointer<'_> {
    type Value = Cow<'de, str>;

    fn deserialize<D: Deserializer<'de>>(
        self,
        de: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        if self.0.is_empty() {
            return Text::deserialize(de).map(|Text(text)| text);
        }
        // RFC 6901 的 ~01 表示字面量 ~1，必须最后再解 ~0。
        let segment = &self.0[1..];
        let end = segment.find('/').unwrap_or(segment.len());
        let (token, rest) = segment.split_at(end);
        let token = if token.contains('~') {
            Cow::Owned(token.replace("~1", "/").replace("~0", "~"))
        } else {
            Cow::Borrowed(token)
        };
        de.deserialize_any(Find { token, rest })
    }
}

struct Find<'a> {
    token: Cow<'a, str>,
    rest: &'a str,
}

impl<'de> Visitor<'de> for Find<'_> {
    type Value = Cow<'de, str>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON 对象或数组")
    }

    fn visit_map<M: MapAccess<'de>>(
        self,
        mut map: M,
    ) -> std::result::Result<Self::Value, M::Error> {
        let mut value = None;
        while let Some(Text(key)) = map.next_key::<Text>()? {
            if key == self.token {
                if value.is_some() {
                    return Err(M::Error::custom("目标字段重复"));
                }
                value = Some(map.next_value_seed(Pointer(self.rest))?);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        value.ok_or_else(|| M::Error::custom("目标字段缺失"))
    }

    fn visit_seq<S: SeqAccess<'de>>(
        self,
        mut seq: S,
    ) -> std::result::Result<Self::Value, S::Error> {
        let invalid = || S::Error::custom("数组下标无效");
        if self.token.starts_with('+') || (self.token.len() > 1 && self.token.starts_with('0')) {
            return Err(invalid());
        }
        let index = self.token.parse::<usize>().map_err(|_| invalid())?;
        for _ in 0..index {
            seq.next_element::<IgnoredAny>()?.ok_or_else(invalid)?;
        }
        let value = seq
            .next_element_seed(Pointer(self.rest))?
            .ok_or_else(invalid)?;
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(value)
    }
}

fn invalid_json() -> PluginError {
    PluginError::Runtime("无法按 base64Path 从插件服务的 JSON 响应读取文件".into())
}

pub(super) fn decode(
    bytes: &[u8],
    path: &str,
    file: impl Write,
    mut remaining: u64,
    credential: Option<&AccountCredential>,
    cancel: &watch::Receiver<bool>,
) -> Result<()> {
    active(cancel)?;
    check_pointer(path)?;
    if let Some(credential) = credential {
        let raw: &RawValue = serde_json::from_slice(bytes).map_err(|_| invalid_json())?;
        credential.check_body(raw)?;
        active(cancel)?;
    }
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let text = Pointer(path)
        .deserialize(&mut de)
        .map_err(|_| invalid_json())?;
    de.end().map_err(|_| invalid_json())?;
    drop(de);
    let mut data = DecoderReader::new(text.as_bytes(), &STANDARD);
    let mut buf = Zeroizing::new(vec![0u8; 8192]);
    let mut file = BufWriter::with_capacity(64 * 1024, file);
    let mut guard = EchoGuard::new(credential);
    loop {
        active(cancel)?;
        let n = data.read(&mut buf).map_err(|_| bad_base64())?;
        if n == 0 {
            break;
        }
        remaining = remaining.checked_sub(n as u64).ok_or_else(quota)?;
        guard.check(&buf[..n])?;
        file.write_all(&buf[..n])
            .map_err(|_| PluginError::Storage)?;
    }
    guard.finish()?;
    file.flush().map_err(|_| PluginError::Storage)
}
