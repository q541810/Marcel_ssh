//! Agent tool framework.
//!
//! Each tool implements [`AgentTool`] and is registered in [`ToolRegistry`].
//! The registry is the single source of truth for tool metadata: its
//! [`ToolRegistry::definitions`] feeds the LLM tool-use API, and
//! [`ToolRegistry::get`] dispatches incoming tool calls.
//!
//! Tools execute by calling [`ToolContext::exec`], which opens a dedicated
//! SSH exec channel on the active session. This keeps tool implementations
//! self-contained and makes them trivially unit-testable: swap the
//! [`ToolContext`] and the rest is pure logic.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tauri::AppHandle;

use crate::agent::risk::Disposition;
use crate::config::settings::ExperimentalSettings;
use crate::error::AppError;
use crate::ssh::connection::SshManager;

#[cfg(test)]
pub mod base64;
pub mod bash;
pub mod browser_cdp;
pub mod connection_info;
pub mod deepseek_api;
pub mod file_ops;
pub mod hand_back;
pub mod history;
pub mod http_get;
pub mod job_ops;
// Desktop uses the host OS. Android only enables these tools after negotiating Linux.
#[cfg(target_os = "android")]
mod android_file_ops;
#[cfg(any(desktop, target_os = "android"))]
pub mod local_bash;
#[cfg(target_os = "android")]
use android_file_ops as local_file_ops;
#[cfg(desktop)]
pub mod local_file_ops;
// 桌面走本机文件系统。Android 只经绑定的 Linux 通道或系统文档选择器。
#[cfg(desktop)]
pub mod local_fs;
pub mod local_handlers;
// 本机子 agent 的派发工具只在本机环境可用时提供。
#[cfg(any(desktop, target_os = "android"))]
pub mod local_subagent;
pub mod mcp;
pub mod memory;
pub mod open_cloud_page;
pub mod plan;
pub mod plugin_tool;
pub mod question;
pub mod render_html;
pub mod search;
pub mod suggest_next;
// SFTP 远端探测（stat）：调度器「写前必须已读」预检里「远端目标存在吗」的回落实现。
pub(crate) mod sftp_probe;
pub mod sftp_transfer;
pub mod skill;
pub mod subagent;
pub mod system;
pub mod view_image;
pub mod web_result;
pub mod web_search;

// ───────────────────────── Public types ─────────────────────────

/// A kernel-registered local handler invoked by plugin tools that declare
/// `kind: "local"`. Implementations live in [`local_handlers`] and are
/// registered once at app startup; plugins reference them by name (e.g.
/// `"fs.read"`, `"fs.append"`) without being able to register their own.
///
/// The handler receives the tool parameters (already substituted with
/// context variables) and the live [`ToolContext`]. It returns a JSON
/// value that [`PluginAgentTool`] wraps into a [`ToolOutput`].
///
/// Capability checks happen *before* the handler is called (in
/// [`PluginAgentTool::execute`]), so the handler itself can assume the
/// calling plugin has declared the required capability.
#[async_trait]
pub trait LocalHandler: Send + Sync {
    async fn call(
        &self,
        params: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<serde_json::Value, AppError>;
}

/// Output from a tool execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolOutput {
    pub success: bool,
    /// Short human-readable summary, shown in the UI tool-call card header.
    pub summary: String,
    /// Full output fed back to the LLM. Tools should pre-truncate when needed.
    pub output: String,
    /// Optional structured metadata (paths, byte counts, exit codes, ...).
    pub metadata: Option<serde_json::Value>,
    /// 仅内置工具生成的会话图片引用，不能由外部工具通过 JSON 注入。
    #[serde(skip)]
    pub(crate) image_paths: Option<Vec<String>>,
}

impl ToolOutput {
    pub fn ok(summary: impl Into<String>, output: impl Into<String>) -> Self {
        Self {
            success: true,
            summary: summary.into(),
            output: output.into(),
            metadata: None,
            image_paths: None,
        }
    }

    pub fn fail(summary: impl Into<String>, output: impl Into<String>) -> Self {
        Self {
            success: false,
            summary: summary.into(),
            output: output.into(),
            metadata: None,
            image_paths: None,
        }
    }

    pub fn with_metadata(mut self, meta: serde_json::Value) -> Self {
        self.metadata = Some(meta);
        self
    }
}

/// Schema description of a tool, exposed to the LLM via the tool-use API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

/// Execution context handed to a tool. Provides the live SSH session and
/// helper methods for running commands on it.
#[derive(Clone)]
pub struct ToolContext {
    pub ssh: SshManager,
    pub session_id: String,
    pub app_handle: AppHandle,
    /// Application config directory. Used by local handlers (e.g. `fs.read`)
    /// to resolve plugin-relative paths.
    pub config_dir: PathBuf,
    pub tool_call_id: Option<String>,
    pub event_name: Option<String>,
    /// 当前所属的 agent task id（agent_loop 构造时注入）。
    /// `subagent` 工具用它做子agent嵌套检查与子agent注册。
    pub task_id: Option<String>,
    /// 可选的安全策略：设置后，需要风险评估的工具（如 `bash`）遵循它，
    /// 而不是回落到 [`crate::agent::risk::RiskAssessor::default`]。
    pub policy: Option<Arc<crate::agent::risk::SecurityPolicy>>,
    /// Kernel-registered local handlers, keyed by name (e.g. `"fs.read"`).
    /// Shared via `Arc` so the context can be cloned cheaply per tool call.
    pub local_handlers: Arc<HashMap<String, Arc<dyn LocalHandler>>>,
    /// 命令执行统一管理器。生产路径由 agent_loop 注入；所有 exec* 辅助
    /// 方法优先经它执行（登记记录 + 断连级联取消 + 后台作业）。仅测试
    /// 场景为 None（回退到 SshManager 兼容 shim，行为一致但不登记）。
    pub command_exec: Option<crate::command_exec::CommandExecutionManager>,
    /// 多机操控：本工具调用的**目标机器**展示名（host 参数解析后由
    /// `fork_for` 设置；None = 当前会话机器）。用于传输中心条目与结果
    /// metadata 的归属展示，工具执行无需再自行解析 host。
    pub target_host_label: Option<String>,
    /// 本工具调用所属的会话 id（agent_loop 构造时注入）。
    /// 回读历史这类工具靠它知道"我在哪个会话里"——比从 `task_id` 反查
    /// `AppState.agent_tasks` 更直接，也不会在任务表里查不到时静默读到别的会话。
    pub conversation_id: Option<String>,
    /// 本工具调用所属的**根对话**（agent_loop 构造时注入）：
    /// 主 agent 就是自己的对话，子 agent 是派它的那个用户对话。
    /// 后台作业按它归属——与 `conversation_id` 的区别在于子 agent：
    /// 子 agent 的作业要算在父对话名下，否则父对话既看不到、重启后也认不回。
    pub owner_conversation_id: Option<String>,
    /// **本机侧标记**：这个 ctx 的目标是用户自己这台电脑（而不是 SSH 会话那台
    /// 服务器）。只有本机子 agent 的 ctx 会置 `true`（由组装处置位，见
    /// [`Self::with_local_side`]）；默认 `false`。
    ///
    /// 为什么必须有它：`local_bash` 只能在本机 ctx 上执行。而
    /// [`Self::exec_ticket`] 在 `command_exec` 为 None 时会回退到 SSH 管理器，
    /// 拿错 ctx 就会把「本机命令」打到服务器上——正是这类工具要避免的事。
    /// 标记是那个工具的最后一道闸门，不是路由依据：本机能力只经本机子 agent 的
    /// registry 暴露（声明表的 `ToolRoles::LocalSubOnly`）。
    pub local_side: bool,
    #[cfg(target_os = "android")]
    pub(crate) linux: Option<crate::linux_runtime::Environment>,
    /// **任务启动时的 Agent 设置快照**（agent_loop 构造 ctx 时注入，与本任务
    /// dispatcher 手里那份是同一个值），默认 `None`。
    ///
    /// 为什么工具需要一个「可能过期的设置」：有些工具要在自己内部**重算一遍**
    /// dispatcher 的审批结论（`local_subagent` 的补问：只有 dispatcher 不问的那些
    /// 组合才补一次）。两处必须用同一份输入 —— 工具若改读实时设置，任务中途改设置
    /// 就会让「dispatcher 问不问」与「工具补不补」错位，出现重复问、或谁都不问。
    ///
    /// `None` = 没注入（测试 / 未来的其它调用方），工具应回落到实时设置并在日志 /
    /// 注释里说清楚这一点。
    pub agent_mode_settings: Option<Arc<crate::config::settings::AgentModeSettings>>,
}

/// 先订阅，再查任务状态。停止会先将任务标记为已取消，再移除并触发信号。
/// 如此即使停止发生在订阅之前，也不会把「信号已被移除」误当作可以继续。
fn task_cancel_signal(
    ctx: &ToolContext,
) -> Result<Option<tokio::sync::watch::Receiver<bool>>, AppError> {
    use tauri::Manager;
    let Some(task_id) = ctx.task_id.as_deref() else {
        return Ok(None);
    };
    let state = ctx.app_handle.state::<crate::AppState>();
    let signal = state.task_cancel.subscribe(task_id);
    if state
        .agent_tasks
        .read()
        .get(task_id)
        .is_some_and(|task| task.status.is_cancelled())
    {
        return Err(AppError::Cancelled("任务已取消".into()));
    }
    Ok(signal)
}

/// 所属任务被取消时结束的 future。
///
/// `job_output(wait=true)` 一等就是几分钟。停止级联只终止被停任务**自己名下**的
/// 作业；模型等的如果是更早一轮留下的旧作业，没有谁来替它结算，等待就只能挂到
/// 超时——「停止」按钮看起来像没反应。所以等待同时听任务自己的取消信号。
///
/// 信号被置位（已取消）与发送端被丢弃（任务收尾）都算结束。没有可听的信号时
/// （没有任务上下文，或这个任务不在取消登记表里）**永不结束**：这种情况只是
/// 「听不到取消」，不代表任务已被取消——把它当成已取消，会让不登记的调用路径
/// 每次读取都被误判成取消。
pub(super) async fn task_cancelled(ctx: &ToolContext) {
    match task_cancel_signal(ctx) {
        Err(_) => (),
        Ok(None) => std::future::pending::<()>().await,
        Ok(Some(mut rx)) => {
            let _ = rx.changed().await;
        }
    };
}

impl ToolContext {
    /// 由后端的本机工具声明和实际绑定环境生成，不能让模型通过参数改写审批目标。
    #[cfg(target_os = "android")]
    pub(crate) fn approval_endpoint(
        &self,
        tool: &str,
        mut metadata: Option<serde_json::Value>,
    ) -> Option<serde_json::Value> {
        if let Some(env) = &self.linux {
            if BUILTIN_TOOLS_LOCAL.iter().any(|spec| spec.name == tool) {
                let meta = metadata.get_or_insert_with(|| serde_json::json!({}));
                if let Some(obj) = meta.as_object_mut() {
                    obj.insert(
                        "linuxEnvironment".into(),
                        serde_json::json!({"id":env.id,"name":env.name,"phoneMounted":env.phone_mounted}),
                    );
                }
            }
        }
        metadata
    }
    pub(crate) fn can_transfer(&self) -> bool {
        #[cfg(target_os = "android")]
        {
            self.linux.is_some() && !self.local_side
        }
        #[cfg(not(target_os = "android"))]
        {
            cfg!(desktop) && !self.local_side
        }
    }

    #[cfg(target_os = "android")]
    pub(crate) fn validate_local_linux(&self) -> Result<(), AppError> {
        if self.local_side
            && self
                .linux
                .as_ref()
                .is_some_and(|env| env.session_id() == self.session_id)
        {
            Ok(())
        } else {
            Err(AppError::Agent("当前任务没有绑定本机 Linux 环境".into()))
        }
    }

    fn prepare_ticket(
        &self,
        mut ticket: crate::command_exec::CommandTicket,
    ) -> Result<crate::command_exec::CommandTicket, AppError> {
        ticket.task_cancel = task_cancel_signal(self)?;
        if !self.local_side {
            ticket.interactive_sudo = true;
            if ticket.task_id.is_none() {
                ticket.task_id = self.task_id.clone();
            }
            if ticket.owner_conversation_id.is_none() {
                ticket.owner_conversation_id = self
                    .owner_conversation_id
                    .clone()
                    .or_else(|| self.conversation_id.clone());
            }
        }
        Ok(ticket)
    }
    /// `conversation_id` 是**必填**参数而不是可选 builder：工具拿不到"我在哪个
    /// 会话里"就只能报错（回读历史全靠它）。放进构造函数，漏注入是**编译错误**
    /// 而不是运行时才发现。
    pub fn new(
        ssh: SshManager,
        session_id: impl Into<String>,
        conversation_id: impl Into<String>,
        app_handle: AppHandle,
    ) -> Self {
        Self {
            ssh,
            session_id: session_id.into(),
            app_handle,
            config_dir: PathBuf::new(),
            tool_call_id: None,
            event_name: None,
            task_id: None,
            policy: None,
            local_handlers: Arc::new(HashMap::new()),
            command_exec: None,
            target_host_label: None,
            conversation_id: Some(conversation_id.into()),
            owner_conversation_id: None,
            local_side: false,
            #[cfg(target_os = "android")]
            linux: None,
            agent_mode_settings: None,
        }
    }

    /// 声明这个上下文的目标是**用户自己这台电脑**（本机子 agent 组装 ctx 时调用）。
    ///
    /// 置位后 `ctx.command_exec` 应当挂 `AppState.local_command_exec`；`local_bash`
    /// 用它做最后一道闸门（见该字段与 `tools/local_bash.rs` 的说明）。
    pub fn with_local_side(mut self, local: bool) -> Self {
        self.local_side = local;
        self
    }

    /// 注入**任务启动时的 Agent 设置快照**（agent_loop 组装 ctx 时调用，传的正是
    /// 本任务 dispatcher 手里那份）。工具要用它重算审批结论才不会与 dispatcher
    /// 漂移，见字段说明。
    pub fn with_agent_mode_settings(
        mut self,
        settings: Arc<crate::config::settings::AgentModeSettings>,
    ) -> Self {
        self.agent_mode_settings = Some(settings);
        self
    }

    /// 声明归属对话（根对话）。子 agent 的上下文由此把作业记在父对话名下；
    /// 不注入时按"不设限"处理（见 tools/job_ops.rs 的 tool_caller）。
    pub fn with_owner_conversation(mut self, conversation_id: impl Into<String>) -> Self {
        self.owner_conversation_id = Some(conversation_id.into());
        self
    }

