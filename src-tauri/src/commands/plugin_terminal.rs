//! 可信终端界面发起一次请求。用户批准的是在 Rust 中已经固定的命令和连接，
//! 确认回包只能唤醒原请求，不能传入另一条命令或指定另一台机器。
use std::{collections::HashMap, time::Duration};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tauri::{ipc::Channel, State};
use tokio::sync::{oneshot, watch};
use uuid::Uuid;

use crate::{
    agent::{
        risk::{Disposition, SecurityPolicy},
        task::AgentMode,
        tool_dispatcher::decide_command,
    },
    command_exec::{CommandTicket, SubmitOutcome},
    config::AppSettings,
    error::AppError,
    plugins::PluginManager,
    AppState,
};

const OPERATION: &str = "terminal.execute";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TerminalCommand {
    id: String,
    revision: String,
    entry: String,
    session_id: String,
    request_id: String,
    command: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalReview {
    approval_id: String,
    host: String,
    port: u16,
    username: String,
    reason: String,
    disposition: Disposition,
}

#[derive(Default)]
pub struct TerminalApprovals(Mutex<HashMap<String, oneshot::Sender<()>>>);

struct Pending<'a> {
    id: String,
    owner: &'a TerminalApprovals,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.owner.0.lock().remove(&self.id);
    }
}

impl TerminalApprovals {
    fn register(&self) -> (Pending<'_>, oneshot::Receiver<()>) {
        let id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.0.lock().insert(id.clone(), tx);
        (Pending { id, owner: self }, rx)
    }

    fn approve(&self, id: &str) -> Result<(), AppError> {
        self.0
            .lock()
            .remove(id)
            .and_then(|tx| tx.send(()).ok())
            .ok_or_else(|| AppError::Cancelled("这次命令确认已经结束".into()))
    }
}

fn assess(command: &str, settings: &AppSettings) -> Result<(Disposition, String), AppError> {
    // 只接受可以在本次确认中原样呈现的文本。多行命令按整段展示、检查、下发。
    if command.trim().is_empty() || command.chars().any(|c| {
        (c.is_control() && !matches!(c, '\n' | '\t'))
            || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }) {
        return Err(AppError::Other("命令为空，或包含无法可靠展示的控制字符".into()));
    }
    let policy = SecurityPolicy::from_app_settings(settings);
    let decision = decide_command(
        command,
        &AgentMode::Agent,
        &settings.agent_mode_settings,
        Some(&policy),
    );
    if decision.disposition == Disposition::Deny {
        return Err(AppError::Other(format!(
            "命令未执行。{}",
            decision.reason_with_rule()
        )));
    }
    Ok((decision.disposition, decision.reason_with_rule()))
}

async fn wait_for_user(
    mut cancel: watch::Receiver<bool>,
    approval: oneshot::Receiver<()>,
) -> Result<(), AppError> {
    let cancelled = || AppError::Cancelled("已取消执行，命令未发送".into());
    if *cancel.borrow() {
        return Err(cancelled());
    }
    tokio::select! {
        biased;
        _ = cancel.changed() => Err(cancelled()),
        result = approval => result.map_err(|_| cancelled()),
        // WebView 被操作系统回收时可能来不及撤回，不能一直保留命令和批准入口。
        _ = tokio::time::sleep(Duration::from_secs(300)) => {
            Err(AppError::Other("确认已过期，命令未发送。请重新申请执行".into()))
        }
    }
}

fn status(outcome: SubmitOutcome) -> Result<String, AppError> {
    match outcome {
        SubmitOutcome::Completed { exit, .. } if exit.signal.is_some() => {
            Ok("命令收到终止信号".into())
        }
        SubmitOutcome::Completed { exit, .. } => Ok(match exit.code {
            Some(0) => "命令执行成功".into(),
            Some(code) => format!("命令执行结束，退出码为 {code}"),
            None => "命令通道已关闭，未收到退出码".into(),
        }),
        SubmitOutcome::TimedOut { .. } => Err(AppError::Ssh(
            "等待超时，已关闭命令通道。服务器上的进程可能仍在运行".into(),
        )),
        SubmitOutcome::Cancelled { .. } => Err(AppError::Cancelled(
            "已停止等待，服务器上的进程可能仍在运行".into(),
        )),
        SubmitOutcome::Failed { error } => Err(error),
    }
}

