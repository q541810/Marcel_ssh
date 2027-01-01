//! 本轮模型流只用一个转发器。未选用流式插件时沿用 25ms 展示合批；选用后
//! 公开正文先合批交给插件，思维和用量不经插件，工具卡只在正文稳定后重放。
use std::sync::Arc;
use tokio::sync::{oneshot, watch};

use super::*;
use crate::agent::hooks::reply_stream::{public_delta, ReplyStream};

pub(super) struct Forward {
    pub app: AppHandle,
    pub event_name: String,
    pub visible: Arc<HashSet<String>>,
    pub defer_reply: bool,
    pub stream: Option<Box<ReplyStream>>,
    pub cancel: watch::Receiver<bool>,
}

impl Forward {
    pub(super) async fn run(
        mut self,
        mut rx: mpsc::UnboundedReceiver<StreamEvent>,
        interrupt: oneshot::Sender<()>,
    ) -> (AttemptUsage, Result<Option<Box<ReplyStream>>, LoopOutcome>) {
        let mut started = HashMap::new();
        let mut attempts = AttemptUsage::default();
        let mut thinking_filter = ThinkingFilterState::default();
        let mut pending = None;
        let mut batch_deadline = None;
        let mut interrupt = Some(interrupt);
        let mut error = None;
        let app = &self.app;
        let name = &self.event_name;
        loop {
            let stream_deadline = self.stream.as_ref().and_then(|s| s.deadline());
            tokio::select! {
                ev = rx.recv() => {
                    let Some(event) = ev else { break };
                    attempts.observe(&event);
                    if error.is_some() {
                        // 插件失败立即停止模型，仍收集已到达的用量。
                        continue;
                    }
                    if let StreamEvent::Retrying { discard_partial, .. } = &event {
                        if *discard_partial || self.stream.is_some() {
                            thinking_filter = ThinkingFilterState::default();
                        }
                        if let Some(stream) = &mut self.stream {
                            stream.retry();
                        }
                    }
                    if defer_stream_event(&event) && (self.defer_reply || self.stream.is_some()) {
                        if let (Some(stream), StreamEvent::TextDelta { text }) = (&mut self.stream, &event) {
                            let filtered = public_delta(text, &mut thinking_filter);
                            stream.push(&filtered);
                        }
                        continue;
                    }
                    if !forward_tool_preview(&event, &self.visible, &mut started) {
                        continue;
                    }
                    match event {
                        StreamEvent::TextDelta { text } => {
                            let filtered = filter_thinking_tags(&text, &mut thinking_filter);
                            if !filtered.is_empty() {
                                pending = push_delta(app, name, pending, PendingDelta::Text(filtered), &mut batch_deadline);
                            }
                        }
                        StreamEvent::ThinkingDelta { text } => {
                            pending = push_delta(app, name, pending, PendingDelta::Thinking(text), &mut batch_deadline);
                        }
                        StreamEvent::ToolCallDelta { id, arguments_delta } => {
                            pending = push_delta(app, name, pending, PendingDelta::ToolArguments { id, arguments: arguments_delta }, &mut batch_deadline);
                        }
                        // 原始用量已由 attempts 收集，界面只接收写库后的 ContextUsage。
                        // provider 的错误只代表这次请求（可能还会重试），不等于任务终态。
                        StreamEvent::Usage { .. } | StreamEvent::Error { .. } | StreamEvent::Done
                            | StreamEvent::Cancelled | StreamEvent::AwaitingParent { .. } => {
                            flush_delta_batch(app, name, pending.take(), &mut batch_deadline);
                        }
                        other => {
                            flush_delta_batch(app, name, pending.take(), &mut batch_deadline);
                            emit_event(app, name, other);
                        }
                    }
                }
                _ = delta_batch_deadline_wait(batch_deadline) => {
                    flush_delta_batch(app, name, pending.take(), &mut batch_deadline);
                }
                _ = delta_batch_deadline_wait(stream_deadline) => {
                    flush_delta_batch(app, name, pending.take(), &mut batch_deadline);
                    if let Some(stream) = &mut self.stream {
                        let defer = self.defer_reply;
                        let send = |text| {
                            if !defer {
                                emit_event(app, name, StreamEvent::TextDelta { text });
                            }
                        };
                        if let Err(failure) = Box::pin(stream.flush(&mut self.cancel, send)).await {
                            error = Some(failure);
                            if let Some(stop) = interrupt.take() {
                                let _ = stop.send(());
                            }
                        }
                    }
                }
            }
        }
        flush_delta_batch(app, name, pending, &mut batch_deadline);
        // 插件的尾批用最终模型正文核验和补齐。普通流仍还原悬空的半个标签。
        if self.stream.is_none() {
            let tail = thinking_filter.take_pending();
            if !tail.is_empty() {
                emit_event(app, name, StreamEvent::TextDelta { text: tail });
            }
        }
        (attempts, error.map_or(Ok(self.stream), Err))
    }
}
