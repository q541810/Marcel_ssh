//! 主模型的公开回复。先让宿主跨 delta 去掉推理，再按语义边界合批；只把
//! 本批正文交给插件，不传用量、工具、附件、请求标识或协议帧。失败不降级为原文。
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use tokio::{sync::watch, time::Instant};

use super::{
    intercepted, strip_thinking_tags, visible, ExtensionCall, HookEvent, LlmMessage, LlmRole,
    LoopOutcome, PluginHooks,
};
use crate::agent::thinking_filter::{filter_thinking_tags, ThinkingFilterState};
use crate::plugins::MAX_BUFFER_BYTES;

#[cfg(test)]
#[path = "reply_stream_tests.rs"]
mod tests;

const EVENT: HookEvent = HookEvent::ReplyStream;
const WINDOW: Duration = Duration::from_millis(120);
// 合并零碎 token，避免低速返回时为每个单字重新启动解释器。
const MIN_BATCH: usize = 32;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    text: Option<String>,
}

#[derive(Default)]
struct BatchState {
    original: String,
    first_visible: Option<usize>,
    consumed: usize,
    boundary: usize,
    output: String,
    index: usize,
    deadline: Option<Instant>,
    protected: bool,
}

impl BatchState {
    /// 一次尝试的加工结果最多比已消费的原文多一个宿主缓冲区。按累计长度比较，
    /// 避免小缓冲区拆出的每个片段都被放大，也允许长原文原样通过。
    fn commit(
        &mut self,
        count: usize,
        text: String,
        send: &mut (dyn FnMut(String) + Send),
    ) -> Result<(), LoopOutcome> {
        let consumed = self.consumed + count;
        if self.output.len().saturating_add(text.len()) > consumed.saturating_add(MAX_BUFFER_BYTES)
        {
            return Err(intercepted(
                "流式插件累计增加的正文超出缓冲区上限，已停止交付".into(),
            ));
        }
        self.index += 1;
        self.consumed = consumed;
        if !text.is_empty() {
            self.output.push_str(&text);
            send(text);
        }
        Ok(())
    }
}

pub(in crate::agent) struct ReplyStream {
    hooks: PluginHooks,
    capacity: usize,
    attempt: u32,
    stages: Vec<ThinkingFilterState>,
    state: BatchState,
}

impl PluginHooks {
    pub(in crate::agent) async fn reply_stream(
        &self,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Option<Box<ReplyStream>>, LoopOutcome> {
        let Some(hooks) = self.active() else {
            return Ok(None);
        };
        let Some(targets) = hooks.targets.get(&EVENT) else {
            return Ok(None);
        };
        // 在发起可能计费的请求前确认每个参与者的授权和容量。按最宽的序号保留信封。
        let reserved =
            json!({"event":EVENT,"text":"","index":usize::MAX,"attempt":u32::MAX,"done":false})
                .to_string()
                .len();
        let mut capacity = usize::MAX;
        for target in targets {
            let available = tokio::select! {
                biased;
                _ = cancel.wait_for(|stopped| *stopped) => return Err(LoopOutcome::Cancelled),
                result = hooks.host.extension_input_capacity(target, ExtensionCall::Hook(EVENT)) =>
                    result.map_err(|_| intercepted(format!("无法核对插件 {} 的流式回复权限", target.id)))?,
            };
            capacity = capacity.min(available.saturating_sub(reserved));
            if capacity < "[已隐藏]".len() {
                return Err(intercepted(format!(
                    "插件 {} 的缓冲区不足以处理流式回复",
                    target.id
                )));
            }
        }
        Ok(Some(Box::new(ReplyStream {
            hooks: self.clone(),
            capacity,
            attempt: 1,
            stages: vec![ThinkingFilterState::default(); targets.len()],
            state: BatchState::default(),
        })))
    }
}

// UTF-8 缓冲区按 JSON 编码计费，跨字符切分或用原字节数会把引号和换行切坏。
fn prefix_len(text: &str, budget: usize) -> usize {
    let mut left = budget;
    for (start, ch) in text.char_indices() {
        let cost = match ch {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{0008}' | '\u{000c}' => 2,
            '\u{0000}'..='\u{001f}' => 6,
            _ => ch.len_utf8(),
        };
        if cost > left {
            return start;
        }
        left -= cost;
    }
    text.len()
}

fn boundary(c: char) -> bool {
    // 不在一个 ASCII 单词、网址、令牌或私钥标记内切批，保留完整尾词再检查。
    c.is_whitespace() || matches!(c, '。' | '！' | '？' | '，' | '；' | '、')
}

fn cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}')
}

