//! 两种协议（chat/completions、responses）共用的请求内容拼装与流式收尾零件。
//!
//! 放在这里的东西与「线上的字段名」无关：用户消息的文本 / 图片 / 占位符降级、
//! 时间标记、工具调用参数的宽容解析、最终 `LlmMessage` 的组装。各协议适配器只把
//! 这些结果翻译成自己的线上形状。
use serde::Serialize;
use tokio::sync::mpsc;

use crate::llm::provider::{LlmMessage, LlmRole, ToolCall, IMAGE_PLACEHOLDER};
use crate::llm::streaming::StreamEvent;

/// 流式文本回调（用于压缩摘要等内嵌 LLM 调用）。
/// - `reset`：新一轮流开始前调用（重试会重新发起请求），调用方应清空已展示的进度文本。
/// - `delta`：每次收到内容增量时调用。
///
/// `pub`：它出现在公开方法（`OpenAiProvider::execute_stream` 等）的签名里。
#[derive(Clone, Copy)]
pub struct TextSink<'a> {
    pub reset: &'a (dyn Fn() + Send + Sync),
    pub delta: &'a (dyn Fn(&str) + Send + Sync),
}

/// 用户 / 系统消息的内容：纯文本，或「文本 + 图片」分段（视觉开启时）。
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum RequestContent {
    Text(String),
    Parts(Vec<RequestContentPart>),
}

