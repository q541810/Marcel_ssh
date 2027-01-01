//! 会话历史到 LLM 协议的只读投影。
//!
//! `HistorySnapshot` 描述调用方已经持有的消息次序：有数据库身份的消息按 id 回读，
//! 尚无身份的流式尾部保留原始记录。数据库里后来增加的消息不会自行混进这次快照。
//! 工具组重建、协议闭合与压缩卡 framing 在这里统一完成；不改变压缩、预算或任务策略。

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::messages::MESSAGES_COLUMNS;
use super::{ConversationDb, HistoryError, StoredMessage};
use crate::agent::context::summarizer::{checkpoint_preamble, SUMMARY_CLOSE_TAG, SUMMARY_OPEN_TAG};
use crate::agent::conversation_persister::COMPACTION_CARD_PREFIX;
use crate::llm::provider::{LlmMessage, LlmRole, ToolCall};

/// 原始历史快照，不是调用方预先组装好的 provider 消息。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistorySnapshot {
    #[serde(default)]
    pub entries: Vec<HistoryEntry>,
}

impl HistorySnapshot {
    /// 只有本轮新追加的「用户输入 + 等待回复」能替代独立 prompt。
    /// 不从旧消息、数据库回读或正文相同的更早一轮猜测。
    pub(crate) fn has_current_user_prompt(&self) -> bool {
        matches!(
            self.entries.as_slice(),
            [.., HistoryEntry::Transient { message: user }, HistoryEntry::Transient { message: pending }]
                if user.role == "user" && !user.is_loading && user.db_id.is_none()
                    && !user.content.is_empty()
                    && pending.role == "assistant" && pending.is_loading
        )
    }
}

/// 已加载的消息引用与尚未取得数据库身份的流式记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum HistoryEntry {
    Stored {
        id: String,
        /// 缺字段保留数据库 / fallback 的原值；显式 null 清除，字符串替换。
        /// 现有 live 行为会清除中间 assistant 的 reasoning，明确传 null 才表达
        /// 这次清除，不能把旧快照不认识该字段也解释成清除。
        #[serde(
            rename = "reasoningContent",
            default,
            deserialize_with = "reasoning_override",
            skip_serializing_if = "Option::is_none"
        )]
        reasoning_content: Option<Option<String>>,
        /// 迁移期间的恢复快照：行被删除或数据库暂时不可读时，不丢已有有效内容。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback: Option<Box<HistoryMessage>>,
    },
    Transient {
        message: Box<HistoryMessage>,
    },
}

