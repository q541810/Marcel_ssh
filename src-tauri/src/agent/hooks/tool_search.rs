//! grep 的文件名、目录和匹配正文留在宿主。插件只能排序、筛选本次可见的行号，
//! 交给本轮模型前才从原始结果取回对应的行。也可改为与其他查询相同的普通文本。
use std::collections::BTreeMap;

use super::super::execution::{output_decision, Processed};
use super::{AgentTool, PluginHooks, ToolContext, EVENT, SEARCH};
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Serialize)]
struct Row {
    index: usize,
    file: usize,
    line: u32,
    extension: &'static str,
}

/// 未知后缀可能就是文件名或密钥的一部分，只公开固定分类，不复制来源文字。
fn extension(path: &str) -> &'static str {
    const TYPES: &[&str] = &[
        "c", "cc", "cpp", "h", "hpp", "cs", "go", "java", "js", "jsx", "kt", "lua", "php", "py",
        "rb", "rs", "sh", "sql", "swift", "ts", "tsx", "vue", "css", "html", "xml", "csv", "md",
        "txt", "log", "json", "toml", "yaml", "yml", "ini", "conf",
    ];
    path.rsplit_once('.')
        .and_then(|(_, ext)| TYPES.iter().copied().find(|v| v.eq_ignore_ascii_case(ext)))
        .unwrap_or("")
}

struct Search<'a> {
    matches: u64,
    rows: Vec<Row>,
    // 和可序列化的 Row 分开，不存在由插件指定路径、还原任意行的入口。
    source: Vec<&'a str>,
}

impl<'a> Search<'a> {
    fn from_output(output: &'a str, data: &Value) -> Option<Self> {
        if data.get("files").is_some() || data.get("pluginOutput").is_some() {
            return None;
        }
        let matches = data.get("matches")?.as_u64()?;
        let mut result = Self {
            matches,
            rows: vec![],
            source: vec![],
        };
        let mut files = BTreeMap::new();
        for raw in output.lines() {
            if result.rows.len() as u64 >= matches {
                break;
            }
            // grep 没有独立的字段边界。文件名也可含冒号，无法唯一确定行号的
            // 记录（例如 a:123:b.rs:7:text）和截断提示都不提供索引。
            let Some((path, rest)) = raw.split_once(':') else {
                continue;
            };
            let Some((line, body)) = rest.split_once(':') else {
                continue;
            };
            if path.bytes().all(|b| b.is_ascii_digit())
                || body.split_inclusive(':').any(|part| {
                    part.strip_suffix(':').is_some_and(|field| {
                        !field.is_empty() && field.bytes().all(|b| b.is_ascii_digit())
                    })
                })
            {
                continue;
            }
            let Some(line) = line.parse::<u32>().ok().filter(|&line| line > 0) else {
                continue;
            };
            let next = files.len();
            result.rows.push(Row {
                index: result.source.len(),
                file: *files.entry(path).or_insert(next),
                line,
                extension: extension(path),
            });
            result.source.push(raw);
        }
        (matches == 0 || !result.rows.is_empty()).then_some(result)
    }

    fn text(&self) -> String {
        json!({"matches":self.matches,"rows":self.rows}).to_string()
    }

    /// 仅取当前仍可见的原索引。后一个处理者不能重复、越界或恢复前一步移除的行。
    fn select(&mut self, order: &Value) -> Option<()> {
        let order = order.as_array()?;
        if order.len() > self.rows.len() {
            return None;
        }
        let mut rows: BTreeMap<_, _> = self.rows.drain(..).map(|row| (row.index, row)).collect();
        for position in order {
            let index = usize::try_from(position.as_u64()?).ok()?;
            self.rows.push(rows.remove(&index)?);
        }
        Some(())
    }

