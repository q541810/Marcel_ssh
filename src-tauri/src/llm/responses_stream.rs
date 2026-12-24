//! Responses 协议的流式解析：把 `text/event-stream` 的行逐条喂进来，翻成 Marcel
//! 通用的 [`StreamEvent`]，收尾时拼出最终消息与「回程票」。
//!
//! # 与 chat/completions 的差别
//!
//! - 没有 `data: [DONE]` 哨兵，靠**带类型的终态事件**收尾：`response.completed` /
//!   `response.incomplete` / `response.failed`；另有独立的 `error` 事件。终态一到就
//!   不再等对端关连接（个别中转会多拖一段）。中转在末尾多发一行 `[DONE]` 也认，忽略。
//! - 事件种类很多且还在增加（联网搜索、代码解释器、MCP、图片生成……），
//!   **不认识的类型一律忽略**，只有解析不出 JSON 的行才计数报错。
//! - 工具调用按 `output_index` 聚合：`output_item.added` 给 `call_id` 与名字，
//!   `function_call_arguments.delta` 给参数增量，`output_item.done` 给完整参数。
//! - 加密思考（回程票的密文）只在 `output_item.done` / 终态事件的 `response.output`
//!   里才有，所以回程票从**完整的条目**里取，不从增量里攒。
use std::collections::{BTreeMap, HashSet};

use serde_json::Value;
use tokio::sync::mpsc;

use crate::llm::error::LlmError;
use crate::llm::provider::{LlmMessage, TokenUsage, ToolCall};
use crate::llm::responses_replay::ProviderOutput;
use crate::llm::stream_common::{assemble_final_message, TextSink};
use crate::llm::streaming::StreamEvent;

/// Responses 协议的工具参数字符串 → 参数值。**宽容，但不做部分修复**：
/// - 空串 / 纯空白 / `null` → `{}`（「没给参数」，不按解析失败处理——部分兼容端点
///   对无参工具就回空串）；
/// - 合法 JSON → 原值；
/// - 解析失败 → 保留原始字符串（工具层按无法解析报错给模型自纠，不执行）。
///
/// 与 chat/completions 的老口径（`stream_common::PartialToolCall::into_tool_call`：
/// 解析失败一律保留原串，空串也算失败）刻意不同——老路径的行为不动，所以它不放进
/// 共用零件里。
fn lenient_tool_arguments(arguments: &str) -> serde_json::Value {
    if arguments.trim().is_empty() {
        return serde_json::Value::Object(Default::default());
    }
    match serde_json::from_str::<serde_json::Value>(arguments) {
        Ok(serde_json::Value::Null) => serde_json::Value::Object(Default::default()),
        Ok(value) => value,
        Err(_) => serde_json::Value::String(arguments.to_string()),
    }
}

/// 流式状态机：一行一行喂，收尾时 `finish`。
pub(crate) struct ResponsesStream {
    text: String,
    reasoning: String,
    /// `output_index` → 调用（按 index 升序即模型给出的并行调用顺序）。
    calls: BTreeMap<u64, PartialCall>,
    /// `output_index` → 已完成的原始条目。
    items: BTreeMap<u64, Value>,
    /// 已经实时收到过的文本 / 拒答分段，完成帧只补缺失，不重复追加。
    text_parts_seen: HashSet<String>,
    refusal_parts_seen: HashSet<String>,
    /// 终态 `response.output` 重建出的完整正文；存在时以它为准，纠正残缺增量。
    final_content: Option<String>,
    terminal: Option<Terminal>,
    consecutive_parse_errors: u32,
}

struct PartialCall {
    call_id: String,
    name: String,
    arguments: String,
    announced: bool,
}

enum Terminal {
    /// `response.completed` / `response.incomplete`（后者带未完成原因）。
    Done { incomplete_reason: Option<String> },
    /// `response.failed` / `error`：接口在响应途中自己报的错。
    Failed {
        code: Option<String>,
        message: String,
    },
}

impl ResponsesStream {
    pub(crate) fn new() -> Self {
        Self {
            text: String::new(),
            reasoning: String::new(),
            calls: BTreeMap::new(),
            items: BTreeMap::new(),
            text_parts_seen: HashSet::new(),
            refusal_parts_seen: HashSet::new(),
            final_content: None,
            terminal: None,
            consecutive_parse_errors: 0,
        }
    }

    pub(crate) fn is_terminal(&self) -> bool {
        self.terminal.is_some()
    }

    /// 只允许用可以由 Marcel 在下一轮完整重建的输出续传。
    pub(super) fn replayable_items(&self) -> impl Iterator<Item = &Value> {
        self.items.values()
    }

    /// 喂一行（已去掉行尾换行）。终态事件返回后调用方应停止读取。
    pub(crate) fn feed(
        &mut self,
        line: &str,
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        sink: Option<TextSink<'_>>,
    ) -> Result<(), LlmError> {
        let Some(payload) = line.strip_prefix("data:") else {
            return Ok(());
        };
        let payload = payload.trim();
        if payload.is_empty() || payload == "[DONE]" {
            return Ok(());
        }
        let event: Value = match serde_json::from_str(payload) {
            Ok(v) => {
                self.consecutive_parse_errors = 0;
                v
            }
            Err(e) => {
                self.consecutive_parse_errors += 1;
                log::warn!("无法解析 Responses SSE 数据: {} | 原文: {}", e, payload);
                if self.consecutive_parse_errors >= 3 {
                    return Err(LlmError::ParseError(format!(
                        "LLM 流式响应连续解析失败 ({} 次): 最近错误: {}",
                        self.consecutive_parse_errors, e
                    )));
                }
                return Ok(());
            }
        };

        self.feed_event(event, event_tx, sink)
    }