/// 投影需要的原始消息字段。显示状态、附件展示元数据和回合收尾状态不参与协议构建。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<HistoryToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call: Option<HistoryToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_result: Option<HistoryToolResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_paths: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_id: Option<String>,
    /// 落库时刻（只有库里读出来的行有；前端 transient 记录没有，也不需要传）。
    /// 用户 / 告知消息据此带上发送时刻，见 `LlmMessage::sent_at`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction: Option<HistoryCompaction>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_loading: bool,
    /// Responses 协议的「回程票」（库里读出来的助手行才有；前端 transient 记录不带）。
    /// 原样投影到 `LlmMessage::provider_output`，不进前端。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_output: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryToolCall {
    #[serde(
        default,
        deserialize_with = "optional_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub id: Option<String>,
    #[serde(
        default,
        deserialize_with = "optional_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryToolResult {
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryCompaction {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

impl HistoryMessage {
    /// 与旧 `storedMessageToAgentMessage` 的请求相关转换保持一致。
    /// 错误元数据只影响自身字段；正文始终原样保留，不重组 `user_input_json`。
    fn from_stored(message: StoredMessage) -> Self {
        let mut history = Self {
            role: message.role,
            content: message.content,
            reasoning_content: message.reasoning_content,
            image_paths: message
                .image_paths_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
                .filter(|paths| !paths.is_empty()),
            db_id: Some(message.id),
            created_at: Some(message.created_at),
            provider_output: nonempty(message.provider_output_json),
            ..Self::default()
        };

        if history.content.starts_with(COMPACTION_CARD_PREFIX) {
            let summary = history
                .content
                .split_once('\n')
                .map(|(_, body)| body.trim_start_matches(is_js_whitespace))
                .filter(|body| !body.is_empty())
                .map(str::to_owned);
            history.compaction = Some(HistoryCompaction {
                status: "done".into(),
                summary,
            });
        }

        let parsed = message
            .tool_calls_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
        match (history.role.as_str(), parsed) {
            ("assistant", Some(raw)) => {
                let calls = match raw {
                    Value::Array(calls) => calls,
                    other => vec![other],
                };
                // JS 的 c.id 在 null 上抛错（整组降级），但 {} / 数字等只得到缺失
                // 字段。后者不能连有效项一起丢：随后结果到达顺序未必等于调用顺序。
                if !calls.is_empty() && !calls.iter().any(Value::is_null) {
                    history.tool_calls = Some(
                        calls
                            .into_iter()
                            .map(|mut call| HistoryToolCall {
                                id: call.get("id").and_then(Value::as_str).map(str::to_owned),
                                name: call.get("name").and_then(Value::as_str).map(str::to_owned),
                                arguments: call.get_mut("arguments").map(Value::take),
                            })
                            .collect(),
                    );
                }
            }
            ("tool", Some(raw)) => {
                // 新格式是对象；旧格式是调用数组，旧转换只使用数组第一项。
                let raw = match raw {
                    Value::Array(calls) => calls.into_iter().next(),
                    other => Some(other),
                };
                if let Some(mut raw) = raw {
                    if let Some(name) = raw.get("name").and_then(Value::as_str) {
                        history.tool_result = Some(HistoryToolResult {
                            tool_name: name.to_owned(),
                            // 已落库结果就是正文，投影时直接取 content。
                            result: None,
                            arguments: raw.get_mut("arguments").map(Value::take),
                            tool_call_id: raw.get("id").and_then(Value::as_str).map(str::to_owned),
                        });
                    }
                }
            }
            _ => {}
        }
        history
    }
}

impl ConversationDb {
    /// 组装上下文只需要知道哪些旧轮可移动。按本次投影逐个核验锚点，
    /// 不查询其它会话、附件、提示或工具内容，不复制正文给插件。
    pub(in crate::agent) fn movable_turns<'a>(
        &self,
        conversation_id: &str,
        starts: impl Iterator<Item = (usize, &'a LlmMessage)>,
    ) -> Result<HashSet<usize>, HistoryError> {
        use crate::agent::task::TurnState;
        use rusqlite::OptionalExtension;

        let connection = self.conn.lock().unwrap();
        let mut stmt = connection.prepare_cached(
            "SELECT content FROM messages WHERE id = ?1 AND conversation_id = ?2
             AND role = 'user' AND turn_state = ?3 AND tool_calls_json IS NULL",
        )?;
        let mut movable = HashSet::new();
        for (index, start) in starts {
            let Some(id) = start.db_id.as_deref() else {
                continue;
            };
            if start.role == LlmRole::User
                && stmt
                    .query_row(
                        [id, conversation_id, TurnState::Completed.as_str()],
                        |row| Ok(row.get_ref(0)?.as_str().ok() == Some(start.content.as_str())),
                    )
                    .optional()?
                    == Some(true)
            {
                movable.insert(index);
            }
        }
        Ok(movable)
    }

    /// 仅在有明确正文授权时按快照主键核验。普通请求快照刻意没有身份区分（notice
    /// 也是 user）或附件边界。不可从相同正文、时间戳或者前端 fallback 猜测来源。
    /// 不重读整个会话，也不把附件元数据和工具参数带出这一步。
    pub(in crate::agent) fn projected_text(
        &self,
        conversation_id: &str,
        messages: &[LlmMessage],
        completed_only: bool,
        user_text: impl for<'a> Fn(&'a str, Option<&[u8]>) -> Option<&'a str>,
    ) -> Result<Vec<Option<String>>, HistoryError> {
        use crate::agent::task::TurnState;
        use rusqlite::{types::ValueRef, OptionalExtension};

        let connection = self.conn.lock().unwrap();
        let mut stmt = connection.prepare_cached(
            "SELECT user_input_json, turn_state, content FROM messages WHERE id = ?1
             AND conversation_id = ?2 AND role = ?3 AND tool_calls_json IS NULL",
        )?;
        let mut result = vec![None; messages.len()];
        for (message, slot) in messages.iter().zip(&mut result) {
            let Some(id) = message.db_id.as_deref() else {
                continue;
            };
            if message.tool_calls.is_some() || message.tool_call_id.is_some() {
                continue;
            }
            let role = match message.role {
                LlmRole::User => "user",
                LlmRole::Assistant => "assistant",
                _ => continue,
            };
            *slot = stmt
                .query_row([id, conversation_id, role], |row| {
                    // 只借用行内字节比较，避免把整段附件再次绑定到 SQLite 参数。
                    if row.get_ref(2)?.as_str().ok() != Some(message.content.as_str()) {
                        return Ok(None);
                    }
                    if message.role == LlmRole::Assistant {
                        return Ok(Some(message.content.clone()));
                    }
                    let state = row
                        .get_ref(1)?
                        .as_str()
                        .ok()
                        .and_then(TurnState::from_db_str);
                    // 无回合锚点的 user 还包括空回复补问、计划提醒等内部消息。
                    if state.is_none() || (completed_only && state != Some(TurnState::Completed)) {
                        return Ok(None);
                    }
                    let metadata = match row.get_ref(0)? {
                        ValueRef::Null => None,
                        ValueRef::Text(bytes) => Some(bytes),
                        _ => return Ok(None),
                    };
                    Ok(user_text(&message.content, metadata).map(str::to_owned))
                })
                .optional()?
                .flatten();
        }
        Ok(result)
    }

    /// 脚本回放与夹具会重复使用同一个快照。生产入口直接交出所有权。
    #[cfg(test)]
    pub(crate) fn resolve_llm_history(
        &self,
        conversation_id: &str,
        snapshot: &HistorySnapshot,
    ) -> Result<Vec<LlmMessage>, HistoryError> {
        self.resolve_owned_llm_history(conversation_id, snapshot.clone())
    }

    /// 按快照次序解析消息并构建 LLM 历史，不读取引用之外的消息，不修改数据库。
    ///
    /// 所有数据库读取在同一个事务里完成；id 查询固定限定在当前会话。缺失引用只能
    /// 使用该项明确携带的 fallback，不能改成读取会话最新历史或悄悄删掉这一项。
    pub(crate) fn resolve_owned_llm_history(
        &self,
        conversation_id: &str,
        snapshot: HistorySnapshot,
    ) -> Result<Vec<LlmMessage>, HistoryError> {
        let mut duplicates = HashSet::new();
        let mut seen = HashSet::new();
        let ids: Vec<&str> = snapshot
            .entries
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(index, entry)| {
                let HistoryEntry::Stored { id, .. } = entry else {
                    return None;
                };
                if seen.insert(id.as_str()) {
                    Some(id.as_str())
                } else {
                    // 最后一次引用直接取走该行，只有更早的重复引用需要复制。
                    duplicates.insert(index);
                    None
                }
            })
            .collect();
        drop(seen);

        let mut stored = match self.read_history_snapshot_rows(conversation_id, &ids) {
            Ok(rows) => rows,
            Err(error) => {
                if snapshot
                    .entries
                    .iter()
                    .any(|entry| matches!(entry, HistoryEntry::Stored { fallback: None, .. }))
                {
                    return Err(error.into());
                }
                // 前端旧路径只读内存；迁移后数据库短暂不可读时仍能沿用已有快照。
                log::warn!("读取上下文历史失败，沿用已有消息快照：{error}");
                HashMap::new()
            }
        };

        let mut messages = Vec::with_capacity(snapshot.entries.len());
        for (index, entry) in snapshot.entries.into_iter().enumerate() {
            match entry {
                HistoryEntry::Stored {
                    id,
                    reasoning_content,
                    fallback,
                } => {
                    let row = if duplicates.contains(&index) {
                        stored.get(&id).cloned()
                    } else {
                        stored.remove(&id)
                    };
                    let mut message = match row {
                        Some(row) => HistoryMessage::from_stored(row),
                        None => *fallback.ok_or(HistoryError::Missing(id))?,
                    };
                    if let Some(reasoning_content) = reasoning_content {
                        message.reasoning_content = reasoning_content;
                    }
                    messages.push(message);
                }
                HistoryEntry::Transient { message } => messages.push(*message),
            }
        }
        drop(stored);
        Ok(project_llm_history(messages))
    }

    /// 子 agent 续派用：把一个已有对话的**活跃段**（最新压缩卡起，同归档边界）整条投影成
    /// 请求历史。子对话没有前端 live 消息，库里就是全部真相，所以不必先拼 `HistorySnapshot`。
    /// 上一轮若中途崩溃/被取消留下未配对的工具调用，由 `project_llm_history` 的闭合步骤
    /// 补齐，请求不会因协议残缺被 provider 拒掉。
    pub(crate) fn load_llm_history_for_resume(
        &self,
        conversation_id: &str,
    ) -> Result<Vec<LlmMessage>, HistoryError> {
        let active = self.load_active_messages(conversation_id)?;
        let messages: Vec<HistoryMessage> = active
            .messages
            .into_iter()
            .map(HistoryMessage::from_stored)
            .collect();
        Ok(project_llm_history(messages))
    }

    fn read_history_snapshot_rows(
        &self,
        conversation_id: &str,
        ids: &[&str],
    ) -> rusqlite::Result<HashMap<String, StoredMessage>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let mut rows_by_id = HashMap::with_capacity(ids.len());
        // 留出 conversation_id 参数；老 SQLite 的变量上限也能容纳这一批。
        for chunk in ids.chunks(500) {
            let sql = history_snapshot_sql(chunk.len());
            let mut params: Vec<&dyn rusqlite::ToSql> = vec![&conversation_id];
            params.extend(chunk.iter().map(|id| id as &dyn rusqlite::ToSql));
            let mut stmt = tx.prepare(&sql)?;
            let rows =
                stmt.query_map(rusqlite::params_from_iter(params), Self::map_stored_message)?;
            for row in rows {
                let row = row?;
                rows_by_id.insert(row.id.clone(), row);
            }
        }
        tx.finish()?;
        Ok(rows_by_id)
    }
}