    /// Attach the owning agent task id (builder-style).
    pub fn with_task_id(mut self, task_id: impl Into<String>) -> Self {
        self.task_id = Some(task_id.into());
        self
    }

    /// Attach a security policy to this context (builder-style).
    pub fn with_policy(mut self, policy: Arc<crate::agent::risk::SecurityPolicy>) -> Self {
        self.policy = Some(policy);
        self
    }

    /// Attach a tool call ID to this context so the tool can emit streaming events.
    pub fn with_tool_call_id(mut self, id: impl Into<String>) -> Self {
        self.tool_call_id = Some(id.into());
        self
    }

    /// Attach the stream event name for streaming tool output.
    pub fn with_event_name(mut self, name: impl Into<String>) -> Self {
        self.event_name = Some(name.into());
        self
    }

    /// Attach the application config directory (used by local handlers for
    /// plugin-relative path resolution).
    pub fn with_config_dir(mut self, dir: PathBuf) -> Self {
        self.config_dir = dir;
        self
    }

    /// Attach the local handler registry (built once at app startup and shared
    /// across all tool calls).
    pub fn with_local_handlers(
        mut self,
        handlers: Arc<HashMap<String, Arc<dyn LocalHandler>>>,
    ) -> Self {
        self.local_handlers = handlers;
        self
    }

    /// Attach the unified command execution manager (builder-style).
    /// agent_loop 在生产路径注入；未注入时 exec* 回退到 SshManager
    /// 兼容 shim（仅测试场景）。
    pub fn with_command_exec(mut self, mgr: crate::command_exec::CommandExecutionManager) -> Self {
        self.command_exec = Some(mgr);
        self
    }

    /// 派生一个「执行目标」不同的工具上下文（多机操控换机执行）。
    /// 事件通道 / 工具调用 id / 任务 id / 安全策略 / 本地处理器全部保留，
    /// 仅替换 SSH 会话——工具换机执行时，审批与流式输出仍回到原任务的
    /// 事件通道，风险评估策略与取消归属也不变。
    pub fn fork_for(&self, session_id: impl Into<String>) -> Self {
        let mut next = self.clone();
        next.session_id = session_id.into();
        next
    }

    /// 多机跨机执行：换目标会话并记录目标机器展示名（传输中心条目 /
    /// 结果 metadata 归属展示用）。
    pub fn fork_to(&self, session_id: impl Into<String>, host_label: impl Into<String>) -> Self {
        let mut next = self.clone();
        next.session_id = session_id.into();
        next.target_host_label = Some(host_label.into());
        next
    }

    /// 把管理器结果映射回旧 `(output, was_timeout)` 形状。
    /// 超时是 Ok（与旧 exec_timed / exec_streamed 语义一致，由调用方
    /// 处理 was_timeout）；断连级联取消与执行失败是 Err。
    async fn submit_shaped(
        &self,
        ticket: crate::command_exec::CommandTicket,
    ) -> Result<(String, bool), AppError> {
        let shaped = self.submit_full(ticket).await?;
        Ok((shaped.output, shaped.was_timeout))
    }

    /// 同 [`Self::submit_shaped`]，但保留退出事实（退出码 / 信号）。
    /// `bash` 用它把「命令到底成功没有」如实交给模型。
    async fn submit_full(
        &self,
        ticket: crate::command_exec::CommandTicket,
    ) -> Result<ExecTicketOutcome, AppError> {
        let mgr = self.command_exec.as_ref().ok_or_else(|| {
            // 不可能到达：无 manager 时调用方走 ssh 回退分支
            AppError::Agent("command_exec manager not configured".into())
        })?;
        Self::map_finished(
            mgr.submit(&self.app_handle, self.prepare_ticket(ticket)?)
                .await,
        )
    }

    /// 前台命令的结果映射（`submit_full` 与可转后台的路径共用）。
    fn map_finished(
        outcome: crate::command_exec::SubmitOutcome,
    ) -> Result<ExecTicketOutcome, AppError> {
        use crate::command_exec::SubmitOutcome;
        match outcome {
            SubmitOutcome::Completed { output, exit } => Ok(ExecTicketOutcome {
                output,
                was_timeout: false,
                exit,
                detached: None,
            }),
            SubmitOutcome::TimedOut { output } => Ok(ExecTicketOutcome {
                output,
                was_timeout: true,
                exit: Default::default(),
                detached: None,
            }),
            SubmitOutcome::Cancelled { reason } => Err(match reason {
                crate::command_exec::CancelReason::User => AppError::Ssh("命令已取消".into()),
                // Agent/Task 变体只出现在后台作业与任务级联路径；
                // 前台命令穷尽匹配时按取消语义降级为同一文案。
                crate::command_exec::CancelReason::Agent
                | crate::command_exec::CancelReason::Task => AppError::Ssh("命令已取消".into()),
                // 应用退出时通道随进程消失：前台命令同样只有这个结局。
                crate::command_exec::CancelReason::RuntimeRestart => {
                    AppError::Ssh("命令已取消（应用退出）".into())
                }
                crate::command_exec::CancelReason::Disconnected => {
                    AppError::Ssh("命令已取消（会话断开）".into())
                }
            }),
            SubmitOutcome::Failed { error } => Err(error),
        }
    }

    /// 以后台作业模式提交 ticket（`bash` 的
    /// `run_in_background` 语义）：立即返回 [`crate::command_exec::JobInfo`]，
    /// 输出沉淀进作业缓冲，经 `job_output` / `job_kill` / `job_list` 消费。
    /// 执行记录、取消注册、断连级联与前台执行共用。
    pub async fn submit_background(
        &self,
        ticket: crate::command_exec::CommandTicket,
        description: Option<String>,
    ) -> Result<crate::command_exec::JobInfo, AppError> {
        let mgr = self
            .command_exec
            .as_ref()
            .ok_or_else(|| AppError::Agent("command_exec manager not configured".into()))?;
        mgr.submit_background(
            Some(&self.app_handle),
            self.prepare_ticket(ticket)?,
            description,
        )
        .await
    }

    /// Run a command on a dedicated SSH exec channel and return combined stdout+stderr.
    /// 120s 超时；超时返回 Err（与旧 `SshManager::exec_command` 一致）。
    pub async fn exec(&self, command: &str) -> Result<String, AppError> {
        if let Some(mgr) = &self.command_exec {
            let ticket = crate::command_exec::CommandTicket::new(
                &self.session_id,
                command,
                crate::command_exec::CommandSource::Agent,
            )
            .timeout(Duration::from_secs(120));
            match mgr
                .submit(&self.app_handle, self.prepare_ticket(ticket)?)
                .await
            {
                crate::command_exec::SubmitOutcome::Completed { output, .. } => return Ok(output),
                crate::command_exec::SubmitOutcome::TimedOut { .. } => {
                    return Err(AppError::Ssh(format!(
                        "命令在 120 秒后超时: {}",
                        crate::command_exec::executor::timeout_preview(command)
                    )))
                }
                crate::command_exec::SubmitOutcome::Cancelled {
                    reason: crate::command_exec::CancelReason::Disconnected,
                } => return Err(AppError::Ssh("命令已取消（会话断开）".into())),
                crate::command_exec::SubmitOutcome::Cancelled { .. } => {
                    return Err(AppError::Cancelled(
                        "已取消命令并关闭通道；远端已执行的操作不会回退".into(),
                    ))
                }
                crate::command_exec::SubmitOutcome::Failed { error } => return Err(error),
            }
        }
        self.ssh.exec_command(&self.session_id, command).await
    }

    /// Run a command with a timeout. Returns (output, was_timeout).
    pub async fn exec_timed(
        &self,
        command: &str,
        timeout: Duration,
    ) -> Result<(String, bool), AppError> {
        if self.command_exec.is_some() {
            let ticket = crate::command_exec::CommandTicket::new(
                &self.session_id,
                command,
                crate::command_exec::CommandSource::Agent,
            )
            .timeout(timeout);
            return self.submit_shaped(ticket).await;
        }
        self.ssh
            .exec_command_timed(&self.session_id, command, timeout)
            .await
    }

    /// Run a command with a timeout and streaming output to frontend.
    /// Emits intermediate output chunks on the given event channel.
    pub async fn exec_streamed(
        &self,
        command: &str,
        timeout: Duration,
        event_name: &str,
        tool_call_id: &str,
    ) -> Result<(String, bool), AppError> {
        if self.command_exec.is_some() {
            let ticket = crate::command_exec::CommandTicket::new(
                &self.session_id,
                command,
                crate::command_exec::CommandSource::Agent,
            )
            .timeout(timeout)
            .streaming(event_name, tool_call_id);
            return self.submit_shaped(ticket).await;
        }
        self.ssh
            .exec_command_streamed(
                &self.session_id,
                command,
                timeout,
                &self.app_handle,
                event_name,
                tool_call_id,
            )
            .await
    }

    /// 以完整 ticket 提交执行。原始命令保留在 `display_command`；
    /// sudo 密码由执行器单独传送，不进入 ticket 或执行记录。
    ///
    /// **超时不掐断，而是转成后台作业**：`ticket.timeout` 是软超时，到点命令还没结束，
    /// 就把正在跑的同一个进程原地转成后台作业（见
    /// [`crate::command_exec::CommandExecutionManager::submit_detachable`]），结果里
    /// `detached` 带着作业信息。`description` 是转成作业后在作业列表里显示的说明。
    pub async fn exec_ticket(
        &self,
        ticket: crate::command_exec::CommandTicket,
        description: Option<String>,
    ) -> Result<ExecTicketOutcome, AppError> {
        if let Some(mgr) = &self.command_exec {
            return self.submit_detachable_full(mgr, ticket, description).await;
        }
        // 测试回退：ticket 的 streaming / display 差异在此路径不可用，
        // 也没有管理器捕获退出码（退出事实为空，不猜）。
        let (output, was_timeout) = match ticket.streaming {
            Some(ref s) => {
                self.ssh
                    .exec_command_streamed(
                        &self.session_id,
                        &ticket.command,
                        ticket.timeout,
                        &self.app_handle,
                        &s.event_name,
                        &s.stream_id,
                    )
                    .await?
            }
            None => {
                self.ssh
                    .exec_command_timed(&self.session_id, &ticket.command, ticket.timeout)
                    .await?
            }
        };
        let output = match ticket.detachable_preview {
            Some(limit) => truncate_output(output, limit),
            None => output,
        };
        Ok(ExecTicketOutcome {
            output,
            was_timeout,
            exit: Default::default(),
            detached: None,
        })
    }

    async fn submit_detachable_full(
        &self,
        mgr: &crate::command_exec::CommandExecutionManager,
        ticket: crate::command_exec::CommandTicket,
        description: Option<String>,
    ) -> Result<ExecTicketOutcome, AppError> {
        use crate::command_exec::{DetachableOutcome, SubmitOutcome};
        match mgr
            .submit_detachable(
                Some(&self.app_handle),
                self.prepare_ticket(ticket)?,
                description,
            )
            .await
        {
            DetachableOutcome::Detached { job, output } => Ok(ExecTicketOutcome {
                output,
                was_timeout: false,
                exit: Default::default(),
                detached: Some(job),
            }),
            DetachableOutcome::Finished(outcome) => Self::map_finished(outcome),
        }
    }
}

/// 前台命令到软超时仍未结束、已原地转成后台作业时，追在输出末尾给模型的说明。
///
/// `bash` / `local_bash` 共用这一份：进程没有被中断，生命周期已经交给作业系统，
/// 模型要知道的就三件事——它还在跑、怎么看后续输出、怎么停；不用再去 `ps/pgrep` 找它。
pub(crate) fn detached_job_message(
    job: &crate::command_exec::JobInfo,
    timeout_secs: u64,
) -> String {
    let id = &job.job_id;
    format!(
        "\n\n[命令运行超过 {timeout_secs} 秒仍未结束，没有被中断：\
         已原地转为后台作业继续运行（上面是转后台前已收到的输出）。\
         Job ID: {id}。用 job_output(job_id=\"{id}\") 读取后续输出（只返回你还没读过的部分）；\
         下一步依赖它的结果时加 wait=true 等它结束（单次默认最长 6 分钟），\
         job_kill(job_id=\"{id}\") 终止它；它结束时系统会通知你。\
         如果它其实是在等输入或已经卡死，直接 job_kill，不要放着不管。]"
    )
}

/// 把「已转成后台作业」这件事落进工具结果：输出尾部接说明，metadata 带作业信息
/// （界面卡片据此亮「转后台」，历史回放也还认得出这条结果带着一个作业）。
///
/// `bash` / `local_bash` 共用这一份。分开写会让两边慢慢漂移——远端曾经漏掉整段处理，
/// 模型超时后只拿到半截输出、不知道命令还在跑，也没有 job_id 去收后续输出。
/// `base_metadata` 是调用方原有的那几项（风险档位、多机归属等），在这里与作业信息合并。
pub(crate) fn detached_job_output(
    job: &crate::command_exec::JobInfo,
    summary: String,
    mut body: String,
    timeout_secs: u64,
    base_metadata: serde_json::Value,
) -> ToolOutput {
    body.push_str(&detached_job_message(job, timeout_secs));
    let mut meta = match base_metadata {
        serde_json::Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    meta.insert("job_id".to_string(), serde_json::json!(job.job_id));
    meta.insert(
        "status".to_string(),
        serde_json::json!(job.status.to_string()),
    );
    meta.insert(
        "description".to_string(),
        serde_json::json!(job.description),
    );
    meta.insert("detached_on_timeout".to_string(), serde_json::json!(true));
    ToolOutput::ok(summary, body).with_metadata(serde_json::Value::Object(meta))
}

/// 前台命令执行的返回形状：输出、是否超时、退出事实。
///
/// 退出事实单独带出来，是因为「命令有没有成功」不能靠读输出去猜
/// （`grep -q`、`test -f` 这类命令成功时本来就没有输出）。
pub struct ExecTicketOutcome {
    pub output: String,
    pub was_timeout: bool,
    pub exit: crate::command_exec::ExecExit,
    /// 命令到软超时还没结束、已原地转成后台作业时的作业信息。此时 `output` 是转换前
    /// 已收到的部分输出，`was_timeout` 为 false（它没有被掐断，是在继续跑）。
    pub detached: Option<crate::command_exec::JobInfo>,
}

/// 一个会**起进程**的工具把进程起在哪台机器上。
///
/// 用户中断 / 超时都只是「停止等待」，进程可能还活着，收尾得由模型自己做；
/// 而收尾手段取决于进程在哪（服务器 `ps`/`kill`，还是本机 `Get-Process`/`Stop-Process`）。
/// 所以中断文案按这个枚举分档（`agent_loop::tool_exec::interruption_notice`），
/// 而不是按工具名匹配——插件 `kind=ssh` 工具同样在服务器上起进程，不该被漏掉。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandHost {
    /// 经 SSH 通道在远端服务器上执行。
    Remote,
    /// 在用户自己这台电脑上执行。
    Local,
}

