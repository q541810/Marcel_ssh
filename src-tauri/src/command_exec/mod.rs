//! # 命令执行统一管理（command_exec）
//!
//! 分层架构（借鉴「组合优于继承」的语音系统设计）：
//!
//! ```text
//! 调用方（commands/ssh.rs、commands/sftp.rs、ToolContext）
//!    │  构造 CommandTicket —— 只声明意图（哪个会话、什么命令、怎么展示、
//!    │  超时多久、是否可取消、是否流式）
//!    ▼
//! CommandExecutionManager（协调层 manager.rs）
//!    │  执行记录 / 取消注册表 / 断连级联取消 / 快照查询
//!    ▼
//! executor（执行适配层 executor.rs，≈ VoicePlayer）
//!    │  开 exec channel / 超时宽限关闭 / 断连检测 / 流式事件
//!    ▼
//! SshManager / SshConnection（连接层）
//! ```
//!
//! - **调用方只声明意图**（像 `PlayVoice(VoiceID)` 一样 `submit(ticket)`），
//!   所有执行细节与调度决策在子系统内闭环。
//! - **后台作业**是同一体系的一种执行模式（`submit_background`）：立即
//!   返回 `job_id`，输出流式沉淀（环形缓冲 + 溢出文件），由
//!   `job_output` / `job_kill` / `job_list` 消费——执行记录、取消注册、
//!   断连级联与前台执行完全共用，不存在平行的作业管理器。
//! - 作业的**在册状态**随进程存在（通道、缓冲、结算通知都是进程内资源），
//!   但 job 序号水位落在台账文件里（`ledger.rs`），保证 `job_id` 跨应用
//!   运行单调递增、旧 id 永不复用。
//! - `SshManager::exec_command*` 系列保留为兼容 shim（内部委托 executor
//!   核心，不登记记录）；新代码一律走 manager。
//! - 安全：sudo 密码走独立 SSH stdin，不拼入命令、事件或日志。

mod auth_wait;
mod detachable_output;
pub(crate) mod executor;
mod job;
mod ledger;
/// 本机执行的传输层（与远端同构，见 `local_transport.rs` 模块注释）。
mod local_transport;
mod manager;
pub(crate) mod sudo;
mod sudo_script;
mod terminal;
mod ticket;

pub(crate) use executor::emit_output as emit_tool_output;
pub use executor::ExecExit;
#[cfg(target_os = "android")]
pub(crate) use executor::SshExecTransport;
pub use job::{JobInfo, JobOutputResult, JobStatus};
pub use ledger::LEDGER_FILE_NAME;
pub use local_transport::LocalExecTransport;
pub(crate) use manager::BACKGROUND_JOB_TIMEOUT;
pub use manager::{
    CommandExecutionManager, DetachableOutcome, JobCaller, JobFilter, SubmitOutcome,
};
pub use ticket::{
    truncate_display, CancelReason, CommandSource, CommandTicket, ExecutionSnapshot,
    ExecutionStatus, StreamTarget,
};

use serde::Serialize;

/// sudo 凭据弹窗的内容：谁在问、为哪条命令、上次是不是被拒。
///
/// 定义在命令执行层（`sudo.rs` 是唯一的产出方），agent 的交互详情只是原样透传，
/// 所以它住在 `command_exec`，而不是反过来让命令层认识 agent。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialDetail {
    pub username: String,
    pub command: String,
    pub rejected: bool,
    /// 这条会话是不是已保存连接——决定前端该说「会加密保存在本设备」还是「仅本次连接」。
    pub persist: bool,
}
