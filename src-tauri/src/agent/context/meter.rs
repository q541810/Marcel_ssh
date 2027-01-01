//! 启发式 token 估算：非 CJK 文本按统一密度 `chars/4`（对齐 DSH
//! `token-meter/estimate.ts`），中日韩按 ~0.7 token/字（对齐前端
//! `tokenUsage.ts` 的 `estimateTextTokens`——同一仓库两套估算器必须同口径），
//! 随消息发送的图片按张计一笔。另加每文本块 4 token 结构开销 + 每消息
//! 4 token 角色开销，`content`/`reasoning_content`/tool 参数一视同仁。
//! 只用于压缩触发判断、压力兜底与展示估算，不参与任何持久化/事件。

use std::{collections::HashSet, sync::Arc};

use crate::llm::provider::{LlmMessage, LlmRole, ToolDefinition};

/// 统一文本密度：每 4 字符约 1 token（对齐 DSH）。
pub const CHARS_PER_TOKEN: usize = 4;
/// 单个内容块的结构开销（JSON 框架 / 类型标签）。
pub const BLOCK_OVERHEAD: usize = 4;
/// 每条消息的角色字段开销。
pub const ROLE_OVERHEAD: usize = 4;
/// 中日韩字符密度分子/分母：每字约 0.7 token（中文在主流 tokenizer 里
/// 0.6~1 token/字，`chars/4` 只给 0.25，会把中文会话的用量低估三倍上下）。
const CJK_TOKENS_NUMERATOR: usize = 7;
const CJK_TOKENS_DENOMINATOR: usize = 10;
/// 单张随消息发送图片的估算（Claude 口径 `(宽×高)/750` 的常见档位）。provider
/// 实际按分辨率计；vision 关闭时真实请求只发 `[image]` 占位符，这一笔会偏高
/// ——偏高只会让压力触发提前，方向安全。
pub const IMAGE_TOKEN_ESTIMATE: usize = 1600;

#[inline]
fn ceil_div(n: usize, d: usize) -> usize {
    (n + d - 1) / d
}

/// 中日韩字符（范围与前端 `estimateTextTokens` 逐字对齐：汉字/假名/韩文/全角形式）。
#[inline]
fn is_cjk(ch: char) -> bool {
    let c = ch as u32;
    (0x2e80..=0x9fff).contains(&c)
        || (0xac00..=0xd7af).contains(&c)
        || (0xff00..=0xffef).contains(&c)
}

/// 文本 token 估算：CJK 按字计（0.7/字），其余按 chars/4。
#[inline]
fn text_tokens(s: &str) -> usize {
    let mut cjk = 0usize;
    let mut other = 0usize;
    for ch in s.chars() {
        if is_cjk(ch) {
            cjk += 1;
        } else {
            other += 1;
        }
    }
    cjk * CJK_TOKENS_NUMERATOR / CJK_TOKENS_DENOMINATOR + ceil_div(other, CHARS_PER_TOKEN)
}

/// 估算一条消息的 token 数（content + reasoning_content + tool_calls + 图片 + 角色开销）。
///
/// 结果 memo 在消息自带的 `estimate_cache` 里（首算一次，之后每轮的全量估算
/// 只做求和——此前每轮对每条工具调用重新 `arguments.to_string()`、对全部正文
/// 逐字扫一遍）。原地修剪、临时追加或还原系统提示后须经
/// [`invalidate_estimate`] 重置。
pub fn estimate_message(msg: &LlmMessage) -> usize {
    if let Some(cached) = msg.estimate_cache.get() {
        return cached;
    }
    let tokens = compute_message_tokens(msg);
    msg.estimate_cache.set(tokens);
    tokens
}

/// 重置一条消息的估算 memo（内容被原地改写后调用）。
pub fn invalidate_estimate(msg: &LlmMessage) {
    msg.estimate_cache.invalidate();
}