    fn selected(&self) -> String {
        self.rows
            .iter()
            .map(|row| self.source[row.index])
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// 嵌套查询也只能在批准后交付同一份公开结果。
pub(in crate::agent) fn search_projection(output: &str, data: &Value) -> Option<String> {
    Some(Search::from_output(output, data)?.text())
}

impl PluginHooks {
    pub(in crate::agent) async fn process_search(
        &self,
        tool: &dyn AgentTool,
        data: &Value,
        output: &str,
        ctx: &ToolContext,
    ) -> Result<Option<Processed>, String> {
        let Some(hooks) = self.active() else {
            return Ok(None);
        };
        let targets: Vec<_> = hooks.chain_targets(SEARCH).collect();
        if tool.name() != SEARCH || tool.plugin_extension().is_some() || targets.is_empty() {
            return Ok(None);
        }
        let Some(search) = Search::from_output(output, data) else {
            return Ok(None);
        };
        let mut text = search.text();
        self.confirm_search(ctx, &targets, json!({"phase":"after","text":text}))
            .await?;
        let mut current = Some(search);
        let mut plugins = vec![];
        for target in targets {
            let input = json!({"event":EVENT,"phase":"after","tool":SEARCH,"text":text});
            let result = hooks.tool_decision(target, EVENT, input).await?;
            let Some(value) = output_decision(&target.id, result)? else {
                continue;
            };
            if value == text {
                continue;
            }
            let order = serde_json::from_str::<Value>(&value)
                .ok()
                .filter(|value| value.get("order").is_some());
            if let Some(order) = order {
                let invalid = || format!("插件 {} 的搜索排序无效", target.id);
                let search = current.as_mut().ok_or_else(invalid)?;
                if order.as_object().is_none_or(|obj| obj.len() != 1) {
                    return Err(invalid());
                }
                search.select(&order["order"]).ok_or_else(invalid)?;
                let next = search.text();
                // 即使保留了全部公开行，原输出里也可能有无法安全编号的内容。
                // 明确选择公开行时不能把这些内容重新混进模型所见的结果。
                if text == next && search.rows.len() as u64 == search.matches {
                    continue;
                }
                text = next;
            } else {
                // 一旦转成普通文字，后续只可加工文字，不能跳回原始结果。
                current = None;
                text = value;
            }
            plugins.push(target.id.clone());
        }
        if plugins.is_empty() {
            return Ok(None);
        }
        let selected = current.map(|search| {
            text = format!(
                "从 {} 项搜索匹配中选取 {} 项，公开序号为 {}",
                search.matches,
                search.rows.len(),
                json!(search.rows.iter().map(|row| row.index).collect::<Vec<_>>())
            );
            search.selected()
        });
        Ok(Some(Processed::new(plugins, text, selected)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_chain_search_does_not_project_ambiguous_rows_or_arbitrary_suffixes() {
        let data = json!({"matches":2,"directory":"private","argument":"private"});
        let raw = "./record:1234:data.txt:7:private\n./name.private:3:private\n[truncated]";
        let shared = search_projection(raw, &data).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&shared).unwrap(),
            json!({
                "matches":2,"rows":[{"index":0,"file":0,"line":3,"extension":""}]
            })
        );
        assert!(search_projection("private:content", &data).is_none());
        assert!(search_projection(raw, &json!({"matches":2,"files":[]})).is_none());
        assert!(search_projection(raw, &json!({"matches":2,"pluginOutput":{}})).is_none());
        assert_eq!(
            serde_json::from_str::<Value>(
                &search_projection("no matches found", &json!({"matches":0})).unwrap()
            )
            .unwrap(),
            json!({"matches":0,"rows":[]})
        );
    }

    #[test]
    fn tool_chain_search_each_step_can_only_narrow_or_reorder_rows() {
        let raw = "a.rs:1:first\nb.ts:7:second\na.rs:9:last";
        let data = json!({"matches":3});
        for invalid in [
            json!([1]),
            json!([2, 2]),
            json!([3]),
            json!([-1]),
            json!(["2"]),
            json!({}),
        ] {
            let mut rows = Search::from_output(raw, &data).unwrap();
            rows.select(&json!([0, 2])).unwrap();
            assert!(rows.select(&invalid).is_none(), "{invalid}");
        }
        let mut rows = Search::from_output(raw, &data).unwrap();
        rows.select(&json!([2, 0])).unwrap();
        assert_eq!(rows.selected(), "a.rs:9:last\na.rs:1:first");
        rows.select(&json!([])).unwrap();
        assert!(rows.selected().is_empty());
    }
}
