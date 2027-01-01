//! 命令执行的「意图声明」类型。
//!
//! 对应分层架构中的 Ticket 层：调用方只描述「我要在哪个会话上、以什么身份、
//! 执行什么命令、多久超时、怎么流式输出、怎么取消」，所有执行细节
//! （exec channel 生命周期、超时关闭、取消中断、事件路由）由
//! [`crate::command_exec::executor`] 统一处理。
//!
//! 安全约定：
//! - `command` 是实际下发到远端的命令，不得嵌入密码。sudo 密码只经独立 SSH stdin 发送。
//! - `display_command` 是记录与快照使用的展示文本，调用方必须传原始命令
//!   （未重写、不含密码）。

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// 前台命令的默认超时（与旧 `SshManager::exec_command` 的 120s 一致）。
/// 长周期系统任务（压缩 / 解压 / 快速删除等）必须用
/// [`CommandTicket::timeout`] 显式覆写，不要停留在默认值。
pub const DEFAULT_EXEC_TIMEOUT: Duration = Duration::from_secs(120);

/// 取消原因。决定 [`super::manager::SubmitOutcome::Cancelled`] 的语义与
/// 调用方映射的错误/状态文案。变体必须穷尽「谁发起了终止」：
/// 界面用户、Agent 自己、任务级联、断连——后台作业的终止来源文案
/// 依赖这一区分，不能把不同来源混进同一个变体。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelReason {
    /// 用户在界面主动取消（命令取消按钮、作业「终止」按钮）。
    User,
    /// Agent 通过 `job_kill` 工具终止自己派发的后台作业。
    Agent,
    /// Agent 任务被停止（`agent_stop_task`）时的级联取消。
    Task,
    /// 会话断开，由断连观察者级联取消。
    Disconnected,
    /// 应用退出（进程结束）：通道随进程一起没了，作业记录从台账恢复为
    /// [`crate::command_exec::JobStatus::Interrupted`]。
    /// 这不是「谁终止了它」——远端进程可能仍在运行，没人发过信号。
    RuntimeRestart,
}

/// 命令来源。用于执行记录归属、统一事件与未来的优先级/嘈杂度策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandSource {
    /// 用户侧直接执行（ProcessPanel / NetworkPanel）。
    User,
    /// 系统内部长任务（压缩 / 解压 / 快速删除等由产品功能构造的命令）。
    SystemTask,
    /// Agent `bash` 工具（原 `bash`，已过风险评估与审批）。
    Agent,
    /// 外部 MCP client 调用（绕过风险评估，外部 agent 自负其责）。
    ExternalMcp,
}

/// 执行生命周期状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStatus {
    Running,
    Completed,
    TimedOut,
    Cancelled,
    Failed,
    Killed,
}

/// 流式输出目标：每个数据 chunk 以 `{type:"toolOutput", toolCallId, chunk}`
/// payload 发射到 `event_name` 事件（与旧 `exec_command_streamed` 协议逐字节一致）。
#[derive(Debug, Clone)]
pub struct StreamTarget {
    /// chunk 事件名（如 `ssh-long-output` 或 Agent 工具的事件通道）。
    pub event_name: String,
    /// payload 中 `toolCallId` 字段的值（压缩等长任务为 task_id，Agent 工具为 tool_call_id）。
    pub stream_id: String,
}

/// 一次命令执行的完整请求描述。
#[derive(Debug, Clone)]
pub struct CommandTicket {
    pub session_id: String,
    /// 用户在明确的终端连接上批准的一次独立命令。重连不能接手，不借用
    /// 已存的 sudo 凭据，也不向调用方提供 stdout/stderr 或流式事件。
    pub(super) terminal_generation: Option<u64>,
    /// 仅在用户核对过命令和指标名后设置。空集不缓存任何输出。
    pub(crate) terminal_metrics: Vec<String>,
    /// 实际执行的命令，不得含应用保存的密码。
    pub command: String,
    /// 展示用命令（原始命令，不含密码）。默认等于 `command`；调用方在
    /// command 被重写时必须通过 [`CommandTicket::display_as`] 显式指定。
    pub display_command: String,
    pub source: CommandSource,
    /// 允许应用弹 sudo 密码框。系统轮询等须显式启用；
    /// 外部 MCP 保持 false，只在无界面时自动使用当前连接已有的凭据。
    pub interactive_sudo: bool,
    pub(crate) auth_wait: super::auth_wait::AuthWait,
    pub timeout: Duration,
    /// 可取消标识：同时是取消注册表的键（`ssh_exec_long_cancel(task_id)`）。
    pub task_id: Option<String>,
    /// 仅 Agent 工具携带。提交到执行器前即已订阅，覆盖命令还没登记的取消窗口。
    pub(crate) task_cancel: Option<tokio::sync::watch::Receiver<bool>>,
    /// 后台作业的归属对话（用户视角的那次对话；子 agent 派发的作业算在
    /// 派它的父对话名下）。这是唯一跨应用重启仍然有效的归属键——
    /// `session_id` 是每次连接新生成的 UUID，`task_id` 每次任务新生成，
    /// 重启后都指不回任何东西，而作业台账要靠它把旧作业认回来。
    pub owner_conversation_id: Option<String>,
    pub streaming: Option<StreamTarget>,
    /// 可转后台命令只需返回前缀时的字节预算。流式事件与作业回读不受影响。
    pub(crate) detachable_preview: Option<usize>,
    /// 取消时返回给调用方的错误文案（不同调用方文案不同，保持旧兼容）。
    pub cancelled_message: String,
}