#[tauri::command]
pub async fn plugin_terminal_prepare(
    state: State<'_, AppState>,
    plugins: State<'_, PluginManager>,
    approvals: State<'_, TerminalApprovals>,
    request: TerminalCommand,
    review: Channel<TerminalReview>,
) -> Result<String, AppError> {
    let TerminalCommand {
        id,
        revision,
        entry,
        session_id,
        request_id,
        command,
    } = request;
    let permit = plugins
        .ui_host_request(
            id.clone(),
            revision.clone(),
            entry.clone(),
            OPERATION.into(),
            request_id,
        )
        .await?;
    let (disposition, reason) = assess(&command, &*state.settings.read().await)?;
    let (pending, rx) = approvals.register();
    let generation = {
        let conn = state
            .ssh_manager
            .get_connection(&session_id)
            .await
            .filter(|c| !c.headless)
            .ok_or_else(|| AppError::Ssh("终端已断开，请重新连接".into()))?;
        // 只送给宿主的确认面板，目标来自当前 SSH 握手；不接受插件自行传入地址。
        review
            .send(TerminalReview {
                approval_id: pending.id.clone(),
                host: conn.host.clone(),
                port: conn.port,
                username: conn.username.clone(),
                reason: reason.clone(),
                disposition,
            })
            .map_err(|_| AppError::Other("无法打开命令确认，请重新申请执行".into()))?;
        conn.generation
    };
    wait_for_user(permit.cancel_receiver(), rx).await?;
    drop(pending);
    plugins
        .check_ui_host(id, revision, entry, OPERATION.into())
        .await?;
    if assess(&command, &*state.settings.read().await)? != (disposition, reason) {
        return Err(AppError::Other("命令审批规则已更改，请重新申请执行".into()));
    }
    let ticket = CommandTicket::approved_terminal(session_id, command, generation);
    let outcome = state
        .command_exec
        .submit_opt_with_cancel(None, ticket, Some(permit.cancel_receiver()))
        .await;
    let result = status(outcome)?;
    permit.finish().await?;
    Ok(result)
}

#[tauri::command]
pub fn plugin_terminal_execute(
    approvals: State<'_, TerminalApprovals>,
    approval_id: String,
) -> Result<(), AppError> {
    approvals.approve(&approval_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::risk::CustomRiskRule;

    #[test]
    fn terminal_uses_saved_rules_and_preserves_the_reviewed_command() {
        let mut settings = AppSettings::default();
        assert!(assess("rm -rf /etc", &settings).is_err());
        assert!(assess("echo one\necho two", &settings).is_ok());
        for hidden in ["\0", "\u{1b}", "\r", "\u{202e}"] {
            assert!(assess(&format!("echo {hidden}abc"), &settings).is_err());
        }
        settings.custom_risk_rules.push(CustomRiskRule {
            id: "terminal-example".into(),
            name: "只读测试".into(),
            command: "demo-command".into(),
            arg_contains: String::new(),
            enabled: true,
            level: Disposition::Deny,
            message: "请先调整权限".into(),
        });
        assert!(assess("demo-command", &settings)
            .unwrap_err()
            .to_string()
            .contains("请先调整权限"));
        settings.custom_risk_rules.last_mut().unwrap().level = Disposition::ForceApproval;
        assert_eq!(
            assess("demo-command", &settings).unwrap().0,
            Disposition::ForceApproval
        );
    }

    #[tokio::test]
    async fn terminal_approval_is_single_use_and_cancellation_wins() {
        let approvals = TerminalApprovals::default();
        let (a, first) = approvals.register();
        let (b, second) = approvals.register();
        let (tx, rx) = watch::channel(false);
        assert!(approvals.approve("unknown").is_err());
        approvals.approve(&a.id).unwrap();
        assert!(approvals.approve(&a.id).is_err());
        wait_for_user(rx.clone(), first).await.unwrap();
        approvals.approve(&b.id).unwrap();
        tx.send(true).unwrap();
        assert!(wait_for_user(rx, second).await.is_err());
        let (pending, _unused) = approvals.register();
        let id = pending.id.clone();
        drop(pending);
        assert!(approvals.approve(&id).is_err());
        assert!(approvals.0.lock().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn terminal_approval_expires_when_the_webview_is_lost() {
        let approvals = TerminalApprovals::default();
        let (pending, approval) = approvals.register();
        let (_tx, cancel) = watch::channel(false);
        let started = tokio::time::Instant::now();
        let error = wait_for_user(cancel, approval).await.unwrap_err();
        assert!(error.to_string().contains("确认已过期"));
        assert!(started.elapsed() >= Duration::from_secs(300));
        let id = pending.id.clone();
        drop(pending);
        assert!(approvals.approve(&id).is_err());
        assert!(approvals.0.lock().is_empty());
    }
}
