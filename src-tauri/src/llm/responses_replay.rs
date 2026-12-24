//! Responses 协议的「回程票」：落库形态、发送前过滤、被拒识别。
//!
//! # 为什么需要它
//!
//! 用推理模型调工具时，接口要求把这一轮返回的思考条目（`reasoning`）随工具结果
//! 原样回传，模型才能接着上一轮的思考走。 Marcel 不让服务商保存对话
//! （每次请求都发 `store:false`），所以这些条目在响应里是一段**加密的不透明数据**
//! （`encrypted_content`），必须跟着助手消息一起落库，下一轮再带回去。
//!
//! # 发送前的四条规则（每条都对应一种真实的 400 / 5xx）
//!
//! 1. **同源才回传**：密文绑定产生它的模型与服务。换了模型或渠道再回传会被拒
//!    （`invalid_encrypted_content`），所以发送前先比对身份，不同就丢。
//! 2. **只回传带非空密文的条目**：没有密文的条目会被当成「引用服务端存过的条目」，
//!    不做存储的兼容端点直接 5xx；空串密文同样不能发。
//! 3. **后面没有正文或工具调用的思考条目丢掉**：接口以「reasoning provided without its
//!    required following item」拒绝（取消、断流、输出额度在思考阶段用完都会留下这种）。
//! 4. **被拒后的修复**：回传的密文仍可能被拒（换了组织的 Key、中转路由到别的上游账号、
//!    闲置后过期）。识别这种 400，丢掉回程票重发一次，并把作废的票清掉。
//!
//! 规则来源：ZCode `docs/openai-responses-tool-continuation-boundary.md`、
//! `@ai-sdk/openai` 的 `convert-to-openai-responses-input.ts`、官方推理模型指南。
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 回程票的落库 / 内存形态（`LlmMessage::provider_output` 里存的就是它的 JSON）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProviderOutput {
    /// 产生它的模型名（`LlmConfig.model`）——同源规则的依据之一。
    pub model: String,
    /// 产生它的渠道根地址（去首尾空白与末尾斜杠的 `base_url`）——同源规则的依据之二。
    pub base_url: String,
    /// 这一轮的原始输出条目（裁剪到回传需要的字段，保持原顺序）：
    /// `reasoning`（id / encrypted_content / summary）、`message`（id / phase / 正文分段）、
    /// `function_call`（id / call_id）。message 分段用来说明每条 reasoning 原来的后继位置。
    pub items: Vec<Value>,
}

/// 代码里引用的 OpenAI 官方根地址（没配 `base_url` 时的回落值，与 `transport` 一致）。
pub(crate) const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

/// 回传时要带的 `include` 值（仅在本次请求要推理时发）。
pub(crate) const ENCRYPTED_REASONING_INCLUDE: &str = "reasoning.encrypted_content";

/// 根地址的规范形态：裁首尾空白与末尾所有 `/`（`https://x/v1/` 与 `https://x/v1` 视为同一处）。
pub(crate) fn normalize_base_url(base_url: &str) -> String {
    base_url.trim().trim_end_matches('/').to_string()
}

impl ProviderOutput {
    pub(crate) fn new(model: &str, base_url: &str, items: Vec<Value>) -> Self {
        Self {
            model: model.to_string(),
            base_url: normalize_base_url(base_url),
            items,
        }
    }

    pub(crate) fn to_json(&self) -> Option<String> {
        serde_json::to_string(self).ok()
    }

    fn parse(json: &str) -> Option<Self> {
        serde_json::from_str(json).ok()
    }

    /// 同源规则：票上记的模型与根地址都与当前请求一致才算同源。
    fn same_source(&self, model: &str, base_url: &str) -> bool {
        self.model == model && self.base_url == normalize_base_url(base_url)
    }

