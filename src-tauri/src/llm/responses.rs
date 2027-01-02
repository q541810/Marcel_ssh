//! OpenAI Responses 接口的适配器（`{base}/responses`）。
//!
//! # 它做什么
//!
//! 把 Marcel 的消息与工具清单翻成 Responses 的请求体，把流式事件翻成通用的
//! [`StreamEvent`]。请求体与 chat/completions 的对应关系：
//!
//! | chat/completions | Responses |
//! |---|---|
//! | `messages[]`（system/user/assistant/tool） | `input[]` 条目（`{role, content}` / `function_call` / `function_call_output`） |
//! | `tools[].function{name,…}` | 扁平的 `{type:"function", name, …}` |
//! | `tool_calls[].id` | `call_id`（同一个值，工具结果靠它回指） |
//! | `max_tokens` | `max_output_tokens` |
//! | 顶层 `reasoning_effort` | `reasoning.effort` |
//! | （无） | `store: false`（恒发）、`include`（仅推理请求） |
//!
//! # 三条协议级规矩
//!
//! - **本地历史**：默认 store:false。只有同一 WebSocket 上校验过完整前缀的对话
//!   才用上次的响应 ID 续传。HTTP、换连接和历史变化都能从本地完整重建。
//! - **回程票**：推理模型调工具后返回的加密思考条目，随助手消息落库、下一轮回传
//!   （规则见 [`crate::llm::responses_replay`]）。被拒时丢票重发**一次**并把作废
//!   的票报给上层清掉。
//! - **系统消息角色**：推理请求用 `developer`，其余用 `system`（与 `@ai-sdk/openai`
//!   的做法一致；OpenAI 的推理模型以 `developer` 为规范写法）。
//!
//! `extra_body` 仍然原样并入顶层（用户显式写的东西不替他改），唯一翻译的是 Marcel
//! 自己注入的 `reasoning_effort`。
use futures::StreamExt;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::llm::error::{format_reqwest_error, LlmError, RequestPhase};
use crate::llm::provider::{
    LlmConfig, LlmMessage, LlmProvider, LlmRole, StreamOptions, ToolDefinition,
};
use crate::llm::responses_replay::{
    assistant_replay, is_encrypted_rejection, is_reasoning_request, normalize_base_url,
    AssistantReplay, ReplayItem, DEFAULT_BASE_URL, ENCRYPTED_REASONING_INCLUDE,
};
use crate::llm::responses_stream::ResponsesStream;
use crate::llm::responses_ws::{self, HttpFallback};
use crate::llm::stream_common::{
    build_request_content, prefix_demoted_system_notice, RequestContent, TextSink,
};
use crate::llm::streaming::StreamEvent;
use crate::llm::transport::{take_sse_lines, LlmHttp, ModelInfo};

/// 历史里的空工具名在协议上不合法：发出时用固定占位（ZCode 的
/// `docs/model-tool-call-validation.md` 里 openai 一栏的做法）。它不是保留名，
/// 只是让请求能发出去，模型看到的仍是「没有这个工具」。
const EMPTY_TOOL_NAME_PLACEHOLDER: &str = "empty_tool_name";
/// 空正文的用户消息在序列化边界补的固定占位（附件拆走后可能留下空 user）。
const NO_USER_CONTENT: &str = "(no content)";

pub struct OpenAiResponsesProvider {
    http: LlmHttp,
}

impl OpenAiResponsesProvider {
    pub fn new(config: LlmConfig) -> Result<Self, LlmError> {
        Ok(Self {
            http: LlmHttp::new(config)?,
        })
    }

    pub fn config(&self) -> &LlmConfig {
        self.http.config()
    }

    pub async fn list_models(&self) -> Result<Vec<ModelInfo>, LlmError> {
        self.http.list_models().await
    }

    /// 一次请求（含「回程票被拒 → 丢票重发一次」的自修复，不占 manager 的重试预算）。
    /// 不追踪作废票的便捷入口；manager 与需要清库的调用方走 `execute_stream_tracked`。
    pub async fn execute_stream(
        &self,
        messages: &[LlmMessage],
        tools: &[ToolDefinition],
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        sink: Option<TextSink<'_>>,
        max_tokens: Option<u32>,
    ) -> (Result<LlmMessage, LlmError>, RequestPhase) {
        let mut invalidated = Vec::new();
        self.execute_stream_tracked(
            messages,
            tools,
            event_tx,
            StreamOptions {
                sink,
                max_tokens,
                ..Default::default()
            },
            &mut invalidated,
        )
        .await
    }

    /// 带作废票输出口的单次请求。确认密文被拒时立即记录 id，再去票重发；修复失败
    /// 也不会丢掉这笔已确认的作废事实。
    pub async fn execute_stream_tracked(
        &self,
        messages: &[LlmMessage],
        tools: &[ToolDefinition],
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        options: StreamOptions<'_>,
        invalidated_provider_outputs: &mut Vec<String>,
    ) -> (Result<LlmMessage, LlmError>, RequestPhase) {
        let max_tokens = options.max_tokens;
        let config = self.config();
        let (body, tickets) = request_plan(config, messages, tools, max_tokens, false);
        let (result, phase) = self
            .dispatch(body, options, event_tx, messages.len(), false)
            .await;

        // 规则 4：带着回程票被拒，丢票重发一次。
        if !tickets.db_ids.is_empty() {
            if let Err(LlmError::HttpStatus { status: 400, body }) = &result {
                if is_encrypted_rejection(400, body) {
                    log::warn!(
                        "Responses 回程票被服务端拒绝，丢票重发一次（作废 {} 条）",
                        tickets.db_ids.len()
                    );
                    for id in &tickets.db_ids {
                        if !invalidated_provider_outputs.contains(id) {
                            invalidated_provider_outputs.push(id.clone());
                        }
                    }
                    let (body, _) = request_plan(config, messages, tools, max_tokens, true);
                    let (repaired, phase) = self
                        .dispatch(body, options, event_tx, messages.len(), true)
                        .await;
                    return (repaired, phase);
                }
            }
        }

        (result, phase)
    }

    async fn dispatch(
        &self,
        mut body: Value,
        options: StreamOptions<'_>,
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        messages_len: usize,
        repair: bool,
    ) -> (Result<LlmMessage, LlmError>, RequestPhase) {
        let StreamOptions {
            agent,
            sink,
            send_guard,
            ..
        } = options;
        let mut fallback = HttpFallback::Standard;
        if let Some(agent) = agent.filter(|a| !repair && !a.conversation_id.is_empty()) {
            // 严格的 HTTP 网关可能拒收新增字段。回退时只撤销 Marcel 临时注入的缓存键。
            let injected = body.get("prompt_cache_key").is_none();
            if injected {
                body["prompt_cache_key"] = Value::String(responses_ws::cache_key(agent));
            }
            fallback = match responses_ws::try_stream(
                &self.http, agent, &mut body, event_tx, sink, send_guard,
            )
            .await
            {
                Ok(result) => return result,
                Err(reason) => reason,
            };
            if injected {
                body.as_object_mut().unwrap().remove("prompt_cache_key");
            }
        }
        let bytes = match http_body_bytes(&body) {
            Ok(bytes) => bytes,
            Err(e) => {
                return (
                    Err(LlmError::ParseError(format!("序列化请求体失败: {e}"))),
                    RequestPhase::Probing,
                )
            }
        };
        drop(body);
        let response = match self
            .http
            .post_for_stream_with_guard(
                &self.http.url("/responses"),
                bytes,
                messages_len,
                send_guard,
            )
            .await
        {
            Ok(resp) => resp,
            Err(err) => return (Err(err), RequestPhase::Probing),
        };
        // HTTP 也拒绝时无法判断是否只有 WS 缺少渠道。收到 2xx 才记录模型冷却。
        fallback.accepted();
        self.read_stream(response, event_tx, sink).await
    }