fn history_snapshot_sql(count: usize) -> String {
    let placeholders = (2..count + 2)
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(",");
    // 直接写 conversation_id = ?1 时，SQLite 会按会话索引逐批扫过全部归档。
    // IS TRUE 保留原来的归属比较，让 SQLite 先按消息主键查找，再逐行核对会话。
    format!(
        "SELECT {} FROM messages WHERE id IN ({placeholders}) AND (conversation_id = ?1) IS TRUE",
        history_select_columns()
    )
}

/// 用户文本附件已包含在 content 里，展示用的 user_input_json 可能再携带一遍全文。
/// 请求快照不读取这份副本，仍按同一列序映射，保留图片同步引用和 Responses 回程票。
fn history_select_columns() -> &'static str {
    static CACHE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        MESSAGES_COLUMNS
            .iter()
            .map(|&column| match column {
                "user_input_json" => "NULL AS user_input_json",
                other => other,
            })
            .collect::<Vec<_>>()
            .join(", ")
    })
}

/// 纯投影：迁移原前端 `buildLlmHistory` 的转换顺序与降级，不调整 harness 策略。
fn project_llm_history(messages: Vec<HistoryMessage>) -> Vec<LlmMessage> {
    let start = messages
        .iter()
        .rposition(|message| {
            message.role == "system"
                && message
                    .compaction
                    .as_ref()
                    .is_some_and(|card| card.status == "done")
        })
        .unwrap_or(0);
    let mut output: Vec<LlmMessage> = Vec::new();
    let mut pending_assistant: Option<usize> = None;
    let mut open_tool_group = false;

    for message in messages.into_iter().skip(start) {
        if message.is_loading {
            continue;
        }
        match message.role.as_str() {
            "system" => {
                if let Some(card) = message
                    .compaction
                    .as_ref()
                    .filter(|card| card.status == "done")
                {
                    if let Some(summary) = card.summary.as_deref().filter(|text| !text.is_empty()) {
                        output.push(LlmMessage::user(format!(
                            "{}\n\n{SUMMARY_OPEN_TAG}\n{summary}\n{SUMMARY_CLOSE_TAG}",
                            checkpoint_preamble()
                        )));
                        // checkpoint 沿既有协议不带 db_id，不能新增 pressure 的可用锚点。
                        pending_assistant = None;
                        open_tool_group = false;
                    }
                }
            }
            "user" | "notice" => {
                let mut item = LlmMessage::user(message.content);
                item.db_id = nonempty(message.db_id);
                item.sent_at = message.created_at;
                item.image_paths = message.image_paths.filter(|paths| !paths.is_empty());
                output.push(item);
                pending_assistant = None;
                open_tool_group = false;
            }
            "assistant" => {
                let calls = message
                    .tool_calls
                    .filter(|calls| !calls.is_empty())
                    .or_else(|| message.tool_call.map(|call| vec![call]));
                let mut item = LlmMessage::assistant(message.content);
                item.db_id = nonempty(message.db_id);
                item.reasoning_content = nonempty(message.reasoning_content);
                item.provider_output = nonempty(message.provider_output);
                match calls {
                    Some(calls) => {
                        // Some([]) 在这里仍表示“原始记录有调用组，但项都缺少协议字段”。
                        // 后续 tool 可以补入这个组；没有结果时仍要经过闭合裁剪，不能
                        // 提前降成普通 assistant 而改变空正文 / reasoning 的保留行为。
                        item.tool_calls =
                            Some(calls.into_iter().filter_map(project_tool_call).collect());
                        output.push(item);
                        pending_assistant = None;
                        open_tool_group = true;
                    }
                    None => {
                        output.push(item);
                        pending_assistant = Some(output.len() - 1);
                        open_tool_group = false;
                    }
                }
            }
            "tool" => {
                let Some(result) = message.tool_result else {
                    open_tool_group = false;
                    continue;
                };
                let Some(call_id) = nonempty(result.tool_call_id) else {
                    open_tool_group = false;
                    continue;
                };
                let call = ToolCall {
                    id: call_id.clone(),
                    name: result.tool_name,
                    arguments: project_arguments(result.arguments),
                };
                if let Some(index) = pending_assistant.take() {
                    // 把第一个结果挂到前导纯文本 assistant；其正文、reasoning 与 id 不动。
                    output[index].tool_calls = Some(vec![call]);
                    open_tool_group = true;
                } else if open_tool_group {
                    for previous in output.iter_mut().rev() {
                        if previous.role == LlmRole::Assistant {
                            if let Some(calls) = previous.tool_calls.as_mut() {
                                if !calls.iter().any(|previous| previous.id == call.id) {
                                    calls.push(call);
                                }
                                break;
                            }
                        }
                        if previous.role == LlmRole::User {
                            break;
                        }
                    }
                } else {
                    let mut assistant = LlmMessage::assistant("");
                    assistant.tool_calls = Some(vec![call]);
                    output.push(assistant);
                    open_tool_group = true;
                }
                let content = nonempty(result.result).unwrap_or(message.content);
                let mut item = LlmMessage::assistant(content);
                item.role = LlmRole::Tool;
                item.image_paths = message.image_paths.filter(|p| !p.is_empty());
                item.tool_call_id = Some(call_id);
                item.db_id = nonempty(message.db_id);
                output.push(item);
            }
            _ => open_tool_group = false,
        }
    }

    enforce_tool_protocol(close_tool_call_groups(output))
}