    /// 规则 1 + 2 之后剩下的可回传材料；没有同源票或一条都不可回传时返回空。
    fn replayable(self, model: &str, base_url: &str) -> Option<AssistantReplay> {
        if !self.same_source(model, base_url) {
            return None;
        }
        let items = self
            .items
            .into_iter()
            .filter_map(|mut item| match item_type(&item) {
                Some("reasoning") if encrypted_content(&item).is_some_and(|s| !s.is_empty()) => {
                    Some(ReplayItem::Reasoning(item))
                }
                Some("message") => Some(ReplayItem::Message {
                    id: item.get("id").and_then(Value::as_str).map(str::to_owned),
                    phase: item.get("phase").and_then(Value::as_str).map(str::to_owned),
                    content: item
                        .get_mut("content")
                        .and_then(Value::as_array_mut)
                        .map(std::mem::take)
                        .unwrap_or_default(),
                }),
                Some("function_call") => {
                    let call_id = item.get("call_id").and_then(Value::as_str)?;
                    if call_id.is_empty() {
                        return None;
                    }
                    Some(ReplayItem::FunctionCall {
                        call_id: call_id.to_string(),
                        id: item.get("id").and_then(Value::as_str).map(str::to_owned),
                    })
                }
                _ => None,
            })
            .collect();
        Some(AssistantReplay { items })
    }
}

/// 一条助手消息经规则 1–2 过滤后，可回传的材料。
///
/// 条目保持服务端原始顺序。正文 / 工具调用的**内容**仍取 Marcel 自己的字段；票里
/// 额外保留 message 分段，用来说明每条 reasoning 原来后面跟的是哪一段正文或调用。
#[derive(Debug, Default, PartialEq)]
pub(crate) struct AssistantReplay {
    pub(crate) items: Vec<ReplayItem>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum ReplayItem {
    Reasoning(Value),
    Message {
        id: Option<String>,
        phase: Option<String>,
        content: Vec<Value>,
    },
    FunctionCall {
        call_id: String,
        id: Option<String>,
    },
}

/// 取一条助手消息的回传材料。
///
/// `has_following_output` = 这条消息有正文或有工具调用（规则 3 的判据）。
/// 票解析不了（脏数据 / 未来版本写的形态）按「没有票」处理，不报错。
pub(crate) fn assistant_replay(
    msg: &crate::llm::provider::LlmMessage,
    model: &str,
    base_url: &str,
) -> AssistantReplay {
    let Some(json) = msg.provider_output.as_deref() else {
        return AssistantReplay::default();
    };
    let Some(output) = ProviderOutput::parse(json) else {
        log::warn!("回程票无法解析，按没有票处理（模型 {}）", model);
        return AssistantReplay::default();
    };
    output
        .replayable(model, base_url)
        .filter(|_| assistant_has_following_output(msg))
        .unwrap_or_default()
}

/// 规则 3 的判据：有正文（非空白）或有至少一个工具调用。
fn assistant_has_following_output(msg: &crate::llm::provider::LlmMessage) -> bool {
    !msg.content.trim().is_empty()
        || msg
            .tool_calls
            .as_ref()
            .is_some_and(|calls| !calls.is_empty())
}

/// 规则 4 的识别：这个 HTTP 错误是不是「回传的密文被拒」。
///
/// 只认 HTTP 400，且满足其一：
/// - 结构化错误码 `invalid_encrypted_content`（OpenAI 官方）；
/// - 正文同时点名密文（`encrypted content` / `encrypted_content`）并说它
///   「could not be verified」或「has expired」（不带 code 的兼容网关的已确认原文）。
///
/// 刻意收窄：别的 400 不许当成可修的——那是真错，重发一遍也一样。
pub(crate) fn is_encrypted_rejection(status: u16, body: &str) -> bool {
    if status != 400 {
        return false;
    }
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        let code = value
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(Value::as_str);
        if code == Some("invalid_encrypted_content") {
            return true;
        }
    }
    let lower = body.to_lowercase();
    (lower.contains("encrypted content") || lower.contains("encrypted_content"))
        && (lower.contains("could not be verified") || lower.contains("has expired"))
}

/// 这次请求算不算「推理请求」：`extra_body` 里带 `reasoning`（对象）或
/// `reasoning_effort`（ Marcel 的思考强度注入写的就是这个键）。
///
/// 它决定两件事：系统消息用 `developer` 还是 `system` 角色、要不要发 `include`
/// （非推理模型带 `include` 会被 OpenAI 400「Encrypted content is not supported
/// with this model」）。
pub(crate) fn is_reasoning_request(extra_body: Option<&Value>) -> bool {
    let Some(extra) = extra_body else {
        return false;
    };
    let reasoning = extra.get("reasoning").is_some_and(Value::is_object);
    reasoning || extra.get("reasoning_effort").is_some_and(|v| !v.is_null())
}

fn item_type(item: &Value) -> Option<&str> {
    item.get("type").and_then(Value::as_str)
}

