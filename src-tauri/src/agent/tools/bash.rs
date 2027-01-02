//! `bash` — run an arbitrary shell command on the remote server.
//!
//! Security:
//! - The [`RiskAssessor`] is consulted before execution and rejects destructive
//!   patterns regardless of agent mode.
//! - Higher-level confirmation/approval flow is implemented in
//!   `commands/agent.rs`, which wraps this tool with mode-aware policy.
//!
//! Sudo authentication is handled by command_exec's askpass bridge.
//!
//! Multi-host:
//! - Optional `host` param (only meaningful when multi-host control is enabled)
//!   resolves to a target machine's session and executes there; all execution
//!   still goes through the unified `command_exec` manager. When the target is
//!   the current session no fork happens; when it differs, a forked
//!   [`ToolContext`] (same event channel / task id / policy) is used.
//!
//! 与 [`super::local_bash`] 共用一份实现：两个工具的执行链路一模一样（风险评估兜底 →
//! `CommandTicket` → ctx 上挂的命令执行管理器），差别只有给模型和用户看的几句话，
//! 收在 [`ShellSide`] 里。`local_bash` 自己只留闸门和它的描述 / 参数表。

use async_trait::async_trait;
use serde_json::json;
use std::time::Duration;

use crate::agent::risk::{Disposition, RiskAssessor};
use crate::agent::tools::{AgentTool, ToolContext, ToolOutput};
use crate::error::AppError;

/// Maximum bytes of combined stdout+stderr returned to the LLM.
const MAX_OUTPUT_BYTES: usize = 8_000;

/// `bash`（远端）与 `local_bash`（本机）在工具壳上的全部差异。
///
/// 把差异收成数据、实现只留一份（[`execute_shell`]），就不会再出现「改了这处忘那处」
/// ——此前 `local_bash` 是整段抄的 `bash`，连注释都要靠人记得两边同步。
#[derive(Clone, Copy)]
pub(super) struct ShellSide {
    /// 工具名：出现在提示里，让模型知道该重新调用谁。
    pub tool_name: &'static str,
    /// 取消时记进作业台账的原因。
    pub cancel_reason: &'static str,
    /// 被风险评估直接拒绝时，提示末尾的那半句。
    pub blocked_hint: &'static str,
    /// 超时补充文案。远端关的是 SSH 通道、进程常因 SIGPIPE 退出；本机关的是我们这侧的读端，
    /// 没有 sshd 替用户回收进程——两边都不能写成「已终止进程」。
    pub timeout_message: fn(u64) -> String,
    /// 「缺 `command`」时给模型的话。
    pub missing_command: &'static str,
    /// 「缺 `description`」时给模型的话。
    pub missing_description: &'static str,
    /// 执行前是否打一行日志（档位 + 命令 + 是否后台）。本机此前就没有这行，保持不变。
    pub logs_command: bool,
}

/// 超时补充文案（远端）。
///
/// 措辞是纪律：只说「停止等待、关闭 SSH 通道」，绝不能说「已终止进程」——
/// 见 `command_exec` 的收尾语义。
fn remote_timeout_message(timeout_secs: u64) -> String {
    format!(
        "\n\n[命令超时（{} 秒）：已停止等待输出并关闭 SSH 通道，但远端进程不保证已终止——只有它之后还往 stdout/stderr 写东西时，才可能因管道断开（SIGPIPE）退出；静默运行、重定向了输出、被 nohup/setsid/& 脱离的命令会继续在服务器上运行。必要时用 ps/pgrep 确认并按需 kill 清理。]",
        timeout_secs
    )
}

/// 超时补充文案（本机）。
///
/// 单独提出来是为了可测：措辞是纪律 —— **只说「停止等待、关闭我们这侧的读端」，
/// 绝不能说「已终止进程」**（见 `command_exec::local_transport` 的收尾语义），
/// 并且必须指路本机的收尾手段（`Get-Process` / `Stop-Process -Id`；
/// `ps` / `pgrep` + `kill <pid>`），因为本机没有 sshd 替用户回收进程。
#[cfg(target_os = "android")]
pub(super) fn local_timeout_message(timeout_secs: u64) -> String {
    format!("\n\n[已等待 {timeout_secs} 秒，未确认本机 Debian 进程是否结束。请先检查进程和已有作业，再决定是否收尾。]")
}