    pub(super) fn feed_event(
        &mut self,
        mut event: Value,
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        sink: Option<TextSink<'_>>,
    ) -> Result<(), LlmError> {
        let event_type = event.get("type").and_then(Value::as_str).unwrap_or("");
        match event_type {
            "response.output_item.added" => self.on_item_added(&event, event_tx),
            "response.output_text.delta" => {
                if let Some(delta) = event.get("delta").and_then(Value::as_str) {
                    self.text_parts_seen.insert(part_key(&event));
                    self.push_text(delta, event_tx, sink);
                }
            }
            // 拒答是确定性结果，必须作为可见正文交给上层；不能落成空响应反复重试。
            "response.refusal.delta" => {
                if let Some(delta) = event.get("delta").and_then(Value::as_str) {
                    self.refusal_parts_seen.insert(part_key(&event));
                    self.push_text(delta, event_tx, sink);
                }
            }
            "response.refusal.done" => {
                let key = part_key(&event);
                if self.refusal_parts_seen.insert(key) {
                    if let Some(refusal) = event.get("refusal").and_then(Value::as_str) {
                        self.push_text(refusal, event_tx, sink);
                    }
                }
            }
            // 思考摘要与原始思考文本都算思维链（要不要摘要由 extra_body 的
            // `reasoning.summary` 决定；默认不要，OpenAI 推理模型就只回密文）。
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(delta) = event.get("delta").and_then(Value::as_str) {
                    self.push_reasoning(delta, event_tx);
                }
            }
            "response.function_call_arguments.delta" => self.on_arguments_delta(&event, event_tx),
            "response.function_call_arguments.done" => self.on_arguments_done(&event),
            "response.output_item.done" => self.on_item_done(&mut event, event_tx, sink),
            "response.completed" | "response.incomplete" => {
                self.on_finished(&mut event, event_tx, sink)
            }
            "response.failed" => {
                let response = event.get("response");
                self.terminal = Some(Terminal::Failed {
                    code: response
                        .and_then(|r| r.get("error"))
                        .and_then(|e| e.get("code"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    message: provider_error_message(response.and_then(|r| r.get("error")), &event),
                });
            }
            "error" => {
                self.terminal = Some(Terminal::Failed {
                    code: event
                        .pointer("/error/code")
                        .or_else(|| event.get("code"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    message: provider_error_message(
                        Some(event.get("error").unwrap_or(&event)),
                        &event,
                    ),
                });
            }
            // 不认识的事件类型：接口还在加新事件，忽略
            _ => {}
        }
        Ok(())
    }

    /// 收尾：终态是失败就报错；否则拼最终消息，带得上回程票就挂上。
    pub(crate) fn finish(mut self, model: &str, base_url: &str) -> Result<LlmMessage, LlmError> {
        let incomplete_reason = match self.terminal.take() {
            Some(Terminal::Failed { code, message }) => {
                let transient = error_is_transient(code.as_deref());
                return Err(LlmError::StreamFailed {
                    code,
                    message,
                    transient,
                });
            }
            Some(Terminal::Done { incomplete_reason }) => incomplete_reason,
            None => None,
        };

        // 原始条目只用于续传核对和取票，解析长工具参数前先释放。
        let output = self.provider_output(model, base_url);
        drop(self.items);
        let tool_calls: Vec<ToolCall> = self
            .calls
            .into_values()
            .filter(|call| !call.call_id.is_empty())
            .map(|call| ToolCall {
                id: call.call_id,
                name: call.name,
                arguments: lenient_tool_arguments(&call.arguments),
            })
            .collect();

        let finish_reason = match incomplete_reason {
            Some(reason) => finish_reason_of(&reason).to_string(),
            // 没等到终态就对端关了连接（与 chat/completions 的宽容口径一致：有什么算什么）
            None if !tool_calls.is_empty() => "tool_calls".to_string(),
            None => "stop".to_string(),
        };

        let content = self.final_content.take().unwrap_or(self.text);
        let mut msg =
            assemble_final_message(content, self.reasoning, tool_calls, Some(finish_reason));
        if let Some(output) = output {
            msg.provider_output = output.to_json();
        }
        Ok(msg)
    }

    /// 从完整条目里取回程票：至少有一条带非空密文的思考条目才值得存。
    fn provider_output(&self, model: &str, base_url: &str) -> Option<ProviderOutput> {
        // 普通文本响应没有回程票，不为裁剪再复制一份正文。
        let has_ticket = self.items.values().any(|item| {
            item.get("type").and_then(Value::as_str) == Some("reasoning")
                && item
                    .get("encrypted_content")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
        });
        has_ticket.then(|| {
            let items = self
                .items
                .values()
                .filter_map(trim_item_for_replay)
                .collect();
            ProviderOutput::new(model, base_url, items)
        })
    }

    fn on_item_added(&mut self, event: &Value, event_tx: &mpsc::UnboundedSender<StreamEvent>) {
        let Some(item) = event.get("item") else {
            return;
        };
        if item.get("type").and_then(Value::as_str) == Some("function_call") {
            let index = output_index_of(event, self.calls.len());
            let mut call = PartialCall {
                call_id: str_field(item, "call_id"),
                name: str_field(item, "name"),
                // added 帧里通常还没有参数；兼容端点可能一次给全
                arguments: str_field(item, "arguments"),
                announced: false,
            };
            // 与 chat/completions 同口径：id 与名字都到了才广播 start
            //（前端靠 start 按 id 注册路由）。
            if !call.call_id.is_empty() && !call.name.is_empty() {
                call.announced = true;
                let _ = event_tx.send(StreamEvent::ToolCallStart {
                    id: call.call_id.clone(),
                    name: call.name.clone(),
                });
            }
            self.calls.insert(index, call);
        }
    }

    fn on_arguments_delta(&mut self, event: &Value, event_tx: &mpsc::UnboundedSender<StreamEvent>) {
        let (Some(index), Some(delta)) = (
            event.get("output_index").and_then(Value::as_u64),
            event.get("delta").and_then(Value::as_str),
        ) else {
            return;
        };
        let Some(call) = self.calls.get_mut(&index) else {
            return;
        };
        call.arguments.push_str(delta);
        if !call.call_id.is_empty() {
            let _ = event_tx.send(StreamEvent::ToolCallDelta {
                id: call.call_id.clone(),
                arguments_delta: delta.to_string(),
            });
        }
    }

    fn on_arguments_done(&mut self, event: &Value) {
        let (Some(index), Some(arguments)) = (
            event.get("output_index").and_then(Value::as_u64),
            event.get("arguments").and_then(Value::as_str),
        ) else {
            return;
        };
        if !arguments.is_empty() {
            if let Some(call) = self.calls.get_mut(&index) {
                // done 帧是完整参数，必须覆盖途中可能残缺的增量。
                call.arguments = arguments.to_string();
            }
        }
    }

    fn on_item_done(
        &mut self,
        event: &mut Value,
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        sink: Option<TextSink<'_>>,
    ) {
        let index = output_index_of(event, self.items.len());
        let Some(item) = event.get_mut("item") else {
            return;
        };
        match item.get("type").and_then(Value::as_str) {
            Some("function_call") => self.upsert_call(index, item, event_tx, true),
            Some("message") => self.recover_message_content(item, index, event_tx, sink),
            _ => {}
        }
        self.items.insert(index, item.take());
    }

    fn on_finished(
        &mut self,
        event: &mut Value,
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        sink: Option<TextSink<'_>>,
    ) {
        // 终态事件带完整 output：以它为准（比途中攒的 done 帧更权威）。
        if let Some(output) = event
            .pointer_mut("/response/output")
            .and_then(Value::as_array_mut)
        {
            self.items.clear();
            let final_content = content_from_output(output);
            for (index, item) in output.drain(..).enumerate() {
                if item.get("type").and_then(Value::as_str) == Some("function_call") {
                    self.upsert_call(index as u64, &item, event_tx, true);
                }
                self.items.insert(index as u64, item);
            }
            if let Some(content) = final_content.as_deref() {
                // 增量已经完整就不要再广播；只补终态比实时文本多出来的后缀。
                if self.text.is_empty() {
                    self.push_text(content, event_tx, sink);
                } else if content.len() > self.text.len() && content.starts_with(&self.text) {
                    self.push_text(&content[self.text.len()..], event_tx, sink);
                }
            }
            self.final_content = final_content;
        }
        let response = event.get("response");
        if let Some(usage) = response.and_then(|r| r.get("usage")).and_then(usage_from) {
            let _ = event_tx.send(StreamEvent::Usage { usage });
        }
        self.terminal = Some(Terminal::Done {
            incomplete_reason: response
                .and_then(|r| r.pointer("/incomplete_details/reason"))
                .and_then(Value::as_str)
                .map(str::to_owned),
        });
    }

    /// 用完成帧补齐一次工具调用；`replace_arguments` 为真时完整参数覆盖残缺增量。
    fn upsert_call(
        &mut self,
        index: u64,
        item: &Value,
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        replace_arguments: bool,
    ) {
        let call = self.calls.entry(index).or_insert_with(|| PartialCall {
            call_id: String::new(),
            name: String::new(),
            arguments: String::new(),
            announced: false,
        });
        if call.call_id.is_empty() {
            call.call_id = str_field(item, "call_id");
        }
        if call.name.is_empty() {
            call.name = str_field(item, "name");
        }
        let arguments = str_field(item, "arguments");
        if !arguments.is_empty() && (replace_arguments || call.arguments.is_empty()) {
            call.arguments = arguments;
        }
        if !call.announced && !call.call_id.is_empty() && !call.name.is_empty() {
            call.announced = true;
            let _ = event_tx.send(StreamEvent::ToolCallStart {
                id: call.call_id.clone(),
                name: call.name.clone(),
            });
        }
    }

    /// 完成帧里的message content 补救缺失的文本/拒答增量；已收到的分段不重复追加。
    fn recover_message_content(
        &mut self,
        item: &Value,
        output_index: u64,
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        sink: Option<TextSink<'_>>,
    ) {
        let Some(content) = item.get("content").and_then(Value::as_array) else {
            return;
        };
        for (content_index, part) in content.iter().enumerate() {
            let key = item_part_key(item, output_index, content_index);
            match part.get("type").and_then(Value::as_str) {
                Some("output_text") => {
                    if self.text_parts_seen.insert(key) {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            self.push_text(text, event_tx, sink);
                        }
                    }
                }
                Some("refusal") => {
                    if self.refusal_parts_seen.insert(key) {
                        if let Some(text) = part.get("refusal").and_then(Value::as_str) {
                            self.push_text(text, event_tx, sink);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn push_text(
        &mut self,
        delta: &str,
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        sink: Option<TextSink<'_>>,
    ) {
        if delta.is_empty() {
            return;
        }
        self.text.push_str(delta);
        let _ = event_tx.send(StreamEvent::TextDelta {
            text: delta.to_string(),
        });
        if let Some(s) = sink {
            (s.delta)(delta);
        }
    }

    fn push_reasoning(&mut self, delta: &str, event_tx: &mpsc::UnboundedSender<StreamEvent>) {
        if delta.is_empty() {
            return;
        }
        self.reasoning.push_str(delta);
        let _ = event_tx.send(StreamEvent::ThinkingDelta {
            text: delta.to_string(),
        });
    }
}

/// `output_index`；缺省时顺延到「最后一个已登记条目之后」。
fn output_index_of(event: &Value, fallback_len: usize) -> u64 {
    event
        .get("output_index")
        .and_then(Value::as_u64)
        .unwrap_or(fallback_len as u64)
}

/// 流式事件里一个内容分段的稳定键；兼容端点缺 item_id 时退回 output_index。
fn part_key(event: &Value) -> String {
    let content_index = event
        .get("content_index")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if let Some(item_id) = event.get("item_id").and_then(Value::as_str) {
        return format!("{item_id}:{content_index}");
    }
    format!(
        "{}:{content_index}",
        event
            .get("output_index")
            .and_then(Value::as_u64)
            .unwrap_or(0)
    )
}

fn item_part_key(item: &Value, output_index: u64, content_index: usize) -> String {
    if let Some(item_id) = item.get("id").and_then(Value::as_str) {
        return format!("{item_id}:{content_index}");
    }
    format!("{output_index}:{content_index}")
}

/// 终态 output 的完整可见正文；没有 message 文本/拒答时返回 None，保留增量兜底。
fn content_from_output(output: &[Value]) -> Option<String> {
    let mut content = String::new();
    let mut has_content = false;
    for item in output {
        if item.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        let Some(parts) = item.get("content").and_then(Value::as_array) else {
            continue;
        };
        for part in parts {
            let text = match part.get("type").and_then(Value::as_str) {
                Some("output_text") => part.get("text").and_then(Value::as_str),
                Some("refusal") => part.get("refusal").and_then(Value::as_str),
                _ => None,
            };
            if let Some(text) = text.filter(|text| !text.is_empty()) {
                content.push_str(text);
                has_content = true;
            }
        }
    }
    has_content.then_some(content)
}

fn str_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// 未完成原因 → chat/completions 的 `finish_reason` 口径（上层只认 `length` /
/// `content_filter`）。认不出的未完成原因也按 `length` 处理：没说完就是没说完。
fn finish_reason_of(incomplete_reason: &str) -> &'static str {
    match incomplete_reason {
        "content_filter" => "content_filter",
        _ => "length",
    }
}

/// 用量：`input_tokens / output_tokens / input_tokens_details.cached_tokens /
/// output_tokens_details.reasoning_tokens`。两个主字段一个都没有 = 没报用量（不发，
/// 上层会退回本地估算）。
fn usage_from(usage: &Value) -> Option<TokenUsage> {
    let input = usage.get("input_tokens").and_then(Value::as_u64);
    let output = usage.get("output_tokens").and_then(Value::as_u64);
    let count = |v: Option<u64>| v.and_then(|n| u32::try_from(n).ok());
    let (input, output) = (count(input)?, count(output).unwrap_or(0));
    let total = usage
        .get("total_tokens")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(input.saturating_add(output));
    Some(TokenUsage {
        prompt_tokens: input,
        completion_tokens: output,
        total_tokens: total,
        reasoning_tokens: usage
            .pointer("/output_tokens_details/reasoning_tokens")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        cached_read_tokens: usage
            .pointer("/input_tokens_details/cached_tokens")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
    })
}

/// 接口自报的错误文案：优先 `error.message`，退回事件自身的 `message` / `param`，
/// 都没有就写「未知原因」，绝不留空。
fn provider_error_message(error: Option<&Value>, event: &Value) -> String {
    error
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .or_else(|| event.get("message").and_then(Value::as_str))
        .map(str::to_owned)
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| {
            event
                .get("param")
                .and_then(Value::as_str)
                .map(|p| format!("参数 {p} 不被接受"))
                .unwrap_or_else(|| "未知原因".to_string())
        })
}

/// 中途失败是否值得重试：限流、过载、服务端内部错误算；参数错、鉴权错不算。
fn error_is_transient(code: Option<&str>) -> bool {
    let Some(code) = code else {
        return false;
    };
    let code = code.to_ascii_lowercase();
    code.contains("rate_limit")
        || code.contains("overload")
        || matches!(
            code.as_str(),
            "server_error"
                | "service_unavailable"
                | "internal_error"
                | "timeout"
                | "temporarily_unavailable"
        )
}

/// 裁剪到回传需要的字段（体积只留给真正要带回接口的东西）。
fn trim_item_for_replay(item: &Value) -> Option<Value> {
    let take = |key: &str| item.get(key).cloned().unwrap_or(Value::Null);
    match item.get("type").and_then(Value::as_str)? {
        "reasoning" => Some(serde_json::json!({
            "type": "reasoning",
            "id": take("id"),
            "encrypted_content": take("encrypted_content"),
            "summary": item.get("summary").cloned().unwrap_or_else(|| serde_json::json!([])),
        })),
        "message" => Some(serde_json::json!({
            "type": "message",
            "id": take("id"),
            "phase": take("phase"),
            // 分段正文用来说明 reasoning 原来的后继位置；注解等无关字段不落票。
            "content": item
                .get("content")
                .and_then(Value::as_array)
                .map(|parts| {
                    parts
                        .iter()
                        .filter_map(|part| match part.get("type").and_then(Value::as_str) {
                            Some("output_text") => Some(serde_json::json!({
                                "type": "output_text",
                                "text": part.get("text").cloned().unwrap_or(Value::Null),
                            })),
                            Some("refusal") => Some(serde_json::json!({
                                "type": "refusal",
                                "refusal": part.get("refusal").cloned().unwrap_or(Value::Null),
                            })),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_else(|| Vec::new()),
        })),
        "function_call" => Some(serde_json::json!({
            "type": "function_call",
            "id": take("id"),
            "call_id": take("call_id"),
        })),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const MODEL: &str = "gpt-6.1-terra";
    const BASE: &str = "https://gateway.example.com/v1";

    fn feed_all(
        state: &mut ResponsesStream,
        frames: &[Value],
    ) -> mpsc::UnboundedReceiver<StreamEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        for frame in frames {
            state
                .feed(&format!("data: {}", frame), &tx, None)
                .expect("feed ok");
        }
        rx
    }

    fn events_of(mut rx: mpsc::UnboundedReceiver<StreamEvent>) -> Vec<StreamEvent> {
        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        events
    }

    fn text_frames(text: &str) -> Vec<Value> {
        vec![
            serde_json::json!({ "type": "response.created", "response": { "id": "resp_3", "created_at": 1, "model": MODEL } }),
            serde_json::json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "message", "id": "msg_3" } }),
            serde_json::json!({ "type": "response.output_text.delta", "item_id": "msg_3", "delta": text }),
            serde_json::json!({ "type": "response.output_item.done", "output_index": 0, "item": { "type": "message", "id": "msg_3", "status": "completed", "role": "assistant", "content": [{ "type": "output_text", "text": text, "annotations": [] }] } }),
            serde_json::json!({ "type": "response.completed", "response": { "id": "resp_3", "status": "completed", "output": [], "usage": { "input_tokens": 75, "input_tokens_details": { "cached_tokens": 64 }, "output_tokens": 1186, "output_tokens_details": { "reasoning_tokens": 1024 }, "total_tokens": 1261 } } }),
        ]
    }

    /// ZCode 线上形状测试里的真实帧序列：思考 → 摘要两段 → 密文 → 工具调用。
    fn reasoning_and_tool_call_frames() -> Vec<Value> {
        vec![
            serde_json::json!({ "type": "response.created", "response": { "id": "resp_1", "created_at": 1, "model": MODEL } }),
            serde_json::json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "reasoning", "id": "rs_1", "encrypted_content": null } }),
            serde_json::json!({ "type": "response.reasoning_summary_part.added", "item_id": "rs_1", "summary_index": 0 }),
            serde_json::json!({ "type": "response.reasoning_summary_text.delta", "item_id": "rs_1", "summary_index": 0, "delta": "first summary" }),
            serde_json::json!({ "type": "response.reasoning_summary_part.done", "item_id": "rs_1", "summary_index": 0 }),
            serde_json::json!({ "type": "response.reasoning_summary_part.added", "item_id": "rs_1", "summary_index": 1 }),
            serde_json::json!({ "type": "response.reasoning_summary_text.delta", "item_id": "rs_1", "summary_index": 1, "delta": "second summary" }),
            serde_json::json!({ "type": "response.reasoning_summary_part.done", "item_id": "rs_1", "summary_index": 1 }),
            serde_json::json!({ "type": "response.output_item.done", "output_index": 0, "item": { "type": "reasoning", "id": "rs_1", "encrypted_content": "opaque-encrypted-reasoning", "summary": [] } }),
            serde_json::json!({ "type": "response.output_item.added", "output_index": 1, "item": { "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "Read", "arguments": "" } }),
            serde_json::json!({ "type": "response.function_call_arguments.delta", "item_id": "fc_1", "output_index": 1, "delta": "{\"path\":" }),
            serde_json::json!({ "type": "response.function_call_arguments.delta", "item_id": "fc_1", "output_index": 1, "delta": "\"README.md\"}" }),
            serde_json::json!({ "type": "response.output_item.done", "output_index": 1, "item": { "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "Read", "arguments": "{\"path\":\"README.md\"}", "status": "completed" } }),
            serde_json::json!({ "type": "response.completed", "response": { "usage": { "input_tokens": 10, "output_tokens": 5, "total_tokens": 15 } } }),
        ]
    }

    #[test]
    fn completed_items_take_over_payloads_and_terminal_output_wins() {
        let mut state = ResponsesStream::new();
        let (tx, rx) = mpsc::unbounded_channel();
        let part = json!({"type":"response.output_item.done","output_index":0,
            "item":{"type":"message","content":[{"type":"output_text","text":"开头"}]}});
        let ptr = part["item"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .as_ptr();
        state.feed_event(part, &tx, None).unwrap();
        assert_eq!(
            state.items[&0]["content"][0]["text"]
                .as_str()
                .unwrap()
                .as_ptr(),
            ptr
        );

        let text = format!("开头{}", "完整正文🙂".repeat(4096));
        let done = json!({"type":"response.completed","response":{"output":[
            {"type":"message","content":[{"type":"output_text","text":text}]},
            {"type":"function_call","name":"Read","call_id":"c","arguments":"{\"path\":\"a\"}"}
        ]}});
        let ptr = done["response"]["output"][0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .as_ptr();
        state.feed_event(done, &tx, None).unwrap();
        assert_eq!(
            state.items[&0]["content"][0]["text"]
                .as_str()
                .unwrap()
                .as_ptr(),
            ptr
        );
        let msg = state.finish(MODEL, BASE).unwrap();
        assert!(msg.provider_output.is_none());
        assert_eq!(msg.content, text);
        assert_eq!(msg.tool_calls.unwrap()[0].arguments, json!({"path":"a"}));
        let streamed: String = events_of(rx)
            .into_iter()
            .filter_map(|ev| match ev {
                StreamEvent::TextDelta { text } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(streamed, text);
    }

    #[test]
    fn text_stream_yields_deltas_usage_and_stop() {
        let mut state = ResponsesStream::new();
        let events = events_of(feed_all(&mut state, &text_frames("done")));
        assert!(matches!(
            events.as_slice(),
            [StreamEvent::TextDelta { text }, StreamEvent::Usage { .. }] if text == "done"
        ));
        let msg = state.finish(MODEL, BASE).expect("ok");
        assert_eq!(msg.content, "done");
        assert_eq!(msg.finish_reason.as_deref(), Some("stop"));
        assert!(msg.provider_output.is_none(), "没有密文的回复不存回程票");
    }

    #[test]
    fn refusal_delta_and_terminal_content_are_visible_once() {
        let mut state = ResponsesStream::new();
        let events = events_of(feed_all(
            &mut state,
            &[
                json!({ "type": "response.refusal.delta", "item_id": "msg_r", "output_index": 0, "content_index": 0, "delta": "不能" }),
                json!({ "type": "response.refusal.done", "item_id": "msg_r", "output_index": 0, "content_index": 0, "refusal": "不能帮你" }),
                json!({ "type": "response.completed", "response": { "output": [{
                    "type": "message", "id": "msg_r", "role": "assistant",
                    "content": [{ "type": "refusal", "refusal": "不能帮你" }]
                }] } }),
            ],
        ));
        let streamed: String = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(streamed, "不能帮你", "拒答只广播一次完整文本");
        let msg = state.finish(MODEL, BASE).unwrap();
        assert_eq!(msg.content, "不能帮你");
        assert_eq!(msg.finish_reason.as_deref(), Some("stop"));
    }

    #[test]
    fn terminal_only_refusal_and_text_are_recovered() {
        let mut state = ResponsesStream::new();
        let _events = feed_all(
            &mut state,
            &[
                json!({ "type": "response.completed", "response": { "output": [{
                "type": "message", "id": "msg_r", "role": "assistant",
                "content": [
                    { "type": "output_text", "text": "先说明：" },
                    { "type": "refusal", "refusal": "不能执行。" }
                ]
            }] } }),
            ],
        );
        assert_eq!(
            state.finish(MODEL, BASE).unwrap().content,
            "先说明：不能执行。"
        );
    }

    #[test]
    fn done_and_terminal_frames_repair_partial_tool_arguments() {
        for final_frame in [
            json!({ "type": "response.output_item.done", "output_index": 0, "item": {
                "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "Read",
                "arguments": "{\"path\":\"README.md\"}"
            } }),
            json!({ "type": "response.function_call_arguments.done", "output_index": 0, "item_id": "fc_1", "arguments": "{\"path\":\"README.md\"}" }),
            json!({ "type": "response.completed", "response": { "output": [{
                "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "Read",
                "arguments": "{\"path\":\"README.md\"}"
            }] } }),
        ] {
            let mut state = ResponsesStream::new();
            let (tx, _rx) = mpsc::unbounded_channel();
            for frame in [
                json!({ "type": "response.output_item.added", "output_index": 0, "item": {
                    "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "Read", "arguments": ""
                } }),
                json!({ "type": "response.function_call_arguments.delta", "output_index": 0, "item_id": "fc_1", "delta": "{\"path\":" }),
                final_frame,
            ] {
                state.feed(&format!("data: {frame}"), &tx, None).unwrap();
            }
            let call = state
                .finish(MODEL, BASE)
                .unwrap()
                .tool_calls
                .expect("tool call");
            assert_eq!(call[0].arguments, json!({ "path": "README.md" }));
        }
    }

    #[test]
    fn terminal_only_function_call_is_not_dropped() {
        let mut state = ResponsesStream::new();
        let events = events_of(feed_all(
            &mut state,
            &[
                json!({ "type": "response.completed", "response": { "output": [{
                "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "Read",
                "arguments": "{\"path\":\"README.md\"}"
            }] } }),
            ],
        ));
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::ToolCallStart { id, name } if id == "call_1" && name == "Read"
        )));
        let call = state
            .finish(MODEL, BASE)
            .unwrap()
            .tool_calls
            .expect("tool call");
        assert_eq!(call[0].arguments, json!({ "path": "README.md" }));
    }

    #[test]
    fn terminal_text_completes_partial_delta_without_duplication() {
        let mut state = ResponsesStream::new();
        let events = events_of(feed_all(
            &mut state,
            &[
                json!({ "type": "response.output_text.delta", "item_id": "msg_1", "output_index": 0, "content_index": 0, "delta": "hel" }),
                json!({ "type": "response.completed", "response": { "output": [{
                    "type": "message", "id": "msg_1", "role": "assistant",
                    "content": [{ "type": "output_text", "text": "hello" }]
                }] } }),
            ],
        ));
        let streamed: String = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(streamed, "hello");
        assert_eq!(state.finish(MODEL, BASE).unwrap().content, "hello");
    }

    #[test]
    fn reasoning_and_tool_call_stream_assembles_call_and_ticket() {
        let mut state = ResponsesStream::new();
        let events = events_of(feed_all(&mut state, &reasoning_and_tool_call_frames()));
        let kinds: Vec<String> = events
            .iter()
            .map(|e| {
                serde_json::to_value(e).unwrap()["type"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        // start 必须先于参数增量
        let start = kinds
            .iter()
            .position(|k| *k == "toolCallStart")
            .expect("start");
        let delta = kinds
            .iter()
            .position(|k| *k == "toolCallDelta")
            .expect("delta");
        assert!(start < delta, "{kinds:?}");
        assert!(events.iter().any(|e| matches!(
            e,
            StreamEvent::ToolCallStart { id, name } if id == "call_1" && name == "Read"
        )));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, StreamEvent::ThinkingDelta { .. }))
                .map(|e| match e {
                    StreamEvent::ThinkingDelta { text } => text.as_str(),
                    _ => unreachable!(),
                })
                .collect::<String>(),
            "first summarysecond summary"
        );

        let msg = state.finish(MODEL, BASE).expect("ok");
        let calls = msg.tool_calls.expect("tool calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_1");
        assert_eq!(calls[0].name, "Read");
        assert_eq!(
            calls[0].arguments,
            serde_json::json!({ "path": "README.md" })
        );
        assert_eq!(msg.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(
            msg.reasoning_content.as_deref(),
            Some("first summarysecond summary")
        );

        // 回程票：带非空密文的思考条目才存；身份 = 模型 + 根地址
        let output: ProviderOutput =
            serde_json::from_str(&msg.provider_output.expect("ticket")).unwrap();
        assert_eq!(output.model, MODEL);
        assert_eq!(output.base_url, BASE);
        assert_eq!(
            output.items.len(),
            2,
            "reasoning + function_call: {:?}",
            output.items
        );
        assert_eq!(
            output.items[0]["encrypted_content"],
            "opaque-encrypted-reasoning"
        );
        assert_eq!(output.items[1]["id"], "fc_1");
        assert_eq!(output.items[1]["call_id"], "call_1");
    }

    #[test]
    fn completed_output_overrides_items_seen_mid_stream() {
        let mut state = ResponsesStream::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut frames = reasoning_and_tool_call_frames();
        frames.push(serde_json::json!({
            "type": "response.completed",
            "response": { "output": [
                { "type": "reasoning", "id": "rs_final", "encrypted_content": "final-enc", "summary": [] },
                { "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "Read", "arguments": "{}" }
            ] }
        }));
        for frame in &frames {
            state.feed(&format!("data: {frame}"), &tx, None).unwrap();
        }
        // 第二个终态：以最后到达的为准
        let msg = state.finish(MODEL, BASE).unwrap();
        let output: ProviderOutput = serde_json::from_str(&msg.provider_output.unwrap()).unwrap();
        assert_eq!(output.items[0]["id"], "rs_final");
        assert_eq!(output.items[0]["encrypted_content"], "final-enc");
    }

    #[test]
    fn incomplete_max_output_tokens_maps_to_length() {
        let mut state = ResponsesStream::new();
        let rx = feed_all(
            &mut state,
            &[
                serde_json::json!({ "type": "response.output_text.delta", "item_id": "m", "delta": "半截" }),
                serde_json::json!({ "type": "response.incomplete", "response": { "status": "incomplete", "incomplete_details": { "reason": "max_output_tokens" }, "usage": { "input_tokens": 3, "output_tokens": 9 } } }),
            ],
        );
        assert!(events_of(rx)
            .iter()
            .any(|e| matches!(e, StreamEvent::Usage { usage } if usage.completion_tokens == 9)));
        let msg = state.finish(MODEL, BASE).unwrap();
        assert_eq!(msg.finish_reason.as_deref(), Some("length"));
        assert_eq!(msg.content, "半截");
    }

    #[test]
    fn incomplete_content_filter_maps_to_content_filter() {
        let mut state = ResponsesStream::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        state
            .feed(
                r#"data: {"type":"response.incomplete","response":{"incomplete_details":{"reason":"content_filter"}}}"#,
                &tx,
                None,
            )
            .unwrap();
        assert_eq!(
            state.finish(MODEL, BASE).unwrap().finish_reason.as_deref(),
            Some("content_filter")
        );
    }

    #[test]
    fn failed_event_becomes_stream_failed_error() {
        let mut state = ResponsesStream::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        state
            .feed(
                r#"data: {"type":"response.failed","response":{"error":{"code":"server_error","message":"The server had an error"}}}"#,
                &tx,
                None,
            )
            .unwrap();
        assert!(state.is_terminal());
        match state.finish(MODEL, BASE) {
            Err(LlmError::StreamFailed {
                code, transient, ..
            }) => {
                assert_eq!(code.as_deref(), Some("server_error"));
                assert!(transient);
            }
            other => panic!("应为 StreamFailed: {other:?}"),
        }
    }

    #[test]
    fn error_event_without_code_uses_message() {
        let mut state = ResponsesStream::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        state
            .feed(r#"data: {"type":"error","code":"rate_limit_exceeded","message":"Rate limit reached"}"#, &tx, None)
            .unwrap();
        match state.finish(MODEL, BASE) {
            Err(LlmError::StreamFailed {
                code,
                message,
                transient,
            }) => {
                assert_eq!(code.as_deref(), Some("rate_limit_exceeded"));
                assert_eq!(message, "Rate limit reached");
                assert!(transient);
            }
            other => panic!("应为 StreamFailed: {other:?}"),
        }
    }

    #[test]
    fn non_transient_failure_code_is_not_retryable() {
        let mut state = ResponsesStream::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        state
            .feed(
                r#"data: {"type":"error","code":"invalid_prompt","message":"bad prompt"}"#,
                &tx,
                None,
            )
            .unwrap();
        match state.finish(MODEL, BASE) {
            Err(LlmError::StreamFailed { transient, .. }) => assert!(!transient),
            other => panic!("应为 StreamFailed: {other:?}"),
        }
    }

    #[test]
    fn unknown_events_and_done_sentinel_are_ignored() {
        let mut state = ResponsesStream::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        for line in [
            r#"data: {"type":"response.web_search_call.in_progress","item_id":"ws_1"}"#,
            "data: [DONE]",
            ": keep-alive comment",
            "event: response.output_text.delta",
            "",
        ] {
            state.feed(line, &tx, None).expect("ignored");
        }
        assert!(!state.is_terminal());
        let msg = state.finish(MODEL, BASE).unwrap();
        assert!(msg.content.is_empty());
        assert_eq!(msg.finish_reason.as_deref(), Some("stop"));
    }

    #[test]
    fn three_unparseable_lines_in_a_row_fail() {
        let mut state = ResponsesStream::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        assert!(state.feed("data: {not json", &tx, None).is_ok());
        assert!(state.feed("data: still not", &tx, None).is_ok());
        match state.feed("data: nope", &tx, None) {
            Err(LlmError::ParseError(_)) => {}
            other => panic!("应连续解析失败: {other:?}"),
        }
        // 中间夹一条合法行会把计数清零
        let mut state = ResponsesStream::new();
        state.feed("data: bad", &tx, None).unwrap();
        state
            .feed(r#"data: {"type":"response.created"}"#, &tx, None)
            .unwrap();
        state.feed("data: bad", &tx, None).unwrap();
        assert!(state.feed("data: bad", &tx, None).is_ok());
    }

    #[test]
    fn empty_arguments_become_empty_object() {
        let mut state = ResponsesStream::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        for frame in [
            serde_json::json!({ "type": "response.output_item.added", "output_index": 0, "item": { "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "ping", "arguments": "" } }),
            serde_json::json!({ "type": "response.output_item.done", "output_index": 0, "item": { "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "ping", "arguments": "" } }),
            serde_json::json!({ "type": "response.completed", "response": {} }),
        ] {
            state.feed(&format!("data: {frame}"), &tx, None).unwrap();
        }
        let calls = state
            .finish(MODEL, BASE)
            .unwrap()
            .tool_calls
            .expect("calls");
        assert_eq!(calls[0].arguments, serde_json::json!({}));
    }

    /// Responses 的宽容口径（与 chat/completions 的老口径刻意不同）：「没给参数」的三种
    /// 写法归成 `{}`，解析失败保留原串，合法 JSON 原值。
    #[test]
    fn lenient_tool_argument_rules() {
        assert_eq!(lenient_tool_arguments(""), serde_json::json!({}));
        assert_eq!(lenient_tool_arguments("  \n"), serde_json::json!({}));
        assert_eq!(lenient_tool_arguments("null"), serde_json::json!({}));
        assert_eq!(
            lenient_tool_arguments("ls -la"),
            serde_json::Value::String("ls -la".into())
        );
        assert_eq!(
            lenient_tool_arguments("{\"p\""),
            serde_json::Value::String("{\"p\"".into())
        );
        assert_eq!(
            lenient_tool_arguments(r#"{"path":"/a"}"#),
            serde_json::json!({ "path": "/a" })
        );
    }

    #[test]
    fn completed_without_usage_emits_no_usage() {
        let mut state = ResponsesStream::new();
        let rx = feed_all(
            &mut state,
            &[serde_json::json!({ "type": "response.completed", "response": { "usage": {} } })],
        );
        assert!(events_of(rx).is_empty(), "没报用量就不发 Usage");
    }

    #[test]
    fn sink_receives_text_deltas() {
        let mut state = ResponsesStream::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let seen2 = seen.clone();
        let sink = TextSink {
            reset: &|| {},
            delta: &move |d: &str| seen2.lock().unwrap().push_str(d),
        };
        for frame in text_frames("你好") {
            state
                .feed(&format!("data: {frame}"), &tx, Some(sink))
                .unwrap();
        }
        drop(tx);
        assert_eq!(*seen.lock().unwrap(), "你好");
    }
}