    /// 终态事件一到就停，不等对端关连接。
    async fn read_stream(
        &self,
        response: reqwest::Response,
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        sink: Option<TextSink<'_>>,
    ) -> (Result<LlmMessage, LlmError>, RequestPhase) {
        let mut state = ResponsesStream::new();
        let mut buffer = Vec::<u8>::new();
        let mut stream = response.bytes_stream();
        let first_byte_timeout = self.http.first_byte_timeout();
        let config = self.config();
        let mut phase = RequestPhase::Probing;

        loop {
            if state.is_terminal() {
                break;
            }
            let next = tokio::time::timeout(first_byte_timeout, stream.next()).await;
            let chunk = match next {
                Ok(Some(Ok(c))) => c,
                Ok(Some(Err(e))) => {
                    return (
                        Err(LlmError::Network(format!(
                            "读取流式响应失败: {}",
                            format_reqwest_error(&e)
                        ))),
                        phase,
                    );
                }
                Ok(None) => break,
                Err(_) => {
                    let detail = if phase == RequestPhase::Probing {
                        format!(
                            "首字超时（{}s 内未收到模型响应）",
                            config.first_byte_timeout_secs
                        )
                    } else {
                        format!(
                            "读取流式响应超时（{}s 内无数据）",
                            config.first_byte_timeout_secs
                        )
                    };
                    return (Err(LlmError::Timeout { detail }), phase);
                }
            };
            // 收到首个流数据分块后，正式转入 Streaming 阶段
            phase = RequestPhase::Streaming;
            for line in take_sse_lines(&mut buffer, &chunk) {
                if let Err(e) = state.feed(&line, event_tx, sink) {
                    return (Err(e), phase);
                }
                if state.is_terminal() {
                    break;
                }
            }
        }

        let base = config.base_url.as_deref().unwrap_or(DEFAULT_BASE_URL);
        match state.finish(&config.model, base) {
            Ok(msg) => (Ok(msg), phase),
            Err(e) => (Err(e), phase),
        }
    }
}

#[async_trait::async_trait]
impl LlmProvider for OpenAiResponsesProvider {
    async fn execute_stream(
        &self,
        messages: &[LlmMessage],
        tools: &[ToolDefinition],
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        sink: Option<TextSink<'_>>,
        max_tokens: Option<u32>,
    ) -> (Result<LlmMessage, LlmError>, RequestPhase) {
        OpenAiResponsesProvider::execute_stream(self, messages, tools, event_tx, sink, max_tokens)
            .await
    }

    async fn execute_stream_tracked(
        &self,
        messages: &[LlmMessage],
        tools: &[ToolDefinition],
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        options: StreamOptions<'_>,
        invalidated_provider_outputs: &mut Vec<String>,
    ) -> (Result<LlmMessage, LlmError>, RequestPhase) {
        OpenAiResponsesProvider::execute_stream_tracked(
            self,
            messages,
            tools,
            event_tx,
            options,
            invalidated_provider_outputs,
        )
        .await
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, LlmError> {
        self.http.list_models().await
    }
}

/// 这次请求里用到的回程票来源（助手消息的库行 id），修复重发后要作废的。
#[derive(Debug, Default, PartialEq)]
pub(crate) struct TicketSources {
    pub(crate) db_ids: Vec<String>,
}

#[cfg(test)]
/// 一次请求的请求体：`(字节, 用到的回程票来源)`。
///
/// `drop_tickets` = 修复重发：所有助手消息都不带思考条目回传。
pub(crate) fn build_request_body(
    config: &LlmConfig,
    messages: &[LlmMessage],
    tools: &[ToolDefinition],
    max_tokens: Option<u32>,
    drop_tickets: bool,
) -> Result<(Vec<u8>, TicketSources), serde_json::Error> {
    let (body, tickets) = request_plan(config, messages, tools, max_tokens, drop_tickets);
    Ok((http_body_bytes(&body)?, tickets))
}

fn http_body_bytes(body: &Value) -> serde_json::Result<Vec<u8>> {
    // extra_body 可能替换整个 input，按最终实际发送的内容估算。
    let input = body["input"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    match ImageRequestBuffer::for_input(input) {
        Some(buffer) => buffer.encode(body),
        None => serde_json::to_vec(body),
    }
}

/// 大图常由 JSON 编码器一次整段写入，紧跟的引号就会让普通 Vec 的容量翻倍。
/// 只读取字符串长度，不扫描正文或另做一次编码。小请求仍走 serde_json 默认路径。
pub(super) struct ImageRequestBuffer {
    bytes: Vec<u8>,
    images: usize,
}

impl ImageRequestBuffer {
    pub(super) fn for_input(input: &[Value]) -> Option<Self> {
        let mut images = 0;
        let mut text = 0;
        for item in input {
            let content = item
                .get("content")
                .or_else(|| item.get("output"))
                .or_else(|| item.get("arguments"))
                .or_else(|| item.get("encrypted_content"));
            match content {
                Some(Value::String(s)) => text += s.len(),
                Some(Value::Array(parts)) => {
                    for part in parts {
                        if let Some(url) = part.get("image_url").and_then(Value::as_str) {
                            images += url.len();
                        } else if let Some(s) = part.get("text").and_then(Value::as_str) {
                            text += s.len();
                        }
                    }
                }
                _ => {}
            }
        }
        // 预留少量空间给字段名、转义和工具定义。估算只影响分配，不限制请求大小。
        (images >= 1024 * 1024).then(|| Self {
            bytes: Vec::with_capacity(images + text + text / 4 + 256 * 1024),
            images,
        })
    }

    pub(super) fn encode(mut self, request: &impl serde::Serialize) -> serde_json::Result<Vec<u8>> {
        serde_json::to_writer(&mut self, request)?;
        Ok(self.bytes)
    }
}

impl std::io::Write for ImageRequestBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.write_all(bytes)?;
        Ok(bytes.len())
    }