/// Trait implemented by every agent tool.
///
/// `private_interfaces` 豁免：`preview_write` 的 Err 载荷是
#[async_trait]
pub trait AgentTool: Send + Sync {
    /// Unique name used by the LLM to reference this tool.
    fn name(&self) -> &str;

    /// 本工具若会起进程，进程起在哪台机器上。默认 `None`（不起进程）。
    ///
    /// 声明了它，用户中断时工具结果末尾就会带上「进程不保证已结束、请自行确认并
    /// 清理」的收尾提醒，与命令超时的提醒同一口径。新增任何「执行命令」的工具都要实现。
    fn command_host(&self) -> Option<CommandHost> {
        None
    }

    /// Human-readable description shown to the LLM.
    fn description(&self) -> &str;

    /// JSON Schema describing the tool's parameters.
    fn parameters_schema(&self) -> serde_json::Value;

    /// 本工具默认的处置档位。
    ///
    /// 它只是**基线**：命令类工具的真实档位由 dispatcher 按命令文本现算，写路径类
    /// 工具写到受保护路径时会抬到强制审批。
    fn disposition(&self) -> Disposition;

    /// 本工具**即将执行的命令文本**，供风险评估与命令名单使用。默认 `None`。
    ///
    /// 内置工具都不需要实现它 —— 声明了 [`ToolSemantics::command_arg`] 的（目前是
    /// `bash`）由 dispatcher 直接从参数里取。这个是给**动态工具**用的：插件
    /// `kind=ssh` 的命令要先渲染模板才成型，参数里没有现成的字符串，于是它曾经
    /// 完全绕过命令名单、自己评一次就执行 —— 两份判定并存，而且那份只用等号比
    /// 「强制审批」，把更狠的「直接拒绝」漏了过去。
    async fn rendered_command(
        &self,
        _params: &serde_json::Value,
        _ctx: &ToolContext,
    ) -> Option<String> {
        None
    }

    /// **本机侧问题**：这个工具的目标（`semantics.path_arg` 指的那个路径）现在存在吗？
    ///
    /// 默认 `None` = 「不由本机回答」，dispatcher 回落到远端实现
    /// （`remote_file_exists`，SFTP stat）。它的唯一用途是 `PathWrite::Overwrite`
    /// 的写前检查：**「覆盖已存在文件前必须先读过」这一半与机器无关**，但「目标在
    /// 不在」必须问对机器 —— 拿本机路径去 stat 服务器，结论毫无意义（本机没有的
    /// 文件在服务器上可能有，反之亦然）。
    ///
    /// 实现者注意：只回答存在性，不做校验、不报错。任何查询失败都按远端口径算
    /// 「不存在」（新建放行），真正的失败由写自己报。
    async fn target_exists(&self, _ctx: &ToolContext, _params: &serde_json::Value) -> Option<bool> {
        None
    }

    /// **本机侧问题**：审批前预演（`ToolSemantics::preview_before_approval`）。
    ///
    /// dispatcher 在弹审批之前调它，把返回的 metadata 交给审批面板（`edit_file`
    /// 借此展示完整上下文 diff）；预演本身失败（目标读不到、`old_content` 不匹配）
    /// 说明这次调用注定失败，dispatcher 走**与远端同一条**降级分支：直接失败并
    /// 把原因回给模型，不打开审批对话框。
    ///
    /// 默认 `None` = 「不由本机回答」，dispatcher 回落到远端实现
    /// （`file_ops::preview_edit_for_approval`，读 SFTP 上的同名路径）。本机工具
    /// **必须**回答：`None` 会让审批面板展示服务器上那个同名文件的 diff —— 比
    /// 没有预览更糟。
    async fn preview_write(
        &self,
        _ctx: &ToolContext,
        _params: &serde_json::Value,
    ) -> Option<Result<serde_json::Value, file_ops::EditPreviewError>> {
        None
    }

    /// External tools may request approval even when their coarse risk appears low.
    fn requires_approval_by_default(&self) -> bool {
        false
    }

    /// 参数预检：**在弹审批之前**跑一遍，返回 `Err(给模型看的一句话)` 表示这次调用
    /// 不该继续。默认通过。
    ///
    /// 为什么必须在弹审批之前：审批对话框在 `execute()` 之前打开（见
    /// `tool_dispatcher` 的审批分支）。属于"参数不合格"的失败若留到 execute 里才报，
    /// 用户会先点一次批准、再看到工具失败、然后模型补参数重来又弹一次 —— 白点一次
    /// 批准，而且不明白刚才批准的东西为什么没执行。同一个理由也适用于模型审批：
    /// 注定失败的调用不值得占用它一次。
    ///
    /// 实现者注意：**别在这里做慢操作**。它跑在每次工具调用的关键路径上，语义是
    /// "参数对不对"，不是"能不能跑通"（要预演的走
    /// [`ToolSemantics::preview_before_approval`]）。
    fn validate_arguments(&self, _params: &serde_json::Value) -> Result<(), String> {
        Ok(())
    }

    /// Whether this tool is safe to execute concurrently with adjacent concurrent-safe tools.
    /// Default is `false` (strictly sequential execution to preserve causal dependencies).
    /// Pure, read-only isolated subagents (`SubagentTool`) override this to `true`.
    fn is_concurrent_safe(&self) -> bool {
        false
    }

    /// Execute the tool with the given parameters and SSH context.
    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, AppError>;

    /// Default-derived [`ToolDefinition`] for the LLM tool-use API.
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_string(),
            description: self.description().to_string(),
            parameters: self.parameters_schema(),
        }
    }
}

// ───────────────────────── Registry ─────────────────────────

/// Registry holding every available agent tool.
///
/// The registry is the single source of truth: the agent loop calls
/// [`ToolRegistry::definitions`] to advertise tools to the LLM and
/// [`ToolRegistry::get`] to dispatch tool calls.
///
/// **新增内置工具只改两处**：
///   1. 在 `tools/<name>.rs` 里实现 [`AgentTool`]；
///   2. 在 [`BUILTIN_TOOLS_COMMON`]（或依赖本机环境的 [`BUILTIN_TOOLS_LOCAL`]）
///      里加一行声明。
///
/// 「在哪些模式可用 / 子 agent 能不能拿到 / 挂在哪个实验性开关后面」全部写在
/// 声明里，三个 builder 从同一张表过滤生成；不要再往 builder 里加 `if`。
pub struct ToolRegistry {
    #[cfg(target_os = "android")]
    pub(crate) linux: Option<crate::linux_runtime::Environment>,
    tools: HashMap<String, Arc<dyn AgentTool>>,
    local_handlers: HashMap<String, Arc<dyn LocalHandler>>,
    /// 内置工具的参数语义，按名字索引。动态工具（skill / 插件 / MCP 工具）没有
    /// 条目 —— 它们在 dispatcher 里一律走通用路径，风险取 `AgentTool::disposition()`。
    builtin_semantics: HashMap<String, ToolSemantics>,
}

/// Whether the `render_html` tool and the `builtin.visualize` skill are
/// available. Desktop and mobile render the same sandboxed iframe, so the
/// switch is the only gate; the tool and the skill must follow it together.
pub(crate) fn html_render_enabled(experimental_settings: &ExperimentalSettings) -> bool {
    experimental_settings.enable_html_render
}

// ───────────────────── 内置工具声明表 ─────────────────────

/// Registry 的目标运行模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryMode {
    /// Plan 模式：只读调研与规划，不含写工具、计划编排工具与本机文件系统工具。
    Plan,
    /// Agent / Auto 模式：读写执行。
    Execute,
}

/// 工具可用的运行模式集合。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolModes {
    plan: bool,
    execute: bool,
}

impl ToolModes {
    /// Plan 与 Agent/Auto 都能拿到。
    pub const ALL: Self = Self {
        plan: true,
        execute: true,
    };
    /// 仅 Agent / Auto（写工具、计划编排、需要本机文件系统的工具）。
    pub const EXECUTE: Self = Self {
        plan: false,
        execute: true,
    };
    /// 仅 Plan 模式。
    pub const PLAN: Self = Self {
        plan: true,
        execute: false,
    };

    fn matches(self, mode: RegistryMode) -> bool {
        match mode {
            RegistryMode::Plan => self.plan,
            RegistryMode::Execute => self.execute,
        }
    }
}

/// 工具面向哪一类 agent。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolAudience {
    /// 主任务：能拿到编排类工具（派发子 agent、维护 todolist）。
    Main,
    /// 子 agent：单任务执行者，不编排。这条收敛规则写在声明里，
    /// 不再「先注册全套、再回头按名字删掉」。
    Sub,
    /// **本机子 agent**：在桌面系统或手机 Linux 环境中执行任务的子 agent。
    ///
    /// 与 `Sub` 的差别不是"更小的子集"，而是**目标机器**：它的 ctx 挂本机命令
    /// 执行器（`AppState.local_command_exec`）且 `local_side = true`。本机专属
    /// 工具只对它放行（见 [`ToolRoles::LocalSubOnly`]）。
    LocalSub,
}

/// 工具对「角色」的限制。
///
/// 这里表达的是**谁能拿到**，不是**在哪台机器上执行**（后者由工具的 `side` 与
/// ctx 决定）。两条边界：
///
/// 1. **远端子 agent / 主 agent 拿不到本机工具**：`local_bash` 与本机四个文件
///    工具声明为 `LocalSubOnly`，只在 `audience == LocalSub` 时放行 —— 本机能力
///    只经本机子 agent 暴露给模型。
/// 2. **本机子 agent 不拿远端语义的工具**：这条不在 `roles` 里强制，因为它没法
///    在这里表达 —— `Both` 的工具里既有远端语义的（`bash` / `read_file`），也有
///    本机子 agent 确实需要的（`read_history` / `hand_back` / `job_output` 等；
///    `job_*` 读的是 `ctx.command_exec`，本机 ctx 上挂的就是本机管理器，是
///    `local_bash` 后台模式的唯一出口）。所以本机子 agent 的 registry 由组装处
///    收敛（按名字 `remove` 掉远端语义工具，清单见 [`LOCAL_SUB_EXCLUDED_TOOLS`]），
///    `roles` 这一维不为它特判。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRoles {
    /// 主任务与子 agent 都能拿到。
    Both,
    /// 只有主任务能拿到（编排类工具）。
    MainOnly,
    /// 只有**本机子 agent**能拿到（`local_bash` 与本机文件工具）。
    LocalSubOnly,
    /// 只有子 agent（远端子 agent 与本机子 agent）能拿到：`hand_back`。
    /// 主 agent 没有上级可交回。
    SubsOnly,
}

impl ToolRoles {
    fn allows(self, audience: ToolAudience) -> bool {
        match self {
            Self::Both => true,
            Self::MainOnly => matches!(audience, ToolAudience::Main),
            Self::LocalSubOnly => matches!(audience, ToolAudience::LocalSub),
            Self::SubsOnly => matches!(audience, ToolAudience::Sub | ToolAudience::LocalSub),
        }
    }
}

/// 本机子 agent（`ToolAudience::LocalSub`）的工具集必须**剔除**的工具。
///
/// 为什么这一维不在 [`ToolRoles`] 里表达：见上面的说明 —— `Both` 里既有远端语义的
/// （`bash` / `read_file`），也有本机子 agent 确实要用的（`read_history` / `hand_back`
/// / `job_*`），`roles` 表达不了这个差集。收窄由组装处按这份清单 `remove`
/// （`AgentManager` 的 `build_role_registry`），清单是**唯一来源**：
/// `local_sub_exclusions_cover_every_machine_facing_tool` 会拦下「新增了面向机器的
/// 工具却忘了收窄」——判据是 `side` 为 `Remote` / `Both` **或**声明了
/// `path_arg` / `command_arg`（`Local` 侧整体豁免，那是本机能力本体）。
///
/// **必须保留**的（不在清单里）：5 个 `local_*`（本机能力本体）、
/// `job_output` / `job_kill` / `job_list`（读的正是 `ctx.command_exec`，本机 ctx 上
/// 挂的就是本机管理器 —— 它们是 `local_bash` 后台作业的唯一出口）、`read_history`
/// （回读父会话派发它时的上下文）、`hand_back` 与 `web_search` / `http_get` /
/// `render_html` / `open_cloud_page`（本机侧 / 应用内，与目标机器无关）。
pub(crate) const LOCAL_SUB_EXCLUDED_TOOLS: &[&str] = &[
    // ── 远端命令 / 文件 / 系统信息 ──
    "bash",
    "read_file",
    "view_image",
    "write_file",
    "edit_file",
    "list_directory",
    "search_files",
    "system_info",
    // 查的是当前 SSH 会话（本机子 agent 的 ctx.session_id 是哨兵 "local"，
    // 调它只会报「当前会话不存在」—— 别给它一条注定失败的工具）。
    "connection_info",
    // ── 本机 ↔ 远端文件搬运：远端语义的另一半 ──
    "upload_file",
    "download_file",
    // ── 编排：`MainOnly` 已经挡掉一部分，这里是纵深防御（禁止嵌套与计划编排）──
    "subagent",
    "local_subagent",
    "create_plan",
    "update_plan_item",
    "edit_plan",
];

/// 声明为远端侧、但**本机子 agent 必须保留**的工具（收窄清单的豁免）。
///
/// `job_output` / `job_kill` / `job_list` 面上的 `side` 是 `Remote`（它们最早只服务
/// 远端 `bash` 的后台作业），可它们实际读的是 `ctx.command_exec` —— 本机子 agent 的
/// ctx 上挂的是 `AppState.local_command_exec`，所以它们对本机作业同样成立，是
/// `local_bash(run_in_background)` 的唯一出口。
///
/// 生产路径用不到它（豁免名单里的名字本来就**不在** [`LOCAL_SUB_EXCLUDED_TOOLS`] 里）；
/// 它是给 `local_sub_exclusions_cover_every_machine_facing_tool` 当输入的：那份测试
/// 据此自动发现「新增了面向机器的工具却忘了收窄」。
#[cfg(test)]
pub(crate) const LOCAL_SUB_REMOTE_SIDE_EXCEPTIONS: &[&str] =
    &["job_output", "job_kill", "job_list"];

/// `ExperimentalSettings` 里控制工具可见性的开关。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolSwitch {
    WebSearch,
    HttpFetch,
    CloudPage,
    HtmlRender,
}