fn compute_message_tokens(msg: &LlmMessage) -> usize {
    let mut tokens = 0usize;

    if !msg.content.is_empty() {
        tokens += text_tokens(&msg.content) + BLOCK_OVERHEAD;
    }
    if let Some(rs) = msg.reasoning_content.as_ref() {
        if !rs.is_empty() {
            tokens += text_tokens(rs) + BLOCK_OVERHEAD;
        }
    }
    if let Some(calls) = msg.tool_calls.as_ref() {
        for tc in calls {
            tokens += text_tokens(&tc.name);
            tokens += text_tokens(&tc.arguments.to_string());
            tokens += BLOCK_OVERHEAD;
        }
    }
    // 历史投影每次都会把图片路径填回消息（llm_history），vision 开启时它们
    // 随消息作为多模态内容发出并被 provider 计入 prompt——估算不能对它们盲区。
    if let Some(paths) = msg.image_paths.as_ref() {
        tokens += paths.len() * IMAGE_TOKEN_ESTIMATE;
    }
    // 发请求时会在用户消息前补一行时间标记（`LlmMessage::request_text`）。
    if msg.sent_at.is_some() && msg.role == LlmRole::User {
        tokens += crate::llm::provider::SENT_AT_TAG_TOKENS;
    }

    tokens + ROLE_OVERHEAD
}

/// 估算一段消息的总 token 数。
pub fn estimate_messages(msgs: &[LlmMessage]) -> usize {
    msgs.iter().map(estimate_message).sum()
}

/// 估算请求 header（对齐 DSH `estimateHeader`）：system 提示 + 工具 schema。
/// DSH 的 pressure 判断把这两块固定开销计入 `totalTokens`；msl 之前只算
/// messages，低估了每个请求的真实占用。
pub fn estimate_header(system: Option<&str>, tools: &[ToolDefinition]) -> usize {
    let system_tokens = system
        .filter(|s| !s.is_empty())
        .map(|s| text_tokens(s) + ROLE_OVERHEAD)
        .unwrap_or(0);
    let tools_tokens = if tools.is_empty() {
        0
    } else {
        text_tokens(&serde_json::to_string(tools).unwrap_or_default()) + BLOCK_OVERHEAD
    };
    system_tokens + tools_tokens
}

/// 一份不可变的工具清单。估算跟着清单走，压力检查、摘要预算和界面展示
/// 共用一次序列化。手动压缩或未用到的清单无需预先计算。
#[derive(Default)]
pub struct ToolSchema {
    definitions: Vec<ToolDefinition>,
    tokens: std::sync::OnceLock<usize>,
    names: std::sync::OnceLock<Arc<HashSet<String>>>,
}

impl ToolSchema {
    pub fn new(definitions: Vec<ToolDefinition>) -> Self {
        Self {
            definitions,
            tokens: Default::default(),
            names: Default::default(),
        }
    }

    pub fn definitions(&self) -> &[ToolDefinition] {
        &self.definitions
    }

    /// 模式执行检查和流式预览共用这份实际下发的名单。工具门控未变时跨轮复用。
    pub(in crate::agent) fn names(&self) -> Arc<HashSet<String>> {
        self.names
            .get_or_init(|| Arc::new(self.definitions.iter().map(|t| t.name.clone()).collect()))
            .clone()
    }

    pub fn tokens(&self) -> usize {
        *self
            .tokens
            .get_or_init(|| estimate_header(None, self.definitions()))
    }
}

/// 完整请求压力估算（对齐 DSH `measure().totalTokens`）：header + 消息。
/// 注意：**system 提示已在 messages 里**（msl 的 `messages[0]` 就是 system），
/// 这里只追加 tools schema 的 header，避免 system 双重计数
/// （DSH 的 system 只在 request header、surface 无 system，只计一次）。
pub fn estimate_total(msgs: &[LlmMessage], tools: &ToolSchema) -> usize {
    tools.tokens() + estimate_messages(msgs)
}

/// 一次请求的上下文构成估算（对齐 DSH `ContextBreakdownProjection` 的三分段）。
/// 三段互斥，相加恒等于 [`estimate_total`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ContextBreakdown {
    /// 系统提示词：`messages[0]` 是 system 时的那一条（msl 的 system 走消息列表）。
    pub system: usize,
    /// 工具 schema（请求 header）。
    pub tools: usize,
    /// 其余对话消息。
    pub messages: usize,
}

