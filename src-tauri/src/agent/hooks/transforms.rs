//! 四项独立授权。模型发送前只改临时投影，返回时只接触公开正文。
//! 不把模型请求、协议对象或原始工具调用序列化给控制器。

use std::collections::HashMap;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use tokio::sync::watch;

use super::{ContextDecision, Plan, TextEdit};
use crate::agent::conversation_persister::ConversationPersister;
use crate::agent::hooks::{
    intercepted, strip_thinking_tags, visible, HookEvent, Hooks, LlmMessage, LlmRole, LoopOutcome,
    PluginHooks,
};
use crate::agent::templates::StyleSections;
use crate::plugins::{ExtensionCall, ExtensionTarget};

#[cfg(test)]
#[path = "transform_tests.rs"]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PromptDecision {
    sections: Option<Vec<Section>>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Section {
    id: String,
    #[serde(default, deserialize_with = "section_text")]
    text: Option<String>,
}

// 缺省表示保留原文，显式 null 是格式错误。顶层字段已经由 Hooks::control 核验。
fn section_text<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestDecision {
    text: Option<String>,
    context: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplyDecision {
    text: Option<String>,
}

fn invalid(plugin: &str, event: HookEvent) -> LoopOutcome {
    intercepted(format!(
        "插件 {plugin} 的 {} 返回了无效内容，请检查对话组合",
        event.as_str()
    ))
}

fn select_sections(
    mut available: Vec<Section>,
    decision: PromptDecision,
    plugin: &str,
) -> Result<Vec<Section>, LoopOutcome> {
    let Some(sections) = decision.sections else {
        return Ok(available);
    };
    let fail = || invalid(plugin, HookEvent::PromptSections);
    let mut selected = Vec::new();
    for section in sections {
        // 每个位置只能取一次，后一个插件不能复活前一个插件已移除的段落。
        let index = available
            .iter()
            .position(|s| s.id == section.id)
            .ok_or_else(fail)?;
        let mut current = available.remove(index);
        if let Some(text) = section.text {
            if text.trim().is_empty() {
                return Err(fail());
            }
            current.text = Some(text);
        }
        selected.push(current);
    }
    Ok(selected)
}

impl Plan {
    pub(super) async fn prompt_sections(
        &mut self,
        hooks: &Hooks,
        messages: &[LlmMessage],
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(), LoopOutcome> {
        let event = HookEvent::PromptSections;
        let Some(targets) = hooks.targets.get(&event) else {
            return Ok(());
        };
        let style = messages
            .first()
            .filter(|m| m.role == LlmRole::System)
            .and_then(|m| StyleSections::in_prompt(&m.content))
            .ok_or_else(|| {
                intercepted("无法确认可定制的系统提示范围，请检查应用与插件版本".into())
            })?;
        let original: Vec<_> = style
            .entries
            .into_iter()
            .map(|(id, text)| Section {
                id: id.into(),
                text: Some(text.into()),
            })
            .collect();
        let mut sections = original.clone();
        for target in targets {
            let input = json!({"event":event, "sections":sections});
            let decision = hooks.control(target, event, input, cancel).await?;
            sections = select_sections(sections, decision, &target.id)?;
        }
        if sections != original {
            self.edits.push(TextEdit {
                message: 0,
                range: style.range,
                text: sections
                    .into_iter()
                    .filter_map(|s| s.text)
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            });
        }
        Ok(())
    }

    pub(super) async fn history_text(
        &mut self,
        hooks: &Hooks,
        messages: &[LlmMessage],
        window: u64,
        persister: &ConversationPersister,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(), LoopOutcome> {
        let event = HookEvent::HistoryText;
        let Some(targets) = hooks.targets.get(&event) else {
            return Ok(());
        };
        for target in targets {
            let capacity = history_capacity(hooks, event, target, cancel).await?;
            let (input, offered) = self.history_input(messages, window, capacity, |turn| {
                if *cancel.borrow() {
                    return Err(LoopOutcome::Cancelled);
                }
                visible::messages(&persister.conv_db, &persister.conversation_id, turn, true)
            })?;
            let decision: ContextDecision = hooks.control(target, event, input, cancel).await?;
            // 未完成、无法确认或装不下的轮次没有展示，不能借 keep:[] 删除。
            self.apply_visible(&target.id, decision, |index| offered.contains_key(&index))?;
        }
        Ok(())
    }

    /// 以插件实际剩余槽位为上限，从近到远核验完整回合，装不下即停止读库。
    /// 发送仍按原顺序。不为每个插件提前复制整份历史。
    fn history_input(
        &self,
        messages: &[LlmMessage],
        window: u64,
        capacity: usize,
        read: impl FnMut(&[LlmMessage]) -> Result<Vec<Option<String>>, LoopOutcome>,
    ) -> Result<(Value, HashMap<usize, usize>), LoopOutcome> {
        let turns = self
            .turns
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, turn)| turn.keep)
            .map(|(index, turn)| Some((index, &messages[turn.range.clone()])));
        Self::history_payload(HookEvent::HistoryText, turns, window, capacity, read)
    }

    /// 旧版按原顺序筛选；新版只在连续的可见轮次内重排。两种授权共用正文核验和
    /// 容量算法。输入按从近到远的顺序构造，None 表示不能跨越的受保护区间。
    pub(super) fn history_payload<'a>(
        event: HookEvent,
        slots: impl Iterator<Item = Option<(usize, &'a [LlmMessage])>>,
        window: u64,
        capacity: usize,
        mut read: impl FnMut(&[LlmMessage]) -> Result<Vec<Option<String>>, LoopOutcome>,
    ) -> Result<(Value, HashMap<usize, usize>), LoopOutcome> {
        let mut input = json!({"event":event, "contextWindow":window, "turns":[]});
        let too_small = || intercepted("历史插件的输入容量太小，无法传递轮次信息".into());
        let mut remaining = capacity
            .checked_sub(input.to_string().len())
            .ok_or_else(too_small)?;
        let mut turns = Vec::new();
        let mut truncated = false;
        let mut group = 0;
        let mut previous = None;
        for (position, slot) in slots.enumerate() {
            let Some((index, source)) = slot else {
                continue;
            };
            let texts = read(source)?;
            if !texts.first().is_some_and(Option::is_some) {
                continue;
            }
            let bytes: usize = texts.iter().flatten().map(String::len).sum();
            if bytes > remaining {
                truncated = true;
                break;
            }
            let entries: Vec<_> = source
                .iter()
                .zip(texts)
                .filter_map(|(message, text)| {
                    let text = text?;
                    Some(json!({"role":message.role, "text":text}))
                })
                .collect();
            let mut entry = json!({"index":index, "messages":entries});
            if event == HookEvent::HistoryView {
                if previous.is_some_and(|last| last + 1 != position) {
                    group += 1;
                }
                previous = Some(position);
                entry["group"] = json!(group);
            }
            let cost = entry.to_string().len() + usize::from(!turns.is_empty());
            if cost > remaining {
                truncated = true;
                break;
            }
            remaining -= cost;
            turns.push(((index, group), entry, cost));
        }
        if truncated {
            input["truncated"] = Value::Bool(true);
            while remaining < r#","truncated":true"#.len() {
                let (_, _, cost) = turns.pop().ok_or_else(too_small)?;
                remaining += cost;
            }
        }
        turns.reverse();
        let (offered, entries) = turns
            .into_iter()
            .map(|(index_group, entry, _)| (index_group, entry))
            .unzip();
        input["turns"] = Value::Array(entries);
        Ok((input, offered))
    }

    pub(super) async fn request_text(
        &mut self,
        hooks: &Hooks,
        messages: &[LlmMessage],
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(), LoopOutcome> {
        let event = HookEvent::RequestTransform;
        let Some(targets) = hooks.targets.get(&event) else {
            return Ok(());
        };
        let fail = || intercepted("无法核对本次用户输入，已停止模型请求".into());
        let latest = hooks.latest.lock().clone().ok_or_else(fail)?;
        let sent_at = latest.sent_at.ok_or_else(fail)?;
        let Some(index) = messages
            .iter()
            .rposition(|m| m.role == LlmRole::User && m.sent_at == Some(sent_at))
        else {
            // 压缩已把本轮输入归档。不能将摘要、工具结果或宿主补问当作原始用户消息。
            return Ok(());
        };
        let range = latest.start..latest.start + latest.text.len();
        let original = messages[index]
            .content
            .get(range.clone())
            .ok_or_else(fail)?;
        if original != latest.text.as_ref() {
            return Err(fail());
        }
        let mut text = std::borrow::Cow::Borrowed(original);
        for target in targets {
            let (input, editable) = public_input(event, &text);
            let decision: RequestDecision = hooks.control(target, event, input, cancel).await?;
            if let Some(next) = decision.text {
                if next.trim().is_empty() {
                    return Err(invalid(&target.id, event));
                }
                if editable {
                    text = std::borrow::Cow::Owned(next);
                }
            }
            if let Some(context) = decision.context {
                self.apply(
                    &target.id,
                    ContextDecision {
                        keep: None,
                        summary: None,
                        context: Some(context),
                    },
                )?;
            }
        }
        if text != original {
            self.edits.push(TextEdit {
                message: index,
                range,
                text: text.into_owned(),
            });
        }
        Ok(())
    }
}

pub(super) async fn history_capacity(
    hooks: &Hooks,
    event: HookEvent,
    target: &ExtensionTarget,
    cancel: &mut watch::Receiver<bool>,
) -> Result<usize, LoopOutcome> {
    tokio::select! {
        biased;
        _ = cancel.wait_for(|stopped| *stopped) => Err(LoopOutcome::Cancelled),
        result = hooks.host.extension_input_capacity(target, ExtensionCall::Hook(event)) =>
            result.map_err(|_| intercepted(format!("无法核对插件 {} 的 {} 权限，请检查组合", target.id, event.as_str()))),
    }
}

/// 含明显凭据的消息保留原件，不允许占位文本覆盖真实回复或导致额外模型重试。
fn public_input(event: HookEvent, text: &str) -> (Value, bool) {
    let (body, editable) = visible::public_input(text);
    (json!({"event":event, "text":body}), editable)
}

impl PluginHooks {
    pub(in crate::agent) fn transforms_reply(&self) -> bool {
        self.active()
            .is_some_and(|hooks| hooks.targets.contains_key(&HookEvent::ReplyTransform))
    }

    pub(in crate::agent) async fn transform_reply(
        &self,
        message: &mut LlmMessage,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(), LoopOutcome> {
        let event = HookEvent::ReplyTransform;
        let Some(hooks) = self.active() else {
            return Ok(());
        };
        let Some(targets) = hooks.targets.get(&event) else {
            return Ok(());
        };
        if message.role != LlmRole::Assistant || message.tool_call_id.is_some() {
            return Err(intercepted("无法确认模型回复的正文来源，已停止交付".into()));
        }
        let mut text = strip_thinking_tags(&message.content);
        if !text.trim().is_empty() {
            for target in targets {
                let (input, editable) = public_input(event, &text);
                let decision: ReplyDecision = hooks.control(target, event, input, cancel).await?;
                if let Some(next) = decision.text {
                    let next = strip_thinking_tags(&next);
                    if next.trim().is_empty() {
                        return Err(invalid(&target.id, event));
                    }
                    if editable {
                        text = next;
                    }
                }
            }
        }
        tokio::select! {
            biased;
            _ = cancel.wait_for(|stopped| *stopped) => return Err(LoopOutcome::Cancelled),
            result = self.verify_controls() => result.map_err(intercepted)?,
        }
        if *cancel.borrow() {
            return Err(LoopOutcome::Cancelled);
        }
        message.content = text;
        message.estimate_cache = Default::default();
        Ok(())
    }
}