impl RequestContent {
    /// 分段的 `(类型, 文本, 图片地址)` 三元组视图，供各协议适配器翻成自己的字段名。
    pub(crate) fn parts(&self) -> Vec<(&'static str, Option<&str>, Option<&str>)> {
        match self {
            Self::Text(text) => vec![("text", Some(text.as_str()), None)],
            Self::Parts(parts) => parts
                .iter()
                .map(|p| {
                    (
                        p.part_type,
                        p.text.as_deref(),
                        p.image_url.as_ref().map(|u| u.url.as_str()),
                    )
                })
                .collect(),
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct RequestContentPart {
    #[serde(rename = "type")]
    pub(crate) part_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) image_url: Option<RequestImageUrl>,
}

#[derive(Debug, Serialize)]
pub(crate) struct RequestImageUrl {
    pub(crate) url: String,
}

/// 降格的非首位系统消息在内容前加的声明：这条文本虽以 user 身份到达，
/// 但来自系统，不是用户发言（见 `LlmConfig.demote_non_leading_system`）。
pub(crate) const DEMOTED_SYSTEM_NOTICE: &str = "【系统消息，非用户发言】\n";

/// 给降格系统消息的内容加声明前缀。系统消息不携带图片（正常只会是纯文本）；
/// 异常形态（数组内容）时把声明插为首段文本。
pub(crate) fn prefix_demoted_system_notice(content: RequestContent) -> RequestContent {
    match content {
        RequestContent::Text(text) => {
            RequestContent::Text(format!("{DEMOTED_SYSTEM_NOTICE}{text}"))
        }
        RequestContent::Parts(mut parts) => {
            parts.insert(
                0,
                RequestContentPart {
                    part_type: "text",
                    text: Some(DEMOTED_SYSTEM_NOTICE.to_string()),
                    image_url: None,
                },
            );
            RequestContent::Parts(parts)
        }
    }
}

/// 读本机图片缓存，转成 `data:` 地址。协议无关的唯一取图入口。
fn image_data_url(rel: &str) -> Result<String, String> {
    crate::agent::image_store::read_image_data_url_cached(rel).map_err(|e| e.to_string())
}

/// `send_images`: true when vision is enabled (all image-bearing user turns keep images).
pub(crate) fn build_request_content(m: &LlmMessage, send_images: bool) -> RequestContent {
    // 带发送时刻的用户消息在这里补时间标记（只改发出去的文本，见 `request_text`）。
    let content = m.request_text();
    let paths = m.image_paths.as_ref().filter(|p| !p.is_empty());
    let Some(paths) = paths else {
        return RequestContent::Text(content.into_owned());
    };

    if !send_images || m.role != LlmRole::User {
        let mut text = content.to_string();
        append_image_placeholders(&mut text, paths.len());
        return RequestContent::Text(text);
    }

    let mut parts: Vec<RequestContentPart> = Vec::new();
    if !content.is_empty() {
        parts.push(RequestContentPart {
            part_type: "text",
            text: Some(content.to_string()),
            image_url: None,
        });
    }

    let mut loaded = 0usize;
    for rel in paths {
        match image_data_url(rel) {
            Ok(url) => {
                loaded += 1;
                parts.push(RequestContentPart {
                    part_type: "image_url",
                    text: None,
                    image_url: Some(RequestImageUrl { url }),
                });
            }
            Err(e) => {
                log::warn!("Failed to load image for LLM request ({}): {}", rel, e);
            }
        }
    }

    if loaded == 0 {
        // Missing files: degrade to placeholder text
        let mut text = content.to_string();
        append_image_placeholders(&mut text, paths.len());
        return RequestContent::Text(text);
    }

    if parts.len() == 1 && parts[0].part_type == "text" {
        RequestContent::Text(content.into_owned())
    } else {
        RequestContent::Parts(parts)
    }
}

pub(crate) fn append_image_placeholders(content: &mut String, count: usize) {
    if count == 0 {
        return;
    }
    let block = std::iter::repeat(IMAGE_PLACEHOLDER)
        .take(count)
        .collect::<Vec<_>>()
        .join(" ");
    if content.is_empty() {
        *content = block;
    } else if !content.contains(IMAGE_PLACEHOLDER) {
        content.push('\n');
        content.push_str(&block);
    }
}

/// 把一轮流式输出拼成最终消息（思维链不算正文；没有工具调用时不挂空列表）。
pub(crate) fn assemble_final_message(
    content: String,
    reasoning: String,
    tool_calls: Vec<ToolCall>,
    finish_reason: Option<String>,
) -> LlmMessage {
    let mut msg = LlmMessage::assistant(content);
    if !reasoning.is_empty() {
        msg.reasoning_content = Some(reasoning);
    }
    if !tool_calls.is_empty() {
        msg.tool_calls = Some(tool_calls);
    }
    msg.finish_reason = finish_reason;
    msg
}

/// 流式到达的工具调用（chat/completions 的 `delta.tool_calls` 分片形态）。
#[derive(Default)]
pub(crate) struct PartialToolCall {
    id: String,
    name: String,
    arguments: String,
    announced: bool,
}

impl PartialToolCall {
    pub(crate) fn apply_delta(
        &mut self,
        delta: DeltaToolCallParts<'_>,
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
    ) {
        // id / name 均取首次到达值（first-write-wins），防异常 provider 重发覆盖。
        if let Some(id) = delta.id {
            if self.id.is_empty() {
                self.id = id.to_string();
            }
        }
        if let Some(name) = delta.name {
            if self.name.is_empty() {
                self.name = name.to_string();
            }
        }
        // start 必须先于本 delta 的 ToolCallDelta 发出（前端靠 start 按 id 注册路由）。
        // 广播要求 id 与 name 均已到达：主流 provider 首个 delta 同时携带两者；
        // name 先到、id 后到的异常分片在 id 到达的那次 delta 上补广播。
        self.maybe_emit_start(event_tx);
        if let Some(args) = delta.arguments {
            self.arguments.push_str(args);
            if !self.id.is_empty() {
                let _ = event_tx.send(StreamEvent::ToolCallDelta {
                    id: self.id.clone(),
                    arguments_delta: args.to_string(),
                });
            }
        }
    }

    fn maybe_emit_start(&mut self, event_tx: &mpsc::UnboundedSender<StreamEvent>) {
        if !self.announced && !self.id.is_empty() && !self.name.is_empty() {
            self.announced = true;
            let _ = event_tx.send(StreamEvent::ToolCallStart {
                id: self.id.clone(),
                name: self.name.clone(),
            });
        }
    }

    pub(crate) fn into_tool_call(self) -> Option<ToolCall> {
        // 空 id 的调用没有可靠的回执路由（tool result 以 id 关联），丢弃；
        // 空 name 保留，交给 dispatcher 以 unknown-tool 错误反馈给模型。
        if self.id.is_empty() {
            return None;
        }
        Some(ToolCall {
            id: self.id,
            name: self.name,
            // chat/completions 的老口径：解析失败一律保留原串（空串也算失败）。
            arguments: serde_json::from_str(&self.arguments)
                .unwrap_or_else(|_| serde_json::Value::String(self.arguments.clone())),
        })
    }
}

/// 一帧工具调用分片里与本调用相关的三个字段（已按协议解出来，不带协议形状）。
#[derive(Default, Clone, Copy)]
pub(crate) struct DeltaToolCallParts<'a> {
    pub(crate) id: Option<&'a str>,
    pub(crate) name: Option<&'a str>,
    pub(crate) arguments: Option<&'a str>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// chat/completions 的老口径钉住：空串参数算解析失败、保留原串（不悄悄改成 `{}`）。
    #[test]
    fn chat_path_keeps_empty_arguments_as_raw_string() {
        let mut tc = PartialToolCall::default();
        let (tx, _rx) = mpsc::unbounded_channel();
        tc.apply_delta(
            DeltaToolCallParts {
                id: Some("c1"),
                name: Some("bash"),
                arguments: Some(""),
            },
            &tx,
        );
        let call = tc.into_tool_call().expect("call");
        assert_eq!(call.arguments, serde_json::Value::String(String::new()));
    }

    #[test]
    fn request_content_text_part_view() {
        let m = LlmMessage::user("hi");
        let content = build_request_content(&m, false);
        assert_eq!(content.parts(), vec![("text", Some("hi"), None)]);
    }

    #[test]
    fn vision_off_appends_placeholders() {
        let mut m = LlmMessage::user("look");
        m.image_paths = Some(vec!["c/a.webp".into()]);
        match build_request_content(&m, false) {
            RequestContent::Text(text) => assert!(text.contains("[image]")),
            other => panic!("vision off must stay text: {other:?}"),
        }
    }
}
