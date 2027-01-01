//! 一轮任务只有一个结局。先在任务表写锁内与停止请求对齐，再落库、释放会话，
//! 最后才通知前端。前端收到终态就可以立即发送下一条。

use super::task::{AgentStatus, AgentTask};
use crate::llm::streaming::StreamEvent;
use crate::notification::{notification_enabled, send_notification, NotificationKind};
use crate::plugins::{CompletionNotice, PluginManager};
use crate::{emit_event, AppState};
use tauri::{AppHandle, Manager};

/// 只在主任务成功时调用。完成状态已经发出，不等待通知插件，也不传入任务或回复。
async fn notify_completed(app: &AppHandle, state: &AppState) {
    let kind = NotificationKind::AgentTaskDone;
    let flags = state.settings.read().await.notification_settings.flags();
    if !notification_enabled(app, kind, &flags) {
        return;
    }
    let app = app.clone();
    let settings = state.settings.clone();
    tauri::async_runtime::spawn(async move {
        let decision = match app.try_state::<PluginManager>() {
            Some(host) => {
                host.completion_notice(async {
                    let flags = settings.read().await.notification_settings.flags();
                    notification_enabled(&app, kind, &flags)
                })
                .await
            }
            None => Ok(CompletionNotice::Original),
        };
        let Some((title, body)) = completion_message(decision) else {
            return;
        };
        let flags = settings.read().await.notification_settings.flags();
        send_notification(&app, kind, &flags, title, &body);
    });
}

fn completion_message(
    decision: crate::plugins::Result<CompletionNotice>,
) -> Option<(&'static str, String)> {
    match decision {
        Ok(CompletionNotice::Mute) => None,
        Ok(CompletionNotice::Original) => {
            Some(("Agent 任务完成", "您的 Agent 任务已成功完成".into()))
        }
        Ok(CompletionNotice::Custom(body)) => Some(("Agent 任务完成 · 插件通知", body)),
        // 插件不可用时既不丢提醒也不换用其他插件，锁屏上不显示底层错误。
        Err(_) => Some((
            "Agent 任务完成",
            "通知插件不可用，请在本机插件设置中检查。".into(),
        )),
    }
}

pub(super) enum LoopOutcome {
    Completed(String),
    HandedBack {
        tool_call_id: String,
        report: String,
    },
    Cancelled,
    Forced(String),
    Failed {
        message: String,
        notification: Option<String>,
        timed_out: bool,
    },
}

impl LoopOutcome {
    pub(super) fn failed(message: String) -> Self {
        Self::Failed {
            message,
            notification: None,
            timed_out: false,
        }
    }

    pub(super) fn model_failed(message: String, timed_out: bool) -> Self {
        let first_line = message.lines().next().unwrap_or(&message);
        let notification = Some(format!("错误信息: {first_line}"));
        Self::Failed {
            message,
            notification,
            timed_out,
        }
    }

    pub(super) fn record(&mut self, task: &mut AgentTask) {
        task.transition_to(match self {
            Self::Completed(_) | Self::HandedBack { .. } => AgentStatus::Completed,
            Self::Cancelled | Self::Forced(_) => AgentStatus::Cancelled,
            Self::Failed { .. } => AgentStatus::Failed,
        });
        // 停止可能刚好落在最后一次检查和此处之间。后续的事件和 join 也必须尊重它。
        let forced = task.interjection.finish();
        if task.status.is_cancelled() {
            *self = forced.map_or(Self::Cancelled, Self::Forced);
        }
        task.handed_back = matches!(self, Self::HandedBack { .. });
        task.failure = match self {
            Self::Failed { message, .. } => Some(message.clone()),
            _ => None,
        };
    }

    pub(super) async fn publish(
        self,
        app: &AppHandle,
        state: &AppState,
        task_id: &str,
        is_subtask: bool,
    ) -> Option<String> {
        let stream = format!("agent://stream/{task_id}");
        let send = |event| emit_event(app, &stream, event);
        match self {
            Self::Completed(text) => {
                send(StreamEvent::Done);
                if !is_subtask {
                    notify_completed(app, state).await;
                }
                Some(text)
            }
            Self::HandedBack {
                tool_call_id,
                report,
            } => {
                // 本轮已完成。保留交回标记和报告，主 agent 可以用 continue_id 开新一轮。
                send(StreamEvent::AwaitingParent {
                    tool_call_id,
                    report: report.clone(),
                });
                Some(report)
            }
            Self::Cancelled => {
                send(StreamEvent::Cancelled);
                None
            }
            Self::Forced(request_id) => {
                send(StreamEvent::InterjectionForced { request_id });
                None
            }
            Self::Failed {
                message,
                notification,
                ..
            } => {
                send(StreamEvent::Error {
                    message: message.clone(),
                });
                if !is_subtask {
                    let flags = state.settings.read().await.notification_settings.flags();
                    send_notification(
                        app,
                        NotificationKind::AgentTaskFailed,
                        &flags,
                        "Agent 任务失败",
                        notification.as_deref().unwrap_or(&message),
                    );
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_explicit_mute_suppresses_the_completion_and_failures_do_not_echo_data() {
        assert!(completion_message(Ok(CompletionNotice::Mute)).is_none());
        let original = completion_message(Ok(CompletionNotice::Original)).unwrap();
        assert_eq!(original.0, "Agent 任务完成");
        assert_eq!(original.1, "您的 Agent 任务已成功完成");
        let custom = completion_message(Ok(CompletionNotice::Custom("完成".into()))).unwrap();
        assert_eq!(custom.0, "Agent 任务完成 · 插件通知");
        assert_eq!(custom.1, "完成");
        let failed =
            completion_message(Err(crate::plugins::PluginError::Runtime("private".into())))
                .unwrap();
        assert_eq!(failed.0, original.0);
        assert!(failed.1.contains("插件不可用"));
        assert!(!failed.1.contains("private"));
    }
}