impl ToolSwitch {
    fn is_on(self, settings: &ExperimentalSettings) -> bool {
        match self {
            Self::WebSearch => settings.enable_web_search,
            Self::HttpFetch => settings.enable_http_fetch,
            Self::CloudPage => settings.enable_cloud_page,
            // 平台维度不在这里判断：`render_html` 的条目只在桌面端存在。
            Self::HtmlRender => settings.enable_html_render,
        }
    }
}

/// 工具对 `path_arg` 的写方式，决定「写前必须已读」的检查强度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathWrite {
    /// 不写路径（`read_file`）。
    None,
    /// 改写既有文件：目标没读过就直接失败，不进入审批 —— 注定失败的编辑不该
    /// 让用户白点一次审批。目标不存在的情况由 `execute()` 自己报错。
    Edit,
    /// 写入 / 覆盖：目标已存在且未读过才拦，新建放行。
    Overwrite,
    /// 纯写入（新建或覆盖都按写入处理），不参与「写前必须已读」检查：上传的是
    /// 外部文件内容，不是对远端文本的编辑，拿不出一份「已读」的上下文。
    /// 受保护路径判定照常生效（`path_write != None` 就会查）。
    Write,
}

/// 工具的参数语义 —— 让 dispatcher 不必靠工具名硬编码就能正确处理它。
///
/// 这些字段回答的是「这个工具的参数里，哪个键是命令、哪个是路径、它会不会写路径」。dispatcher 只认这些声明，不再出现
/// `if tc.name == "bash"` / `if tc.name == "edit_file"` 这类判断：
/// 新增一个「执行命令」或「改远端文件」的工具时，填好这里的声明就自动获得
/// 动态风险、读前检查、受保护路径提权、审批摘要等全部通用处理。
#[derive(Debug, Clone, Copy)]
pub struct ToolSemantics {
    /// 参数里承载「要执行的 shell 命令」的键。有它的工具会：按命令文本算动态
    /// 风险、走命令名单审批、走模型审批、被拒绝时摘要格式化成 `$ cmd`。
    pub command_arg: Option<&'static str>,
    /// 参数里承载「远端路径」的键。有它的工具会：成功执行后把该路径记入
    /// 「本任务已读」、写到 `protected_paths` 命中时把档位抬到强制审批
    /// （见 `tool_dispatcher::resolve_disposition`）。
    pub path_arg: Option<&'static str>,
    /// 该工具会写 `path_arg` 指向的路径，以及写前检查的强度。
    pub path_write: PathWrite,
    /// 弹审批前先预演一次（文件修改族：编辑与写入）：预演就会失败的调用不弹窗。
    pub preview_before_approval: bool,
}

impl ToolSemantics {
    /// 无参数语义：dispatcher 走通用路径，风险直接取 `AgentTool::disposition()`。
    pub const NONE: Self = Self {
        command_arg: None,
        path_arg: None,
        path_write: PathWrite::None,
        preview_before_approval: false,
    };

    /// 命令类工具（`bash`）：风险由命令文本决定，走名单与模型审批。
    pub const fn command(key: &'static str) -> Self {
        Self {
            command_arg: Some(key),
            ..Self::NONE
        }
    }

    /// 只读路径类工具（`read_file`）：成功即记账，不参与写前检查。
    pub const fn reads_path(key: &'static str) -> Self {
        Self {
            path_arg: Some(key),
            ..Self::NONE
        }
    }

    /// 编辑类工具（`edit_file`）：改写既有文件，弹窗前先预演。
    pub const fn edits_path(key: &'static str) -> Self {
        Self {
            path_arg: Some(key),
            path_write: PathWrite::Edit,
            preview_before_approval: true,
            command_arg: None,
        }
    }

    /// 写入类工具（`write_file`）：可新建可覆盖，覆盖前要求已读过。
    ///
    /// 与编辑类共用同一套预演；要不要审批由设置页「需要审批的工具」按工具名定档位
    /// （默认两者都「请求审批」）。
    pub const fn overwrites_path(key: &'static str) -> Self {
        Self {
            path_arg: Some(key),
            path_write: PathWrite::Overwrite,
            preview_before_approval: true,
            command_arg: None,
        }
    }
}

/// 工具在系统提示词里需要的附加段。
///
/// 这里只说「语义需求」（这个工具需要联网搜索的说明段），具体渲染成哪个模板、
/// 排在什么位置由 `templates.rs` 的 `render_agent_prompt` 决定 —— 提示词结构的
/// 权威在那里，工具层不该知道模板文件名。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PromptSection {
    /// 可主动查看任务相关图片。
    ViewImage,
    /// 「联网搜索」段。
    WebSearch,
    /// 「网页访问」段。
    HttpFetch,
    /// 「子agent 派发」段。
    Subagent,
    /// 不是某个工具的段，而是一个**模式标记**：当前联网搜索走的是本机浏览器或
    /// 裸抓 HTML（结果噪音大），而不是搜索 API。由 `manager` 按设置插入，
    /// 模板据此决定要不要提醒「web_search 质量有限，优先派子agent」。
    WebSearchNoisy,
}

/// 工具作用在哪一侧。
///
/// 模型最容易在这里想错：系统提示词曾断言过"你的操作均在远程服务器上进行"
/// （`templates/agent/角色.hbs` 里那句历史遗留），而 `http_get` / `web_search`
/// 其实从运行 Marcel SSH 的这台电脑发起、`render_html` 只在应用内渲染。
///
/// **权威写在各工具自己的 `description()` 里**——它是模型每轮都会读到的、
/// 且与工具同生共死（不注册就不出现，不会说隔夜话）的那一处。这里只声明事实，
/// 供 `acting_tools_state_their_side` 测试核对描述有没有跟上。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolSide {
    /// 经 SSH 在远端服务器上执行（命令、远端文件、远端系统信息）。
    Remote,
    /// 在用户本机执行（本机浏览器、从本机发起的网络请求）。
    Local,
    /// 两端都有：文件在用户本机与远端之间搬运。
    Both,
    /// 不作用于任何一台机器：应用内的弹窗、计划、会话库、渲染。
    App,
}

/// 一个内置工具的完整声明。
///
/// 三个模式 builder 都从声明表过滤生成，所以「要不要在 Plan 模式出现」
/// （`modes`）、「子 agent 能不能拿到」（`roles`）、「挂在哪个实验性开关后面」
/// （`switch`）、「参数里哪个是命令/路径」（`semantics`）、「要不要提示词段」
/// （`prompt_section`）、「作用在哪一侧」（`side`）都只在这里写一遍，不必再去
/// builder / dispatcher / 提示词拼装处找对应的 `if`。
#[derive(Clone, Copy)]
struct BuiltinToolSpec {
    /// 工具名，必须与 `AgentTool::name()` 完全一致。同名条目允许出现两条，
    /// 只要 `modes` 不重叠 —— Plan 模式的 `ask_user` 就是这样（见下）。
    name: &'static str,
    /// 作用在哪一侧。**必填**（不是 `Option`、没有默认值）是刻意的：新工具
    /// 不声明就编译不过；声明了但描述里没写，由 `acting_tools_state_their_side`
    /// 测试拦下。两处都拦不住才是这次想修的漏。
    side: ToolSide,
    modes: ToolModes,
    roles: ToolRoles,
    /// 需要在设置里打开的开关（在「设置 → 工具能力」里，用户看到的中文名见
    /// [`ToolSwitch::label`]）；`None` = 无条件可用。
    switch: Option<ToolSwitch>,
    semantics: ToolSemantics,
    /// 注册时要在系统提示词里追加的段。
    prompt_section: Option<PromptSection>,
    build: fn() -> Arc<dyn AgentTool>,
}

/// 声明表里「工具名 → 提示词段」的查询。
///
/// 提示词拼装处拿到的是一份扁平的 [`ToolDefinition`] 列表（名字 + 描述 + schema），
/// 拿不到 registry，所以这里提供按名字查声明的能力 —— 它仍然只有一个数据来源。
pub(crate) fn prompt_section_of(tool_name: &str) -> Option<PromptSection> {
    builtin_tool_specs()
        .into_iter()
        .find(|spec| spec.name == tool_name)
        .and_then(|spec| spec.prompt_section)
}

/// 只在「本会话真有读不到的东西」时才出现的工具名。
///
/// 这类工具的价值是有条件的：会话一次都没压缩过、也没派发过子对话时，历史本来就
/// 在上下文里，它一个字都读不到——却要为每次请求付整份说明的钱（`read_history`
/// 是 700 余字符），还多给模型一条"不信任自己上下文、回去翻一遍"的路径。
///
/// 门控放在**请求侧**按这份清单过滤，注册表照旧全量构建：注册表是任务启动时建
/// 一次、整任务共用的，而压缩可能发生在任务中途，所以"这次该不该给"只能在每次
/// 发请求前问一次（调用点见 `agent_loop` 与 `AgentManager::current_tool_definitions`）。
///
/// 声明驱动：谁被门控只在这里写一遍，不散落到 builder / 循环 / 提示词拼装处。
pub(crate) const STATE_GATED_TOOLS: &[&str] = &["read_history"];

/// 长期记忆的工具名（记忆总开关关掉时整对摘掉，见 `AgentManager::build_registry`）。
pub(crate) const MEMORY_TOOLS: &[&str] = &["memory", "memory_recall"];

/// 全平台共用的内置工具声明。
///
/// 顺序不影响行为（[`ToolRegistry::definitions`] 按名字排序），按「核心执行 →
/// 计划编排 → 实验性」分组只是为了好读。
static BUILTIN_TOOLS_COMMON: &[BuiltinToolSpec] = &[
    // ── 只读 / 通用 ──
    BuiltinToolSpec {
        name: "connection_info",
        side: ToolSide::App,
        modes: ToolModes::ALL,
        roles: ToolRoles::Both,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(connection_info::ConnectionInfoTool::new()),
    },
    BuiltinToolSpec {
        name: "bash",
        side: ToolSide::Remote,
        modes: ToolModes::ALL,
        roles: ToolRoles::Both,
        switch: None,
        semantics: ToolSemantics::command("command"),
        prompt_section: None,
        build: || Arc::new(bash::BashTool::new()),
    },
    BuiltinToolSpec {
        // 回读会话历史原文（含被压缩掉的归档原文）：本机只读，不需要审批；
        // 范围与上限由工具自己把关（见 tools/history.rs）。
        name: "read_history",
        side: ToolSide::App,
        modes: ToolModes::ALL,
        roles: ToolRoles::Both,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(history::ReadHistoryTool::new()),
    },
    // 长期记忆：写入只给主 agent（子 agent 把发现写进交回的结论，由主 agent 决定记不记）；
    // 回忆两边都给。都是应用内操作，不审批（写入在对话里有可撤销的卡片）。记忆总开关
    // 关掉时由 `AgentManager::build_registry` 整对摘掉。
    BuiltinToolSpec {
        name: "memory",
        side: ToolSide::App,
        modes: ToolModes::ALL,
        roles: ToolRoles::MainOnly,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(memory::MemoryTool),
    },
    BuiltinToolSpec {
        name: "memory_recall",
        side: ToolSide::App,
        modes: ToolModes::ALL,
        roles: ToolRoles::Both,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(memory::MemoryRecallTool),
    },
    BuiltinToolSpec {
        name: "view_image",
        side: ToolSide::Remote,
        modes: ToolModes::ALL,
        roles: ToolRoles::Both,
        switch: None,
        // 看过缩放后的快照不能算作写前读过文件原文。
        semantics: ToolSemantics::NONE,
        prompt_section: Some(PromptSection::ViewImage),
        build: || Arc::new(view_image::ViewImageTool),
    },
    BuiltinToolSpec {
        name: "read_file",
        side: ToolSide::Remote,
        modes: ToolModes::ALL,
        roles: ToolRoles::Both,
        switch: None,
        semantics: ToolSemantics::reads_path("path"),
        prompt_section: None,
        build: || Arc::new(file_ops::ReadFileTool::new()),
    },
    BuiltinToolSpec {
        name: "list_directory",
        side: ToolSide::Remote,
        modes: ToolModes::ALL,
        roles: ToolRoles::Both,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(file_ops::ListDirectoryTool::new()),
    },
    BuiltinToolSpec {
        name: "search_files",
        side: ToolSide::Remote,
        modes: ToolModes::ALL,
        roles: ToolRoles::Both,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(search::SearchFilesTool::new()),
    },
    BuiltinToolSpec {
        name: "system_info",
        side: ToolSide::Remote,
        modes: ToolModes::ALL,
        roles: ToolRoles::Both,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(system::SystemInfoTool::new()),
    },
    // ── 后台作业 ──
    BuiltinToolSpec {
        name: "job_output",
        side: ToolSide::Remote,
        modes: ToolModes::ALL,
        roles: ToolRoles::Both,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(job_ops::JobOutputTool::new()),
    },
    BuiltinToolSpec {
        name: "job_kill",
        side: ToolSide::Remote,
        modes: ToolModes::ALL,
        roles: ToolRoles::Both,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(job_ops::JobKillTool::new()),
    },
    BuiltinToolSpec {
        name: "job_list",
        side: ToolSide::Remote,
        modes: ToolModes::ALL,
        roles: ToolRoles::Both,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(job_ops::JobListTool::new()),
    },
    // ── 提问：两种模式各一个实例 ──
    // Plan 模式是「先调研清楚再动手」，不接受「要不要切到 Auto 模式」这类提问，
    // 所以 Plan 用的实例开 `reject_plan_mode_switch_questions`。
    BuiltinToolSpec {
        name: "ask_user",
        side: ToolSide::App,
        modes: ToolModes::PLAN,
        roles: ToolRoles::MainOnly,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(question::QuestionTool::new(true)),
    },
    BuiltinToolSpec {
        name: "ask_user",
        side: ToolSide::App,
        modes: ToolModes::EXECUTE,
        roles: ToolRoles::MainOnly,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(question::QuestionTool::new(false)),
    },
    // ── 任务做完后的小建议卡片：不阻塞，用户点选 = 一条新的用户消息（机制见 `suggest_next.rs`）──
    BuiltinToolSpec {
        name: "suggest_next",
        side: ToolSide::App,
        modes: ToolModes::ALL,
        roles: ToolRoles::MainOnly,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(suggest_next::SuggestNextTool::new()),
    },
    // ── 子 agent 把情况交回主 agent：任务没做完时以交回收尾（机制见 `hand_back.rs`）──
    // 子 agent 没有 `ask_user`（它不能直接打断用户，做不下去就把情况交回主 agent）。
    BuiltinToolSpec {
        name: "hand_back",
        side: ToolSide::App,
        modes: ToolModes::ALL,
        roles: ToolRoles::SubsOnly,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(hand_back::HandBackTool::new()),
    },
    // ── 写工具：Plan 模式不提供 ──
    BuiltinToolSpec {
        name: "write_file",
        side: ToolSide::Remote,
        modes: ToolModes::EXECUTE,
        roles: ToolRoles::Both,
        switch: None,
        semantics: ToolSemantics::overwrites_path("path"),
        prompt_section: None,
        build: || Arc::new(file_ops::WriteFileTool::new()),
    },
    BuiltinToolSpec {
        name: "edit_file",
        side: ToolSide::Remote,
        modes: ToolModes::EXECUTE,
        roles: ToolRoles::Both,
        switch: None,
        semantics: ToolSemantics::edits_path("path"),
        prompt_section: None,
        build: || Arc::new(file_ops::EditFileTool::new()),
    },
    // ── 编排：子 agent 是「单任务执行者」，不派发子 agent、不维护 todolist ──
    BuiltinToolSpec {
        name: "create_plan",
        side: ToolSide::App,
        modes: ToolModes::EXECUTE,
        roles: ToolRoles::MainOnly,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(plan::CreatePlanTool::new()),
    },
    BuiltinToolSpec {
        name: "update_plan_item",
        side: ToolSide::App,
        modes: ToolModes::EXECUTE,
        roles: ToolRoles::MainOnly,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(plan::UpdatePlanItemTool::new()),
    },
    BuiltinToolSpec {
        name: "edit_plan",
        side: ToolSide::App,
        modes: ToolModes::EXECUTE,
        roles: ToolRoles::MainOnly,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(plan::EditPlanTool::new()),
    },
    BuiltinToolSpec {
        name: "subagent",
        side: ToolSide::App,
        modes: ToolModes::ALL,
        roles: ToolRoles::MainOnly,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: Some(PromptSection::Subagent),
        // 无候选实例；配置了候选清单时由 manager::build_role_registry 的
        // inject_subagent_model_choices 用 with_choices 同名覆盖。
        build: || Arc::new(subagent::SubagentTool::new()),
    },
    // ── 实验性：联网能力 ──
    BuiltinToolSpec {
        name: "web_search",
        side: ToolSide::Local,
        modes: ToolModes::ALL,
        roles: ToolRoles::Both,
        switch: Some(ToolSwitch::WebSearch),
        semantics: ToolSemantics::NONE,
        prompt_section: Some(PromptSection::WebSearch),
        build: || Arc::new(web_search::WebSearchTool::new()),
    },
    BuiltinToolSpec {
        name: "http_get",
        side: ToolSide::Local,
        modes: ToolModes::ALL,
        roles: ToolRoles::Both,
        switch: Some(ToolSwitch::HttpFetch),
        semantics: ToolSemantics::NONE,
        prompt_section: Some(PromptSection::HttpFetch),
        build: || Arc::new(http_get::HttpGetTool::new()),
    },
    // 需要联网打开云厂商控制台；离线不可用，也不属于只读调研，故不进 Plan 模式。
    BuiltinToolSpec {
        name: "open_cloud_page",
        side: ToolSide::Local,
        modes: ToolModes::EXECUTE,
        roles: ToolRoles::Both,
        switch: Some(ToolSwitch::CloudPage),
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(open_cloud_page::OpenCloudPageTool::new()),
    },
    // 应用内渲染的交互可视化：桌面与手机都是同一个沙箱 iframe，没有平台差异。
    BuiltinToolSpec {
        name: "render_html",
        side: ToolSide::App,
        modes: ToolModes::ALL,
        roles: ToolRoles::Both,
        switch: Some(ToolSwitch::HtmlRender),
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(render_html::RenderHtmlTool::new()),
    },
];