impl CommandTicket {
    pub fn new(
        session_id: impl Into<String>,
        command: impl Into<String>,
        source: CommandSource,
    ) -> Self {
        let command = command.into();
        Self {
            display_command: command.clone(),
            command,
            session_id: session_id.into(),
            terminal_generation: None,
            terminal_metrics: Vec::new(),
            source,
            interactive_sudo: false,
            auth_wait: Default::default(),
            timeout: DEFAULT_EXEC_TIMEOUT,
            task_id: None,
            task_cancel: None,
            owner_conversation_id: None,
            streaming: None,
            detachable_preview: None,
            cancelled_message: "命令已取消".to_string(),
        }
    }

    pub(crate) fn approved_terminal(session_id: String, command: String, generation: u64) -> Self {
        let mut ticket = Self::new(session_id, command, CommandSource::User)
            .display_as("用户已确认的插件终端命令");
        ticket.terminal_generation = Some(generation);
        ticket
    }

    /// 登记到执行表后、实际启动前检查。正常收尾只关闭信号，仍允许后台作业启动。
    pub(crate) fn task_cancelled(&self) -> bool {
        self.task_cancel.as_ref().is_some_and(|rx| *rx.borrow())
    }

    pub fn interactive_sudo(mut self, enabled: bool) -> Self {
        self.interactive_sudo = enabled;
        self
    }

    /// 声明归属对话（后台作业台账与访问围栏都用它）。
    pub fn owned_by(mut self, conversation_id: impl Into<String>) -> Self {
        self.owner_conversation_id = Some(conversation_id.into());
        self
    }

    /// 覆盖展示命令。command 被执行适配层包装时仍保留用户提交的文本。
    pub fn display_as(mut self, display: impl Into<String>) -> Self {
        self.display_command = display.into();
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub(crate) fn detachable_preview(mut self, max_bytes: usize) -> Self {
        self.detachable_preview = Some(max_bytes);
        self
    }

    /// 声明可取消：注册取消键并指定取消时的错误文案。
    pub fn cancellable(
        mut self,
        task_id: impl Into<String>,
        cancelled_message: impl Into<String>,
    ) -> Self {
        self.task_id = Some(task_id.into());
        self.cancelled_message = cancelled_message.into();
        self
    }

    /// 声明流式输出。
    pub fn streaming(
        mut self,
        event_name: impl Into<String>,
        stream_id: impl Into<String>,
    ) -> Self {
        self.streaming = Some(StreamTarget {
            event_name: event_name.into(),
            stream_id: stream_id.into(),
        });
        self
    }
}

/// 对外查询快照（不包含实际执行命令全文，展示文本已截断）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionSnapshot {
    pub exec_id: u64,
    pub session_id: String,
    pub source: CommandSource,
    pub task_id: Option<String>,
    pub display_command: String,
    pub started_at_millis: u128,
}

/// 快照中展示命令的最大长度（字符）。
pub const DISPLAY_COMMAND_MAX_CHARS: usize = 120;

pub fn truncate_display(display: &str) -> String {
    if display.chars().count() <= DISPLAY_COMMAND_MAX_CHARS {
        display.to_string()
    } else {
        let truncated: String = display.chars().take(DISPLAY_COMMAND_MAX_CHARS).collect();
        format!("{}…", truncated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_defaults_match_legacy_exec_command() {
        let t = CommandTicket::new("s1", "ls -la", CommandSource::User);
        assert_eq!(t.timeout, DEFAULT_EXEC_TIMEOUT);
        assert_eq!(t.display_command, "ls -la");
        assert!(t.task_id.is_none());
        assert!(t.streaming.is_none());
        assert_eq!(t.cancelled_message, "命令已取消");
    }

    #[test]
    fn display_as_decouples_execution_and_display() {
        let t = CommandTicket::new("s1", "printf 'pw' | sudo -S ls", CommandSource::Agent)
            .display_as("sudo ls");
        assert_eq!(t.command, "printf 'pw' | sudo -S ls");
        assert_eq!(t.display_command, "sudo ls");
    }

    #[test]
    fn truncate_display_keeps_short_and_cuts_long() {
        assert_eq!(truncate_display("ls"), "ls");
        let long = "a".repeat(500);
        let out = truncate_display(&long);
        assert!(out.chars().count() <= DISPLAY_COMMAND_MAX_CHARS + 1);
        assert!(out.ends_with('…'));
    }

    #[test]
    fn truncate_display_is_char_safe_for_cjk() {
        let long = "测".repeat(300);
        let out = truncate_display(&long);
        assert!(out.chars().count() <= DISPLAY_COMMAND_MAX_CHARS + 1);
    }
}