#[cfg(not(target_os = "android"))]
pub(super) fn local_timeout_message(timeout_secs: u64) -> String {
    format!(
        "\n\n[命令超时（{} 秒）：已停止等待输出并关闭我们这侧的读端，但本机进程不保证已结束——只有它之后还往 stdout/stderr 写东西时，才可能因管道断开而退出；静默运行、重定向了输出、被 Start-Process / nohup / & 脱离的命令会继续在这台电脑上运行。要收尾就自己查了再结束：Windows 用 `Get-Process` 找到它、`Stop-Process -Id <pid>` 结束；macOS/Linux 用 `ps` / `pgrep` 找到它、`kill <pid>` 结束。]",
        timeout_secs
    )
}

/// 必填参数检查（`command` 与 `description`），两个命令工具共用，措辞按 `side`。
///
/// 提成一个函数，是为了让「弹审批之前」的预检（[`AgentTool::validate_arguments`]）与
/// 执行兜底说的是同一句话 —— 两处各写一份，改了这处忘那处，用户看到的提示就会对不上。
///
/// `command` 也必须在这里判：schema 声明的 required 是 `command` + `description`，
/// 而它过去只在执行主体里兜底 —— 于是「缺 command」的调用会被预检放行、
/// 照样弹一次审批，用户点完批准才看到参数错，正是预检要消除的那次往返。
///
/// `description` 为什么必填：审批弹窗要把它显示在命令上方，让用户不用读 shell 语法
/// 就能判断这条命令在干什么。缺了它，那道审批就只剩一串命令本身。
pub(super) fn missing_required_argument(
    params: &serde_json::Value,
    side: ShellSide,
) -> Option<String> {
    match params.get("command").and_then(|v| v.as_str()) {
        Some(text) if !text.trim().is_empty() => {}
        _ => return Some(side.missing_command.to_string()),
    }
    match params.get("description").and_then(|v| v.as_str()) {
        Some(text) if !text.trim().is_empty() => None,
        // 区分"没给"和"给了空白"对模型没用，提示里一并说清就行
        _ => Some(side.missing_description.to_string()),
    }
}