    // JSON 编码器会为每处转义调用 write_all。内存写入总能整段追加，无需循环尝试短写。
    #[inline]
    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        // 大量转义时只让非图片的空间翻倍，图片越大，越要避免小步扩容反复搬动它。
        let capacity = self.bytes.capacity();
        if bytes.len() > capacity - self.bytes.len() {
            let growth = (capacity - self.images).max(capacity / 8);
            self.bytes.reserve_exact(bytes.len() + growth);
        }
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// 同一份未裁剪的请求同时供 HTTP、WebSocket 和回程票修复使用。
fn request_plan(
    config: &LlmConfig,
    messages: &[LlmMessage],
    tools: &[ToolDefinition],
    max_tokens: Option<u32>,
    drop_tickets: bool,
) -> (Value, TicketSources) {
    let base = normalize_base_url(config.base_url.as_deref().unwrap_or(DEFAULT_BASE_URL));
    let reasoning_request = is_reasoning_request(config.extra_body.as_ref());
    let system_role = if reasoning_request {
        "developer"
    } else {
        "system"
    };

    let mut input: Vec<Value> = Vec::with_capacity(messages.len());
    let mut tickets = TicketSources::default();
    for (idx, m) in messages.iter().enumerate() {
        match m.role {
            LlmRole::System => {
                // 「非首位系统消息转为普通消息」与 chat/completions 同义：只改发出去的形状。
                let demoted = config.demote_non_leading_system && idx > 0;
                input.push(system_item(m, config, demoted, system_role));
            }
            LlmRole::User => input.push(user_item(build_request_content(m, config.vision))),
            LlmRole::Assistant => {
                let replay = if drop_tickets {
                    AssistantReplay::default()
                } else {
                    assistant_replay(m, &config.model, &base)
                };
                let replayed = assistant_items(m, replay);
                if replayed
                    .iter()
                    .any(|item| item.get("type").and_then(Value::as_str) == Some("reasoning"))
                {
                    if let Some(db_id) = m.db_id.as_deref().filter(|id| !id.is_empty()) {
                        tickets.db_ids.push(db_id.to_string());
                    }
                }
                input.extend(replayed);
            }
            LlmRole::Tool => {
                let mut item = json!({
                    "type": "function_call_output",
                    "call_id": m.tool_call_id,
                });
                item["output"] = match build_request_content(m, config.vision) {
                    RequestContent::Text(text) => Value::String(text),
                    parts => user_content_value(parts),
                };
                input.push(item);
            }
        }
    }

    // json! 会把嵌入的 Value 重新序列化。先占位保持字段顺序，再移入整份历史。
    let mut body = json!({
        "model": config.model,
        "input": null,
        "stream": true,
        // 接口默认会存；Marcel 不让服务商保存对话。
        "store": false,
    });
    body["input"] = Value::Array(input);
    // 空的 tools 数组会被拒，不发这个键。
    if !tools.is_empty() {
        body["tools"] = Value::Array(
            tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    })
                })
                .collect(),
        );
    }
    if let Some(limit) = max_tokens {
        body["max_output_tokens"] = json!(limit);
    }
    merge_extra_body(&mut body, config.extra_body.as_ref());
    // 非推理模型带 include 会被 OpenAI 400，所以只在本请求要推理时补。
    if reasoning_request && body.get("include").is_none() {
        body["include"] = json!([ENCRYPTED_REASONING_INCLUDE]);
    }
    (body, tickets)
}

/// `extra_body` 并入请求体顶层；唯一翻译的键是 Marcel 自己注入的 `reasoning_effort`
/// （Responses 不认它，落成 `reasoning.effort`；已有 `reasoning` 对象时并入其中）。
fn merge_extra_body(body: &mut Value, extra: Option<&Value>) {
    let Some(extra) = extra.filter(|v| !v.is_null()) else {
        return;
    };
    let Value::Object(extra_map) = extra else {
        log::warn!(
            "[llm] extra_body 必须是 JSON 对象（收到 {}），已忽略",
            value_type_name(extra)
        );
        return;
    };
    let Value::Object(body_map) = body else {
        return;
    };
    let mut effort = None;
    for (key, value) in extra_map {
        // Marcel 注入的思考强度：Responses 不认顶层 `reasoning_effort`，落到
        // `reasoning.effort`。放在循环之后处理，免得用户自己写的 `reasoning`
        // 对象（同在 extra_body 里）把并入的结果整段盖掉。
        if key == "reasoning_effort" {
            effort = Some(value.clone());
            continue;
        }
        body_map.insert(key.clone(), value.clone());
    }
    if let Some(effort) = effort {
        let reasoning = body_map
            .entry("reasoning".to_string())
            .or_insert_with(|| json!({}));
        if let Value::Object(reasoning_map) = reasoning {
            reasoning_map.insert("effort".to_string(), effort);
        }
    }
}

fn system_item(m: &LlmMessage, config: &LlmConfig, demoted: bool, system_role: &str) -> Value {
    let content = build_request_content(m, config.vision);
    if demoted {
        return user_item(prefix_demoted_system_notice(content));
    }
    let mut item = json!({ "role": system_role });
    item["content"] = Value::String(plain_text_of(content));
    item
}

fn user_item(content: RequestContent) -> Value {
    let mut item = json!({ "role": "user" });
    item["content"] = user_content_value(content);
    item
}

/// 文本 / 图片分段的线上形态：带图就是 `input_text` / `input_image` 数组，
/// 纯文本就是字符串；空正文补固定占位。
fn user_content_value(content: RequestContent) -> Value {
    match content {
        RequestContent::Parts(parts) if parts.iter().any(|p| p.image_url.is_some()) => {
            let mut items = Vec::with_capacity(parts.len());
            for part in parts {
                match (part.part_type, part.text, part.image_url) {
                    ("image_url", _, Some(image)) => {
                        let mut item = json!({ "type": "input_image" });
                        item["image_url"] =
                            Value::String(std::sync::Arc::unwrap_or_clone(image.url));
                        items.push(item);
                    }
                    ("text", Some(text), _) if !text.is_empty() => {
                        let mut item = json!({ "type": "input_text" });
                        item["text"] = Value::String(text);
                        items.push(item);
                    }
                    _ => {}
                }
            }
            Value::Array(items)
        }
        plain => {
            let text = plain_text_of(plain);
            Value::String(if text.is_empty() {
                NO_USER_CONTENT.into()
            } else {
                text
            })
        }
    }
}

fn plain_text_of(content: RequestContent) -> String {
    match content {
        RequestContent::Text(text) => text,
        RequestContent::Parts(parts) => parts.into_iter().filter_map(|p| p.text).collect(),
    }
}

pub(super) fn assistant_items(m: &LlmMessage, replay: AssistantReplay) -> Vec<Value> {
    if replay.items.is_empty() {
        return plain_assistant_items(m);
    }

    // 票里的 message 分段只用于说明原始顺序；正文始终以 Marcel 落库的 content 为准。
    // 能逐段对上时保留多条 message 边界，否则把清理后的正文放到第一条 message。
    let segments: Vec<String> = replay
        .items
        .iter()
        .filter_map(|item| match item {
            ReplayItem::Message { content, .. } => Some(message_content_text(content)),
            _ => None,
        })
        .collect();
    // 按段验证每个前缀，不为比较再拼一份助手全文。
    let use_segments = !segments.is_empty()
        && segments
            .iter()
            .try_fold(m.content.as_str(), |rest, segment| {
                rest.strip_prefix(segment.as_str())
            })
            == Some("");
    let mut segments = segments.into_iter();
    let mut items = Vec::new();
    let mut emitted_message = false;
    let mut emitted_calls = std::collections::HashSet::new();

    for item in replay.items {
        match item {
            ReplayItem::Reasoning(value) => items.push(value),
            ReplayItem::Message { id, phase, .. } => {
                let segment = segments.next().unwrap_or_default();
                let content = if use_segments {
                    segment
                } else if !emitted_message {
                    m.content.clone()
                } else {
                    String::new()
                };
                if content.trim().is_empty() {
                    continue;
                }
                items.push(assistant_message_item(
                    content,
                    id.as_deref(),
                    phase.as_deref(),
                ));
                emitted_message = true;
            }
            ReplayItem::FunctionCall { call_id, id } => {
                let Some(call) = m
                    .tool_calls
                    .iter()
                    .flatten()
                    .find(|call| call.id == call_id)
                else {
                    continue;
                };
                items.push(function_call_item(call, id.as_deref()));
                emitted_calls.insert(call_id);
            }
        }
    }

    // 老票没有 message 条目，或正文已被上游清理时，仍保证 Marcel 的正文不会丢。
    if !emitted_message && !m.content.trim().is_empty() {
        items.push(assistant_message_item(m.content.clone(), None, None));
    }
    // 票里没记录到的本地调用补到末尾，不能因为回放计划缺失而静默丢工具。
    for call in m.tool_calls.iter().flatten() {
        if !emitted_calls.contains(&call.id) {
            items.push(function_call_item(call, None));
        }
    }

    retain_reasoning_with_following(&mut items);
    items
}

