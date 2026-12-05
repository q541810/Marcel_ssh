//! 会话行的共享形状：消息行、token 用量与压缩卡片前缀。
//!
//! 这些类型只描述落库的形状，不碰 SQLite、不碰 agent 的运行时类型；放在根层，
//! 让记忆、同步这些同层领域模块直接引用，而不必反向依赖 `agent::conversation`。
//! 会话库在 `agent::conversation` 里 re-export 它们，老路径照旧可用。

use chrono::Utc;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredMessage {
    pub id: String,
    pub conversation_id: String,
    pub role: String,
    pub content: String,
    pub timestamp: String,
    pub created_at: chrono::DateTime<Utc>,
    /// JSON-serialized tool_calls metadata (for assistant messages with tool invocations).
    pub tool_calls_json: Option<String>,
    /// Reasoning/thinking content from the model (DeepSeek thinking mode).
    /// Must be passed back to the API unchanged in subsequent requests.
    pub reasoning_content: Option<String>,
    /// JSON array of relative image paths under `images/` (user messages).
    pub image_paths_json: Option<String>,
    /// 回合收尾状态（`agent::task::TurnState` 的落库字符串）。
    ///
    /// **只写在回合首条 user 消息行上**（其余行恒为 NULL）：一行代表整个回合。
    /// `None` = 没有记录 —— 旧数据、或本回合没锚定到 user 行；前端据此回落
    /// 「按消息形态判定」的既有行为（不清空、不重置任何东西）。
    /// 读到不认识的字符串同样回落 `None`（见 `TurnState::from_db_str`）。
    pub turn_state: Option<String>,
    /// 用户输入与文本附件的展示快照；content 始终是完整模型输入。
    /// 前端验证版本、结构和重组一致性，缺失或损坏时仍按 content 展示。
    #[serde(default)]
    pub user_input_json: Option<String>,
    /// Responses 协议的「回程票」（`LlmMessage::provider_output` 的落库形态）。
    /// **永不序列化**：只给请求投影读，不进前端、不进任何快照。
    #[serde(skip)]
    pub provider_output_json: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LastContext {
    pub used_tokens: u64,
    pub estimated: bool,
    pub system_tokens: u64,
    pub tools_tokens: u64,
    pub message_tokens: u64,
}

/// 会话级 token 用量（落库在 `conversations.usage_json`）。
///
/// 两套口径各占一半，别混着读：
/// - 前五项是**累计**：本会话每一次 LLM 请求之和（所有任务、所有工具轮次）。
///   子 agent 有它自己那一行，父会话**不重复计入**——前端的「含子 agent」
///   是把父行与各子行相加得到的。
/// - `last_context` 是**最近一次请求**的上下文快照，供占用环使用。
///
/// **窗口不在这里**：窗口由配置派生（模型级 → 全局），存进库会在用户改设置后
/// 说谎。窗口由会话读时 overlay（`commands::agent_conversation`）实时给出。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConversationUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    /// `None` = 该渠道从未报过这个字段（与 0 区分：0 是「报了，是 0」）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    /// 同上（OpenAI 兼容协议的 `prompt_tokens_details.cached_tokens`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_read_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_context: Option<LastContext>,
}

impl ConversationUsage {
    /// 整块为空（从未记过任何用量）：老会话、还没跑过请求的会话。
    /// 返回 `true` 时不给前端发这个字段，让「没数据」与「0 token」在界面上区分开。
    pub fn is_empty(&self) -> bool {
        self.prompt_tokens == 0
            && self.completion_tokens == 0
            && self.total_tokens == 0
            && self.reasoning_tokens.is_none()
            && self.cached_read_tokens.is_none()
            && self.last_context.is_none()
    }

    /// 把 `usage_json` 列读成结构。**缺失 / 空串 / 损坏 / 形状不符**一律回落
    /// 到「整块为空」——老数据与脏数据都不该让会话打不开，也不该伪造出一个 0。
    pub fn from_json_column(raw: Option<String>) -> Self {
        let Some(raw) = raw else {
            return Self::default();
        };
        if raw.trim().is_empty() {
            return Self::default();
        }
        serde_json::from_str(&raw).unwrap_or_default()
    }
}

/// 压缩卡片内容前缀（与前端 `parseCompactionSummary` 同源；改任一侧需同步）。
pub const COMPACTION_CARD_PREFIX: &str = "【上下文已压缩】";