/// 两个命令工具共用的执行主体。
///
/// `ctx` 决定命令落在哪台机器上（远端挂 SSH 会话的管理器，本机挂 `local_command_exec`；
/// 多机换机时由 [`BashTool::execute`] 传入 fork 后的上下文）。`target_label` = 多机换机时
/// 目标机器的可读名，附加到结果 metadata 供前端卡片展示归属；本机没有多机语义，传 `None`。
pub(super) async fn execute_shell(
    params: serde_json::Value,
    ctx: &ToolContext,
    side: ShellSide,
    target_label: Option<&str>,
) -> Result<ToolOutput, AppError> {
    // 必填参数（`command` + `description`）。正常情况下 dispatcher 的预检已经在
    // 弹审批之前拦下了，走到这里说明工具被别的路径直接调起来（多机换机、测试等）
    // ——兜底要给出和预检**同一句话**（判据只有 `missing_required_argument` 一处，
    // 它已经保证 command 是非空白字符串与空命令的情形）。
    if let Some(message) = missing_required_argument(&params, side) {
        return Err(AppError::Agent(message));
    }

    let command = params
        .get("command")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AppError::Agent(side.missing_command.to_string()))?
        .trim();

    let run_in_background = params
        .get("run_in_background")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let description = params
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();

    let timeout_ms = params.get("timeout_ms").and_then(|v| v.as_u64());

    // 多机归属：target_label 非空时附加到结果 metadata（前端卡片 badge）。
    let attach_target = |meta: serde_json::Value| -> serde_json::Value {
        match target_label {
            Some(label) => {
                let mut m = meta.as_object().cloned().unwrap_or_default();
                m.insert("targetHostLabel".to_string(), json!(label));
                serde_json::Value::Object(m)
            }
            None => meta,
        }
    };

    // 执行前的风险评估 —— **兜底的那一道**。
    //
    // 权威判定在 `tool_dispatcher::decide_command`：它拿着同一个策略、调同一个
    // `assess_command`，所以两边不可能得出不同结论，正常情况下这里根本不会命中。
    // 保留它是因为 dispatcher 依赖 `ToolSemantics` 声明去取命令文本 —— 万一哪天
    // 声明丢了、或者工具被别的路径直接调起来，这里也得拦住。安全闸门要往
    // 「不放行」的方向倒；本机侧更是打在**用户自己的电脑**上。
    let assessor = RiskAssessor::from_optional(ctx.policy.as_deref());
    let assessment = assessor.assess_command(command);
    if assessment.disposition == Disposition::Deny {
        let reason = assessment
            .reason
            .clone()
            .unwrap_or_else(|| "判定为灾难性操作".to_string());
        return Ok(ToolOutput::fail(
            format!("$ {}", command),
            format!("BLOCKED: 命令未执行 —— {}。\n{}", reason, side.blocked_hint),
        )
        .with_metadata(attach_target(json!({
            "blocked": true,
            "reason": reason,
        }))));
    }

    if side.logs_command {
        log::info!(
            "{}: disposition={:?} cmd={} bg={}",
            side.tool_name,
            assessment.disposition,
            command,
            run_in_background
        );
    }

    if run_in_background {
        // 后台作业走统一命令执行体系：立即返回 job_id，输出沉淀进
        // 作业缓冲（环形 + 溢出文件），经 job_output / job_kill /
        // job_list 消费（本机 ctx 上挂的就是本机管理器，所以这三个工具天然管到本机作业）。
        // 取消注册 / 断连级联 / 执行记录与前台共用。
        let mut ticket = crate::command_exec::CommandTicket::new(
            &ctx.session_id,
            command,
            crate::command_exec::CommandSource::Agent,
        )
        .display_as(command);
        if let Some(task_id) = &ctx.task_id {
            ticket = ticket.cancellable(task_id, side.cancel_reason);
        }
        // 归属对话：作业台账与访问围栏的键，跨应用重启仍然有效
        // （子 agent 派发的作业记在派它的父对话名下）。
        if let Some(owner) = &ctx.owner_conversation_id {
            ticket = ticket.owned_by(owner);
        }
        let job_info = ctx
            .submit_background(ticket, Some(description.clone()))
            .await?;

        let summary = format!("$ {} (Job ID: {})", command, job_info.job_id);
        let output = format!(
            "Command started in background.\nJob ID: {}\nStatus: {}\n\
             Read its output with `job_output(job_id=\"{}\")` — each call only returns output \
             you have not been given yet. Add `wait=true` to block until the job settles or the \
             wait times out (6 minutes per call by default), only when your next step depends on \
             its result. Stop it with `job_kill(job_id=\"{}\")`.",
            job_info.job_id, job_info.status, job_info.job_id, job_info.job_id
        );

        return Ok(
            ToolOutput::ok(summary, output).with_metadata(attach_target(json!({
                "job_id": job_info.job_id,
                "status": job_info.status.to_string(),
                "description": job_info.description,
                "run_in_background": true,
            }))),
        );
    }

    let timeout_secs = timeout_ms.map(|ms| (ms / 1000).max(1)).unwrap_or_else(|| {
        ctx.policy
            .as_ref()
            .map(|p| p.command_timeout_secs)
            .unwrap_or(180)
    });
    let timeout = Duration::from_secs(timeout_secs);

    let mut ticket = crate::command_exec::CommandTicket::new(
        &ctx.session_id,
        command,
        crate::command_exec::CommandSource::Agent,
    )
    .display_as(command)
    .detachable_preview(MAX_OUTPUT_BYTES)
    .timeout(timeout);
    if let Some(task_id) = &ctx.task_id {
        ticket = ticket.cancellable(task_id, side.cancel_reason);
    }
    // 归属对话：命令超时转成后台作业时，作业台账与访问围栏要靠它认主。
    if let Some(owner) = &ctx.owner_conversation_id {
        ticket = ticket.owned_by(owner);
    }
    if let (Some(tool_call_id), Some(event_name)) = (&ctx.tool_call_id, &ctx.event_name) {
        ticket = ticket.streaming(event_name, tool_call_id);
    }
    // 超时不掐断：到点还没结束就把同一个进程原地转成后台作业（见 `exec_ticket`）。
    let exec_result = ctx.exec_ticket(ticket, Some(description.clone())).await;

    match exec_result {
        Ok(shaped) => {
            let mut truncated = shaped.output;
            // 退出事实紧跟在输出后面：模型必须能直接看出命令成功没有
            // （`grep -q`、`test -f` 成功时本来就没有输出）。成功不贴标记。
            if shaped.exit.is_known() && !shaped.exit.is_success() {
                if !truncated.is_empty() && !truncated.ends_with('\n') {
                    truncated.push('\n');
                }
                truncated.push_str(&format!("[{}]", shaped.exit.describe()));
            }
            // 软超时到点还在跑：进程没被掐断，原地转成了后台作业。必须把作业交给
            // 模型，否则它只看到半截输出——既不知道命令还在跑，也没有 job_id 去
            // 收后续输出。
            if let Some(job) = &shaped.detached {
                return Ok(super::detached_job_output(
                    job,
                    format!("$ {}", command),
                    truncated,
                    timeout_secs,
                    attach_target(json!({
                        "disposition": assessment.disposition.label(),
                        "was_timeout": false,
                    })),
                ));
            }
            if shaped.was_timeout {
                truncated.push_str(&(side.timeout_message)(timeout_secs));
            }
            Ok(
                ToolOutput::ok(format!("$ {}", command), truncated).with_metadata(attach_target(
                    json!({
                        "disposition": assessment.disposition.label(),
                        "was_timeout": shaped.was_timeout,
                        "exit_code": shaped.exit.code,
                        "exit_signal": shaped.exit.signal,
                    }),
                )),
            )
        }
        Err(e) => Ok(ToolOutput::fail(
            format!("$ {}", command),
            format!("execution failed: {}", e),
        )
        .with_metadata(attach_target(json!({ "failed": true })))),
    }
}