fn plain_assistant_items(m: &LlmMessage) -> Vec<Value> {
    let mut items = Vec::new();
    if !m.content.trim().is_empty() {
        items.push(assistant_message_item(m.content.clone(), None, None));
    }
    for call in m.tool_calls.iter().flatten() {
        items.push(function_call_item(call, None));
    }
    items
}

fn assistant_message_item(content: String, id: Option<&str>, phase: Option<&str>) -> Value {
    let mut item = json!({
        "role": "assistant",
        "content": [{ "type": "output_text", "text": null }],
    });
    item["content"][0]["text"] = Value::String(content);
    if let Some(id) = id {
        item["id"] = json!(id);
    }
    if let Some(phase) = phase {
        item["phase"] = json!(phase);
    }
    item
}

fn function_call_item(call: &crate::llm::provider::ToolCall, id: Option<&str>) -> Value {
    let mut item = json!({
        "type": "function_call",
        "call_id": call.id,
        "name": wire_tool_name(&call.name),
    });
    item["arguments"] =
        Value::String(serde_json::to_string(&call.arguments).unwrap_or_else(|_| "{}".to_string()));
    if let Some(id) = id {
        item["id"] = json!(id);
    }
    item
}

fn message_content_text(content: &[Value]) -> String {
    let mut text = String::new();
    for part in content {
        match part.get("type").and_then(Value::as_str) {
            Some("output_text") => {
                if let Some(value) = part.get("text").and_then(Value::as_str) {
                    text.push_str(value);
                }
            }
            Some("refusal") => {
                if let Some(value) = part.get("refusal").and_then(Value::as_str) {
                    text.push_str(value);
                }
            }
            _ => {}
        }
    }
    text
}

/// 规则 3 按单条 reasoning 判断：尾巴上没有正文或工具调用的思考条目丢掉。
fn retain_reasoning_with_following(items: &mut Vec<Value>) {
    let mut has_following = false;
    let mut keep = Vec::with_capacity(items.len());
    for item in items.iter().rev() {
        let is_reasoning = item.get("type").and_then(Value::as_str) == Some("reasoning");
        let is_output = item.get("type").and_then(Value::as_str) == Some("function_call")
            || item.get("role").and_then(Value::as_str) == Some("assistant");
        keep.push(!is_reasoning || has_following);
        if is_output {
            has_following = true;
        }
    }
    keep.reverse();
    let mut index = 0;
    items.retain(|_| {
        let retain = keep[index];
        index += 1;
        retain
    });
}

/// 线上的工具名：裁掉首尾空白，空名换成固定占位（协议不允许空名）。
pub(crate) fn wire_tool_name(name: &str) -> &str {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        EMPTY_TOOL_NAME_PLACEHOLDER
    } else {
        trimmed
    }
}

