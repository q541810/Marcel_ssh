//! 一轮任务只有一个结局。先在任务表写锁内与停止请求对齐，再落库、释放会话，
//! 最后才通知前端。前端收到终态就可以立即发送下一条。

use super::task::{AgentStatus, AgentTask};
use crate::llm::streaming::StreamEvent;
use crate::notification::{send_notification, NotificationKind};
use crate::{emit_event, AppState};
use tauri::AppHandle;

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
    },
}

impl LoopOutcome {
    pub(super) fn failed(message: String) -> Self {
        Self::Failed {
            message,
            notification: None,
        }
    }

    pub(super) fn model_failed(message: String) -> Self {
        let first_line = message.lines().next().unwrap_or(&message);
        let notification = Some(format!("错误信息: {first_line}"));
        Self::Failed {
            message,
            notification,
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
                    let flags = state.settings.read().await.notification_settings.flags();
                    send_notification(
                        app,
                        NotificationKind::AgentTaskDone,
                        &flags,
                        "Agent 任务完成",
                        "您的 Agent 任务已成功完成",
                    );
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
