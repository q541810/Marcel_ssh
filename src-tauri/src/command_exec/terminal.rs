//! 只供经审批的终端命令使用。原文不会成为命令结果、日志、事件或插件输入。
use serde::de::{Error, IgnoredAny, MapAccess, Visitor};
use serde_json::value::RawValue;
use std::collections::{BTreeMap, HashSet};
use zeroize::Zeroizing;

use super::executor::OutputSink;

// 仅供 JSON 指标。溢出后继续排空 SSH 通道，绝不解析截断内容。
const LIMIT: usize = 64 * 1024;

pub(super) struct TerminalMetrics<'a> {
    fields: &'a [String],
    body: Option<Zeroizing<String>>,
}

impl<'a> TerminalMetrics<'a> {
    pub(super) fn new(fields: &'a [String]) -> Self {
        Self {
            fields,
            body: (!fields.is_empty()).then(|| Zeroizing::new(String::with_capacity(LIMIT))),
        }
    }
}

impl OutputSink for TerminalMetrics<'_> {
    type Output = String;
    // stderr 可能与 stdout 的数字交错，不能从拼接后的文本生成监控数据。
    const INCLUDE_STDERR: bool = false;

    fn push(&mut self, chunk: &str) {
        if let Some(body) = &mut self.body {
            if body.len().saturating_add(chunk.len()) > LIMIT {
                self.body = None;
            } else {
                body.push_str(chunk);
            }
        }
    }

    fn finish(self) -> String {
        use serde::Deserializer;
        let Some(body) = self.body else {
            return String::new();
        };
        let mut json = serde_json::Deserializer::from_str(&body);
        match json.deserialize_map(Fields(self.fields)) {
            Ok(values) if json.end().is_ok() => values,
            _ => String::new(),
        }
    }
}

struct Fields<'a>(&'a [String]);

impl<'de> Visitor<'de> for Fields<'_> {
    type Value = String;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JSON 指标对象")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<String, M::Error> {
        let mut selected = BTreeMap::new();
        let fields: HashSet<&str> = self.0.iter().map(String::as_str).collect();
        while let Some(key) = map.next_key::<String>()? {
            let key = Zeroizing::new(key);
            let Some(field) = fields.get(key.as_str()) else {
                map.next_value::<IgnoredAny>()?;
                continue;
            };
            // 不接受字符串、嵌套对象、重复字段，拒绝时不把原文拼入错误。
            let value = map.next_value::<&RawValue>()?;
            let scalar = matches!(value.get(), "true" | "false")
                || serde_json::from_str::<f64>(value.get()).is_ok_and(f64::is_finite);
            if !scalar || selected.insert(*field, value).is_some() {
                return Err(M::Error::custom("指标无效"));
            }
        }
        if selected.len() != self.0.len() {
            return Err(M::Error::custom("缺少指标"));
        }
        serde_json::to_string(&selected).map_err(M::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_only_collects_confirmed_scalars_without_forwarding_text() {
        let fields = ["load".into(), "ready".into()];
        let mut collector = TerminalMetrics::new(&fields);
        collector.push(r#"{"load":0.4,"token":"private","#);
        collector.push(r#""ready":true,"extra":37}"#);
        assert_eq!(collector.finish(), r#"{"load":0.4,"ready":true}"#);
        for bad in [
            r#"{"load":"private","ready":true}"#,
            r#"{"load":2}"#,
            r#"{"load":5,"ready":false} unexpected"#,
            r#"{"load":5,"ready":false,"load":8}"#,
            r#"{"load":{},"ready":true}"#,
            "null",
            "",
        ] {
            let mut output = TerminalMetrics::new(&fields);
            output.push(bad);
            assert_eq!(output.finish(), "");
        }
        let mut overflow = TerminalMetrics::new(&fields);
        overflow.push(&" ".repeat(LIMIT));
        overflow.push(r#"{"load":0.4,"ready":true}"#);
        assert!(overflow.body.is_none());
        assert!(TerminalMetrics::new(&[]).body.is_none());
    }
}