// 把可能紧接冒号、等号的字段名留到下一批。若插件先将完整的 password
// 改写成别的字，后续整篇处理器就无法识别接下来的值需要保护。
fn before_private_field(text: &str) -> usize {
    let prefix = text.trim_end_matches([' ', '\t', '\'', '"']);
    let field = prefix
        .rsplit(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
        .next()
        .unwrap_or_default();
    if !field.is_empty() && super::private_field(field) {
        prefix.len() - field.len()
    } else {
        text.len()
    }
}

// 既有流式过滤器按标签递归处理。同一插件回包可能带大量紧邻的标签，
// 按 UTF-8 字符边界分段输入，保留跨片状态，避免占满手机工作线程的栈。
pub(in crate::agent) fn public_delta(mut text: &str, stage: &mut ThinkingFilterState) -> String {
    const STEP: usize = 512;
    if text.len() <= STEP {
        return filter_thinking_tags(text, stage);
    }
    let mut visible = String::with_capacity(text.len());
    while text.len() > STEP {
        let mut end = STEP;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        visible.push_str(&filter_thinking_tags(&text[..end], stage));
        text = &text[end..];
    }
    visible.push_str(&filter_thinking_tags(text, stage));
    visible
}

impl ReplyStream {
    pub(in crate::agent) fn retry(&mut self) {
        self.attempt = self.attempt.saturating_add(1);
        self.stages.fill(ThinkingFilterState::default());
        self.state = BatchState::default();
    }

    pub(in crate::agent) fn deadline(&self) -> Option<Instant> {
        self.state.deadline
    }

    pub(in crate::agent) fn push(&mut self, filtered: &str) {
        let state = &mut self.state;
        // 模型只发空白时按空回复重试，界面不会撤回已发文字。先保留缩进，
        // 直到待交付的范围包含可见正文，避免插件把空回复加工成成功消息。
        if state.first_visible.is_none() {
            state.first_visible = filtered
                .find(|c: char| !c.is_whitespace())
                .map(|at| state.original.len() + at);
        }
        if let Some((at, separator)) = filtered.rmatch_indices(boundary).next() {
            state.boundary = state.original.len() + at + separator.len();
        }
        state.original.push_str(filtered);
        // 中文等连续书写时也能及时上屏。只推进到第一个非中日韩文字前，
        // 遇到网址、令牌或其他半个单词后仍要等完整边界。
        let tail = &state.original[state.boundary..];
        state.boundary += tail.find(|c| !cjk(c)).unwrap_or(tail.len());
        if state.first_visible.is_some_and(|at| at < state.boundary)
            && state.boundary - state.consumed >= MIN_BATCH.min(self.capacity)
        {
            state
                .deadline
                .get_or_insert_with(|| Instant::now() + WINDOW);
        }
    }

    pub(in crate::agent) async fn flush(
        &mut self,
        cancel: &mut watch::Receiver<bool>,
        mut send: impl FnMut(String) + Send,
    ) -> Result<(), LoopOutcome> {
        self.state.deadline = None;
        let start = self.state.consumed;
        let end = start + before_private_field(&self.state.original[start..self.state.boundary]);
        if start == end || self.state.first_visible.is_none_or(|at| at >= end) {
            return Ok(());
        }
        Box::pin(self.deliver(end, false, cancel, &mut send)).await
    }

    async fn verify(&self, cancel: &mut watch::Receiver<bool>) -> Result<(), LoopOutcome> {
        tokio::select! {
            biased;
            _ = cancel.wait_for(|stopped| *stopped) => return Err(LoopOutcome::Cancelled),
            valid = self.hooks.verify_controls() => valid.map_err(intercepted)?,
        }
        if *cancel.borrow() {
            return Err(LoopOutcome::Cancelled);
        }
        Ok(())
    }

    async fn deliver(
        &mut self,
        end: usize,
        done: bool,
        cancel: &mut watch::Receiver<bool>,
        send: &mut (dyn FnMut(String) + Send),
    ) -> Result<(), LoopOutcome> {
        // 重看前一批结尾，覆盖「password」和后续的「=」、私钥头及多词标记。
        // 一旦出现受保护内容，后续也不可分享，防止刚好在凭据中间切批。
        let start = self.state.original[..self.state.consumed]
            .char_indices()
            .rev()
            .nth(127)
            .map_or(0, |(i, _)| i);
        self.state.protected =
            self.state.protected || !visible::shareable(&self.state.original[start..]);
        let hooks = self
            .hooks
            .active()
            .ok_or_else(|| intercepted("插件组合已失效".into()))?;
        let targets = &hooks.targets[&EVENT];
        loop {
            let pending = &self.state.original[self.state.consumed..end];
            // 敏感内容仅发送固定占位，无需把超长内联数据拆成大量相同的插件调用。
            let count = if self.state.protected {
                pending.len()
            } else {
                prefix_len(pending, self.capacity)
            };
            let last = count == pending.len();
            let final_piece = done && last;
            let mut text = pending[..count].to_string();
            for (stage, target) in self.stages.iter_mut().zip(targets) {
                self.state.protected = self.state.protected || !visible::shareable(&text);
                let body = if self.state.protected {
                    "[已隐藏]"
                } else {
                    &text
                };
                let input = json!({
                    "event":EVENT, "text":body, "index":self.state.index,
                    "attempt":self.attempt, "done":final_piece,
                });
                let reply: Decision = hooks.control(target, EVENT, input, cancel).await?;
                if self.state.protected {
                    // 已识别的敏感内容只保留原始可见文字，不采纳对占位符的改写。
                    let mut tail = stage.take_pending();
                    tail.push_str(&text);
                    text = tail;
                } else {
                    let next = reply.text.as_deref().unwrap_or(&text);
                    text = public_delta(next, stage);
                    if final_piece {
                        text.push_str(&stage.take_pending());
                    }
                }
            }
            self.verify(cancel).await?;
            self.state.commit(count, text, send)?;
            if last {
                return Ok(());
            }
        }
    }

    /// 用适配器最终组装的文本补全尾批。最后一个片段可能只在完成帧中提供，
    /// 已经展示的前缀不能悄悄替换，也不能因插件删空可见正文导致再次请求模型。
    pub(in crate::agent) async fn finish(
        mut self: Box<Self>,
        message: &mut LlmMessage,
        cancel: &mut watch::Receiver<bool>,
        mut send: impl FnMut(String) + Send,
    ) -> Result<(), LoopOutcome> {
        if message.role != LlmRole::Assistant || message.tool_call_id.is_some() {
            return Err(intercepted("无法核对流式回复来源，已停止交付".into()));
        }
        let final_text = strip_thinking_tags(&message.content);
        if !final_text.starts_with(&self.state.original[..self.state.consumed]) {
            return Err(intercepted(
                "模型最终回复与已处理的文字不一致，已停止交付".into(),
            ));
        }
        self.state.original = final_text;
        let visible = !self.state.original.trim().is_empty();
        if visible || self.state.index > 0 {
            Box::pin(self.deliver(self.state.original.len(), true, cancel, &mut send)).await?;
        } else {
            self.verify(cancel).await?;
        }
        if visible && self.state.output.trim().is_empty() {
            return Err(intercepted(
                "流式处理删除了全部回复，已停止任务以免重复计费".into(),
            ));
        }
        if self.state.protected
            && !visible::shareable(&self.state.original)
            && visible::shareable(&self.state.output)
        {
            // 例如跨批的私钥头曾被改写。不能把失去保护标记的值传给整篇改写或历史。
            return Err(intercepted(
                "流式处理改变了敏感内容的标记，已停止交付".into(),
            ));
        }
        message.content = self.state.output;
        message.estimate_cache = Default::default();
        Ok(())
    }
}
