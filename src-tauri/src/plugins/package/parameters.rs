//! 工具和插件间服务向调用方公布的 schema 与宿主真正校验的规则必须一致。
//! 只接受这里实现的 JSON Schema 子集。模型调用时不拉取外部文档、不展开引用。
use std::{cmp::Ordering, collections::HashSet, fmt};

use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

use super::{invalid, safe_text, PluginTool, MAX_BUFFER_BYTES};

/// Value 默认以后一个同名字段为准，工具签名和插件回包不能有两种解释。
struct Unique;

pub(in crate::plugins) fn read<'de, D: Deserializer<'de>>(de: D) -> Result<Value, D::Error> {
    de.deserialize_any(Unique)
}

impl<'de> DeserializeSeed<'de> for Unique {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, de: D) -> Result<Value, D::Error> {
        read(de)
    }
}

impl<'de> Visitor<'de> for Unique {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON with unique object keys")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(Unique)? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut object = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.insert(key, map.next_value_seed(Unique)?).is_some() {
                return Err(A::Error::custom("duplicate JSON object key"));
            }
        }
        Ok(Value::Object(object))
    }
}

pub(super) fn check(schema: &Value) -> super::Result<()> {
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        return Err(invalid("插件输入与返回规则须声明 type 为 object"));
    }
    check_node(schema)
}

fn valid_type(name: &str) -> bool {
    matches!(
        name,
        "object" | "array" | "string" | "integer" | "number" | "boolean" | "null"
    )
}

fn unique_strings(list: &[Value], check: fn(&str) -> bool) -> bool {
    let mut seen = HashSet::new();
    list.iter()
        .all(|v| v.as_str().is_some_and(|s| check(s) && seen.insert(s)))
}

fn check_node(schema: &Value) -> super::Result<()> {
    let Some(node) = schema.as_object() else {
        if schema.is_boolean() {
            return Ok(());
        }
        return Err(invalid("子规则须为对象或布尔值"));
    };
    for (key, rule) in node {
        let valid = match key.as_str() {
            "type" => {
                rule.as_str().is_some_and(valid_type)
                    || rule
                        .as_array()
                        .is_some_and(|types| !types.is_empty() && unique_strings(types, valid_type))
            }
            "properties" => {
                let Some(fields) = rule.as_object() else {
                    return Err(invalid("properties 须为对象"));
                };
                for child in fields.values() {
                    check_node(child)?;
                }
                true
            }
            "required" => rule
                .as_array()
                .is_some_and(|list| unique_strings(list, |_| true)),
            "additionalProperties" | "items" | "not" => {
                check_node(rule)?;
                true
            }
            "allOf" | "anyOf" | "oneOf" => {
                let Some(list) = rule.as_array() else {
                    return Err(invalid("组合规则须为非空数组"));
                };
                for child in list {
                    check_node(child)?;
                }
                !list.is_empty()
            }
            "enum" => rule.as_array().is_some_and(|list| !list.is_empty()),
            "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" => rule.is_number(),
            "minLength" | "maxLength" | "minItems" | "maxItems" | "minProperties"
            | "maxProperties" => rule.is_u64(),
            "title" | "description" | "format" => rule.as_str().is_some_and(|s| safe_text(s, true)),
            "examples" => rule.is_array(),
            "const" | "default" => true,
            "$ref" | "$defs" | "definitions" => {
                return Err(invalid("插件校验规则暂不支持引用，请直接展开定义"))
            }
            _ => return Err(invalid("插件声明含有当前接口不支持的校验规则")),
        };
        if !valid {
            return Err(invalid(&format!("插件校验规则 {key} 的声明无效")));
        }
    }
    Ok(())
}

// 保留 JSON 整数精度，不能把 2^53 以上相邻的整数转为同一个 f64。
fn integer(v: &Value) -> Option<i128> {
    v.as_i64()
        .map(i128::from)
        .or_else(|| v.as_u64().map(i128::from))
        .or_else(|| {
            v.as_f64()
                .filter(|f| f.fract() == 0. && f.abs() <= u64::MAX as f64)
                .map(|f| f as i128)
        })
}

fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    match (integer(a), integer(b)) {
        (Some(a), Some(b)) => Some(a.cmp(&b)),
        _ => a.as_f64()?.partial_cmp(&b.as_f64()?),
    }
}

fn type_matches(rule: &Value, value: &Value) -> bool {
    match rule.as_str() {
        Some("object") => value.is_object(),
        Some("array") => value.is_array(),
        Some("string") => value.is_string(),
        Some("integer") => value.as_f64().is_some_and(|n| n.fract() == 0.),
        Some("number") => value.is_number(),
        Some("boolean") => value.is_boolean(),
        Some("null") => value.is_null(),
        _ => false,
    }
}

struct Check {
    // 阻止一个很大的数组逐项遍历一个很长的枚举或组合规则，把宿主线程卡死。
    remaining: usize,
}

impl Check {
    fn spend(&mut self, work: usize) -> bool {
        self.remaining = self.remaining.saturating_sub(work);
        self.remaining != 0
    }

