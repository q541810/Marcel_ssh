//! 自动标题与持久压缩共享同一轮的服务选择。原文只从会话库核对后的可见正文取得，
//! 不转发模型请求、工具结果、附件、前一张压缩卡或任何宿主标识。
use serde_json::{json, Value};
use tokio::sync::watch;

use super::context::summarizer::{
    self, checkpoint_preamble, strip_analysis_blocks, SUMMARY_CLOSE_TAG, SUMMARY_OPEN_TAG,
};
use super::context::CompactionOutcome;
use super::conversation_persister::ConversationPersister;
use super::hooks::visible;
use crate::llm::manager::LlmManager;
use crate::llm::provider::{LlmMessage, LlmRole};
use crate::plugins::{
    ExtensionCall, ExtensionContext, PluginError, PluginManager, ProviderBinding, ProviderKind,
    MAX_BUFFER_BYTES,
};
use crate::AppState;

const CHANGED: &str = "历史压缩服务或授权已更改，请检查本机插件和对话组合后重试";
const TOO_LARGE: &str =
    "待压缩内容超出插件容量，原始记录已保留。请在本机插件或对话组合中改选压缩服务后重试";

pub(crate) struct Selection {
    host: PluginManager,
    binding: ProviderBinding,
}

impl Selection {
    pub(super) fn new(host: PluginManager, binding: ProviderBinding) -> Self {
        Self { host, binding }
    }

    /// 手动压缩没有运行中的 Agent，在取得会话占位后一次性冻结服务和依赖。
    pub(crate) async fn manual(
        host: &PluginManager,
        conversation: &str,
    ) -> crate::plugins::Result<Self> {
        let (host, _, bindings) = host.scoped_extensions(conversation).await?;
        let binding = bindings
            .into_iter()
            .find(|binding| binding.kind == ProviderKind::HistorySummary)
            .ok_or(PluginError::Conflict)?;
        Ok(Self::new(host, binding))
    }

    pub(crate) fn custom(&self) -> bool {
        self.binding.plugin_id.is_some()
    }

    async fn invoke(&self, input: Value) -> crate::plugins::Result<Value> {
        let output = self
            .host
            .invoke_extension(
                &self.binding.target()?,
                ExtensionCall::Provider(self.binding.kind),
                input,
                ExtensionContext::default(),
            )
            .await?;
        Ok(output.result)
    }
}

/// 两种结果均只能是声明的单个文本字段。插件可自定摘要格式，不能结束宿主的摘要
/// 标签、携带推理块或把明显的凭据直接写进标题和压缩卡。
fn response(value: &Value, key: &str) -> Option<String> {
    let fields = value.as_object().filter(|fields| fields.len() == 1)?;
    let raw = fields.get(key)?.as_str()?;
    let clean = strip_analysis_blocks(raw);
    let text = clean.trim();
    if text.is_empty()
        || !visible::shareable(text)
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if [
        "<think>",
        "<thinking>",
        "<thought>",
        "<compacted-summary",
        "</compacted-summary",
    ]
    .iter()
    .any(|tag| lower.contains(tag))
    {
        return None;
    }
    Some(text.to_owned())
}

/// 自动命名失败不阻断首轮，也不改用原文截取或其他插件。只有可核验的首条用户
/// 输入会交给标题插件，不会因一次重试读出更晚一条消息。
pub(super) async fn title(
    selection: Option<&Selection>,
    persister: &ConversationPersister,
    messages: &[LlmMessage],
    metadata: Option<&Value>,
    interactive: bool,
    cancel: &mut watch::Receiver<bool>,
) -> Option<String> {
    let builtin = || persister.update_title_from_first_user_msg(messages, metadata);
    let Some(service) = selection else {
        return builtin();
    };
    let conversation = persister.untitled()?;
    if !service.custom() {
        return service
            .host
            .commit_builtin(&service.binding, builtin)
            .ok()?;
    }
    if !interactive || *cancel.borrow() {
        return None;
    }
    let first = messages.iter().find(|m| m.role == LlmRole::User)?;
    let text = visible::messages(
        &persister.conv_db,
        &persister.conversation_id,
        std::slice::from_ref(first),
        false,
    )
    .ok()?
    .pop()??;
    if text.len() > MAX_BUFFER_BYTES {
        return None;
    }
    let output = tokio::select! {
        biased;
        _ = cancel.wait_for(|stopped| *stopped) => return None,
        value = service.invoke(json!({"text": text})) => value.ok()?,
    };
    let title = response(&output, "title")?;
    if title.chars().any(char::is_control) {
        return None;
    }
    service
        .host
        .commit_provider(&service.binding, || {
            if *cancel.borrow() {
                return None;
            }
            persister
                .conv_db
                .set_generated_title(&conversation, &title)
                .ok()?
                .then_some(title)
        })
        .ok()?
}

/// 压缩插件没有模型句柄、图像补齐或工具清单。内置压缩保留原有模型、图片、
/// 流式进度与上下文超限后的缩区重试。无宿主的单元测试可单独验证内置算法。
pub(crate) enum Summary<'a> {
    Builtin {
        manager: &'a LlmManager,
        images: Option<(&'a AppState, &'a str)>,
        selection: Option<&'a Selection>,
        persister: Option<&'a ConversationPersister>,
    },
    Plugin {
        service: &'a Selection,
        persister: &'a ConversationPersister,
    },
}