fn encrypted_content(item: &Value) -> Option<&str> {
    item.get("encrypted_content").and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::provider::{LlmMessage, ToolCall};

    const MODEL: &str = "gpt-5.5";
    const BASE: &str = "https://api.openai.com/v1";

    fn reasoning(id: &str, encrypted: Option<&str>) -> Value {
        serde_json::json!({
            "type": "reasoning",
            "id": id,
            "encrypted_content": encrypted,
            "summary": [{ "type": "summary_text", "text": "先看一眼" }],
        })
    }

    fn message(id: &str, phase: Option<&str>) -> Value {
        let mut v = serde_json::json!({ "type": "message", "id": id });
        if let Some(p) = phase {
            v["phase"] = serde_json::json!(p);
        }
        v
    }

    fn function_call(id: &str, call_id: &str) -> Value {
        serde_json::json!({ "type": "function_call", "id": id, "call_id": call_id })
    }

    fn assistant_with_ticket(items: Vec<Value>) -> LlmMessage {
        let mut m = LlmMessage::assistant("我看看");
        m.tool_calls = Some(vec![ToolCall {
            id: "call_1".into(),
            name: "Read".into(),
            arguments: serde_json::json!({ "path": "README.md" }),
        }]);
        m.provider_output = ProviderOutput::new(MODEL, BASE, items).to_json();
        m
    }

    fn reasoning_count(replay: &AssistantReplay) -> usize {
        replay
            .items
            .iter()
            .filter(|item| matches!(item, ReplayItem::Reasoning(_)))
            .count()
    }

    #[test]
    fn replay_moves_ticket_payload_into_following_request() {
        let ticket = reasoning("rs_1", Some(&"opaque".repeat(16384)));
        let ptr = ticket["encrypted_content"].as_str().unwrap().as_ptr();
        let output = ProviderOutput::new(MODEL, BASE, vec![ticket, message("msg", None)]);
        let replay = output.replayable(MODEL, BASE).unwrap();
        let items = crate::llm::responses::assistant_items(&LlmMessage::assistant("回答"), replay);
        assert_eq!(
            items[0]["encrypted_content"].as_str().unwrap().as_ptr(),
            ptr
        );
        assert_eq!(items[1]["content"][0]["text"], "回答");
    }

    #[test]
    fn same_source_ticket_replays_reasoning_and_ids_in_order() {
        let m = assistant_with_ticket(vec![
            reasoning("rs_1", Some("enc")),
            message("msg_1", Some("commentary")),
            function_call("fc_1", "call_1"),
        ]);
        let replay = assistant_replay(&m, MODEL, BASE);
        assert_eq!(replay.items.len(), 3);
        assert_eq!(
            replay.items[0],
            ReplayItem::Reasoning(reasoning("rs_1", Some("enc")))
        );
        assert!(matches!(
            &replay.items[1],
            ReplayItem::Message { id, phase, .. }
                if id.as_deref() == Some("msg_1") && phase.as_deref() == Some("commentary")
        ));
        assert!(matches!(
            &replay.items[2],
            ReplayItem::FunctionCall { call_id, id }
                if call_id == "call_1" && id.as_deref() == Some("fc_1")
        ));
    }

    /// 规则 1：换了模型、换了渠道地址，票都不再回传（但正文与调用照发）。
    #[test]
    fn other_model_or_base_url_drops_the_ticket() {
        let m = assistant_with_ticket(vec![reasoning("rs_1", Some("enc"))]);
        assert!(assistant_replay(&m, "gpt-6.1-terra", BASE).items.is_empty());
        assert!(assistant_replay(&m, MODEL, "https://relay.example.com/v1")
            .items
            .is_empty());
    }

    /// 规则 1 的边界：地址末尾多一个斜杠是同一处，不算换渠道。
    #[test]
    fn trailing_slash_in_base_url_is_the_same_source() {
        let m = assistant_with_ticket(vec![reasoning("rs_1", Some("enc"))]);
        assert_eq!(
            reasoning_count(&assistant_replay(&m, MODEL, "https://api.openai.com/v1/")),
            1
        );
    }

    /// 规则 2：没有密文 / 空串密文的思考条目不回传。
    #[test]
    fn reasoning_without_encrypted_content_is_not_replayed() {
        let m = assistant_with_ticket(vec![
            reasoning("rs_legacy", None),
            reasoning("rs_empty", Some("")),
            reasoning("rs_ok", Some("enc")),
        ]);
        let replay = assistant_replay(&m, MODEL, BASE);
        assert_eq!(reasoning_count(&replay), 1);
        assert_eq!(
            replay.items[0],
            ReplayItem::Reasoning(reasoning("rs_ok", Some("enc")))
        );
    }

    /// 规则 3：只有思考、后面没有正文也没有工具调用的回复，思考条目不回传。
    #[test]
    fn reasoning_with_no_following_output_is_dropped() {
        let mut m = assistant_with_ticket(vec![reasoning("rs_only", Some("enc"))]);
        m.tool_calls = None;
        m.content = "   ".into();
        assert!(
            assistant_replay(&m, MODEL, BASE).items.is_empty(),
            "纯空白正文不算输出"
        );

        // 只有工具调用、没有正文：调用就是后续条目，思考保留。
        let mut m = assistant_with_ticket(vec![reasoning("rs_then_call", Some("enc"))]);
        m.content = String::new();
        assert_eq!(reasoning_count(&assistant_replay(&m, MODEL, BASE)), 1);

        // 只有正文、没有调用：正文就是后续条目。
        let mut m = assistant_with_ticket(vec![reasoning("rs_then_text", Some("enc"))]);
        m.tool_calls = None;
        m.content = "答案".into();
        assert_eq!(reasoning_count(&assistant_replay(&m, MODEL, BASE)), 1);
    }

    #[test]
    fn missing_or_unparseable_ticket_means_no_replay() {
        let mut m = LlmMessage::assistant("hi");
        assert!(assistant_replay(&m, MODEL, BASE).items.is_empty());
        m.provider_output = Some("not json".into());
        assert!(assistant_replay(&m, MODEL, BASE).items.is_empty());
        m.provider_output = Some("null".into());
        assert!(assistant_replay(&m, MODEL, BASE).items.is_empty());
    }

    #[test]
    fn ticket_round_trips_through_json() {
        let output = ProviderOutput::new(
            MODEL,
            "https://api.openai.com/v1/",
            vec![reasoning("rs_1", Some("enc"))],
        );
        let json = output.to_json().expect("serialize");
        assert!(!json.contains("null"), "不带多余字段: {json}");
        assert_eq!(output.base_url, BASE);
        assert_eq!(ProviderOutput::parse(&json), Some(output.clone()));
    }

    #[test]
    fn recognizes_structured_and_textual_encrypted_rejections() {
        assert!(is_encrypted_rejection(
            400,
            r#"{"error":{"message":"The encrypted content for item rs_1 could not be verified.","type":"invalid_request_error","code":"invalid_encrypted_content"}}"#
        ));
        assert!(is_encrypted_rejection(
            400,
            r#"{"error":{"message":"reasoning `encrypted_content` has expired","code":null}}"#
        ));
        assert!(is_encrypted_rejection(
            400,
            "Encrypted content could not be verified."
        ));
    }

    #[test]
    fn other_errors_are_not_treated_as_ticket_rejections() {
        // 别的 400 不许当成可修的
        assert!(!is_encrypted_rejection(
            400,
            r#"{"error":{"message":"Invalid value for 'input'.","code":"invalid_value"}}"#
        ));
        // 同一句话但不是 400
        assert!(!is_encrypted_rejection(
            500,
            "encrypted content has expired"
        ));
        // 只点名密文、没说校验失败或过期
        assert!(!is_encrypted_rejection(
            400,
            "encrypted content is not supported with this model"
        ));
    }

    #[test]
    fn reasoning_request_is_decided_by_extra_body() {
        assert!(!is_reasoning_request(None));
        assert!(!is_reasoning_request(Some(
            &serde_json::json!({ "top_p": 0.9 })
        )));
        assert!(is_reasoning_request(Some(
            &serde_json::json!({ "reasoning": { "summary": "auto" } })
        )));
        assert!(is_reasoning_request(Some(
            &serde_json::json!({ "reasoning": {} })
        )));
        assert!(is_reasoning_request(Some(
            &serde_json::json!({ "reasoning_effort": "high" })
        )));
        assert!(!is_reasoning_request(Some(
            &serde_json::json!({ "reasoning_effort": null })
        )));
    }

    #[test]
    fn normalize_base_url_trims_whitespace_and_slashes() {
        assert_eq!(normalize_base_url(" https://x/v1// "), "https://x/v1");
        assert_eq!(normalize_base_url("https://x"), "https://x");
    }
}