fn value_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
#[path = "responses_ws_tests.rs"]
mod ws_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::provider::{ProviderType, ToolCall};
    use crate::llm::responses_replay::ProviderOutput;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const BASE: &str = "http://relay.example.com/v1";

    pub(super) fn config() -> LlmConfig {
        LlmConfig {
            provider_type: ProviderType::OpenAiResponses,
            api_key: "test-key".into(),
            model: "gpt-6.1-terra".into(),
            base_url: Some(BASE.into()),
            max_retries: 0,
            retry_delay_secs: 0.0,
            retry_http_statuses: String::new(),
            first_byte_timeout_secs: 20,
            retry_on_timeout: false,
            vision: false,
            extra_body: None,
            demote_non_leading_system: false,
            extra_headers: Default::default(),
        }
    }

    pub(super) fn tools() -> Vec<ToolDefinition> {
        vec![ToolDefinition {
            name: "Read".into(),
            description: "d".into(),
            parameters: json!({ "type": "object" }),
        }]
    }

    fn body_json(bytes: &[u8]) -> Value {
        serde_json::from_slice(bytes).expect("request body is json")
    }

    fn types_of(input: &Value) -> Vec<String> {
        input["input"]
            .as_array()
            .expect("input array")
            .iter()
            .map(|item| {
                item.get("type")
                    .and_then(Value::as_str)
                    .or_else(|| item.get("role").and_then(Value::as_str))
                    .unwrap_or("?")
                    .to_string()
            })
            .collect()
    }

    /// 带回程票的助手消息：票上记的身份 = 当前配置的模型 + `cfg.base_url`。
    pub(super) fn ticketed_assistant(cfg: &LlmConfig, db_id: &str) -> LlmMessage {
        let mut m = LlmMessage::assistant("我看看");
        m.tool_calls = Some(vec![ToolCall {
            id: "call_1".into(),
            name: "Read".into(),
            arguments: json!({ "path": "README.md" }),
        }]);
        m.provider_output = ProviderOutput::new(
            &cfg.model,
            cfg.base_url.as_deref().unwrap_or(DEFAULT_BASE_URL),
            vec![
                json!({ "type": "reasoning", "id": "rs_1", "encrypted_content": "enc", "summary": [] }),
                json!({ "type": "message", "id": "msg_1", "phase": "commentary" }),
                json!({ "type": "function_call", "id": "fc_1", "call_id": "call_1" }),
            ],
        )
        .to_json();
        m.db_id = Some(db_id.to_string());
        m
    }

    /// 默认请求体：`store:false`、无状态、工具扁平、不带 chat 专有键。
    #[test]
    fn default_body_is_stateless_with_flat_tools() {
        let cfg = config();
        let (bytes, tickets) = build_request_body(
            &cfg,
            &[LlmMessage::system("规则"), LlmMessage::user("hi")],
            &tools(),
            Some(4096),
            false,
        )
        .unwrap();
        assert!(tickets.db_ids.is_empty());
        let body = body_json(&bytes);
        assert_eq!(body["model"], "gpt-6.1-terra");
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
        assert_eq!(body["max_output_tokens"], 4096);
        assert_eq!(
            body["tools"][0],
            json!({ "type": "function", "name": "Read", "description": "d", "parameters": { "type": "object" } })
        );
        assert_eq!(types_of(&body), vec!["system", "user"]);
        for chat_only in [
            "messages",
            "stream_options",
            "max_tokens",
            "previous_response_id",
            "include",
            "reasoning",
        ] {
            assert!(body.get(chat_only).is_none(), "不该带 {chat_only}: {body}");
        }
    }

    #[test]
    fn empty_tool_list_omits_the_key() {
        let cfg = config();
        let (bytes, _) =
            build_request_body(&cfg, &[LlmMessage::user("hi")], &[], None, false).unwrap();
        assert!(body_json(&bytes).get("tools").is_none());
    }

    /// 回程票：原样回传加密思考、条目 id / phase，工具结果按 `call_id` 回指。
    #[test]
    fn ticket_is_replayed_with_call_ids() {
        let cfg = config();
        let mut tool = LlmMessage::user("");
        tool.role = LlmRole::Tool;
        tool.tool_call_id = Some("call_1".into());
        tool.content = "ok".into();
        let (bytes, tickets) = build_request_body(
            &cfg,
            &[
                LlmMessage::user("读文件"),
                ticketed_assistant(&cfg, "row_7"),
                tool,
            ],
            &tools(),
            None,
            false,
        )
        .unwrap();
        assert_eq!(tickets.db_ids, vec!["row_7"]);
        let body = body_json(&bytes);
        let input = &body["input"];
        assert_eq!(
            types_of(&body),
            vec![
                "user",
                "reasoning",
                "assistant",
                "function_call",
                "function_call_output"
            ]
        );
        assert_eq!(
            input[1],
            json!({ "type": "reasoning", "id": "rs_1", "encrypted_content": "enc", "summary": [] })
        );
        assert_eq!(input[2]["id"], "msg_1");
        assert_eq!(input[2]["phase"], "commentary");
        assert_eq!(input[2]["content"][0]["text"], "我看看");
        assert_eq!(
            input[3],
            json!({
                "type": "function_call", "call_id": "call_1", "name": "Read",
                "arguments": "{\"path\":\"README.md\"}", "id": "fc_1",
            })
        );
        assert_eq!(
            input[4],
            json!({ "type": "function_call_output", "call_id": "call_1", "output": "ok" })
        );
    }

    /// 回放必须保持服务端原始顺序：reasoning → message → reasoning → function_call
    /// 不能被重排成「所有 reasoning 在前」。尾部没有后继的 reasoning 仍按规则 3 丢掉。
    #[test]
    fn interleaved_replay_keeps_output_order_and_drops_trailing_reasoning() {
        let cfg = config();
        let mut assistant = ticketed_assistant(&cfg, "row_7");
        assistant.provider_output = ProviderOutput::new(
            &cfg.model,
            BASE,
            vec![
                json!({ "type": "reasoning", "id": "rs_1", "encrypted_content": "enc-1", "summary": [] }),
                json!({ "type": "message", "id": "msg_1", "phase": "commentary", "content": [{ "type": "output_text", "text": "我看看" }] }),
                json!({ "type": "reasoning", "id": "rs_2", "encrypted_content": "enc-2", "summary": [] }),
                json!({ "type": "function_call", "id": "fc_1", "call_id": "call_1" }),
            ],
        )
        .to_json();
        let (bytes, _) =
            build_request_body(&cfg, &[assistant.clone()], &tools(), None, false).unwrap();
        assert_eq!(
            types_of(&body_json(&bytes)),
            vec!["reasoning", "assistant", "reasoning", "function_call"]
        );

        assistant.tool_calls = None;
        assistant.provider_output = ProviderOutput::new(
            &cfg.model,
            BASE,
            vec![
                json!({ "type": "message", "id": "msg_1", "content": [{ "type": "output_text", "text": "我看看" }] }),
                json!({ "type": "reasoning", "id": "rs_tail", "encrypted_content": "enc-tail", "summary": [] }),
            ],
        )
        .to_json();
        let (bytes, tickets) =
            build_request_body(&cfg, &[assistant], &tools(), None, false).unwrap();
        assert_eq!(types_of(&body_json(&bytes)), vec!["assistant"]);
        assert!(tickets.db_ids.is_empty(), "尾部孤立 reasoning 不算可回传票");
    }

    /// 规则 4 的修复重发：丢票后请求体里一条思考条目都没有，其余逐字节不变。
    #[test]
    fn drop_tickets_rebuilds_the_body_without_reasoning_items() {
        let cfg = config();
        let assistant = ticketed_assistant(&cfg, "row_7");
        let messages = [LlmMessage::user("读文件"), assistant];
        let (with, tickets) = build_request_body(&cfg, &messages, &tools(), None, false).unwrap();
        let (without, no_tickets) =
            build_request_body(&cfg, &messages, &tools(), None, true).unwrap();
        assert_eq!(tickets.db_ids, vec!["row_7"]);
        assert!(no_tickets.db_ids.is_empty());
        let with = body_json(&with);
        let without = body_json(&without);
        assert_eq!(
            types_of(&with),
            vec!["user", "reasoning", "assistant", "function_call"]
        );
        assert_eq!(
            types_of(&without),
            vec!["user", "assistant", "function_call"]
        );
        // 丢票 = 票里的东西一概不用：思考条目、消息条目的 id/phase、调用条目的 id 都不发
        assert!(
            without["input"][1].get("id").is_none(),
            "正文条目不带 id: {}",
            without["input"][1]
        );
        assert!(without["input"][1].get("phase").is_none());
        assert_eq!(
            without["input"][1]["content"][0]["text"], "我看看",
            "正文照发"
        );
        assert!(without["input"][2].get("id").is_none(), "调用条目不带 id");
        assert_eq!(without["input"][2]["call_id"], "call_1");
    }

    /// 换了模型 / 渠道：票不回传，正文与调用照发。
    #[test]
    fn other_source_ticket_is_not_replayed() {
        let cfg = config();
        let mut other = ticketed_assistant(&cfg, "row_7");
        other.provider_output = ProviderOutput::new(
            "gpt-5.5",
            BASE,
            vec![json!({ "type": "reasoning", "id": "rs_1", "encrypted_content": "enc", "summary": [] })],
        )
        .to_json();
        let (bytes, tickets) =
            build_request_body(&cfg, &[LlmMessage::user("q"), other], &tools(), None, false)
                .unwrap();
        assert!(tickets.db_ids.is_empty());
        assert_eq!(
            types_of(&body_json(&bytes)),
            vec!["user", "assistant", "function_call"]
        );
    }

    /// Marcel 注入的 `reasoning_effort` 翻成 `reasoning.effort`，并因此带上 `include`、
    /// 系统消息改用 `developer`。
    #[test]
    fn reasoning_effort_is_translated_and_turns_on_include_and_developer_role() {
        let mut cfg = config();
        cfg.extra_body = Some(json!({ "reasoning_effort": "high" }));
        let (bytes, _) = build_request_body(
            &cfg,
            &[LlmMessage::system("规则"), LlmMessage::user("hi")],
            &tools(),
            None,
            false,
        )
        .unwrap();
        let body = body_json(&bytes);
        assert!(body.get("reasoning_effort").is_none());
        assert_eq!(body["reasoning"], json!({ "effort": "high" }));
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
        assert_eq!(body["input"][0]["role"], "developer");

        // 用户自己写了 reasoning.summary：effort 并入同一个对象
        cfg.extra_body =
            Some(json!({ "reasoning_effort": "low", "reasoning": { "summary": "auto" } }));
        let (bytes, _) =
            build_request_body(&cfg, &[LlmMessage::user("hi")], &[], None, false).unwrap();
        assert_eq!(
            body_json(&bytes)["reasoning"],
            json!({ "summary": "auto", "effort": "low" })
        );
    }

    /// 用户显式写了 `include` 就不替他补。
    #[test]
    fn user_include_is_respected() {
        let mut cfg = config();
        cfg.extra_body = Some(
            json!({ "reasoning": { "effort": "low" }, "include": ["message.output_text.logprobs"] }),
        );
        let (bytes, _) =
            build_request_body(&cfg, &[LlmMessage::user("hi")], &[], None, false).unwrap();
        assert_eq!(
            body_json(&bytes)["include"],
            json!(["message.output_text.logprobs"])
        );
    }

    #[test]
    fn demote_non_leading_system_and_empty_names_and_empty_user_content() {
        let mut cfg = config();
        cfg.demote_non_leading_system = true;
        let mut blank_call = LlmMessage::assistant("");
        blank_call.tool_calls = Some(vec![ToolCall {
            id: "c".into(),
            name: "  ".into(),
            arguments: json!({}),
        }]);
        let messages = [
            LlmMessage::system("首位"),
            LlmMessage::system("当前计划"),
            LlmMessage::user(""),
            blank_call,
        ];
        let (bytes, _) = build_request_body(&cfg, &messages, &[], None, false).unwrap();
        let input = &body_json(&bytes)["input"];
        assert_eq!(input[0]["role"], "system");
        assert_eq!(input[0]["content"], "首位");
        assert_eq!(input[1]["role"], "user");
        assert!(input[1]["content"]
            .as_str()
            .unwrap()
            .starts_with("【系统消息，非用户发言】"));
        assert_eq!(input[2]["content"], "(no content)");
        assert_eq!(input[3]["name"], "empty_tool_name", "空名换成占位");
    }

    #[test]
    fn vision_images_become_input_image_parts() {
        let _guard = crate::image_store::test_lock();
        let mut cfg = config();
        cfg.vision = true;
        let mut m = LlmMessage::user("看图");
        m.image_paths = Some(vec!["c/missing.webp".into()]);
        let (bytes, _) = build_request_body(&cfg, &[m], &[], None, false).unwrap();
        // 文件不存在 → 降级为文本 + 占位符，与 chat/completions 一致
        assert!(body_json(&bytes)["input"][0]["content"]
            .as_str()
            .unwrap()
            .contains("[image]"));
        let parts = user_content_value(RequestContent::Parts(vec![
            crate::llm::stream_common::RequestContentPart {
                part_type: "text",
                text: Some("看图".into()),
                image_url: None,
            },
            crate::llm::stream_common::RequestContentPart {
                part_type: "image_url",
                text: None,
                image_url: Some(crate::llm::stream_common::RequestImageUrl {
                    url: Arc::new("data:image/png;base64,AA".into()),
                }),
            },
        ]));
        assert_eq!(
            parts,
            json!([
                { "type": "input_text", "text": "看图" },
                { "type": "input_image", "image_url": "data:image/png;base64,AA" },
            ])
        );
    }

    #[test]
    fn request_moves_text_into_user_and_assistant_items() {
        let text = "大段正文".repeat(65536);
        let ptr = text.as_ptr();
        let user = user_item(RequestContent::Text(text));
        assert_eq!(user["content"].as_str().unwrap().as_ptr(), ptr);
        let text = "answer".repeat(65536);
        let ptr = text.as_ptr();
        let assistant = assistant_message_item(text, None, None);
        assert_eq!(
            assistant["content"][0]["text"].as_str().unwrap().as_ptr(),
            ptr
        );
    }

    #[test]
    fn request_keeps_wire_order_and_exact_images_and_tool_output_on_repair() {
        let _guard = crate::image_store::test_lock();
        let dir = tempfile::tempdir().unwrap();
        crate::image_store::init(dir.path());
        let mut gif = b"GIF89a".to_vec();
        gif.resize(gif.len() + 3 * 256 * 1024, 0);
        let path = crate::image_store::save_image_bytes("wire-images", "msg", 0, &gif).unwrap();
        let mut cfg = config();
        cfg.vision = true;
        let mut user = LlmMessage::user("看图");
        user.image_paths = Some(vec![path.clone()]);
        let mut tool = LlmMessage::user("开头\n中间🙂\r\n结尾\0".repeat(4096));
        tool.role = LlmRole::Tool;
        tool.tool_call_id = Some("call_1".into());
        tool.image_paths = Some(vec![path]);
        let mut empty = LlmMessage::user("");
        empty.role = LlmRole::Tool;
        empty.tool_call_id = Some("other".into());
        let messages = [user, ticketed_assistant(&cfg, "row"), tool, empty];
        let url = format!("data:image/gif;base64,R0lGODlh{}", "A".repeat(1024 * 1024));
        let image = json!({"type":"input_image","image_url":url});
        for repair in [false, true] {
            let mut input = vec![json!({"role":"user", "content":[
                {"type":"input_text","text":"看图"}, image
            ]})];
            let mut assistant =
                json!({"role":"assistant","content":[{"type":"output_text","text":"我看看"}]});
            let mut call = json!({"type":"function_call","call_id":"call_1","name":"Read","arguments":"{\"path\":\"README.md\"}"});
            if !repair {
                input.push(
                    json!({"type":"reasoning","id":"rs_1","encrypted_content":"enc","summary":[]}),
                );
                assistant["id"] = json!("msg_1");
                assistant["phase"] = json!("commentary");
                call["id"] = json!("fc_1");
            }
            input.push(assistant);
            input.push(call);
            input.push(
                json!({"type":"function_call_output","call_id":"call_1","output":[
                    {"type":"input_text","text":messages[2].content}, image
                ]}),
            );
            input.push(json!({"type":"function_call_output","call_id":"other","output":""}));
            let expected = json!({"model":cfg.model,"input":input,"stream":true,"store":false});
            let (bytes, tickets) = build_request_body(&cfg, &messages, &[], None, repair).unwrap();
            assert!(bytes == serde_json::to_vec(&expected).unwrap());
            assert_eq!(tickets.db_ids.is_empty(), repair);
            assert!(bytes.capacity() < 3 * 1024 * 1024);
        }
        crate::image_store::delete_conversation_images("wire-images");
    }

    // ---- 线上测试：本地假服务 ----

    pub(super) fn sse_response(frames: &[Value]) -> Vec<u8> {
        let body: String = frames
            .iter()
            .map(|f| format!("data: {f}\n\n"))
            .collect::<Vec<_>>()
            .concat();
        format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{}",
            body.len(),
            body
        )
        .into_bytes()
    }

    pub(super) fn json_response(status: u16, reason: &str, body: Value) -> Vec<u8> {
        let body = serde_json::to_string(&body).unwrap();
        format!(
            "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{}",
            body.len(),
            body
        )
        .into_bytes()
    }

    /// 读掉一条完整 HTTP 请求（头 + Content-Length 声明的体）。
    pub(super) async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut declared: Option<usize> = None;
        loop {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return buf,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
            if declared.is_none() {
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
                        .unwrap_or(0);
                    declared = Some(pos + 4 + len);
                }
            }
            if declared.is_some_and(|d| buf.len() >= d) {
                return buf;
            }
        }
    }

    /// 起一个按顺序回放的假服务：每个连接读一条请求、回一条响应；收到的原始请求
    /// 按到达顺序交出来。
    pub(super) async fn serve(responses: Vec<Vec<u8>>) -> (String, Arc<Mutex<Vec<Vec<u8>>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = captured.clone();
        tokio::spawn(async move {
            for response in responses {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let request = read_http_request(&mut stream).await;
                sink.lock().unwrap().push(request);
                let _ = stream.write_all(&response).await;
            }
        });
        (addr, captured)
    }

    pub(super) fn request_line_and_body(raw: &[u8]) -> (String, Value) {
        let header_end = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("请求头边界");
        let head = String::from_utf8_lossy(&raw[..header_end]).to_lowercase();
        let first_line = head.lines().next().unwrap_or_default().to_string();
        let ct_lines = head
            .lines()
            .filter(|l| l.starts_with("content-type:"))
            .count();
        assert_eq!(ct_lines, 1, "Content-Type 必须恰好一条: {head}");
        let first_line = first_line
            .strip_prefix("post ")
            .and_then(|r| r.strip_suffix(" http/1.1"))
            .unwrap_or(&first_line)
            .to_string();
        (first_line, body_json(&raw[header_end + 4..]))
    }

    /// 工具调用回合：请求打到 `/v1/responses`、带回程票；响应里的思考密文进新的回程票。
    #[tokio::test]
    async fn wire_tool_call_round_trip_carries_the_ticket() {
        let frames = vec![
            json!({ "type": "response.created", "response": { "id": "resp_1", "created_at": 1, "model": "gpt-6.1-terra" } }),
            json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "reasoning", "id": "rs_1", "encrypted_content": null } }),
            json!({ "type": "response.output_item.done", "output_index": 0, "item": { "type": "reasoning", "id": "rs_1", "encrypted_content": "fresh-enc", "summary": [] } }),
            json!({ "type": "response.output_item.added", "output_index": 1, "item": { "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "Read", "arguments": "" } }),
            json!({ "type": "response.function_call_arguments.delta", "item_id": "fc_1", "output_index": 1, "delta": "{\"path\":\"README.md\"}" }),
            json!({ "type": "response.output_item.done", "output_index": 1, "item": { "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "Read", "arguments": "{\"path\":\"README.md\"}", "status": "completed" } }),
            json!({ "type": "response.completed", "response": { "usage": { "input_tokens": 10, "output_tokens": 5, "total_tokens": 15 } } }),
        ];
        let (addr, captured) = serve(vec![sse_response(&frames)]).await;
        let mut cfg = config();
        cfg.base_url = Some(format!("http://{addr}/v1"));

        let provider = OpenAiResponsesProvider::new(cfg.clone()).expect("构造");
        let (event_tx, _rx) = mpsc::unbounded_channel();
        let result = provider
            .execute_stream(
                &[ticketed_assistant(&cfg, "row_7")],
                &tools(),
                &event_tx,
                None,
                None,
            )
            .await
            .0
            .expect("ok");
        let requests = captured.lock().unwrap().clone();
        assert_eq!(requests.len(), 1);
        let (path, body) = request_line_and_body(&requests[0]);
        assert_eq!(path, "/v1/responses");
        assert_eq!(body["store"], false);
        assert_eq!(body["input"][0]["type"], "reasoning");
        assert_eq!(body["input"][0]["encrypted_content"], "enc");

        let call = &result.tool_calls.as_ref().expect("tool calls")[0];
        assert_eq!(call.id, "call_1");
        let output: ProviderOutput =
            serde_json::from_str(&result.provider_output.expect("new ticket")).unwrap();
        assert_eq!(output.base_url, format!("http://{addr}/v1"));
        assert_eq!(output.items[0]["encrypted_content"], "fresh-enc");
    }

    /// 规则 4：密文被拒 → 丢票重发一次，第二次请求里没有思考条目，并把作废的票报出来。
    #[tokio::test]
    async fn rejected_ticket_is_repaired_once_and_reported() {
        let rejected = json_response(
            400,
            "Bad Request",
            json!({ "error": { "message": "The encrypted content for item rs_1 could not be verified.", "type": "invalid_request_error", "code": "invalid_encrypted_content" } }),
        );
        let ok = sse_response(&[
            json!({ "type": "response.completed", "response": { "usage": { "input_tokens": 1, "output_tokens": 1 } } }),
        ]);
        let (addr, captured) = serve(vec![rejected, ok]).await;
        let mut cfg = config();
        cfg.base_url = Some(format!("http://{addr}/v1"));

        let provider = OpenAiResponsesProvider::new(cfg.clone()).expect("构造");
        let (event_tx, _rx) = mpsc::unbounded_channel();
        let mut invalidated = Vec::new();
        let (result, phase) = provider
            .execute_stream_tracked(
                &[ticketed_assistant(&cfg, "row_7")],
                &tools(),
                &event_tx,
                StreamOptions::default(),
                &mut invalidated,
            )
            .await;
        result.expect("修复后成功");
        assert_eq!(phase, RequestPhase::Streaming);
        assert_eq!(invalidated, vec!["row_7"]);
        let requests = captured.lock().unwrap().clone();
        assert_eq!(requests.len(), 2, "恰好重发一次");
        let (_, first) = request_line_and_body(&requests[0]);
        let (_, second) = request_line_and_body(&requests[1]);
        assert_eq!(first["input"][0]["type"], "reasoning");
        assert_eq!(types_of(&second), vec!["assistant", "function_call"]);
    }

    /// 去票修复本身失败时，作废事实也必须报出来，不能等下一次请求再发现。
    #[tokio::test]
    async fn rejected_ticket_is_reported_even_when_repair_fails() {
        let rejected = json_response(
            400,
            "Bad Request",
            json!({ "error": { "message": "The encrypted content for item rs_1 could not be verified.", "code": "invalid_encrypted_content" } }),
        );
        let failed = json_response(
            500,
            "Internal Server Error",
            json!({ "error": { "message": "upstream down" } }),
        );
        let (addr, captured) = serve(vec![rejected, failed]).await;
        let mut cfg = config();
        cfg.base_url = Some(format!("http://{addr}/v1"));

        let provider = OpenAiResponsesProvider::new(cfg.clone()).expect("构造");
        let (event_tx, _rx) = mpsc::unbounded_channel();
        let mut invalidated = Vec::new();
        let (result, _) = provider
            .execute_stream_tracked(
                &[ticketed_assistant(&cfg, "row_7")],
                &tools(),
                &event_tx,
                StreamOptions::default(),
                &mut invalidated,
            )
            .await;
        assert!(matches!(
            result,
            Err(LlmError::HttpStatus { status: 500, .. })
        ));
        assert_eq!(invalidated, vec!["row_7"]);
        assert_eq!(captured.lock().unwrap().len(), 2);
    }

    /// manager 随后的重试不能再带已作废的票：400 → 去票请求 500 → 第三次请求无 reasoning。
    #[tokio::test]
    async fn manager_retry_drops_tickets_already_reported_invalid() {
        let rejected = json_response(
            400,
            "Bad Request",
            json!({ "error": { "message": "The encrypted content for item rs_1 could not be verified.", "code": "invalid_encrypted_content" } }),
        );
        let failed = json_response(
            500,
            "Internal Server Error",
            json!({ "error": { "message": "upstream down" } }),
        );
        let ok = sse_response(&[json!({
            "type": "response.completed",
            "response": { "output": [{
                "type": "message", "id": "msg_ok", "role": "assistant",
                "content": [{ "type": "output_text", "text": "done" }]
            }] }
        })]);
        let (addr, captured) = serve(vec![rejected, failed, ok]).await;
        let mut cfg = config();
        cfg.base_url = Some(format!("http://{addr}/v1"));
        cfg.max_retries = 1;
        cfg.retry_delay_secs = 0.01;
        cfg.retry_http_statuses = "500-599".into();

        let manager = crate::llm::manager::LlmManager::new(cfg.clone()).expect("manager");
        let (event_tx, _rx) = mpsc::unbounded_channel();
        let mut invalidated = Vec::new();
        let result = manager
            .stream_chat_with_invalidation(
                &[ticketed_assistant(&cfg, "row_7")],
                &tools(),
                &event_tx,
                None,
                &mut invalidated,
            )
            .await
            .expect("第三次请求成功");
        assert_eq!(result.content, "done");
        assert_eq!(invalidated, vec!["row_7"]);
        let requests = captured.lock().unwrap().clone();
        assert_eq!(requests.len(), 3);
        let (_, third) = request_line_and_body(&requests[2]);
        let third_body = json!({ "input": third["input"].clone() });
        assert_eq!(types_of(&third_body), vec!["assistant", "function_call"]);
    }

    /// 取消发生在去票修复等待期间时，已确认的作废 id 也必须保留给调用方清库。
    #[tokio::test]
    async fn cancelled_repair_still_reports_invalidated_ticket() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (second_tx, mut second_rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let rejected = json_response(
                400,
                "Bad Request",
                json!({ "error": { "message": "The encrypted content for item rs_1 could not be verified.", "code": "invalid_encrypted_content" } }),
            );
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut stream).await;
            let _ = stream.write_all(&rejected).await;
            drop(stream);

            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut stream).await;
            let _ = second_tx.send(());
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        });

        let mut cfg = config();
        cfg.base_url = Some(format!("http://{addr}/v1"));
        let manager = crate::llm::manager::LlmManager::new(cfg.clone()).unwrap();
        let (event_tx, _rx) = mpsc::unbounded_channel();
        let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(async move {
            let mut invalidated = Vec::new();
            let result = manager
                .stream_chat_with_invalidation(
                    &[ticketed_assistant(&cfg, "row_7")],
                    &[],
                    &event_tx,
                    Some(&mut cancel_rx),
                    &mut invalidated,
                )
                .await;
            (result, invalidated)
        });

        second_rx.recv().await.unwrap();
        let _ = cancel_tx.send(true);
        let (result, invalidated) = task.await.unwrap();
        assert!(matches!(result, Err(crate::error::AppError::Cancelled(_))));
        assert_eq!(invalidated, vec!["row_7"]);
    }

    /// 别的 400 不是票的问题：不重发，原样报错。
    #[tokio::test]
    async fn other_400_is_not_repaired() {
        let bad = json_response(
            400,
            "Bad Request",
            json!({ "error": { "message": "Invalid value for 'input'.", "code": "invalid_value" } }),
        );
        let (addr, captured) = serve(vec![bad, sse_response(&[])]).await;
        let mut cfg = config();
        cfg.base_url = Some(format!("http://{addr}/v1"));

        let provider = OpenAiResponsesProvider::new(cfg.clone()).expect("构造");
        let (event_tx, _rx) = mpsc::unbounded_channel();
        let (result, phase) = provider
            .execute_stream(
                &[ticketed_assistant(&cfg, "row_7")],
                &tools(),
                &event_tx,
                None,
                None,
            )
            .await;
        assert!(matches!(
            result,
            Err(LlmError::HttpStatus { status: 400, .. })
        ));
        assert_eq!(phase, RequestPhase::Probing);
        assert_eq!(captured.lock().unwrap().len(), 1, "不许重发");
    }

    /// 没带票的请求遇到同样文案的 400 也不算票被拒（无可丢）。
    #[tokio::test]
    async fn rejection_without_tickets_is_not_repaired() {
        let rejected = json_response(
            400,
            "Bad Request",
            json!({ "error": { "message": "x", "code": "invalid_encrypted_content" } }),
        );
        let (addr, captured) = serve(vec![rejected, sse_response(&[])]).await;
        let mut cfg = config();
        cfg.base_url = Some(format!("http://{addr}/v1"));

        let provider = OpenAiResponsesProvider::new(cfg.clone()).expect("构造");
        let (event_tx, _rx) = mpsc::unbounded_channel();
        let (result, _) = provider
            .execute_stream(&[LlmMessage::user("hi")], &[], &event_tx, None, None)
            .await;
        assert!(matches!(
            result,
            Err(LlmError::HttpStatus { status: 400, .. })
        ));
        assert_eq!(captured.lock().unwrap().len(), 1);
    }

    /// 流中途接口自己报错：按 `StreamFailed` 交出，限流类标成可重试。
    #[tokio::test]
    async fn mid_stream_failure_is_stream_failed() {
        let frames = vec![
            json!({ "type": "response.created", "response": { "id": "r" } }),
            json!({ "type": "error", "code": "rate_limit_exceeded", "message": "Rate limit reached" }),
        ];
        let (addr, _) = serve(vec![sse_response(&frames)]).await;
        let mut cfg = config();
        cfg.base_url = Some(format!("http://{addr}/v1"));

        let provider = OpenAiResponsesProvider::new(cfg.clone()).expect("构造");
        let (event_tx, _rx) = mpsc::unbounded_channel();
        let (result, phase) = provider
            .execute_stream(&[LlmMessage::user("hi")], &[], &event_tx, None, None)
            .await;
        assert_eq!(phase, RequestPhase::Streaming);
        match result {
            Err(LlmError::StreamFailed {
                transient, code, ..
            }) => {
                assert!(transient);
                assert_eq!(code.as_deref(), Some("rate_limit_exceeded"));
            }
            other => panic!("应为 StreamFailed: {other:?}"),
        }
    }

    /// 服务端收完请求后挂起不应答：首字超时兜底，阶段停在首包之前。
    #[tokio::test(start_paused = true)]
    async fn header_wait_times_out_as_probing() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut stream).await;
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        });
        let mut cfg = config();
        cfg.base_url = Some(format!("http://{addr}/v1"));

        let provider = OpenAiResponsesProvider::new(cfg.clone()).expect("构造");
        let (event_tx, _rx) = mpsc::unbounded_channel();
        let (result, phase) = provider
            .execute_stream(&[LlmMessage::user("hi")], &[], &event_tx, None, None)
            .await;
        assert_eq!(phase, RequestPhase::Probing);
        match result {
            Err(LlmError::Timeout { detail }) => assert!(detail.contains("首字超时"), "{detail}"),
            other => panic!("应为首字超时: {other:?}"),
        }
    }
}