/// 需要本机执行环境的工具声明。
///
/// 共享同一份工具语义与角色限制，运行时按本机能力开关。
#[cfg(any(desktop, target_os = "android"))]
static BUILTIN_TOOLS_LOCAL: &[BuiltinToolSpec] = &[
    BuiltinToolSpec {
        name: "upload_file",
        side: ToolSide::Both,
        modes: ToolModes::EXECUTE,
        roles: ToolRoles::Both,
        switch: None,
        semantics: ToolSemantics {
            command_arg: None,
            path_arg: Some("remote_path"),
            path_write: PathWrite::Write,
            preview_before_approval: false,
        },
        prompt_section: None,
        build: || Arc::new(sftp_transfer::UploadFileTool::new()),
    },
    BuiltinToolSpec {
        name: "download_file",
        side: ToolSide::Both,
        modes: ToolModes::EXECUTE,
        roles: ToolRoles::Both,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(sftp_transfer::DownloadFileTool::new()),
    },
    // ── 本机（用户自己这台电脑）执行与文件：只给本机子 agent ──
    //
    // `roles: LocalSubOnly` 是刻意的：本机工具在别处出现只会读错/写错机器
    // （外层主 agent 与远端子 agent 的 ctx 都指向远端会话），本机能力统一经
    // 本机子 agent 暴露。
    //
    // 参数语义（`semantics`）接进**与远端同一套** dispatcher 机制，不另写一份判定。
    // 逐项归属：
    // - 「写前必须已读」（`PathWrite`）与机器无关，照常生效：`local_read_file`
    //   声明 `reads_path`（成功即按 `normalize_path` 记账），`local_write_file` /
    //   `local_edit_file` 分别声明 `overwrites_path` / `edits_path`。不声明读取的
    //   话本机编辑永远过不了写前检查（模型读了也记不上账）；
    // - 「目标存在吗」（`PathWrite::Overwrite` 的存在性检查）必须问对机器：两个本机
    //   写工具实现 [`AgentTool::target_exists`]（本机 stat），dispatcher 拿到
    //   `Some` 就不再调 `remote_file_exists`（SFTP stat）；
    // - 「审批前预演」：`local_edit_file` 声明 `preview_before_approval` 并实现
    //   [`AgentTool::preview_write`]（`local_fs::read` + `file_ops` 的纯逻辑），
    //   产出与远端 `edit_file` 逐字同形的 diff metadata；
    // - 受保护路径提权（`policy.is_protected_path`）是**唯一**仍按远端 POSIX 表算的
    //   一项：它只升不降，对本机 Unix 系统目录给出保守的强制审批，对本机 Windows
    //   盘符路径不命中（无副作用）；本机路径的合法性由 `local_fs` 的
    //   `LocalPathPolicy` 全权把关（详见 `tools/local_file_ops.rs` 的模块注释）。
    //
    // 「已读」表按**任务**隔离（dispatcher 每任务一个、同一张表），而本机工具只经
    // 本机子 agent 暴露、那个 registry 里没有任何远端文件工具 —— 一张表里不会同时
    // 出现本机与远端路径，共用一个集合是安全的。
    // `local_list_directory` 保持 `NONE`：列目录不构成「读过这个文件」。
    BuiltinToolSpec {
        name: "local_bash",
        side: ToolSide::Local,
        modes: ToolModes::ALL,
        roles: ToolRoles::LocalSubOnly,
        switch: None,
        semantics: ToolSemantics::command("command"),
        prompt_section: None,
        build: || Arc::new(local_bash::LocalBashTool::new()),
    },
    BuiltinToolSpec {
        name: "local_read_file",
        side: ToolSide::Local,
        modes: ToolModes::ALL,
        roles: ToolRoles::LocalSubOnly,
        switch: None,
        semantics: ToolSemantics::reads_path("path"),
        prompt_section: None,
        build: || Arc::new(local_file_ops::LocalReadFileTool::new()),
    },
    BuiltinToolSpec {
        name: "local_list_directory",
        side: ToolSide::Local,
        modes: ToolModes::ALL,
        roles: ToolRoles::LocalSubOnly,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(local_file_ops::LocalListDirectoryTool::new()),
    },
    BuiltinToolSpec {
        name: "local_write_file",
        side: ToolSide::Local,
        modes: ToolModes::EXECUTE,
        roles: ToolRoles::LocalSubOnly,
        switch: None,
        semantics: ToolSemantics::overwrites_path("path"),
        prompt_section: None,
        build: || Arc::new(local_file_ops::LocalWriteFileTool::new()),
    },
    BuiltinToolSpec {
        name: "local_edit_file",
        side: ToolSide::Local,
        modes: ToolModes::EXECUTE,
        roles: ToolRoles::LocalSubOnly,
        switch: None,
        semantics: ToolSemantics::edits_path("path"),
        prompt_section: None,
        build: || Arc::new(local_file_ops::LocalEditFileTool::new()),
    },
    // ── 本机子 agent 的派发入口：只有主任务拿得到 ──
    //
    // `roles: MainOnly`（与 `subagent` 相同）：远端子 agent 与**本机子 agent 自己**
    // 都拿不到它，嵌套在工具集层面即不可能；`modes: ALL` 是刻意的 —— Plan 父任务
    // 也能派发**只读**的本机子 agent（`mode="agent"` 由工具在 `execute` 里硬拦），
    // 派发那一次的审批见 `tools/local_subagent.rs` 的模块注释。
    BuiltinToolSpec {
        name: "local_subagent",
        side: ToolSide::Local,
        modes: ToolModes::ALL,
        roles: ToolRoles::MainOnly,
        switch: None,
        semantics: ToolSemantics::NONE,
        prompt_section: None,
        build: || Arc::new(local_subagent::LocalSubagentTool::new()),
    },
];

/// 当前平台的全部内置工具声明。
///
/// 每次构建 registry 时取一份 `Vec`（二十余个 `Copy` 元素），相对一次任务派发
/// 的开销可以忽略。Android 任务还要按绑定的环境决定是否保留本机工具。
#[cfg_attr(mobile, allow(unused_mut))]
fn builtin_tool_specs() -> Vec<BuiltinToolSpec> {
    let mut specs = BUILTIN_TOOLS_COMMON.to_vec();
    #[cfg(any(desktop, target_os = "android"))]
    specs.extend_from_slice(BUILTIN_TOOLS_LOCAL);
    specs
}

/// 内置工具的作用侧（评测沙箱据此拦截本机侧工具，见 `eval_runner`）。
#[cfg(test)]
pub(crate) fn builtin_tool_side(name: &str) -> Option<ToolSide> {
    builtin_tool_specs()
        .into_iter()
        .find(|spec| spec.name == name)
        .map(|spec| spec.side)
}

/// 全部内置工具及其作用侧（评测沙箱的覆盖测试用）。
#[cfg(test)]
pub(crate) fn builtin_tool_sides() -> Vec<(&'static str, ToolSide)> {
    builtin_tool_specs()
        .into_iter()
        .map(|spec| (spec.name, spec.side))
        .collect()
}

/// 设置页「需要审批的工具」里可以点名的内置工具（审批档位表的键，已去重）。
///
/// 清单直接取自内置工具声明表，新增工具自动出现在设置页，不用在前端再抄一份名单
/// （前端那份抄过，漏了十几个）。两类不在其中：命令类工具（`bash` / `local_bash`）
/// 的审批完全由命令规则决定、不读档位表；本机工具（`local_*`）与远端同名工具共用
/// 同一个键（`tool_approval_key`），所以只出现一次。
#[cfg(any(not(target_os = "android"), test))]
pub fn approvable_tool_names() -> Vec<String> {
    approvable_tools_for(true)
}

pub(crate) fn approvable_tools_for(local_available: bool) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for spec in builtin_tool_specs() {
        if !local_available
            && !BUILTIN_TOOLS_COMMON
                .iter()
                .any(|item| item.name == spec.name)
        {
            continue;
        }
        if spec.semantics.command_arg.is_some() {
            continue;
        }
        let key = crate::config::settings::tool_approval_key(spec.name);
        if !names.iter().any(|n| n == key) {
            names.push(key.to_string());
        }
    }
    names
}

impl ToolRegistry {
    /// 在生成工具清单和派发之前统一收窄，按本次实际选用的模型判断。
    pub(crate) fn apply_vision(&mut self, vision: bool) {
        if !vision {
            self.remove("view_image");
        }
    }

    pub fn new() -> Self {
        Self {
            #[cfg(target_os = "android")]
            linux: None,
            tools: HashMap::new(),
            local_handlers: HashMap::new(),
            builtin_semantics: HashMap::new(),
        }
    }

    /// 按声明注册一个内置工具：工具本体 + 它的参数语义一起登记，两者不会走散。
    #[cfg(target_os = "android")]
    pub(crate) fn bind_linux(&mut self, env: Option<crate::linux_runtime::Environment>) {
        if env.is_none() {
            for spec in BUILTIN_TOOLS_LOCAL {
                self.remove(spec.name);
            }
        }
        self.linux = env;
    }

    fn register_builtin(&mut self, spec: &BuiltinToolSpec) {
        let tool = (spec.build)();
        debug_assert_eq!(
            tool.name(),
            spec.name,
            "内置工具声明表里的 name 与 AgentTool::name() 不一致"
        );
        self.builtin_semantics
            .insert(spec.name.to_string(), spec.semantics);
        self.register(tool);
    }

    /// 查内置工具的参数语义。动态工具（skill / 插件 / MCP）返回 `None`，
    /// dispatcher 据此走通用路径。
    pub fn semantics(&self, name: &str) -> Option<ToolSemantics> {
        self.builtin_semantics.get(name).copied()
    }