    fn equal(&mut self, a: &Value, b: &Value) -> bool {
        if !self.spend(1) {
            return false;
        }
        match (a, b) {
            (Value::Number(_), Value::Number(_)) => compare(a, b) == Some(Ordering::Equal),
            (Value::Array(a), Value::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| self.equal(a, b))
            }
            (Value::Object(a), Value::Object(b)) => {
                a.len() == b.len()
                    && a.iter().all(|(k, a)| {
                        self.spend(k.len()) && b.get(k).is_some_and(|b| self.equal(a, b))
                    })
            }
            (Value::String(a), Value::String(b)) => {
                a.len() == b.len() && self.spend(a.len()) && a == b
            }
            _ => a == b,
        }
    }

    fn accepts(&mut self, schema: &Value, value: &Value) -> bool {
        if !self.spend(1) {
            return false;
        }
        let Some(node) = schema.as_object() else {
            return schema == true;
        };
        if let Some(types) = node.get("type") {
            if !type_matches(types, value)
                && !types
                    .as_array()
                    .is_some_and(|ts| ts.iter().any(|t| type_matches(t, value)))
            {
                return false;
            }
        }
        if let Some(object) = value.as_object() {
            if !length_matches(node, object.len(), "minProperties", "maxProperties") {
                return false;
            }
            if let Some(required) = node.get("required").and_then(Value::as_array) {
                if !required.iter().all(|k| {
                    k.as_str()
                        .is_some_and(|k| self.spend(k.len() + 1) && object.contains_key(k))
                }) {
                    return false;
                }
            }
            let fields = node.get("properties").and_then(Value::as_object);
            let extra = node.get("additionalProperties");
            if (fields.is_some() || extra.is_some())
                && !object.iter().all(|(key, value)| {
                    self.spend(key.len() + 1)
                        && fields
                            .and_then(|f| f.get(key))
                            .or(extra)
                            .is_none_or(|s| self.accepts(s, value))
                })
            {
                return false;
            }
        }
        if let Some(items) = value.as_array() {
            if !length_matches(node, items.len(), "minItems", "maxItems")
                || node
                    .get("items")
                    .is_some_and(|s| !items.iter().all(|v| self.accepts(s, v)))
            {
                return false;
            }
        }
        if let Some(s) = value.as_str() {
            if (node.contains_key("minLength") || node.contains_key("maxLength"))
                && (!self.spend(s.len())
                    || !length_matches(node, s.chars().count(), "minLength", "maxLength"))
            {
                return false;
            }
        }
        if value.is_number()
            && (node
                .get("minimum")
                .is_some_and(|v| compare(value, v) == Some(Ordering::Less))
                || node
                    .get("maximum")
                    .is_some_and(|v| compare(value, v) == Some(Ordering::Greater))
                || node
                    .get("exclusiveMinimum")
                    .is_some_and(|v| compare(value, v) != Some(Ordering::Greater))
                || node
                    .get("exclusiveMaximum")
                    .is_some_and(|v| compare(value, v) != Some(Ordering::Less)))
        {
            return false;
        }
        for (key, rule) in node {
            let ok = match key.as_str() {
                "const" => self.equal(rule, value),
                "enum" => rule
                    .as_array()
                    .is_some_and(|vs| vs.iter().any(|v| self.equal(v, value))),
                "not" => !self.accepts(rule, value),
                "oneOf" => rule.as_array().is_some_and(|rs| {
                    rs.iter().filter(|s| self.accepts(s, value)).take(2).count() == 1
                }),
                "anyOf" => rule
                    .as_array()
                    .is_some_and(|rs| rs.iter().any(|s| self.accepts(s, value))),
                "allOf" => rule
                    .as_array()
                    .is_some_and(|rs| rs.iter().all(|s| self.accepts(s, value))),
                _ => true, // 以上单独处理了各类型的约束，注解不参与匹配。
            };
            if !ok || self.remaining == 0 {
                return false;
            }
        }
        true
    }
}

fn length_matches(node: &Map<String, Value>, len: usize, min: &str, max: &str) -> bool {
    node.get(min)
        .is_none_or(|v| v.as_u64().is_some_and(|n| len as u64 >= n))
        && node
            .get(max)
            .is_none_or(|v| v.as_u64().is_some_and(|n| len as u64 <= n))
}

impl PluginTool {
    pub fn validate_arguments(&self, params: &Value) -> Result<(), String> {
        validate(Some(&self.parameters), params, "插件工具参数")
    }
}

/// 内置工具在反序列化时可能忽略未知字段。替换实现只能收到宿主已公开的参数。
pub(crate) fn validate_builtin_arguments(schema: &Value, arguments: &Value) -> Result<(), String> {
    let Some(fields) = schema.get("properties").and_then(Value::as_object) else {
        return Err("内置工具缺少参数声明".into());
    };
    if arguments
        .as_object()
        .is_some_and(|args| args.keys().any(|key| !fields.contains_key(key)))
    {
        return Err("不能向替换插件传递未声明的工具参数".into());
    }
    check(schema).map_err(|_| "内置工具的参数规则不支持插件替换".to_string())?;
    validate(Some(schema), arguments, "内置工具参数")
}

/// 仅将宿主给出的上下文写入错误，避免在审批和回执中泄漏输入。
pub(super) fn validate(
    schema: Option<&Value>,
    value: &Value,
    field: &'static str,
) -> Result<(), String> {
    let mut check = Check {
        remaining: MAX_BUFFER_BYTES * 16,
    };
    if value.is_object() && schema.is_none_or(|s| check.accepts(s, value)) && check.remaining != 0 {
        Ok(())
    } else if check.remaining == 0 {
        Err(format!("{field}校验过于复杂，请简化参数或规则"))
    } else {
        Err(format!("{field}不符合声明，请检查必填项、类型和取值范围"))
    }
}