pub struct BashTool;

impl BashTool {
    pub fn new() -> Self {
        Self
    }

    /// 远端侧的措辞。
    const SIDE: ShellSide = ShellSide {
        tool_name: "bash",
        cancel_reason: "Agent 命令已取消",
        blocked_hint: "请改用更精确的目标路径重试。",
        timeout_message: remote_timeout_message,
        missing_command: "缺少必填参数 \"command\"：要执行的那条 shell 命令。补上后重新调用 bash。",
        missing_description: "缺少必填参数 \"description\"：用一句话说清这条命令在做什么、为什么（5-10 字，例如「重启 nginx 以加载新配置」）。它会显示在用户看到的审批弹窗上，是用户判断这条命令的依据。补上后重新调用 bash。",
        logs_command: true,
    };
}

impl Default for BashTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentTool for BashTool {
    fn name(&self) -> &str {
        "bash"
    }

    fn command_host(&self) -> Option<super::CommandHost> {
        Some(super::CommandHost::Remote)
    }

    fn task_directory_input(&self) -> Option<super::TaskDirectoryInput> {
        Some(super::TaskDirectoryInput::Command)
    }

    fn description(&self) -> &str {
        "Execute a shell command on the remote server via the user's login shell \
         (usually bash). Returns combined stdout+stderr. Long output is truncated. \
         A failed command appends a machine-readable marker (`[exit code: N]`, \
         `[signal: KILL]`); exit code 0 adds nothing — when output is empty and no \
         marker appears, the command succeeded. \
         The command is statically analyzed by a risk assessment before execution: \
         catastrophic patterns (e.g. `rm -rf /`, mkfs/dd/wipefs onto a real block \
         device, or forms the analyzer cannot parse such as `$( )`/backticks) are \
         rejected outright; system-level writes and protected-path writes instead \
         require the user's approval (including in Auto mode). The foreground time \
         limit is configured by the user (default 120s) and is NOT a kill switch: a \
         command still running when it expires keeps running as the same process, \
         converted into a background job (the result ends with its `job_id`; read more \
         with `job_output`, stop with `job_kill`; you are notified when it finishes). \
         So never retry a timed-out command — manage its job instead.\n\
         Set `run_in_background: true` for long-running commands (compilations, \
         large downloads, servers/daemons, ongoing tasks) to receive a `job_id` \
         immediately and manage it via `job_output`, `job_kill`, and `job_list`.\n\
         Multi-host: you may pass an optional `host` (the current machine or a \
         machine from the selected set, by its readable name) to run the command \
         on that machine instead of the current one. Desktop only."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "Shell command line to execute (run via the user's login shell)."
                },
                "run_in_background": {
                    "type": "boolean",
                    "description": "Run in the background and return a job id immediately (collect with job_output, stop with job_kill). Defaults to false."
                },
                "description": {
                    "type": "string",
                    "description": "REQUIRED. What this command does and why, 5-10 words, in the user's language — the same language you write replies in (Chinese-speaking user: 「重启 nginx 以加载新配置」; English-speaking user: 'Restart nginx to pick up the new config'). Do not default to English just because this value lives in a tool call. The user judges the command from it on the approval dialog without reading shell syntax, so make both the action and its purpose concrete. When run_in_background is true it also becomes the job's description."
                },
                "timeout_ms": {
                    "type": "integer",
                    "description": "Optional foreground time limit in milliseconds (default: the user's setting). When it expires the still-running command is converted into a background job, not killed. Ignored when run_in_background is true."
                },
                "host": {
                    "type": "string",
                    "description": format!("Optional. Target machine's readable name: the current machine or one from the multi-host selected set (e.g. 'web-prod-01'). When omitted, runs on the current session's machine. Desktop only; on mobile passing host returns an error. {}", super::HOST_MATCH_RULE)
                }
            },
            "required": ["command", "description"]
        })
    }

    fn validate_arguments(&self, params: &serde_json::Value) -> Result<(), String> {
        match missing_required_argument(params, Self::SIDE) {
            Some(message) => Err(message),
            None => Ok(()),
        }
    }

    fn disposition(&self) -> Disposition {
        // 命令类工具的真实档位由命令文本决定（dispatcher 按文本现算，再与这里取严）。
        // 所以这条声明是**下限**，不是"现算会覆盖它"的占位：命令文本拿不到时（语义
        // 声明丢了、或工具被别的路径直接调起来）至少还得有人点头 —— 兜底要往
        // 「不放行」的方向倒。详见 `tool_dispatcher::resolve_disposition`。
        Disposition::Approval
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, AppError> {
        // ── 多机操控：host 参数 → 目标机器会话 ──
        // 门控语义：host 非空 → 解析目标（集合内或当前机，见 multi_host 模块）；
        // 解析失败/不在集合 → 明确错误，绝不落回当前会话执行（防止模型以为
        // 在 A 却打在 B）。
        if let Some(host) = crate::multi_host::optional_host(&params) {
            // 当前 ctx 的 session_id 由任务绑定，换机需要 task_id 记账。
            let task_id = ctx.task_id.clone().unwrap_or_default();
            if task_id.is_empty() {
                return Ok(ToolOutput::fail(
                    "bash",
                    "多机执行需要任务上下文（缺少 task_id）",
                ));
            }
            let resolved = crate::multi_host::resolve_target_checked(
                &ctx.app_handle,
                &host,
                &task_id,
                &ctx.session_id,
                |id, current| ctx.check_task_target(id, current),
            )
            .await?;
            // 审批期间可能重命名或重新连接；不能让带当前机目录的命令换机执行。
            ctx.verify_task_target(&resolved).await?;
            let target_label = resolved.host_label.clone();
            if resolved.session_id == ctx.session_id {
                // 目标就是当前会话：无需 fork，直接执行（host_label 附到结果）。
                return execute_shell(params, ctx, Self::SIDE, Some(&target_label)).await;
            }
            let target_ctx = ctx.fork_for(&resolved.session_id);
            return execute_shell(params, &target_ctx, Self::SIDE, Some(&target_label)).await;
        }
        execute_shell(params, ctx, Self::SIDE, None).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── 必填参数：命令说明（会被审批弹窗显示给用户） ──

    #[test]
    fn schema_declares_description_as_required() {
        let schema = BashTool::new().parameters_schema();
        let required = schema["required"].as_array().expect("required 必须是数组");
        let required: Vec<&str> = required.iter().filter_map(|v| v.as_str()).collect();
        assert!(required.contains(&"command"));
        assert!(
            required.contains(&"description"),
            "description 必须是必填：审批弹窗要靠它给用户一条判断依据，缺了就没得看"
        );
        assert!(schema["properties"]["description"].is_object());
    }

    #[test]
    fn validate_arguments_rejects_missing_or_blank_description() {
        let tool = BashTool::new();
        for args in [
            serde_json::json!({"command": "ls"}),
            serde_json::json!({"command": "ls", "description": ""}),
            serde_json::json!({"command": "ls", "description": "   "}),
            serde_json::json!({"command": "ls", "description": 42}),
        ] {
            let err = tool
                .validate_arguments(&args)
                .expect_err("缺说明必须被拦下");
            assert!(
                err.contains("description"),
                "提示里要点名缺的是哪个参数：{err}"
            );
        }
    }

    #[test]
    fn validate_arguments_rejects_missing_or_blank_command() {
        let tool = BashTool::new();
        for args in [
            serde_json::json!({"description": "看一眼磁盘"}),
            serde_json::json!({"command": "", "description": "看一眼磁盘"}),
            serde_json::json!({"command": "   ", "description": "看一眼磁盘"}),
            serde_json::json!({"command": 42, "description": "看一眼磁盘"}),
            // 数组/对象形状：`as_str` 取不到，与"没给"同一条路径
            serde_json::json!({"command": ["ls"], "description": "看一眼磁盘"}),
        ] {
            let err = tool
                .validate_arguments(&args)
                .expect_err("缺命令必须被拦下（否则会先弹审批、点完才报参数错）");
            assert!(err.contains("command"), "提示里要点名缺的是哪个参数：{err}");
        }
    }

    #[test]
    fn validate_arguments_accepts_a_real_description() {
        let tool = BashTool::new();
        assert!(tool
            .validate_arguments(&serde_json::json!({
                "command": "systemctl restart nginx",
                "description": "重启 nginx 以加载新配置",
            }))
            .is_ok());
    }

    /// 预检（弹审批之前）与执行兜底走的是同一个函数、同一份措辞：两边各写一份的话，
    /// 用户看到的提示会分叉。
    #[test]
    fn preflight_and_execute_share_one_message() {
        let params = serde_json::json!({"command": "ls"});
        let from_preflight = BashTool::new().validate_arguments(&params).unwrap_err();
        let from_execute =
            missing_required_argument(&params, BashTool::SIDE).expect("应当判定为缺失");
        assert_eq!(from_preflight, from_execute);

        let params = serde_json::json!({"description": "看一眼磁盘"});
        assert_eq!(
            BashTool::new().validate_arguments(&params).unwrap_err(),
            BashTool::SIDE.missing_command
        );
    }

    /// 两边的提示各指各的工具名：模型照着提示重新调用时不能调错。
    #[test]
    fn each_side_points_the_model_at_its_own_tool() {
        let missing_command = serde_json::json!({"description": "看一眼磁盘"});
        let missing_description = serde_json::json!({"command": "ls"});
        for side in [
            BashTool::SIDE,
            super::super::local_bash::LocalBashTool::SIDE,
        ] {
            let command_hint = missing_required_argument(&missing_command, side).unwrap();
            let description_hint = missing_required_argument(&missing_description, side).unwrap();
            assert!(
                command_hint.contains(side.tool_name) && description_hint.contains(side.tool_name),
                "{} 的提示要点名自己：{command_hint} / {description_hint}",
                side.tool_name
            );
        }
    }

    /// 超时文案只说「停止等待」，不许写成「已终止进程」；远端要交代 SSH 通道与 SIGPIPE。
    #[test]
    fn remote_timeout_message_never_claims_the_process_was_killed() {
        let msg = remote_timeout_message(30);
        assert!(msg.contains("已停止等待输出并关闭 SSH 通道"));
        assert!(msg.contains("不保证已终止"));
        assert!(msg.contains("SIGPIPE") && msg.contains("pgrep"));
        assert!(
            !msg.contains("已终止进程") && !msg.contains("已杀掉"),
            "超时/取消不得声称进程已结束：{msg}"
        );
    }
}