/// 把一次请求的估算拆成 system / tools / messages 三段。
///
/// 与 [`estimate_total`] 同口径：system 只算一次（作为 `messages[0]`），
/// header 只追加 tools schema。仅用于展示「上下文都花在哪了」，不参与压缩判定。
pub fn context_breakdown(msgs: &[LlmMessage], tools: &ToolSchema) -> ContextBreakdown {
    let is_system_first = matches!(msgs.first(), Some(first) if first.role == LlmRole::System);
    let (system, rest_start) = if is_system_first {
        (estimate_message(&msgs[0]), 1)
    } else {
        (0, 0)
    };
    ContextBreakdown {
        system,
        tools: tools.tokens(),
        messages: estimate_messages(&msgs[rest_start..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::provider::{LlmMessage, ToolCall, ToolDefinition};

    /// memo 真的在用：首算后手工改 memo，问询必须直接采纳 memo 值；
    /// 失效后重算回到真实估算。
    #[test]
    fn estimate_message_reads_and_honors_the_memo() {
        let m = LlmMessage::user("abcd");
        assert_eq!(estimate_message(&m), 1 + BLOCK_OVERHEAD + ROLE_OVERHEAD);
        m.estimate_cache.set(4321);
        assert_eq!(estimate_message(&m), 4321, "已算过的消息必须直接用 memo");
        invalidate_estimate(&m);
        assert_eq!(
            estimate_message(&m),
            1 + BLOCK_OVERHEAD + ROLE_OVERHEAD,
            "失效后必须重算"
        );
    }

    /// memo 字段绝不进请求体/落库：序列化产物不含它，反序列化缺字段也能成。
    #[test]
    fn memo_field_never_leaks_into_serialization() {
        let m = LlmMessage::user("hi");
        estimate_message(&m);
        let json = serde_json::to_string(&m).expect("serialize");
        assert!(
            !json.contains("estimate"),
            "序列化不得携带 memo 字段: {json}"
        );
        let back: LlmMessage = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.content, "hi");
        assert!(
            back.estimate_cache.get().is_none(),
            "反序列化后 memo 应为未算"
        );
    }

    #[test]
    fn empty_message_costs_role_overhead() {
        let m = LlmMessage::user("");
        assert_eq!(estimate_message(&m), ROLE_OVERHEAD);
    }

    #[test]
    fn text_scales_with_chars_per_token() {
        // "abcd" = 1 token + block overhead + role overhead
        let m = LlmMessage::user("abcd");
        assert_eq!(estimate_message(&m), 1 + BLOCK_OVERHEAD + ROLE_OVERHEAD);
    }

    #[test]
    fn multibyte_non_cjk_counts_as_single_units() {
        // 非 CJK 的多字节字符按字符数计（非字节）："é" 1 字符 = ceil(1/4) = 1 token
        let m = LlmMessage::user("é");
        assert_eq!(estimate_message(&m), 1 + BLOCK_OVERHEAD + ROLE_OVERHEAD);
    }

    #[test]
    fn cjk_chars_priced_at_seven_tenths() {
        // 中文 0.7 token/字（对齐前端 estimateTextTokens）：100 字 = 70 token，
        // 而不是 chars/4 的 25——低估三倍会让压力压缩在中文会话里永不触发。
        let text = "汉".repeat(100);
        let m = LlmMessage::user(&text);
        assert_eq!(estimate_message(&m), 70 + BLOCK_OVERHEAD + ROLE_OVERHEAD);
    }

    #[test]
    fn images_are_priced_per_attachment() {
        // 历史投影把图片路径填回消息、vision 开启时随请求发出：估算不能盲区。
        let mut m = LlmMessage::user("看这张图");
        m.image_paths = Some(vec!["images/a.png".into(), "images/b.png".into()]);
        let with_images = estimate_message(&m);
        let mut bare = LlmMessage::user("看这张图");
        bare.image_paths = None;
        assert_eq!(
            with_images,
            estimate_message(&bare) + 2 * IMAGE_TOKEN_ESTIMATE
        );
    }

    #[test]
    fn reasoning_content_is_priced() {
        let mut m = LlmMessage::assistant("visible");
        m.reasoning_content = Some("hidden reasoning".into());
        let without = estimate_message(&LlmMessage::assistant("visible"));
        assert!(estimate_message(&m) > without);
    }

    #[test]
    fn tool_calls_are_priced() {
        let mut m = LlmMessage::assistant("");
        m.tool_calls = Some(vec![ToolCall {
            id: "call-1".into(),
            name: "read_file".into(),
            arguments: serde_json::json!({"path": "/etc/hosts"}),
        }]);
        let no_calls = estimate_message(&LlmMessage::assistant(""));
        assert!(estimate_message(&m) > no_calls);
    }

    #[test]
    fn estimate_header_counts_system_and_tools() {
        let tools = vec![ToolDefinition {
            name: "read_file".into(),
            description: "read a file".into(),
            parameters: serde_json::json!({}),
        }];
        let none = estimate_header(None, &[]);
        assert_eq!(none, 0);
        let with_system = estimate_header(Some("you are an agent"), &[]);
        assert!(with_system > none);
        let with_tools = estimate_header(None, &tools);
        assert!(with_tools > none);
    }

    #[test]
    fn estimate_total_counts_messages_and_tools_header_only() {
        // system 已含在 messages[0]，estimate_total 只追加 tools header（不双重计数）
        let tools = vec![ToolDefinition {
            name: "read_file".into(),
            description: "read a file".into(),
            parameters: serde_json::json!({}),
        }];
        let mut msgs = vec![
            LlmMessage::system("you are an agent"),
            LlmMessage::user("abc"),
        ];
        let total = estimate_total(&msgs, &ToolSchema::new(tools.clone()));
        assert_eq!(
            total,
            estimate_header(None, &tools) + estimate_messages(&msgs)
        );
        // system 只计一次（作为消息），header 不再加 system
        assert!(
            total < estimate_header(Some("you are an agent"), &tools) + estimate_messages(&msgs)
        );
        msgs.clear();
        assert_eq!(estimate_total(&msgs, &ToolSchema::default()), 0);
    }

    #[test]
    fn estimate_messages_sums() {
        let msgs = vec![LlmMessage::user("a"), LlmMessage::assistant("b")];
        assert_eq!(
            estimate_messages(&msgs),
            estimate_message(&msgs[0]) + estimate_message(&msgs[1])
        );
    }

    fn sample_tools() -> Vec<ToolDefinition> {
        vec![ToolDefinition {
            name: "read_file".into(),
            description: "read a file".into(),
            parameters: serde_json::json!({"type": "object"}),
        }]
    }

    /// 三段互斥且不漏：相加恒等于总估算（界面按这个等式画分段条，
    /// 一旦漏算某段，分段条宽度加起来就对不上百分比）。
    #[test]
    fn context_breakdown_sums_to_estimate_total() {
        let msgs = vec![
            LlmMessage::system("you are an agent"),
            LlmMessage::user("abc"),
            LlmMessage::assistant("def"),
        ];
        let tools = ToolSchema::new(sample_tools());
        let b = context_breakdown(&msgs, &tools);
        assert_eq!(b.system, estimate_message(&msgs[0]));
        assert_eq!(b.tools, estimate_header(None, tools.definitions()));
        assert_eq!(
            b.messages,
            estimate_message(&msgs[1]) + estimate_message(&msgs[2])
        );
        assert_eq!(
            b.system + b.tools + b.messages,
            estimate_total(&msgs, &tools)
        );
    }

    /// 首条不是 system（工具轮次的尾部窗口等）：system 段为 0，全部算进 messages，
    /// 不能把任意首条都当成 system 白拿走一段。
    #[test]
    fn context_breakdown_without_leading_system() {
        let msgs = vec![LlmMessage::user("a"), LlmMessage::assistant("b")];
        let b = context_breakdown(&msgs, &ToolSchema::default());
        assert_eq!(b.system, 0);
        assert_eq!(b.messages, estimate_messages(&msgs));
        assert_eq!(
            b.system + b.tools + b.messages,
            estimate_total(&msgs, &ToolSchema::default())
        );
    }

    #[test]
    fn context_breakdown_of_empty_request_is_zero() {
        let b = context_breakdown(&[], &ToolSchema::default());
        assert_eq!(b, ContextBreakdown::default());
        assert_eq!(b.system + b.tools + b.messages, 0);
    }

    /// 只有 system、没有 tools：tools 段必须是 0 而不是给个结构开销底数。
    #[test]
    fn context_breakdown_tools_are_zero_without_tool_definitions() {
        let msgs = vec![LlmMessage::system("hi")];
        let b = context_breakdown(&msgs, &ToolSchema::default());
        assert_eq!(b.tools, 0);
        assert_eq!(b.system, estimate_message(&msgs[0]));
        assert_eq!(b.messages, 0);
    }
}