    /// Register a tool. The last registration wins on name collision.
    pub fn register(&mut self, tool: Arc<dyn AgentTool>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

    /// Remove a tool by name. Used to converge a registry for a sub-agent
    /// role (e.g. strip `subagent`/plan orchestration tools from execution
    /// sub-agents). Missing name is a no-op.
    pub fn remove(&mut self, name: &str) {
        self.tools.remove(name);
    }

    /// Register a local handler by name. Plugins reference handlers by name
    /// via `kind: "local"` + `handler: "<name>"` in their manifest.
    /// Handlers are registered once at app startup; plugins cannot register
    /// their own (this is a deliberate security boundary).
    pub fn register_local_handler(&mut self, name: &str, handler: Arc<dyn LocalHandler>) {
        self.local_handlers.insert(name.to_string(), handler);
    }

    /// Look up a local handler by name. Returns a cloned `Arc` so the caller
    /// can invoke it without holding a borrow on the registry.
    pub fn get_local_handler(&self, name: &str) -> Option<Arc<dyn LocalHandler>> {
        self.local_handlers.get(name).cloned()
    }

    /// Snapshot the local handlers into a shared `Arc<HashMap>` suitable for
    /// attaching to a [`ToolContext`] via [`ToolContext::with_local_handlers`].
    pub fn local_handlers_arc(&self) -> Arc<HashMap<String, Arc<dyn LocalHandler>>> {
        Arc::new(self.local_handlers.clone())
    }

    /// Look up a tool by name.
    pub fn get(&self, name: &str) -> Option<Arc<dyn AgentTool>> {
        self.tools.get(name).cloned()
    }

    /// JSON-Schema definitions for every tool, sorted by name (deterministic
    /// across runs to keep LLM caches happy).
    pub fn definitions(&self) -> Vec<ToolDefinition> {
        let mut defs: Vec<_> = self.tools.values().map(|t| t.definition()).collect();
        defs.sort_by(|a, b| a.name.cmp(&b.name));
        defs
    }

    /// Register all enabled skills as tools (progressive disclosure).
    /// Each skill becomes a separate tool that the LLM explicitly calls to
    /// retrieve its full instructions.
    pub fn register_skills(&mut self, skills: &[crate::skills::store::Skill]) {
        for s in skills {
            if s.enabled {
                self.register(std::sync::Arc::new(skill::SkillTool::new(s)));
            }
        }
    }

    // ── 模式感知的 registry 构建 ──────────────────────────────────────────
    //
    // 三种模式的工具集不再各写一份 if-else，而是同一张声明表
    // （`BUILTIN_TOOLS_COMMON` / `BUILTIN_TOOLS_LOCAL`）按三个维度过滤：
    //
    //   modes   —— Plan（只读调研）/ Execute（Agent 与 Auto）
    //   roles   —— Main 能编排，Sub 只执行
    //   switch  —— 实验性开关（联网搜索 / 网页抓取 / 云控制台 / 交互式可视化）
    //
    // Plan 与 Agent/Auto 的差异全部落在声明里：写工具、计划编排、本机文件系统
    // 工具标 `EXECUTE`，编排类标 `MainOnly`，联网类挂各自的开关。一个新工具该不该
    // 进 Plan 模式，看声明表就能回答，不必翻 builder。

    /// 从声明表构建 registry。
    ///
    /// skills 在最后注册（渐进披露）；插件本地处理器不在这里，见
    /// [`Self::build_mut_for_mode`]。
    fn build_from_specs(
        mode: RegistryMode,
        audience: ToolAudience,
        enabled_skills: &[crate::skills::store::Skill],
        experimental_settings: &ExperimentalSettings,
    ) -> Self {
        let mut registry = Self::new();
        for spec in builtin_tool_specs() {
            if !spec.modes.matches(mode) || !spec.roles.allows(audience) {
                continue;
            }
            if let Some(switch) = spec.switch {
                if !switch.is_on(experimental_settings) {
                    continue;
                }
            }
            registry.register_builtin(&spec);
        }
        registry.register_skills(enabled_skills);
        registry
    }

    /// Plan 模式的 registry：只读调研 + 规划所需工具，不含写工具与计划编排工具。
    pub fn build_for_plan_mode(
        audience: ToolAudience,
        enabled_skills: &[crate::skills::store::Skill],
        experimental_settings: &ExperimentalSettings,
    ) -> Self {
        Self::build_from_specs(
            RegistryMode::Plan,
            audience,
            enabled_skills,
            experimental_settings,
        )
    }

    /// Agent / Auto 模式的 registry + 插件本地处理器。
    ///
    /// 这是 Agent/Auto 的唯一构建入口：生产路径需要 `kind: "local"` 处理器，
    /// 而「不加本地处理器」的变体没有任何调用方，故不再单独提供。
    pub fn build_mut_for_mode(
        audience: ToolAudience,
        enabled_skills: &[crate::skills::store::Skill],
        experimental_settings: &ExperimentalSettings,
    ) -> Self {
        let mut registry = Self::build_from_specs(
            RegistryMode::Execute,
            audience,
            enabled_skills,
            experimental_settings,
        );
        // Register the 6 generic local handlers (fs.read/fs.write/fs.append/
        // session.info/connection.info/host_port) so any plugin tool declaring
        // `kind: "local"` + `handler: "<name>"` can invoke them. Without this
        // call, plugin local tools would always fail with "handler 未注册".
        local_handlers::register_default_handlers(&mut registry);
        registry
    }

    /// 默认设置下的完整内置工具集（主任务视角）。
    ///
    /// 只给测试与 [`Default`] 用：生产路径一律走 [`Self::build_mut_for_mode`] 与
    /// [`Self::build_for_plan_mode`]，由那里把真实设置与角色传进来。
    pub fn with_builtins() -> Self {
        Self::build_from_specs(
            RegistryMode::Execute,
            ToolAudience::Main,
            &[],
            &ExperimentalSettings::default(),
        )
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

// ───────────────────────── Shared helpers ─────────────────────────

/// POSIX shell-escape a value: wrap in single quotes, escape embedded quotes.
/// Safe for `sh`, `bash`, `zsh`, `dash`.
pub(crate) use crate::util::{shell_escape, truncate_output};

/// `host` 参数“机器名必须逐字符一致”的权威短提示。四个带 host 的工具
/// （bash / subagent / upload_file / download_file）共用这一份，改这里就够。
/// 完整说明只在系统提示词的多机段（`templates/agent/多机.hbs`）——工具侧不得
/// 再复述一遍，`host_rule_is_single_sourced` 会拦下顺手抄的那一份。
pub(crate) const HOST_MATCH_RULE: &str = "IMPORTANT: must match the machine name in the multi-host list character-for-character, case-sensitive — any single-character difference (case, space, punctuation) is rejected, never silently redirected.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approvals_hide_device_only_tools_until_ready() {
        let ordinary = approvable_tools_for(false);
        assert!(ordinary.iter().any(|name| name == "edit_file"));
        for tool in ["upload_file", "download_file"] {
            assert!(!ordinary.iter().any(|name| name == tool));
            #[cfg(any(desktop, target_os = "android"))]
            assert!(approvable_tools_for(true).iter().any(|name| name == tool));
        }
    }
    #[test]
    fn approvable_tool_names_cover_every_non_command_builtin() {
        let names = approvable_tool_names();
        // 没有重复，也没有 `local_` 前缀（本机工具并入远端同名那一条）。
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len(), "重复的键: {names:?}");
        assert!(
            names.iter().all(|n| !n.starts_with("local_")),
            "键里不该有 local_ 前缀: {names:?}"
        );
        // 命令类工具不读档位表，不能被点名。
        assert!(!names.iter().any(|n| n == "bash"), "{names:?}");
        // 声明表里每个非命令类内置工具的键都在清单里。
        for spec in builtin_tool_specs() {
            if spec.semantics.command_arg.is_some() {
                continue;
            }
            let key = crate::config::settings::tool_approval_key(spec.name);
            assert!(
                names.iter().any(|n| n == key),
                "{} 没出现在可点名清单里",
                spec.name
            );
        }
        // 以前前端只抄了其中一部分，这几个是被漏掉的典型。
        for expected in [
            "subagent",
            "system_info",
            "job_kill",
            "memory",
            "render_html",
        ] {
            assert!(names.iter().any(|n| n == expected), "缺 {expected}");
        }
    }

    /// host 规则只允许出现在两处：系统提示词的多机段（完整说明）与本文件的
    /// `HOST_MATCH_RULE`（工具侧短提示）。
    #[test]
    fn host_rule_is_single_sourced() {
        let r = ToolRegistry::with_builtins();
        let mut host_params = 0;
        for def in r.definitions() {
            assert!(
                !def.description
                    .to_lowercase()
                    .contains("character-for-character"),
                "{} 的工具描述里又抄了一份 host 规则；完整说明在多机段，工具侧用 HOST_MATCH_RULE",
                def.name
            );
            let Some(host) = def
                .parameters
                .get("properties")
                .and_then(|p| p.get("host"))
                .and_then(|h| h.get("description"))
                .and_then(|d| d.as_str())
            else {
                continue;
            };
            assert!(
                host.ends_with(HOST_MATCH_RULE),
                "{} 的 host 参数没有复用 HOST_MATCH_RULE：{}",
                def.name,
                host
            );
            host_params += 1;
        }
        // 桌面构建下应有 bash / subagent / upload_file / download_file 四个。
        assert!(
            host_params >= 2,
            "带 host 参数的工具数异常：{}",
            host_params
        );
    }

    /// 作用于机器的工具，必须在自己的 `description()` 里写明作用侧。
    ///
    /// 「模型知道这个工具动的是哪台机器」由三处合起来保证：
    /// 1. `templates/agent/角色.hbs` 只纠正"操作全在远端"这个心智模型 —— 它**不能
    ///    点名工具**（无工具段的构建里出现工具名会碎掉模板测试），所以它只能说
    ///    "以工具说明为准"；
    /// 2. 各工具自己的描述是**权威**：模型每轮请求都会读到工具 schema，且描述与
    ///    工具同生共死（不注册就不出现，不会说隔夜话）；
    /// 3. 这条测试拦住第三件事——新工具加了、`side` 声明了、描述忘了写。
    ///
    /// `side` 必填只保证"声明过"，声明的兑现靠这里。`ToolSide::App` 不要求：
    /// 它压根不碰机器，硬要它写一句"我在应用内跑"只会变成凑词。
    ///
    /// 这是**下限**检查：远端侧只要求描述里出现指向远端的词，不钉具体措辞——
    /// 它拦的是"整篇描述一个字没提作用侧"，不是审文案。
    #[test]
    fn acting_tools_state_their_side() {
        const REMOTE: &[&str] = &["remote", "远端", "远程"];
        const LOCAL: &[&str] = &[
            "this computer",
            "where marcel ssh runs",
            "user's own computer",
            "本机",
            "这台电脑",
        ];
        let has_any = |hay: &str, words: &[&str]| words.iter().any(|w| hay.contains(*w));

        let mut checked = 0;
        for spec in builtin_tool_specs() {
            let wanted: &[(&str, &[&str])] = match spec.side {
                ToolSide::App => continue,
                ToolSide::Remote => &[("远端", REMOTE)],
                ToolSide::Local => &[("本机", LOCAL)],
                ToolSide::Both => &[("远端", REMOTE), ("本机", LOCAL)],
            };
            // 直接构造工具读描述，不走注册表：注册表按模式/角色/开关过滤，
            // 那样会漏掉「这次没被注册」的那些（例如开关关掉的 web_search）。
            let desc = (spec.build)().description().to_lowercase();
            for (label, words) in wanted {
                assert!(
                    has_any(&desc, words),
                    "工具 {} 声明作用于{}侧，但它的 description() 里没有任何对应的词（{}）。\n作用在哪一侧的权威在各工具自己的描述里，补上描述再改声明：\n{}",
                    spec.name,
                    label,
                    words.join(" / "),
                    desc
                );
            }
            checked += 1;
        }
        // 这个下限防止平台差异导致测试未读取完整声明表。
        assert!(
            checked >= 10,
            "只核对到 {} 个作用于机器的工具，声明表可能没读全",
            checked
        );
    }

    /// 全部实验性开关关闭。
    fn all_switches_off() -> ExperimentalSettings {
        ExperimentalSettings {
            enable_web_search: false,
            enable_http_fetch: false,
            enable_cloud_page: false,
            enable_html_render: false,
            ..Default::default()
        }
    }

    /// 全部实验性开关打开。
    fn all_switches_on() -> ExperimentalSettings {
        ExperimentalSettings {
            enable_web_search: true,
            enable_http_fetch: true,
            enable_cloud_page: true,
            enable_html_render: true,
            ..Default::default()
        }
    }

    /// 声明表自身的不变量，两条都在这个测试里钉死：
    /// 1. 每个条目都能构造出来，且工具的 `name()` 与声明的 `name` 一致；
    /// 2. 同名条目在任一「模式 × 角色」组合下**至多命中一条** —— `ask_user`
    ///    有两条（Plan 版 / Execute 版），靠 `modes` 互斥分开，一旦有人把它们
    ///    的模式改成重叠，这里会立刻报出来，而不是让后者静默覆盖前者。
    #[test]
    fn builtin_tool_specs_are_well_formed() {
        for spec in builtin_tool_specs() {
            let tool = (spec.build)();
            assert_eq!(
                tool.name(),
                spec.name,
                "声明表的 name 与 AgentTool::name() 不一致"
            );
        }
        for mode in [RegistryMode::Plan, RegistryMode::Execute] {
            for audience in [
                ToolAudience::Main,
                ToolAudience::Sub,
                ToolAudience::LocalSub,
            ] {
                let mut seen = std::collections::BTreeSet::new();
                for spec in builtin_tool_specs() {
                    if !spec.modes.matches(mode) || !spec.roles.allows(audience) {
                        continue;
                    }
                    assert!(
                        seen.insert(spec.name),
                        "{} 在 {:?} / {:?} 下被声明了两次",
                        spec.name,
                        mode,
                        audience
                    );
                }
            }
        }
    }

    /// 被状态门控的工具必须是声明表里真实存在的名字，且不声明提示词段。
    ///
    /// 前者防"工具改了名却忘了改这里"（那会静默地不再被门控）；后者防门控连带
    /// 改变系统提示词的结构——提示词段是按**已下发**的工具推导的，门控一个带段的
    /// 工具会让同一会话在不同轮次拿到不同的提示词结构。
    #[test]
    fn state_gated_tools_are_declared_and_section_free() {
        for name in STATE_GATED_TOOLS {
            let spec = builtin_tool_specs()
                .into_iter()
                .find(|s| s.name == *name)
                .unwrap_or_else(|| panic!("{name} 不在内置声明表里"));
            assert!(
                spec.prompt_section.is_none(),
                "{name} 声明了提示词段，门控它会连带改变提示词结构"
            );
        }
    }