fn nonempty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.is_empty())
}

fn project_tool_call(call: HistoryToolCall) -> Option<ToolCall> {
    Some(ToolCall {
        id: call.id?,
        name: call.name?,
        arguments: project_arguments(call.arguments),
    })
}

fn optional_string<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Ok(Value::deserialize(deserializer)?
        .as_str()
        .map(str::to_owned))
}

/// serde 的普通 Option 会把缺字段与 null 合并；仅字段出现时包一层 Some，
/// 缺字段由 #[serde(default)] 留成 None，回读时才知道是否真的要求覆盖。
fn reasoning_override<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(deserializer).map(Some)
}

/// 原转换使用 `arguments || {}`；保留 JSON 值，不把合法的非对象参数擅自重写。
fn project_arguments(arguments: Option<Value>) -> Value {
    arguments
        .filter(|value| match value {
            Value::Null => false,
            Value::Bool(value) => *value,
            Value::Number(value) => value.as_f64() != Some(0.0),
            Value::String(value) => !value.is_empty(),
            Value::Array(_) | Value::Object(_) => true,
        })
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()))
}

/// ECMAScript trim/trimStart 的空白集合，避免搬到 Rust 后额外吞掉 U+0085 或保留 BOM。
fn is_js_whitespace(ch: char) -> bool {
    matches!(
        ch,
        '\u{0009}'..='\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn settle_tool_group(
    output: &mut Vec<LlmMessage>,
    open: &mut Option<usize>,
    replied: &mut HashSet<String>,
) {
    let Some(index) = open.take() else {
        return;
    };
    let replies = std::mem::take(replied);
    let item = &mut output[index];
    let Some(calls) = item.tool_calls.as_mut() else {
        return;
    };
    calls.retain(|call| replies.contains(&call.id));
    if !calls.is_empty() {
        return;
    }
    if item.content.trim_matches(is_js_whitespace).is_empty() && item.reasoning_content.is_none() {
        output.remove(index);
    } else {
        item.tool_calls = None;
    }
}

fn close_tool_call_groups(messages: Vec<LlmMessage>) -> Vec<LlmMessage> {
    let mut output = Vec::with_capacity(messages.len());
    let mut open: Option<usize> = None;
    let mut replied = HashSet::new();
    for item in messages {
        if item.role == LlmRole::Assistant && item.tool_calls.is_some() {
            settle_tool_group(&mut output, &mut open, &mut replied);
            open = Some(output.len());
            output.push(item);
            continue;
        }
        if item.role == LlmRole::Tool && open.is_some() {
            if let Some(id) = item.tool_call_id.as_ref().filter(|id| !id.is_empty()) {
                replied.insert(id.clone());
            }
        }
        if item.role == LlmRole::User {
            settle_tool_group(&mut output, &mut open, &mut replied);
        }
        output.push(item);
    }
    settle_tool_group(&mut output, &mut open, &mut replied);
    output
}

fn enforce_tool_protocol(messages: Vec<LlmMessage>) -> Vec<LlmMessage> {
    let mut has_open_calls = false;
    messages
        .into_iter()
        .filter(|item| {
            if item.role == LlmRole::Assistant
                && item
                    .tool_calls
                    .as_ref()
                    .is_some_and(|calls| !calls.is_empty())
            {
                has_open_calls = true;
                return true;
            }
            if item.role == LlmRole::Tool
                && item.tool_call_id.as_ref().is_some_and(|id| !id.is_empty())
            {
                return has_open_calls;
            }
            if item.role == LlmRole::Assistant {
                has_open_calls = false;
            }
            true
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::conversation::test_support::create_test_db;
    use serde_json::json;

    fn snapshot(value: Value) -> HistorySnapshot {
        serde_json::from_value(value).expect("history snapshot")
    }

    #[test]
    fn only_the_unsaved_user_before_the_loading_reply_can_supply_the_prompt() {
        let input = json!({"kind":"transient","message":{
            "role":"user","content":"附件\r\n全文","imagePaths":["c/one.webp"]
        }});
        let pending = json!({"kind":"transient","message":{
            "role":"assistant","content":"","isLoading":true
        }});
        let valid = snapshot(json!({"entries":[input, pending]}));
        assert!(valid.has_current_user_prompt());
        let db = create_test_db();
        let history = db.resolve_owned_llm_history("c", valid).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].content, "附件\r\n全文");
        assert_eq!(history[0].image_paths.as_ref().unwrap()[0], "c/one.webp");
        for entries in [
            json!([]),
            json!([input]),
            json!([stored_entry("x"), pending]),
            json!([input, pending, input]),
            json!([{"kind":"transient","message":{"role":"user","content":"x","dbId":"id"}}, pending]),
            json!([{"kind":"transient","message":{"role":"notice","content":"x"}}, pending]),
        ] {
            assert!(!snapshot(json!({ "entries":entries })).has_current_user_prompt());
        }
    }

    fn stored_entry(id: &str) -> Value {
        json!({ "kind": "stored", "id": id, "reasoningContent": null })
    }

    fn save(
        db: &ConversationDb,
        conversation_id: &str,
        role: &str,
        content: &str,
    ) -> StoredMessage {
        db.save_message(
            conversation_id,
            role,
            content,
            "2026-01-01T00:00:00Z",
            None,
            None,
        )
        .expect("save message")
    }

    /// Responses 的回程票：库里的助手行带票，投影出来的请求消息就带票（下一轮回传
    /// 用）；没票的行、前端 transient 记录都不带。
    #[test]
    fn provider_output_is_projected_from_stored_assistant_rows() {
        let db = create_test_db();
        let conversation = db.create_conversation("connection", "ticket").unwrap();
        let plain = save(&db, &conversation.id, "assistant", "没票");
        let ticketed = save(&db, &conversation.id, "assistant", "有票");
        let ticket = r#"{"model":"m","baseUrl":"https://x/v1","items":[]}"#;
        db.set_message_provider_output(&ticketed.id, ticket)
            .unwrap();

        let rows = db.load_messages(&conversation.id).unwrap();
        assert_eq!(rows.len(), 2);
        let history: Vec<HistoryMessage> =
            rows.into_iter().map(HistoryMessage::from_stored).collect();
        assert!(history[0].provider_output.is_none());
        assert_eq!(history[1].provider_output.as_deref(), Some(ticket));

        let projected = project_llm_history(history);
        assert_eq!(projected.len(), 2);
        assert!(projected[0].provider_output.is_none());
        assert_eq!(projected[0].db_id.as_deref(), Some(plain.id.as_str()));
        assert_eq!(projected[1].provider_output.as_deref(), Some(ticket));
        assert_eq!(projected[1].db_id.as_deref(), Some(ticketed.id.as_str()));
        // 前端 transient 记录（没走过库）不带票
        let transient = HistoryMessage {
            role: "assistant".into(),
            content: "临时".into(),
            ..HistoryMessage::default()
        };
        assert!(project_llm_history(vec![transient])[0]
            .provider_output
            .is_none());
    }

    #[test]
    fn projection_reuses_stored_body_and_skips_the_attachment_display_copy() {
        let db = create_test_db();
        let conversation = db.create_conversation("connection", "projection").unwrap();
        let text = "x".repeat(1024 * 1024);
        let metadata = json!({"textAttachments": [{"content": text}]}).to_string();
        let saved = db
            .save_message_with_user_input(
                &conversation.id,
                "user",
                &text,
                "2026-01-01T00:00:00Z",
                None,
                None,
                Some(r#"["file.webp"]"#),
                Some(&metadata),
            )
            .unwrap();
        let row = db
            .read_history_snapshot_rows(&conversation.id, &[&saved.id])
            .unwrap()
            .remove(&saved.id)
            .unwrap();
        assert!(row.user_input_json.is_none());
        let original = row.content.as_ptr();
        let message = HistoryMessage::from_stored(row);
        assert_eq!(message.content.as_ptr(), original);
        let projected = project_llm_history(vec![message]);
        assert_eq!(projected[0].content.as_ptr(), original);
        assert_eq!(projected[0].content, text);
        assert_eq!(projected[0].image_paths.as_ref().unwrap()[0], "file.webp");
        // 界面读取仍能恢复完整附件信息。
        let display = db
            .load_active_display_messages(&conversation.id, 1)
            .unwrap();
        assert_eq!(
            display.messages[0].user_input_json.as_ref(),
            Some(&metadata)
        );
    }

    #[test]
    fn owned_snapshot_moves_live_and_fallback_text_and_keeps_distinct_duplicate_overrides() {
        let db = create_test_db();
        let conversation = db.create_conversation("connection", "projection").unwrap();
        let saved = save(&db, &conversation.id, "assistant", "stored");
        let input = snapshot(json!({ "entries": [
            { "kind": "stored", "id": saved.id, "reasoningContent": "first" },
            { "kind": "transient", "message": { "role": "user", "content": "实时消息" }},
            { "kind": "stored", "id": "missing", "fallback": {
                "role": "user", "content": "缺行回退"
            }},
            { "kind": "stored", "id": saved.id, "reasoningContent": "last" }
        ] }));
        let HistoryEntry::Transient { message } = &input.entries[1] else {
            unreachable!()
        };
        let HistoryEntry::Stored { fallback, .. } = &input.entries[2] else {
            unreachable!()
        };
        let live = message.content.as_ptr();
        let missing = fallback.as_ref().unwrap().content.as_ptr();
        let output = db
            .resolve_owned_llm_history(&conversation.id, input)
            .unwrap();
        assert_eq!(output.len(), 4);
        assert_eq!(output[0].reasoning_content.as_deref(), Some("first"));
        assert_eq!(output[1].content.as_ptr(), live);
        assert_eq!(output[2].content.as_ptr(), missing);
        assert_eq!(output[3].reasoning_content.as_deref(), Some("last"));
        assert_eq!(output[0].content, output[3].content);
        assert_eq!(output[0].content, "stored");
    }

    #[test]
    fn snapshot_order_is_preserved_and_unreferenced_rows_stay_out() {
        let db = create_test_db();
        let conversation = db.create_conversation("connection", "history").unwrap();
        let first = save(&db, &conversation.id, "user", "first");
        save(&db, &conversation.id, "user", "unseen reminder");
        let last = save(&db, &conversation.id, "user", "last");
        let input = snapshot(json!({
            "entries": [stored_entry(&last.id), stored_entry(&first.id), stored_entry(&last.id)]
        }));
        let output = db.resolve_llm_history(&conversation.id, &input).unwrap();
        assert_eq!(
            output
                .iter()
                .map(|item| item.content.as_str())
                .collect::<Vec<_>>(),
            ["last", "first", "last"]
        );
        assert!(output.iter().all(|item| !item.db_id_known));
        assert_eq!(db.load_messages(&conversation.id).unwrap().len(), 3);
    }

    /// 用户 / 告知消息带上落库时刻（模型据此看到发送时间），其余角色与摘要卡不带。
    #[test]
    fn user_and_notice_rows_carry_their_stored_time_others_do_not() {
        let db = create_test_db();
        let conversation = db.create_conversation("connection", "history").unwrap();
        let user = save(&db, &conversation.id, "user", "查磁盘");
        let reply = save(&db, &conversation.id, "assistant", "好的");
        let notice = save(&db, &conversation.id, "notice", "作业完成");
        let input = snapshot(json!({
            "entries": [stored_entry(&user.id), stored_entry(&reply.id), stored_entry(&notice.id)]
        }));
        let output = db.resolve_llm_history(&conversation.id, &input).unwrap();
        assert_eq!(output[0].sent_at, Some(user.created_at));
        assert_eq!(output[1].sent_at, None);
        assert_eq!(output[2].sent_at, Some(notice.created_at));
        assert_eq!(output[0].content, "查磁盘", "正文原样，标记不进 content");

        let transient = snapshot(json!({ "entries": [
            { "kind": "transient", "message": { "role": "user", "content": "还没落库" } }
        ] }));
        let output = db
            .resolve_llm_history(&conversation.id, &transient)
            .unwrap();
        assert_eq!(output[0].sent_at, None, "没有落库时刻就不猜");
    }

    #[test]
    fn empty_snapshot_does_not_fill_itself_from_the_database() {
        let db = create_test_db();
        let conversation = db.create_conversation("connection", "history").unwrap();
        save(&db, &conversation.id, "user", "keep existing history");
        assert!(db
            .resolve_llm_history(&conversation.id, &HistorySnapshot::default())
            .unwrap()
            .is_empty());
        assert_eq!(db.load_messages(&conversation.id).unwrap().len(), 1);
    }

    #[test]
    fn stored_reference_cannot_read_another_conversation() {
        let db = create_test_db();
        let own = db.create_conversation("connection", "own").unwrap();
        let other = db.create_conversation("connection", "other").unwrap();
        let secret = save(&db, &other.id, "user", "other conversation content");
        let input = snapshot(json!({ "entries": [stored_entry(&secret.id)] }));
        assert!(matches!(
            db.resolve_llm_history(&own.id, &input),
            Err(HistoryError::Missing(id)) if id == secret.id
        ));

        let input = snapshot(json!({ "entries": [{
            "kind": "stored", "id": secret.id, "reasoningContent": null,
            "fallback": { "role": "user", "content": "own snapshot" }
        }] }));
        let output = db.resolve_llm_history(&own.id, &input).unwrap();
        assert_eq!(output[0].content, "own snapshot");
    }

    #[test]
    fn database_content_wins_and_reasoning_override_does_not_modify_storage() {
        let db = create_test_db();
        let conversation = db.create_conversation("connection", "history").unwrap();
        let stored = db
            .save_message(
                &conversation.id,
                "assistant",
                "database original",
                "2026-01-01T00:00:00Z",
                None,
                Some("stored reasoning"),
            )
            .unwrap();
        let input = snapshot(json!({ "entries": [{
            "kind": "stored", "id": stored.id, "reasoningContent": null,
            "fallback": { "role": "assistant", "content": "stale fallback", "reasoningContent": "old" }
        }] }));
        let output = db.resolve_llm_history(&conversation.id, &input).unwrap();
        assert_eq!(output[0].content, "database original");
        assert!(output[0].reasoning_content.is_none());
        assert_eq!(output[0].db_id.as_deref(), Some(stored.id.as_str()));
        assert_eq!(
            db.load_messages(&conversation.id).unwrap()[0]
                .reasoning_content
                .as_deref(),
            Some("stored reasoning")
        );
    }

    #[test]
    fn stored_reasoning_override_distinguishes_omission_clear_and_replace() {
        let db = create_test_db();
        let conversation = db.create_conversation("connection", "history").unwrap();
        let stored = db
            .save_message(
                &conversation.id,
                "assistant",
                "database original",
                "2026-01-01T00:00:00Z",
                None,
                Some("stored reasoning"),
            )
            .unwrap();
        let before = serde_json::to_value(db.load_messages(&conversation.id).unwrap()).unwrap();
        for (override_value, expected) in [
            (None, Some("stored reasoning")),
            (Some(Value::Null), None),
            (
                Some(json!("replacement reasoning")),
                Some("replacement reasoning"),
            ),
        ] {
            let mut entry = json!({ "kind": "stored", "id": stored.id });
            if let Some(value) = override_value {
                entry["reasoningContent"] = value;
            }
            let input = snapshot(json!({ "entries": [entry.clone()] }));
            let roundtrip = serde_json::to_value(&input).unwrap();
            assert_eq!(
                roundtrip["entries"][0].get("reasoningContent"),
                entry.get("reasoningContent")
            );
            let output = db.resolve_llm_history(&conversation.id, &input).unwrap();
            assert_eq!(output[0].content, "database original");
            assert_eq!(output[0].reasoning_content.as_deref(), expected);
            assert_eq!(
                serde_json::to_value(db.load_messages(&conversation.id).unwrap()).unwrap(),
                before
            );
        }
    }

    #[test]
    fn fallback_reasoning_override_distinguishes_omission_clear_and_replace() {
        let db = create_test_db();
        let conversation = db.create_conversation("connection", "history").unwrap();
        for (override_value, expected) in [
            (None, Some("fallback reasoning")),
            (Some(Value::Null), None),
            (
                Some(json!("replacement reasoning")),
                Some("replacement reasoning"),
            ),
        ] {
            let mut entry = json!({
                "kind": "stored", "id": "missing",
                "fallback": {
                    "role": "assistant", "content": "fallback original",
                    "reasoningContent": "fallback reasoning"
                }
            });
            if let Some(value) = override_value {
                entry["reasoningContent"] = value;
            }
            let input = snapshot(json!({ "entries": [entry] }));
            let before = serde_json::to_value(&input).unwrap();
            let output = db.resolve_llm_history(&conversation.id, &input).unwrap();
            assert_eq!(output[0].content, "fallback original");
            assert_eq!(output[0].reasoning_content.as_deref(), expected);
            assert_eq!(serde_json::to_value(&input).unwrap(), before);
            assert!(db.load_messages(&conversation.id).unwrap().is_empty());
        }
    }

    #[test]
    fn tool_content_is_stored_once_and_survives_missing_rows_and_live_replies() {
        let db = create_test_db();
        let conversation = db.create_conversation("connection", "history").unwrap();
        let row = db
            .save_message(
                &conversation.id,
                "tool",
                "已落库\r\n",
                "2026-01-01T00:00:00Z",
                Some(r#"{"id":"a","name":"bash"}"#),
                None,
            )
            .unwrap();
        let id = row.id.clone();
        let history = HistoryMessage::from_stored(row);
        assert!(history.tool_result.unwrap().result.is_none());
        let input = snapshot(json!({ "entries": [
            stored_entry(&id),
            { "kind": "stored", "id": "missing", "fallback": {
                "role": "tool", "content": "缺行兜底\n",
                "toolResult": { "toolName": "bash", "toolCallId": "b" }
            }},
            { "kind": "transient", "message": {
                "role": "tool", "content": "实时输出",
                "toolResult": { "toolName": "bash", "toolCallId": "c" }
            }},
            { "kind": "transient", "message": {
                "role": "tool", "content": "旧正文",
                "toolResult": { "toolName": "bash", "toolCallId": "d", "result": "独立结果" }
            }}
        ] }));
        let output = db.resolve_llm_history(&conversation.id, &input).unwrap();
        assert_closed_protocol(&output);
        let results: Vec<_> = output
            .iter()
            .filter(|m| m.role == LlmRole::Tool)
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(
            results,
            ["已落库\r\n", "缺行兜底\n", "实时输出", "独立结果"]
        );
    }

    #[test]
    fn missing_row_uses_the_existing_fallback_without_inserting_a_row() {
        let db = create_test_db();
        let conversation = db.create_conversation("connection", "history").unwrap();
        let input = snapshot(json!({ "entries": [{
            "kind": "stored", "id": "missing", "reasoningContent": null,
            "fallback": { "role": "user", "content": "still visible", "dbId": "missing" }
        }] }));
        let output = db.resolve_llm_history(&conversation.id, &input).unwrap();
        assert_eq!(output[0].content, "still visible");
        assert_eq!(output[0].db_id.as_deref(), Some("missing"));
        assert!(db.load_messages(&conversation.id).unwrap().is_empty());
    }

    #[test]
    fn read_failure_uses_fallback_only_when_every_reference_has_one() {
        let db = create_test_db();
        db.conn
            .lock()
            .unwrap()
            .execute("DROP TABLE messages", [])
            .unwrap();
        let input = snapshot(json!({ "entries": [{
            "kind": "stored", "id": "missing", "reasoningContent": null,
            "fallback": { "role": "user", "content": "keep the in-memory conversation" }
        }] }));
        let output = db.resolve_llm_history("conversation", &input).unwrap();
        assert_eq!(output[0].content, "keep the in-memory conversation");
        assert!(matches!(
            db.resolve_llm_history(
                "conversation",
                &snapshot(json!({ "entries": [stored_entry("missing")] }))
            ),
            Err(HistoryError::Db(_))
        ));
    }

    #[test]
    fn snapshot_batches_look_up_message_ids_instead_of_scanning_the_conversation() {
        let db = create_test_db();
        let conn = db.conn.lock().unwrap();
        for count in [1, 20, 500] {
            let sql = format!("EXPLAIN QUERY PLAN {}", history_snapshot_sql(count));
            let mut stmt = conn.prepare(&sql).unwrap();
            let plan = stmt
                .query_map(rusqlite::params_from_iter(vec!["id"; count + 1]), |row| {
                    row.get::<_, String>(3)
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert!(
                plan.iter().any(|step| step.contains("(id=?)")),
                "快照应按主键查找 {count} 条消息，实际执行计划为 {plan:?}"
            );
        }
    }

    #[test]
    fn stored_references_are_batched_without_reordering() {
        let db = create_test_db();
        let conversation = db.create_conversation("connection", "history").unwrap();
        let mut entries = Vec::new();
        for index in 0..520 {
            let row = save(&db, &conversation.id, "user", &format!("message {index}"));
            entries.push(stored_entry(&row.id));
        }
        entries.reverse();
        let input = snapshot(json!({ "entries": entries }));
        let output = db.resolve_llm_history(&conversation.id, &input).unwrap();
        assert_eq!(output.len(), 520);
        for (index, item) in output.iter().enumerate() {
            assert_eq!(item.content, format!("message {}", 519 - index));
        }
    }

    fn assert_closed_protocol(messages: &[LlmMessage]) {
        let mut pending = HashSet::new();
        for message in messages {
            match message.role {
                LlmRole::Assistant => {
                    assert!(
                        pending.is_empty(),
                        "unanswered calls before assistant: {pending:?}"
                    );
                    pending = message
                        .tool_calls
                        .iter()
                        .flatten()
                        .map(|call| call.id.clone())
                        .collect();
                }
                LlmRole::Tool => {
                    let id = message.tool_call_id.as_ref().expect("result call id");
                    assert!(pending.remove(id), "result without an open call: {id}");
                }
                _ => assert!(
                    pending.is_empty(),
                    "unanswered calls at turn boundary: {pending:?}"
                ),
            }
        }
        assert!(pending.is_empty(), "unanswered calls at end: {pending:?}");
    }

    /// 对生产投影做组合属性检验；覆盖调用顺序与完成顺序不同、任意已完成子集、
    /// 用户中断、无正文 / 仅 reasoning、旧工具行等，不复制投影算法充当测试对象。
    #[test]
    fn interrupted_and_parallel_histories_keep_a_closed_protocol() {
        let mut cases = 0;
        for count in 1..=4 {
            for replied_mask in 0..(1 << count) {
                for text_kind in 0..3 {
                    for reverse_results in [false, true] {
                        let mut input = vec![json!({ "role": "user", "content": "begin" })];
                        let calls: Vec<Value> = (0..count)
                            .map(|index| {
                                json!({
                                    "id": format!("call-{index}"),
                                    "name": "read_file",
                                    "arguments": { "path": format!("/tmp/{index}") }
                                })
                            })
                            .collect();
                        input.push(json!({
                            "role": "assistant",
                            "content": if text_kind == 0 { "working" } else { "" },
                            "reasoningContent": if text_kind == 2 { Some("keep reasoning") } else { None },
                            "toolCalls": calls,
                            "dbId": "assistant-row"
                        }));
                        let mut completed: Vec<usize> = (0..count)
                            .filter(|index| replied_mask & (1 << index) != 0)
                            .collect();
                        if reverse_results {
                            completed.reverse();
                        }
                        for index in &completed {
                            input.push(json!({
                                "role": "tool", "content": "",
                                "toolResult": {
                                    "toolName": "read_file", "toolCallId": format!("call-{index}"),
                                    "result": format!("output {index}")
                                }
                            }));
                        }
                        input
                            .push(json!({ "role": "tool", "content": "legacy without a call id" }));
                        input.push(json!({ "role": "user", "content": "continue" }));
                        let messages: Vec<HistoryMessage> =
                            serde_json::from_value(json!(input)).unwrap();
                        let output = project_llm_history(messages);
                        assert_closed_protocol(&output);
                        assert_eq!(output.first().unwrap().content, "begin");
                        assert_eq!(output.last().unwrap().content, "continue");
                        let projected_calls: Vec<&str> = output
                            .iter()
                            .filter_map(|item| item.tool_calls.as_ref())
                            .flatten()
                            .map(|call| call.id.as_str())
                            .collect();
                        let expected: Vec<String> = (0..count)
                            .filter(|index| replied_mask & (1 << index) != 0)
                            .map(|index| format!("call-{index}"))
                            .collect();
                        assert_eq!(
                            projected_calls,
                            expected.iter().map(String::as_str).collect::<Vec<_>>()
                        );
                        if text_kind == 2 {
                            assert!(output
                                .iter()
                                .any(|item| item.reasoning_content.as_deref()
                                    == Some("keep reasoning")));
                        }
                        cases += 1;
                    }
                }
            }
        }
        assert!(cases >= 180);
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ProjectionFixture {
        name: String,
        snapshot: HistorySnapshot,
        stored_messages: Vec<StoredMessage>,
        expected: Value,
    }

    /// 期望值由迁移前的真实前端转换生成；同一夹具还由前端测试验证。
    #[test]
    fn shared_fixtures_match_the_legacy_frontend_projection() {
        let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/llm_history.json");
        let fixtures: Vec<ProjectionFixture> = serde_json::from_str(
            &std::fs::read_to_string(fixture_path).expect("shared history fixtures"),
        )
        .expect("history fixtures JSON");
        assert!(!fixtures.is_empty());
        for mut fixture in fixtures {
            let db = create_test_db();
            let conversation = db.create_conversation("connection", &fixture.name).unwrap();
            for row in &mut fixture.stored_messages {
                row.conversation_id.clone_from(&conversation.id);
            }
            db.replace_messages(&conversation.id, &fixture.stored_messages)
                .expect("seed fixture rows");
            let output = db
                .resolve_llm_history(&conversation.id, &fixture.snapshot)
                .unwrap_or_else(|error| panic!("{}: {error}", fixture.name));
            // 夹具是迁移前前端转换的产物，不含后加的 `sentAt`（发送时间标记的素材，
            // 由 `user_and_notice_rows_carry_their_stored_time_others_do_not` 单独验证）。
            let mut actual = serde_json::to_value(output).unwrap();
            for item in actual.as_array_mut().into_iter().flatten() {
                if let Some(obj) = item.as_object_mut() {
                    obj.remove("sentAt");
                }
            }
            assert_eq!(actual, fixture.expected, "fixture: {}", fixture.name);
            let stored_after = db.load_messages(&conversation.id).unwrap();
            assert_eq!(
                stored_after.len(),
                fixture.stored_messages.len(),
                "{}",
                fixture.name
            );
        }
    }
}

#[cfg(test)]
mod resume_tests {
    use super::*;
    use crate::agent::conversation::test_support::create_test_db;

    fn save(db: &ConversationDb, conv: &str, role: &str, content: &str, calls: Option<&str>) {
        db.save_message(conv, role, content, "2026-01-01T00:00:00Z", calls, None)
            .expect("save message");
    }

    /// 续派：整段活跃历史按原次序投影；中途崩溃留下的悬空工具调用被闭合，
    /// 请求里不会出现没有结果的 tool_call。
    #[test]
    fn resume_history_closes_dangling_tool_call_from_a_crashed_turn() {
        let db = create_test_db();
        let parent = db.create_conversation("c", "p").unwrap();
        let sub = db.create_sub_conversation("c", "s", &parent.id).unwrap();
        save(&db, &sub.id, "user", "查磁盘", None);
        save(
            &db,
            &sub.id,
            "assistant",
            "",
            Some(r#"[{"id":"call-1","name":"bash","arguments":{"command":"df -h"}}]"#),
        );
        save(
            &db,
            &sub.id,
            "tool",
            "Filesystem ...",
            Some(r#"{"id":"call-1","name":"bash","arguments":{"command":"df -h"}}"#),
        );
        // 第二次调用发出后进程崩溃：没有对应的 tool 行。
        save(
            &db,
            &sub.id,
            "assistant",
            "",
            Some(r#"[{"id":"call-2","name":"bash","arguments":{"command":"du -sh /"}}]"#),
        );

        let history = db.load_llm_history_for_resume(&sub.id).unwrap();
        assert_eq!(history[0].content, "查磁盘");
        // 每个保留下来的 tool_call 都必须有对应的 tool 回复。
        for item in &history {
            if let Some(calls) = &item.tool_calls {
                for call in calls {
                    assert!(
                        history.iter().any(|m| m.role == LlmRole::Tool
                            && m.tool_call_id.as_deref() == Some(call.id.as_str())),
                        "tool_call {} 没有结果，续派的请求协议不完整",
                        call.id
                    );
                }
            }
        }
        // 已完成的那一组原样在。
        assert!(history
            .iter()
            .any(|m| m.role == LlmRole::Tool && m.content == "Filesystem ..."));
    }

    /// 压缩过的子对话只回灌最新压缩卡起的活跃段（与归档边界同口径）。
    #[test]
    fn resume_history_starts_at_latest_compaction_card() {
        let db = create_test_db();
        let parent = db.create_conversation("c", "p").unwrap();
        let sub = db.create_sub_conversation("c", "s", &parent.id).unwrap();
        save(&db, &sub.id, "user", "很早以前的话", None);
        save(
            &db,
            &sub.id,
            "system",
            &format!("{COMPACTION_CARD_PREFIX}\n摘要正文"),
            None,
        );
        save(&db, &sub.id, "user", "压缩后的话", None);
        let history = db.load_llm_history_for_resume(&sub.id).unwrap();
        assert!(history.iter().all(|m| !m.content.contains("很早以前")));
        assert!(history.iter().any(|m| m.content == "压缩后的话"));
    }
}