impl Summary<'_> {
    pub(crate) fn builtin(&self) -> bool {
        matches!(self, Self::Builtin { .. })
    }

    pub(super) async fn summarize(
        &self,
        input: &summarizer::SummarizationInput<'_>,
        progress: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<String, String> {
        match self {
            Self::Builtin {
                manager, selection, ..
            } => {
                let task = summarizer::summarize_with_llm(manager, input, Some(progress));
                match selection {
                    Some(service) => service
                        .host
                        .while_builtin(&service.binding, task)
                        .await
                        .map_err(|_| CHANGED.to_owned())?,
                    None => task.await,
                }
            }
            Self::Plugin { service, persister } => {
                let payload = summary_input(persister, input.region)?;
                let output = service.invoke(payload).await.map_err(|err| match err {
                    PluginError::Limit(message) if message.contains("缓冲区") => {
                        TOO_LARGE.to_owned()
                    }
                    PluginError::Denied(_) | PluginError::Conflict | PluginError::Cancelled => {
                        CHANGED.to_owned()
                    }
                    _ => "历史压缩插件未能生成摘要，原始记录已保留，请检查插件后重试".to_owned(),
                })?;
                let summary = response(&output, "summary")
                    .ok_or("历史压缩插件返回的摘要无效，原始记录已保留")?;
                Ok(preserve_checkpoint(input.region, summary))
            }
        }
    }

    /// 在替换运行中的上下文、发送 Done 事件前完成最后一次核对和落库。
    pub(super) fn commit(
        &self,
        outcome: &CompactionOutcome,
        cancel: &watch::Receiver<bool>,
    ) -> Result<(), String> {
        let persist = |persister: &ConversationPersister| {
            if *cancel.borrow() {
                return Err("已取消".to_owned());
            }
            persister
                .persist_compaction(outcome)
                .then_some(())
                .ok_or_else(|| "压缩卡片保存失败，原始记录已保留，请重新打开对话后重试".to_owned())
        };
        match self {
            Self::Builtin {
                persister: Some(persister),
                selection: Some(service),
                ..
            } => service
                .host
                .commit_builtin(&service.binding, || persist(persister))
                .map_err(|_| CHANGED.to_owned())?,
            Self::Builtin {
                persister: Some(persister),
                ..
            } => persist(persister),
            Self::Builtin {
                persister: None, ..
            } => Ok(()),
            Self::Plugin { service, persister } => service
                .host
                .commit_provider(&service.binding, || persist(persister))
                .map_err(|_| CHANGED.to_owned())?,
        }
    }
}

fn summary_input(
    persister: &ConversationPersister,
    region: &[LlmMessage],
) -> Result<Value, String> {
    let mut messages = Vec::new();
    let mut remaining = MAX_BUFFER_BYTES;
    // 小批核验，长会话超过 WASM 上限时不必在手机内存里复制完整历史再丢弃。
    for chunk in region.chunks(64) {
        let texts = visible::messages(&persister.conv_db, &persister.conversation_id, chunk, false)
            .map_err(|_| "无法核对压缩范围内的可见正文，请重新打开对话后重试")?;
        for (message, text) in chunk.iter().zip(texts) {
            let Some(text) = text else { continue };
            let role = match message.role {
                LlmRole::User => "user",
                LlmRole::Assistant => "assistant",
                _ => continue,
            };
            // 这里只做体积下界预判，转义和插件设置的实际开销由宿主统一核对。
            let minimum = r#"{"role":"","text":""}"#.len() + role.len() + text.len();
            remaining = remaining.checked_sub(minimum).ok_or(TOO_LARGE)?;
            let mut row = json!({"role":role});
            row["text"] = Value::String(text);
            messages.push(row);
        }
    }
    if messages.is_empty() {
        return Err("此区间没有可分享给历史压缩插件的用户或助手正文，原始记录已保留".into());
    }
    let mut input = json!({});
    input["messages"] = Value::Array(messages);
    Ok(input)
}

/// 上一张卡可能由内置模型根据工具结果生成。宿主自行保留，不作为用户正文交给
/// 下一位插件。合并后的总长度仍须通过压缩收益校验，不能丢弃旧卡来勉强过关。
fn preserve_checkpoint(region: &[LlmMessage], summary: String) -> String {
    let Some(first) = region
        .first()
        .filter(|m| m.role == LlmRole::User && m.db_id.is_none() && m.sent_at.is_none())
    else {
        return summary;
    };
    let prefix = format!("{}\n\n{SUMMARY_OPEN_TAG}\n", checkpoint_preamble());
    match first
        .content
        .strip_prefix(&prefix)
        .and_then(|s| s.strip_suffix(&format!("\n{SUMMARY_CLOSE_TAG}")))
    {
        Some(old) => format!("{old}\n\n{summary}"),
        None => summary,
    }
}

#[cfg(test)]
#[path = "history_services_tests.rs"]
mod tests;