    /// 各「模式 × 角色」的工具集契约。
    ///
    /// 只断言**已有工具**的归位，不做「总数等于 N」的穷举 —— 那样每加一个工具都要
    /// 回来改测试。新工具该进哪个集合，由 `BUILTIN_TOOLS_COMMON` 的声明决定。
    #[test]
    fn registry_tool_sets_per_mode_and_audience() {
        let on = all_switches_on();

        // Plan（只读调研）：有读工具与联网工具，没有写工具、计划编排、本机文件系统工具。
        let plan_main = ToolRegistry::build_for_plan_mode(ToolAudience::Main, &[], &on);
        for name in [
            "ask_user",
            // Plan 规划完要能让用户一键「按计划执行」（点选项时顺带切模式）
            "suggest_next",
            "connection_info",
            "bash",
            "read_file",
            "read_history",
            "list_directory",
            "search_files",
            "system_info",
            "job_output",
            "job_kill",
            "job_list",
            "subagent",
            "web_search",
            "http_get",
        ] {
            assert!(plan_main.get(name).is_some(), "Plan/Main 应含 {}", name);
        }
        for name in [
            "write_file",
            "edit_file",
            "create_plan",
            "update_plan_item",
            "edit_plan",
            "open_cloud_page",
        ] {
            assert!(plan_main.get(name).is_none(), "Plan/Main 不应有 {}", name);
        }

        // Plan 子 agent 不能派发子 agent。
        let plan_sub = ToolRegistry::build_for_plan_mode(ToolAudience::Sub, &[], &on);
        assert!(
            plan_sub.get("subagent").is_none(),
            "Plan/Sub 不应有 subagent"
        );
        assert!(plan_sub.get("bash").is_some(), "Plan/Sub 应保留 bash");
        assert!(
            plan_sub.get("read_history").is_some(),
            "Plan/Sub 应保留 read_history（子代理要能回读主 agent 派发它时的上下文）"
        );

        // Agent/Auto：读写执行 + 计划编排 + 云控制台；插件本地处理器随之注册。
        let exec_main = ToolRegistry::build_mut_for_mode(ToolAudience::Main, &[], &on);
        for name in [
            "bash",
            "read_file",
            "read_history",
            "write_file",
            "edit_file",
            "list_directory",
            "search_files",
            "system_info",
            "create_plan",
            "update_plan_item",
            "edit_plan",
            "subagent",
            "job_output",
            "job_kill",
            "job_list",
            "web_search",
            "http_get",
            "open_cloud_page",
        ] {
            assert!(exec_main.get(name).is_some(), "Execute/Main 应含 {}", name);
        }
        assert!(
            exec_main.get_local_handler("fs.read").is_some(),
            "build_mut_for_mode 必须注册插件本地处理器"
        );

        // Execute 子 agent 拿不到任何编排工具。
        let exec_sub = ToolRegistry::build_mut_for_mode(ToolAudience::Sub, &[], &on);
        for name in ["subagent", "create_plan", "update_plan_item", "edit_plan"] {
            assert!(exec_sub.get(name).is_none(), "Execute/Sub 不应有 {}", name);
        }
        assert!(
            exec_sub.get("write_file").is_some(),
            "Execute/Sub 应保留写工具"
        );
        assert!(
            exec_sub.get("read_history").is_some(),
            "Execute/Sub 应保留 read_history（只读，与 Main 一致）"
        );
    }

    /// 子 agent 没有 `ask_user`、改用 `hand_back`；主 agent 反过来。
    /// 子 agent 做不下去时把情况交回主 agent（见 `hand_back.rs`），由主 agent 决定
    /// 要不要问用户，不直接打断用户；主 agent 没有上级可交回。各「模式 × 角色」组合都钉住。
    #[test]
    fn hand_back_is_for_subagents_and_ask_user_is_for_the_main_agent() {
        let on = all_switches_on();
        for mode in [RegistryMode::Plan, RegistryMode::Execute] {
            for audience in [
                ToolAudience::Main,
                ToolAudience::Sub,
                ToolAudience::LocalSub,
            ] {
                let registry = match mode {
                    RegistryMode::Plan => ToolRegistry::build_for_plan_mode(audience, &[], &on),
                    RegistryMode::Execute => ToolRegistry::build_mut_for_mode(audience, &[], &on),
                };
                let is_main = audience == ToolAudience::Main;
                assert_eq!(
                    registry.get("ask_user").is_some(),
                    is_main,
                    "{mode:?}/{audience:?}: ask_user 只给主 agent"
                );
                assert_eq!(
                    registry.get("hand_back").is_some(),
                    !is_main,
                    "{mode:?}/{audience:?}: hand_back 只给子 agent"
                );
            }
        }
    }

    /// 实验性开关必须逐项独立生效：关掉谁就只少谁。
    #[test]
    fn registry_respects_experimental_tool_toggles() {
        let off = all_switches_off();
        for (mode, names) in [
            (
                RegistryMode::Plan,
                ToolRegistry::build_for_plan_mode(ToolAudience::Main, &[], &off),
            ),
            (
                RegistryMode::Execute,
                ToolRegistry::build_mut_for_mode(ToolAudience::Main, &[], &off),
            ),
        ] {
            let names: Vec<String> = names.definitions().into_iter().map(|d| d.name).collect();
            for absent in ["web_search", "http_get", "open_cloud_page", "render_html"] {
                assert!(
                    !names.iter().any(|n| n == absent),
                    "{:?} 模式在开关全关时不应有 {}",
                    mode,
                    absent
                );
            }
        }

        let on = all_switches_on();
        let names: Vec<String> = ToolRegistry::build_mut_for_mode(ToolAudience::Main, &[], &on)
            .definitions()
            .into_iter()
            .map(|d| d.name)
            .collect();
        for present in ["web_search", "http_get", "open_cloud_page", "render_html"] {
            assert!(
                names.iter().any(|n| n == present),
                "开关全开时应有 {}",
                present
            );
        }
    }

    /// 联网两个开关互不影响：只开一个就只多一个。
    #[test]
    fn registry_toggles_web_search_and_http_get_independently() {
        let only_search = ExperimentalSettings {
            enable_web_search: true,
            enable_http_fetch: false,
            ..all_switches_off()
        };
        let names: Vec<_> = ToolRegistry::build_mut_for_mode(ToolAudience::Main, &[], &only_search)
            .definitions()
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert!(names.iter().any(|n| n == "web_search"));
        assert!(!names.iter().any(|n| n == "http_get"));

        let only_http = ExperimentalSettings {
            enable_web_search: false,
            enable_http_fetch: true,
            ..all_switches_off()
        };
        let names: Vec<_> = ToolRegistry::build_mut_for_mode(ToolAudience::Main, &[], &only_http)
            .definitions()
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert!(!names.iter().any(|n| n == "web_search"));
        assert!(names.iter().any(|n| n == "http_get"));
    }

    /// 参数语义声明的契约。
    ///
    /// dispatcher 不再按工具名硬编码，而是读这些声明来决定：风险怎么算、写前
    /// 要不要检查、受保护路径要不要提权、弹窗前要不要预演。
    /// 所以「哪个工具属于哪一类」必须在这里被钉住 —— 新增同类工具时应当是有意
    /// 为之，而不是被静默继承。
    #[test]
    fn builtin_tool_semantics_are_declared() {
        let sem = |name: &str| {
            builtin_tool_specs()
                .into_iter()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("声明表里没有 {} ", name))
                .semantics
        };

        // 命令类：`bash`（远端）与 `local_bash`（本机）执行 shell
        // 命令，因而按命令文本算风险、走命令名单与模型审批、用 `$ cmd` 作拒绝摘要。
        let command_tools: Vec<&str> = builtin_tool_specs()
            .iter()
            .filter(|s| s.semantics.command_arg.is_some())
            .map(|s| s.name)
            .collect();
        assert_eq!(
            command_tools,
            if cfg!(any(desktop, target_os = "android")) {
                // 声明表顺序：COMMON 在前，本机工具在桌面表里。
                vec!["bash", "local_bash"]
            } else {
                vec!["bash"]
            },
            "命令类工具的归属变了：请确认是新增了执行命令的工具，而不是漏改声明"
        );

        // 路径类：都声明了路径参数键；读工具不参与写前检查。
        assert_eq!(sem("read_file").path_arg, Some("path"));
        assert_eq!(sem("read_file").path_write, PathWrite::None);
        // 写工具必须声明路径参数，否则「写前必须已读」无从下手。
        assert_eq!(sem("edit_file").path_arg, Some("path"));
        assert_eq!(sem("write_file").path_arg, Some("path"));
        // 写前检查的强度不同：改既有文件必须已读；覆盖才查存在性。
        assert_eq!(sem("edit_file").path_write, PathWrite::Edit);
        assert_eq!(sem("write_file").path_write, PathWrite::Overwrite);
        // 但都要预演（审批面板要展示 diff）。
        for name in ["edit_file", "write_file"] {
            assert!(
                sem(name).preview_before_approval,
                "{name} 的审批面板要展示 diff（preview_write 产出）"
            );
        }

        // 上传工具的目标在服务器上：声明 remote_path 为写路径，受保护路径判定
        // 才会对它生效。它不做「写前必须已读」（上传内容不是对远端文本的编辑），
        // 因此用 `Write` 而不是 `Overwrite`。
        #[cfg(any(desktop, target_os = "android"))]
        {
            assert_eq!(sem("upload_file").path_arg, Some("remote_path"));
            assert_eq!(sem("upload_file").path_write, PathWrite::Write);
            assert!(!sem("upload_file").preview_before_approval);
        }

        // 本机族接进同一套：本机读工具也必须声明 `path_arg`，否则
        // 「读过了」记不上账，本机编辑永远过不了写前检查；写 / 编辑与远端同名工具
        // 逐项同档（差别只在 dispatcher 越过 `target_exists` / `preview_write`
        // 问工具的「本机侧问题」）。
        #[cfg(any(desktop, target_os = "android"))]
        {
            assert_eq!(sem("local_read_file").path_arg, Some("path"));
            assert_eq!(sem("local_read_file").path_write, PathWrite::None);
            assert_eq!(sem("local_write_file").path_arg, Some("path"));
            assert_eq!(sem("local_write_file").path_write, PathWrite::Overwrite);
            assert_eq!(sem("local_edit_file").path_arg, Some("path"));
            assert_eq!(sem("local_edit_file").path_write, PathWrite::Edit);
            for name in ["local_edit_file", "local_write_file"] {
                assert!(
                    sem(name).preview_before_approval,
                    "{name} 的审批面板要展示本机预览（preview_write 产出）"
                );
            }
            assert!(
                sem("local_list_directory").path_arg.is_none(),
                "列目录不构成「读过这个文件」，不参与写前检查"
            );
        }

        // 所有文件修改类工具都走同一份预演声明。
        let previewing: Vec<&str> = builtin_tool_specs()
            .iter()
            .filter(|s| s.semantics.preview_before_approval)
            .map(|s| s.name)
            .collect();
        assert_eq!(
            previewing,
            if cfg!(any(desktop, target_os = "android")) {
                vec![
                    "write_file",
                    "edit_file",
                    "local_write_file",
                    "local_edit_file",
                ]
            } else {
                vec!["write_file", "edit_file"]
            },
            "预演清单必须恰好是文件修改族；多出别的工具说明这里没跟上"
        );

