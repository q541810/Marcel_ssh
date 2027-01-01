//! 数据节点只展示值，不能在动态结果中嵌套按钮、宿主操作或可执行模板。
use super::{identifier, invalid, label, safe_text, valid_pointer, HashSet, Result, Value};

fn cell(value: &Value) -> bool {
    match value {
        Value::String(text) => safe_text(text, true),
        Value::Number(number) => number.as_f64().is_some_and(f64::is_finite),
        Value::Bool(_) | Value::Null => true,
        _ => false,
    }
}

fn valid_rows(rows: &[Value], kind: &str) -> bool {
    let mut stack = vec![rows];
    while let Some(level) = stack.pop() {
        for row in level {
            match kind {
                "table" => {
                    if !row.as_object().is_some_and(|map| map.values().all(cell)) {
                        return false;
                    }
                    continue;
                }
                "chart" if row.is_number() && cell(row) => continue,
                "list" | "tree" if row.as_str().is_some_and(label) => continue,
                _ => {}
            }
            if !row["label"].as_str().is_some_and(label)
                || !row.as_object().is_some_and(|map| {
                    map.keys().all(|key| match key.as_str() {
                        "label" | "value" => true,
                        "detail" => kind != "chart",
                        "children" => kind == "tree",
                        _ => false,
                    })
                })
            {
                return false;
            }
            if kind == "chart" {
                if !row["value"].is_number() || !cell(&row["value"]) {
                    return false;
                }
                continue;
            }
            if !row.get("detail").is_none_or(cell) || !row.get("value").is_none_or(cell) {
                return false;
            }
            if let Some(children) = row.get("children") {
                let Some(items) = children.as_array().filter(|_| kind == "tree") else {
                    return false;
                };
                stack.push(items);
            }
        }
    }
    true
}

fn columns(node: &Value) -> bool {
    let mut keys = HashSet::new();
    node["columns"].as_array().is_some_and(|columns| {
        !columns.is_empty()
            && columns.iter().all(|column| {
                column.as_object().is_some_and(|m| m.len() == 2)
                    && column["key"]
                        .as_str()
                        .is_some_and(|s| label(s) && keys.insert(s))
                    && column["label"].as_str().is_some_and(label)
            })
            && node
                .get("selectKey")
                .is_none_or(|key| key.as_str().is_some_and(|s| keys.contains(s)))
    })
}

pub(super) fn validate(node: &Value, kind: &str) -> Result<&'static [&'static str]> {
    if !node
        .get("path")
        .is_none_or(|v| v.as_str().is_some_and(valid_pointer))
    {
        return Err(invalid("控件的 path 须为 JSON Pointer"));
    }
    if kind == "store" {
        if !node["key"].as_str().is_some_and(identifier) {
            return Err(invalid("请在 store 节点的 key 中填写结构化状态标识"));
        }
        return Ok(&["label", "key", "path"]);
    }
    if node["from"] == "store" {
        if !node["store"].as_str().is_some_and(identifier) {
            return Err(invalid("从结构化状态读取数据时请用 store 指定状态标识"));
        }
    } else if node.get("store").is_some() {
        return Err(invalid("只有 from 为 store 的数据控件可指定 store"));
    }
    if let Some(from) = node.get("from") {
        if !matches!(from.as_str(), Some("source" | "store"))
            || ["data", "channel", "field", "selectKey"]
                .iter()
                .any(|key| node.get(*key).is_some())
        {
            return Err(invalid(
                "from 只支持 source 和 store，限原位展示，不能指定其他来源或填入表单",
            ));
        }
    }
    if let Some(data) = node.get("data") {
        if node.get("channel").is_some()
            || node.get("path").is_some()
            || !data.as_array().is_some_and(|rows| valid_rows(rows, kind))
        {
            return Err(invalid(
                "请检查控件的 data 数组，固定数据不与 path 或 channel 混用",
            ));
        }
    }
    if !node
        .get("channel")
        .is_none_or(|v| v.as_str().is_some_and(identifier))
        || !node
            .get("field")
            .is_none_or(|v| v.as_str().is_some_and(identifier))
    {
        return Err(invalid("请检查控件的 channel 或 field 标识"));
    }
    if node.get("channel").is_some() && node.get("field").is_some() {
        return Err(invalid("共享结果只用于展示，不能写入其他表单"));
    }
    match kind {
        "chart" => {
            if !matches!(node["variant"].as_str(), Some("line" | "bar")) {
                return Err(invalid("图表的 variant 请选择 line 或 bar"));
            }
            Ok(&[
                "label", "data", "path", "channel", "from", "store", "variant",
            ])
        }
        "table" => {
            if !columns(node) || node.get("field").is_some() != node.get("selectKey").is_some() {
                return Err(invalid(
                    "请为表格声明不重复的列，需填入输入框时同时指定 field 和对应列 selectKey",
                ));
            }
            Ok(&[
                "label",
                "data",
                "path",
                "channel",
                "from",
                "store",
                "columns",
                "field",
                "selectKey",
            ])
        }
        _ => Ok(&["label", "data", "path", "channel", "from", "store", "field"]),
    }
}
