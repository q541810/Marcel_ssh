//! `local_bash` — 在**用户自己的电脑**（运行 Marcel SSH 的这台机器）上执行 shell 命令。
//!
//! 与 [`super::bash`] 的关系：执行链路是同一条，实现也只有 [`super::bash::execute_shell`]
//! 这一份 —— 风险评估（dispatcher 按命令文本现算）→ `CommandTicket` → `ToolContext`
//! 上挂的命令执行管理器。两边在壳上的全部差异收在 [`super::bash::ShellSide`] 里
//! （本侧的措辞见 [`LocalBashTool::SIDE`]）：
//!
//! 1. **目标机器**：本工具的 ctx 挂的是 `AppState.local_command_exec`
//!    （`command_exec::LocalExecTransport`，本机子进程），`bash` 挂的是当前 SSH
//!    会话的管理器。所以这里不解析 `host`、不做 sudo 密码回填 —— 本机命令就是
//!    在这台电脑上起一个子进程（Windows PowerShell **5.1**：
//!    `powershell -NoProfile -NonInteractive -Command`；
//!    macOS / Linux `bash -lc` 登录 shell），没有任何远端语义。
//! 2. **措辞**：描述与超时文案说「本机 / 这台电脑」，指路本机的进程收尾手段。
//! 3. **闸门**：`ctx.local_side` 不是 `true`、或 ctx 上没挂本机执行器，一律失败（见
//!    [`LocalBashTool::execute`]）—— 本机工具被错误的 ctx 拿到时，`ctx.exec_ticket`
//!    会顺着 SSH 把命令打到服务器上，正是这个工具要避免的事。
//!
//! 本工具只在**本机子 agent** 的 registry 里出现（声明表 `ToolRoles::LocalSubOnly`）：
//! 外层主 agent 与远端子 agent 都拿不到它，本机能力只经本机子 agent 暴露给模型。
//!
//! 超时 / 取消的收尾语义与远端一字不差（见 `command_exec::local_transport` 顶部
//! 模块注释）：**只停止等待、关闭我们这侧的读端，绝不杀进程**。文案因此绝不能
//! 写成「已终止进程」——静默运行 / 重定向输出 / 被 detach 的命令会继续跑。

use async_trait::async_trait;
use serde_json::json;

use crate::agent::risk::Disposition;
use crate::agent::tools::{
    bash::{execute_shell, local_timeout_message, missing_required_argument, ShellSide},
    AgentTool, ToolContext, ToolOutput,
};
use crate::error::AppError;

pub struct LocalBashTool;

impl LocalBashTool {
    pub fn new() -> Self {
        Self
    }

    /// 本机侧的措辞。
    pub(super) const SIDE: ShellSide = ShellSide {
        tool_name: "local_bash",
        cancel_reason: "本机命令已取消",
        blocked_hint: "请改用更精确的目标路径重试，不要原样重发。",
        timeout_message: local_timeout_message,
        missing_command: "缺少必填参数 \"command\"：要在本机环境中执行的那条命令。补上后重新调用 local_bash。",
        missing_description: "缺少必填参数 \"description\"：用一句话说清这条命令在本机环境中做什么、为什么（5-10 字，例如「清理本机下载目录里的旧安装包」）。它会显示在用户看到的审批弹窗上，是用户判断这条命令的依据。补上后重新调用 local_bash。",
        logs_command: false,
    };
}

impl Default for LocalBashTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentTool for LocalBashTool {
    fn name(&self) -> &str {
        "local_bash"
    }

    fn command_host(&self) -> Option<super::CommandHost> {
        Some(super::CommandHost::Local)
    }