        // 其余工具不应误声明语义：随手写上 path_arg 会让它无端参与写前检查。
        let with_semantics: Vec<&str> = builtin_tool_specs()
            .iter()
            .filter(|s| {
                s.semantics.command_arg.is_some()
                    || s.semantics.path_arg.is_some()
                    || s.semantics.preview_before_approval
            })
            .map(|s| s.name)
            .collect();
        assert_eq!(
            with_semantics,
            if cfg!(any(desktop, target_os = "android")) {
                vec![
                    "bash",
                    "read_file",
                    "write_file",
                    "edit_file",
                    "upload_file",
                    "local_bash",
                    "local_read_file",
                    "local_write_file",
                    "local_edit_file",
                ]
            } else {
                vec!["bash", "read_file", "write_file", "edit_file"]
            }
        );
    }

    /// 提示词段声明的契约。
    ///
    /// 系统提示词的组装不再判断「有没有 web_search 工具」，而是问声明表：
    /// 「这次注册进来的工具里有谁需要提示词段」。所以这里既钉住归属，也验证
    /// 这条推导链真的通（声明 → 注册集合 → 派生出的段）。
    #[test]
    fn builtin_tool_prompt_sections_are_declared() {
        let declared: Vec<(&str, PromptSection)> = builtin_tool_specs()
            .iter()
            .filter_map(|spec| spec.prompt_section.map(|section| (spec.name, section)))
            .collect();
        assert_eq!(
            declared,
            vec![
                ("view_image", PromptSection::ViewImage),
                ("subagent", PromptSection::Subagent),
                ("web_search", PromptSection::WebSearch),
                ("http_get", PromptSection::HttpFetch),
            ],
            "带提示词段的工具集变了：请同步确认 templates/agent 下的模板仍对应"
        );

        // 开关全开时，从注册集合推导出的段应与声明一致 —— 验证推导链本身。
        let registry =
            ToolRegistry::build_mut_for_mode(ToolAudience::Main, &[], &all_switches_on());
        let derived: std::collections::BTreeSet<PromptSection> = registry
            .definitions()
            .iter()
            .filter_map(|def| prompt_section_of(&def.name))
            .collect();
        assert_eq!(
            derived,
            std::collections::BTreeSet::from([
                PromptSection::ViewImage,
                PromptSection::Subagent,
                PromptSection::WebSearch,
                PromptSection::HttpFetch,
            ]),
            "从注册集合推导出的提示词段与声明表不一致"
        );
    }

    /// 有本机环境的平台共用同一套本机工具和角色限制。
    #[test]
    fn local_tools_are_platform_and_role_gated() {
        let r = ToolRegistry::build_mut_for_mode(ToolAudience::Main, &[], &all_switches_on());
        for name in [
            "upload_file",
            "download_file",
            // 本机执行与文件工具：主 agent 拿不到（要本机子 agent 才拿得到），
            // 这里只核对「平台门控」——Android 的动态绑定另测。
            "local_bash",
            "local_read_file",
            "local_write_file",
            "local_edit_file",
            "local_list_directory",
            // 本机子 agent 的**派发入口**是主 agent 的工具（`MainOnly`），与本机
            // 工具族其余成员相反：具备本机能力时它必须在。
            "local_subagent",
        ] {
            #[cfg(any(desktop, target_os = "android"))]
            {
                if name == "local_subagent" {
                    assert!(
                        r.get(name).is_some(),
                        "本机子agent 派发入口应出现在主 agent 的 registry 里"
                    );
                } else if name.starts_with("local_") {
                    assert!(
                        r.get(name).is_none(),
                        "本机工具 {} 不该出现在主 agent 的 registry 里",
                        name
                    );
                } else {
                    assert!(r.get(name).is_some(), "具备本机能力时应注册 {}", name);
                }
            }
            #[cfg(not(any(desktop, target_os = "android")))]
            assert!(r.get(name).is_none(), "没有本机能力的平台不应注册 {}", name);
        }
    }

    #[cfg(target_os = "android")]
    #[test]
    fn android_keeps_remote_tools_without_a_ready_environment() {
        for audience in [
            ToolAudience::Main,
            ToolAudience::LocalSub,
            ToolAudience::Sub,
        ] {
            let mut registry = ToolRegistry::build_mut_for_mode(audience, &[], &all_switches_on());
            registry.bind_linux(None);
            for spec in super::BUILTIN_TOOLS_LOCAL {
                assert!(
                    registry.get(spec.name).is_none(),
                    "{} must require Linux",
                    spec.name
                );
            }
            if !matches!(audience, ToolAudience::LocalSub) {
                assert!(registry.get("bash").is_some());
            }
        }
    }

    /// `local_subagent` 的可达性契约：**只有主任务**拿得到 —— 远端子 agent 与本机
    /// 子 agent 都没有它（嵌套在工具集层面即不可能），移动端连声明都没有。
    #[test]
    fn local_subagent_is_main_only() {
        let on = all_switches_on();
        let build = |mode: RegistryMode, audience: ToolAudience| match mode {
            RegistryMode::Plan => ToolRegistry::build_for_plan_mode(audience, &[], &on),
            RegistryMode::Execute => ToolRegistry::build_mut_for_mode(audience, &[], &on),
        };
        for audience in [ToolAudience::Sub, ToolAudience::LocalSub] {
            for mode in [RegistryMode::Plan, RegistryMode::Execute] {
                assert!(
                    build(mode, audience).get("local_subagent").is_none(),
                    "{:?}/{:?} 不该有 local_subagent（禁止嵌套）",
                    mode,
                    audience
                );
            }
        }
        #[cfg(any(desktop, target_os = "android"))]
        for mode in [RegistryMode::Plan, RegistryMode::Execute] {
            assert!(
                build(mode, ToolAudience::Main)
                    .get("local_subagent")
                    .is_some(),
                "具备本机能力时，主 agent 的 {:?} 工具集应有 local_subagent（Plan 也能派发只读本机子 agent）",
                mode
            );
        }
        #[cfg(not(any(desktop, target_os = "android")))]
        assert!(
            build(RegistryMode::Execute, ToolAudience::Main)
                .get("local_subagent")
                .is_none(),
            "该平台没有本机子 agent 派发能力"
        );
    }

    /// 本机子 agent 的收窄清单必须**覆盖全部面向机器的工具**（除豁免名单
    /// `job_*`）：新增一个远端/双向工具、或新增一个声明了 `path_arg` / `command_arg`
    /// 的工具却忘了加进 [`LOCAL_SUB_EXCLUDED_TOOLS`]，它就会悄悄出现在本机子 agent
    /// 的工具集里 —— 在本机 ctx 上它要么注定失败（`connection_info` 查的是 SSH 会话，
    /// 而本机 ctx 的 `session_id` 是哨兵 `"local"`），要么把「路径/命令」解释到错的机器上。
    ///
    /// 判据：`side == Remote | Both`（**都**面向机器 —— 只查 `Remote` 会漏掉 `Both`
    /// 的 `upload_file` / `download_file`），**或**声明了参数语义
    /// （`path_arg` / `command_arg` 非空，参数指向的是某台机器的路径/命令）。
    /// `side == Local` 整体豁免：本机族（`local_*`）是这一侧的能力本体，它们声明的
    /// `command_arg` / `path_arg` 指的就是这台电脑，必须保留。
    ///
    /// **残余（静态判据看不出来的那一类）**：`ToolSide::App`、也没声明参数语义、却
    /// 需要真实 SSH 会话的工具 —— 目前唯一一个是 `connection_info`，靠清单里那条
    /// 手写条目挡住（见 [`LOCAL_SUB_EXCLUDED_TOOLS`] 里它的注释）。它骗得过声明表
    /// 是因为 `side` 只声明「作用在哪台机器」，表达不了「要拿现成会话去查」。
    #[test]
    fn local_sub_exclusions_cover_every_machine_facing_tool() {
        for spec in builtin_tool_specs() {
            // 本机族：这一侧的能力本体，语义里的路径/命令指的就是这台电脑。
            if spec.side == ToolSide::Local {
                continue;
            }
            // job_*：读的是 ctx.command_exec —— 本机 ctx 上挂的正是本机管理器。
            if LOCAL_SUB_REMOTE_SIDE_EXCEPTIONS.contains(&spec.name) {
                continue;
            }
            let machine_facing = matches!(spec.side, ToolSide::Remote | ToolSide::Both)
                || spec.semantics.command_arg.is_some()
                || spec.semantics.path_arg.is_some();
            if machine_facing {
                assert!(
                    LOCAL_SUB_EXCLUDED_TOOLS.contains(&spec.name),
                    "{} 面向机器（side={:?}, command_arg={:?}, path_arg={:?}），\
                     却没有被本机子 agent 的收窄清单剔除；\
                     新增这类工具时要同步 tools/mod.rs 的 LOCAL_SUB_EXCLUDED_TOOLS",
                    spec.name,
                    spec.side,
                    spec.semantics.command_arg,
                    spec.semantics.path_arg
                );
            }
        }
        // 清单里的每个名字都必须是真实存在的工具（防改名/删除后留下死条目，
        // 那会让收窄静默失效）。仅在编译了本机工具族的平台检查。
        #[cfg(any(desktop, target_os = "android"))]
        for name in LOCAL_SUB_EXCLUDED_TOOLS {
            assert!(
                builtin_tool_specs().iter().any(|s| s.name == *name),
                "收窄清单里的 {} 不在声明表里（改名了？）",
                name
            );
        }
        // 豁免名单只允许放真正读 ctx 执行器的作业工具。
        for name in LOCAL_SUB_REMOTE_SIDE_EXCEPTIONS {
            assert!(
                name.starts_with("job_"),
                "{} 不在 job_ 作业工具之列，豁免它需要先想清楚本机子 agent 为什么需要它",
                name
            );
        }
    }

    /// 本机工具的可达性契约：只有本机子 agent 拿得到，主 agent 与远端子 agent
    /// 都拿不到；只读的两个在 Plan 模式也在，写 / 编辑只在 Execute。
    #[test]
    fn local_tools_are_reachable_only_by_the_local_subagent() {
        let on = all_switches_on();
        let local_names = [
            "local_bash",
            "local_read_file",
            "local_write_file",
            "local_edit_file",
            "local_list_directory",
        ];
        // 主 agent 与远端子 agent 一律没有：本机能力只经本机子 agent 暴露。
        for audience in [ToolAudience::Main, ToolAudience::Sub] {
            for mode in [RegistryMode::Plan, RegistryMode::Execute] {
                let r = ToolRegistry::build_from_specs(mode, audience, &[], &on);
                for name in local_names {
                    assert!(
                        r.get(name).is_none(),
                        "本机工具 {} 不该出现在 {:?}/{:?} 的 registry 里",
                        name,
                        mode,
                        audience
                    );
                }
            }
        }

        #[cfg(any(desktop, target_os = "android"))]
        {
            let exec = ToolRegistry::build_mut_for_mode(ToolAudience::LocalSub, &[], &on);
            for name in local_names {
                assert!(exec.get(name).is_some(), "本机子 agent 应含 {}", name);
            }
            // 本机命令工具的预检与远端一致：缺 description 在弹审批之前就被拦下。
            assert!(
                exec.get("local_bash")
                    .expect("local_bash 已注册")
                    .validate_arguments(&serde_json::json!({"command": "ls"}))
                    .is_err(),
                "local_bash 应声明预检"
            );

            let plan = ToolRegistry::build_for_plan_mode(ToolAudience::LocalSub, &[], &on);
            for name in ["local_bash", "local_read_file", "local_list_directory"] {
                assert!(
                    plan.get(name).is_some(),
                    "Plan 模式应含只读的 {}（local_bash 也可能只用来读，声明为 ALL）",
                    name
                );
            }
            for name in ["local_write_file", "local_edit_file"] {
                assert!(
                    plan.get(name).is_none(),
                    "Plan 模式不应含 {}（写工具，声明为 EXECUTE）",
                    name
                );
            }
        }
    }

    #[test]
    fn tool_output_ok_builder() {
        let o = ToolOutput::ok("summary", "full output");
        assert!(o.success);
        assert_eq!(o.summary, "summary");
        assert_eq!(o.output, "full output");
        assert!(o.metadata.is_none());
    }

    #[test]
    fn tool_output_fail_builder() {
        let o = ToolOutput::fail("error summary", "error detail");
        assert!(!o.success);
        assert_eq!(o.summary, "error summary");
        assert_eq!(o.output, "error detail");
    }

    #[test]
    fn tool_output_with_metadata() {
        let meta = serde_json::json!({ "risk": "LowRisk", "was_timeout": true });
        let o = ToolOutput::ok("ok", "out").with_metadata(meta.clone());
        assert_eq!(o.metadata, Some(meta));
    }

    /// 转后台作业的收尾文案与 metadata 只此一份：`bash` 与 `local_bash` 都调这里。
    /// 曾经远端那条路径漏了整段处理，模型超时后只拿到半截输出、既不知道命令还在跑、
    /// 也没有 job_id 去收后续输出——所以这里把「输出尾部带说明」「metadata 带作业信息」
    /// 「调用方原有 metadata 不被吞掉」三件事一起钉住。
    #[test]
    fn detached_job_output_merges_job_metadata_with_the_callers() {
        let job = crate::command_exec::JobInfo {
            job_id: "local_job_7".to_string(),
            session_id: "s1".to_string(),
            task_id: None,
            owner_conversation_id: None,
            description: "编译".to_string(),
            command: "make".to_string(),
            status: crate::command_exec::JobStatus::Running,
            detail: None,
            started_at_millis: 0,
            finished_at_millis: None,
            total_output_bytes: 0,
        };
        let out = detached_job_output(
            &job,
            "$ make".to_string(),
            "compiling...\n".to_string(),
            120,
            serde_json::json!({ "disposition": "Allow" }),
        );

        assert!(out.success);
        assert_eq!(out.summary, "$ make");
        // 已收到的输出保留，说明追在后面。
        assert!(out.output.starts_with("compiling...\n"), "{}", out.output);
        assert!(
            out.output.contains("运行超过 120 秒仍未结束"),
            "{}",
            out.output
        );
        assert!(out.output.contains("没有被中断"), "{}", out.output);
        assert!(out.output.contains("local_job_7"), "{}", out.output);
        assert!(out.output.contains("job_output"), "{}", out.output);
        assert!(out.output.contains("job_kill"), "{}", out.output);

        let meta = out.metadata.expect("转后台必须带 metadata");
        assert_eq!(meta["job_id"], "local_job_7");
        assert_eq!(meta["status"], "running");
        assert_eq!(meta["description"], "编译");
        assert_eq!(meta["detached_on_timeout"], true);
        // 调用方原有的项（风险档位 / 多机归属）不能被作业信息顶掉。
        assert_eq!(meta["disposition"], "Allow");
    }

    /// 非字符串 / 空 metadata 也不能让转换丢作业信息（`attach_target` 可能直接返回
    /// 一个非对象值，或调用方给 None 语义的空值）。
    #[test]
    fn detached_job_output_tolerates_non_object_base_metadata() {
        let job = crate::command_exec::JobInfo {
            job_id: "job_1".to_string(),
            session_id: "s1".to_string(),
            task_id: None,
            owner_conversation_id: None,
            description: String::new(),
            command: "sleep 99".to_string(),
            status: crate::command_exec::JobStatus::Running,
            detail: None,
            started_at_millis: 0,
            finished_at_millis: None,
            total_output_bytes: 0,
        };
        for base in [serde_json::Value::Null, serde_json::json!("x")] {
            let out = detached_job_output(&job, "s".to_string(), String::new(), 1, base);
            assert_eq!(out.metadata.as_ref().unwrap()["job_id"], "job_1");
        }
    }

    #[test]
    fn registry_definitions_sorted_by_name() {
        let r = ToolRegistry::with_builtins();
        let names: Vec<_> = r.definitions().into_iter().map(|d| d.name).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted, "definitions must be sorted alphabetically");
    }

    #[test]
    fn registry_register_overwrites_by_name() {
        struct DummyTool;
        #[async_trait]
        impl AgentTool for DummyTool {
            fn name(&self) -> &str {
                "bash"
            }
            fn description(&self) -> &str {
                "dummy"
            }
            fn parameters_schema(&self) -> serde_json::Value {
                serde_json::json!({})
            }
            fn disposition(&self) -> Disposition {
                Disposition::Allow
            }
            async fn execute(
                &self,
                _: serde_json::Value,
                _: &ToolContext,
            ) -> Result<ToolOutput, AppError> {
                Ok(ToolOutput::ok("dummy", "dummy"))
            }
        }
        let mut r = ToolRegistry::with_builtins();
        let old_desc = r.get("bash").unwrap().description().to_string();
        r.register(Arc::new(DummyTool));
        assert_eq!(r.get("bash").unwrap().description(), "dummy");
        assert_ne!(old_desc, "dummy");
    }

    #[test]
    fn validate_arguments_defaults_to_passing_for_tools_that_do_not_opt_in() {
        // 预检是 **opt-in** 的：没实现它的工具（含插件工具、动态工具）行为必须零变化。
        // 这条同时是"别把预检越权扩大成全局参数校验"的护栏。
        let r = ToolRegistry::with_builtins();
        for name in [
            "read_file",
            "write_file",
            "search_files",
            "subagent",
            "job_kill",
        ] {
            let tool = r.get(name).unwrap_or_else(|| panic!("没有工具 {name}"));
            assert!(
                tool.validate_arguments(&serde_json::json!({})).is_ok(),
                "{name} 没声明预检，就该默认通过"
            );
        }
    }

    #[test]
    fn bash_opts_into_the_preflight() {
        let r = ToolRegistry::with_builtins();
        let bash = r.get("bash").expect("bash 已注册");
        assert!(
            bash.validate_arguments(&serde_json::json!({"command": "ls"}))
                .is_err(),
            "bash 应声明预检，缺 description 时在弹审批之前就被拦下"
        );
    }

    // ── Local handler registry tests (Task 2.4) ──

    /// A trivial LocalHandler that echoes back the `echo` field of its params.
    struct EchoHandler;
    #[async_trait]
    impl LocalHandler for EchoHandler {
        async fn call(
            &self,
            params: serde_json::Value,
            _ctx: &ToolContext,
        ) -> Result<serde_json::Value, AppError> {
            Ok(params)
        }
    }

    #[test]
    fn register_local_handler_then_lookup_succeeds() {
        let mut r = ToolRegistry::new();
        r.register_local_handler("echo", Arc::new(EchoHandler));
        assert!(r.get_local_handler("echo").is_some());
    }

    #[test]
    fn get_local_handler_returns_none_for_unregistered() {
        let r = ToolRegistry::new();
        assert!(r.get_local_handler("nope").is_none());
    }

    #[test]
    fn local_handlers_arc_snapshots_current_handlers() {
        let mut r = ToolRegistry::new();
        r.register_local_handler("echo", Arc::new(EchoHandler));
        let snapshot = r.local_handlers_arc();
        assert!(snapshot.contains_key("echo"));

        // Registering another handler after snapshot does not affect the snapshot
        // (it was cloned into a fresh Arc<HashMap>).
        r.register_local_handler("echo2", Arc::new(EchoHandler));
        assert!(!snapshot.contains_key("echo2"));
        assert!(r.local_handlers_arc().contains_key("echo2"));
    }
}
