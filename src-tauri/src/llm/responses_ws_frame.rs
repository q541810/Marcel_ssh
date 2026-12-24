//! 在最终的 Responses 请求上核对前缀。连接只保存摘要，不长期保留对话或图片。
use serde::Serialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub(super) type Key = [u8; 32];

pub(super) fn digest(value: impl Serialize) -> Key {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, &value).expect("JSON value");
    hash.finalize().into()
}

fn extend(hash: &mut Sha256, items: &[Value]) {
    for item in items {
        serde_json::to_writer(&mut *hash, item).expect("JSON item");
        hash.update(b"\n");
    }
}

pub(super) struct Previous {
    id: String,
    len: usize,
    prefix: Key,
    options: Key,
    catalog: Option<Vec<Key>>,
}

pub(super) struct Frame {
    pub payload: String,
    pub delta: bool,
    pub declaration: bool,
    pub sent_reasoning: bool,
    pub count: usize,
    hash: Sha256,
    len: usize,
    options: Key,
    catalog: Option<Vec<Key>>,
}

// 使用借用切片编码新增 input，大图和未变化的历史不额外复制。
#[derive(Serialize)]
struct Create<'a> {
    #[serde(flatten)]
    options: &'a Map<String, Value>,
    input: Vec<&'a Value>,
}

pub(super) fn eligible(body: &Value) -> bool {
    body["stream"] == true
        && body["store"] == false
        && body["input"].is_array()
        && body["prompt_cache_key"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        && [
            "type",
            "previous_response_id",
            "conversation",
            "generate",
            "stream_id",
            "stream_options",
        ]
        .iter()
        .all(|k| body.get(*k).is_none())
        && (body.get("background").is_none() || body["background"] == false)
}

const FLAG: &str = "ws_request_header_x_openai_internal_codex_responses_lite";

/// 既有函数必须完整且顺序不变。允许按目录排序插入新函数。
fn additions(previous: &[Key], current: &[Key]) -> bool {
    let mut it = current.iter();
    previous.iter().all(|old| it.any(|now| now == old))
}

fn lite_catalog(body: &Value) -> Option<&[Value]> {
    let tools = body["tools"].as_array()?;
    if tools.is_empty()
        || body.get("tool_choice").is_some_and(|v| v != "auto")
        || body.get("parallel_tool_calls").is_some_and(|v| v != false)
        || ["reasoning", "client_metadata"]
            .iter()
            .any(|k| body.get(*k).is_some_and(|v| !v.is_object()))
        || body["reasoning"]
            .get("context")
            .is_some_and(|v| v != "all_turns")
        || body["client_metadata"]
            .get(FLAG)
            .is_some_and(|v| v != "true")
        || body["input"]
            .as_array()?
            .iter()
            .any(|i| i["type"] == "additional_tools")
    {
        return None;
    }
    let mut names = HashSet::new();
    for tool in tools {
        let name = tool["name"].as_str()?;
        if name.trim().is_empty()
            || !names.insert(name)
            || tool["type"] != "function"
            || tool.get("namespace").is_some()
            || tool["defer_loading"] == true
        {
            return None;
        }
    }
    Some(tools)
}

impl Frame {
    /// 调用方已检查 eligible，HTTP 原始请求始终不变。
    pub fn prepare(body: &Value, previous: Option<&Previous>, lite: bool, warmup: bool) -> Self {
        let input = body["input"].as_array().unwrap();
        let tools = if lite { lite_catalog(body) } else { None };
        let catalog = tools.map(|ts| ts.iter().map(digest).collect::<Vec<_>>());
        let mut options: Map<String, Value> = body
            .as_object()
            .unwrap()
            .iter()
            .filter(|(k, _)| {
                !(matches!(k.as_str(), "input" | "stream" | "background")
                    || tools.is_some() && *k == "tools")
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if tools.is_some() {
            options.insert("parallel_tool_calls".into(), json!(false));
            options.entry("reasoning").or_insert_with(|| json!({}))["context"] = json!("all_turns");
            options
                .entry("client_metadata")
                .or_insert_with(|| json!({}))[FLAG] = json!("true");
        }
        let signature = digest(&options);
        let mut hash = Sha256::new();
        let boundary = previous.map_or(0, |p| p.len.min(input.len()));
        extend(&mut hash, &input[..boundary]);
        let anchor = previous.filter(|p| {
            !warmup
                && p.len == boundary
                && p.options == signature
                && p.prefix == <Key>::from(hash.clone().finalize())
                && match (&p.catalog, &catalog) {
                    (None, None) => true,
                    (Some(old), Some(new)) => additions(old, new),
                    _ => false,
                }
        });
        extend(&mut hash, &input[boundary..]);
        let tail = &input[anchor.map_or(0, |a| a.len)..];
        let mut items = Vec::new();
        let declaration;
        if let (Some(tools), Some(keys)) = (tools, &catalog) {
            let known: HashSet<_> = anchor
                .and_then(|p| p.catalog.as_ref())
                .into_iter()
                .flatten()
                .collect();
            let added: Vec<_> = tools
                .iter()
                .zip(keys)
                .filter(|(_, k)| !known.contains(k))
                .map(|(t, _)| t)
                .collect();
            if !added.is_empty() {
                declaration = json!({"type":"additional_tools","role":"developer",
                    "tools":[{"type":"namespace","name":"functions","description":"","tools":added}]});
                items.push(&declaration);
            }
        }
        let has_declaration = !items.is_empty();
        items.extend(tail);
        options.insert("type".into(), json!("response.create"));
        if let Some(p) = anchor {
            options.insert("previous_response_id".into(), json!(p.id));
        }
        if warmup {
            options.insert("generate".into(), json!(false));
        }
        let count = items.len();
        let payload = serde_json::to_string(&Create {
            options: &options,
            input: items,
        })
        .expect("JSON request");
        Self {
            payload,
            delta: anchor.is_some(),
            declaration: has_declaration,
            sent_reasoning: tail.iter().any(|v| v["type"] == "reasoning"),
            count,
            hash,
            len: input.len(),
            options: signature,
            catalog,
        }
    }

    /// 只对 Lite 新加的字段回退。渠道自己指定的父对象或同值开关仍由用户配置负责。
    pub fn lite_injected(&self, original: &Value, param: &str) -> bool {
        if self.catalog.is_none() {
            return false;
        }
        match param {
            "input[0].type" | "additional_tools" => self.declaration,
            "reasoning" | "client_metadata" | "parallel_tool_calls" => {
                original.get(param).is_none()
            }
            "reasoning.context" => original["reasoning"].get("context").is_none(),
            _ => {
                param.strip_prefix("client_metadata.") == Some(FLAG)
                    && original["client_metadata"].get(FLAG).is_none()
            }
        }
    }

    pub fn complete(mut self, id: String, replay: &[Value]) -> Previous {
        extend(&mut self.hash, replay);
        Previous {
            id,
            len: self.len + replay.len(),
            prefix: self.hash.finalize().into(),
            options: self.options,
            catalog: self.catalog,
        }
    }
}