    #[cfg(target_os = "android")]
    fn description(&self) -> &str {
        "Run a Bash command in the Debian environment bound to the current task on this phone, starting in /root. Local command risk assessment and approval apply. Use run_in_background for long jobs. A foreground timeout promotes the same process to a background job. Manage it with job_output, job_kill or job_list instead of running the command again."
    }
    #[cfg(not(target_os = "android"))]
    fn description(&self) -> &str {
        "Execute a shell command on the user's own computer (this computer, where Marcel SSH \
         runs) — not on the remote server. \
         On Windows the command runs in Windows PowerShell 5.1 (`powershell \
         -NoProfile -NonInteractive -Command`), so use PowerShell syntax \
         (`Get-ChildItem`, `Remove-Item`, `Select-String`, ...) — and note 5.1 has NO \
         `&&` / `||` chaining operators: use `;` or separate calls instead. \
         On macOS/Linux it runs in the user's bash login shell (`bash -lc`): PATH and \
         environment match an interactive login, so use bash/POSIX syntax. \
         Returns combined stdout+stderr. Long output is truncated. \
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
         So never retry a timed-out command — manage its job instead. \
         Set `run_in_background: true` for long-running commands (builds, large \
         downloads, servers/daemons, ongoing tasks) to receive a `job_id` immediately \
         and manage it via `job_output`, `job_kill`, and `job_list`. \
         Only the local sub-agent can call this tool; paths and commands address this \
         computer (e.g. `C:\\Users\\you\\project`, `/Users/you/project`), never the server."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        let command = if cfg!(target_os = "android") {
            "Bash command to run in the local Debian environment."
        } else {
            "Shell command line to execute on this computer (Windows PowerShell 5.1 on Windows — no `&&`/`||`, use `;`; bash login shell on macOS/Linux)."
        };
        json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": command
                },
                "run_in_background": {
                    "type": "boolean",
                    "description": "Run in the background and return a job id immediately (collect with job_output, stop with job_kill). Defaults to false."
                },
                "description": {
                    "type": "string",
                    "description": "REQUIRED. What this command does in the local environment and why, 5-10 words, in the user's language — the same language you write replies in (Chinese-speaking user: 「清理本机下载目录里的旧安装包」; English-speaking user: 'Clean old installers from the local downloads folder'). Do not default to English just because this value lives in a tool call. The user judges the command from it on the approval dialog without reading shell syntax, so make both the action and its purpose concrete. When run_in_background is true it also becomes the job's description."
                },
                "timeout_ms": {
                    "type": "integer",
                    "description": "Optional foreground time limit in milliseconds (default: the user's setting). When it expires the still-running command is converted into a background job, not killed. Ignored when run_in_background is true."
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
        // ── 第一道：本机侧标记 ──
        // `ctx.exec_ticket` 在 `command_exec` 为 None 时回退到 SshManager，而在本机
        // subagent 之外构造出来的 ctx 挂的是**当前 SSH 会话**的管理器：那会把命令
        // 打到服务器上，而模型以为在操作本机。所以标记不对就当场失败，绝不执行。
        // 标记由本机子 agent 的 ctx 组装处置 true（见 `ToolContext::with_local_side`）。
        #[cfg(target_os = "android")]
        ctx.validate_local_linux()?;
        if !ctx.local_side {
            return Ok(ToolOutput::fail(
                "local_bash",
                "拒绝执行：当前工具上下文不是本机侧（local_bash 只能在用户这台电脑上跑，\
                 因为它不经过 SSH）。请改用 bash 在远端会话执行，或让本机子 agent 来做这件事。",
            ));
        }
        // 本机侧标记为真但没有本机执行器：宁可明确失败，也不要沿 SSH 打到服务器。
        if ctx.command_exec.is_none() {
            return Ok(ToolOutput::fail(
                "local_bash",
                "拒绝执行：本机命令执行器未配置（本机上下文缺少 local_command_exec）。\
                 此时执行会回退到 SSH，命令将落到错误的机器上。",
            ));
        }
        // 本机只有一个目标机器，没有多机语义：target_label 恒为 None。
        execute_shell(params, ctx, Self::SIDE, None).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_declares_command_and_description_as_required() {
        let schema = LocalBashTool::new().parameters_schema();
        let required = schema["required"].as_array().expect("required 必须是数组");
        let required: Vec<&str> = required.iter().filter_map(|v| v.as_str()).collect();
        assert!(required.contains(&"command"));
        assert!(
            required.contains(&"description"),
            "description 必须是必填：审批弹窗要靠它给用户一条判断依据"
        );
        assert!(schema["properties"]["description"].is_object());
        assert!(
            schema["properties"].get("host").is_none(),
            "本机只有一个目标机器，没有 host 语义"
        );
    }

    #[test]
    fn validate_arguments_rejects_missing_command_or_description() {
        let tool = LocalBashTool::new();
        for args in [
            serde_json::json!({"description": "看一眼本机磁盘"}),
            serde_json::json!({"command": "", "description": "看一眼本机磁盘"}),
            serde_json::json!({"command": "   ", "description": "看一眼本机磁盘"}),
            serde_json::json!({"command": 42, "description": "看一眼本机磁盘"}),
            serde_json::json!({"command": "ls"}),
            serde_json::json!({"command": "ls", "description": "   "}),
            serde_json::json!({"command": "ls", "description": 42}),
        ] {
            assert!(tool.validate_arguments(&args).is_err(), "{args} 应被拦下");
        }
        assert!(tool
            .validate_arguments(&serde_json::json!({
                "command": "Get-Process | Select-Object -First 5",
                "description": "看一眼本机跑着的进程",
            }))
            .is_ok());
    }

    /// 预检（弹审批之前）与执行兜底走的是同一个函数、同一份措辞；缺命令时说的话
    /// 就是本侧那句（指路 `local_bash`，不是 `bash`）。
    #[test]
    fn preflight_and_execute_agree_on_the_missing_argument_message() {
        let params = serde_json::json!({"command": "ls"});
        let from_preflight = LocalBashTool::new()
            .validate_arguments(&params)
            .unwrap_err();
        let from_helper =
            missing_required_argument(&params, LocalBashTool::SIDE).expect("应当判定为缺失");
        assert_eq!(from_preflight, from_helper);

        let params = serde_json::json!({"description": "看一眼磁盘"});
        assert_eq!(
            LocalBashTool::new()
                .validate_arguments(&params)
                .unwrap_err(),
            LocalBashTool::SIDE.missing_command
        );
    }

    /// 描述必须点明作用侧与 shell 形态：模型要能一眼看出这条命令跑在
    /// Windows PowerShell 5.1 还是 bash 登录 shell 上，以及 5.1 没有 `&&`。
    #[test]
    fn description_states_the_local_side_and_shell_semantics() {
        let desc = LocalBashTool::new().description().to_lowercase();
        assert!(
            desc.contains("user's own computer") || desc.contains("this computer"),
            "描述必须写明是本机"
        );
        assert!(
            desc.contains("windows powershell 5.1"),
            "Windows 侧要写明是 Windows PowerShell 5.1（产品决定只用 5.1）"
        );
        assert!(
            desc.contains("&&") && desc.contains("chaining"),
            "必须提醒 5.1 没有 && 链式操作符、让模型改用 ; 或分步"
        );
        assert!(
            desc.contains("bash -lc"),
            "macOS/Linux 侧要写明 bash 登录 shell"
        );
    }

    /// 超时文案只说「停止等待」，不许写成「已终止进程」；并指路本机收尾手段。
    #[test]
    fn timeout_message_never_claims_the_process_was_killed() {
        let msg = (LocalBashTool::SIDE.timeout_message)(30);
        assert!(msg.contains("已停止等待输出并关闭我们这侧的读端"));
        assert!(msg.contains("不保证已结束"));
        assert!(msg.contains("Get-Process") && msg.contains("Stop-Process -Id"));
        assert!(msg.contains("pgrep") && msg.contains("kill <pid>"));
        assert!(
            !msg.contains("已终止进程") && !msg.contains("已杀掉"),
            "超时/取消不得声称进程已结束：{msg}"
        );
    }

    /// 本侧没有那行命令日志——与合并前的行为一致（远端有）。
    #[test]
    fn local_side_does_not_log_the_command() {
        assert!(!LocalBashTool::SIDE.logs_command);
    }
}
