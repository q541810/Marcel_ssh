//! sudo askpass bridge. A separate SSH channel carries requests and each reply
//! has its own stdin channel. The original script runs once; its stdin is intact.

use std::{collections::HashSet, sync::Arc, time::Duration};

use russh::{Channel, ChannelMsg};
use tauri::{AppHandle, Manager};
use tokio::sync::watch;
use zeroize::Zeroizing;

use super::{
    executor::{self, ExecOutcome, OutputSink},
    CredentialDetail,
    ticket::{CancelReason, CommandSource, CommandTicket},
};
use crate::{
    config::keychain::{self, SecretSlot},
    error::AppError,
    ssh::connection::{SshConnection, SshManager},
    utf8_carry::Utf8Carry,
};

type SshChannel = Channel<russh::client::Msg>;

/// Dropping a russh Channel does not send EOF. Cancellation must release cat's
/// stdin even when it interrupts the password request future between awaits.
struct ReplyChannel(Option<SshChannel>);

impl Drop for ReplyChannel {
    fn drop(&mut self) {
        if let Some(channel) = self.0.take() {
            tokio::spawn(async move {
                let _ = tokio::time::timeout(Duration::from_secs(2), async {
                    let _ = channel.eof().await;
                    let _ = channel.close().await;
                })
                .await;
            });
        }
    }
}

pub(crate) fn needed(ticket: &CommandTicket) -> bool {
    super::sudo_script::prepare(&ticket.command, None).0
}

fn remote_error(error: impl std::fmt::Display) -> AppError {
    AppError::Ssh(format!("sudo 密码通道失败：{error}"))
}

/// 密钥链里 `sudo:{连接 id}` 的值：密码 + 它属于哪台机器的哪个账户。
///
/// 带目标三元组是为了：用户改了连接的地址 / 端口 / 用户名之后，旧机器的密码
/// 绝不会被拿去试新机器；换了 sudo 用户（targetpw 之类）也不会拿错人的密码。
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct StoredSudo {
    host: String,
    port: u16,
    username: String,
    password: String,
}

fn sudo_slot(conn: &SshConnection) -> Option<SecretSlot> {
    conn.connection_id.clone().map(SecretSlot::SudoPassword)
}

/// 取这条连接、这个账户已保存的 sudo 密码；目标或账户对不上就当没有。
fn stored_password(conn: &SshConnection, username: &str) -> Option<Zeroizing<String>> {
    stored_password_with(conn, username, |slot| keychain::get(slot).ok().flatten())
}

fn stored_password_with(
    conn: &SshConnection,
    username: &str,
    read: impl FnOnce(&SecretSlot) -> Option<String>,
) -> Option<Zeroizing<String>> {
    let raw = read(&sudo_slot(conn)?)?;
    let saved: StoredSudo = serde_json::from_str(&raw).ok()?;
    matches_target(&saved, &conn.host, conn.port, username).then(|| Zeroizing::new(saved.password))
}

/// 已经拿到的密码优先保留；只有缓存和专用 sudo 密码都没有时才借登录密码。
/// 借来的密码仍只在当前连接内存中，不复制进 sudo 密钥链。
fn with_login_fallback(
    password: Option<Zeroizing<String>>,
    conn: &SshConnection,
    username: &str,
) -> Option<Zeroizing<String>> {
    password.or_else(|| {
        (username == conn.username)
            .then(|| conn.login_password.clone())
            .flatten()
    })
}

/// 存下来的这份是不是「这台机器、这个账户」的密码。
fn matches_target(saved: &StoredSudo, host: &str, port: u16, username: &str) -> bool {
    saved.host == host && saved.port == port && saved.username == username
}

/// 被拒时该不该把密钥链里那份删掉：只有它属于这个账户（或已无法解析）才删。
fn should_clear_stored(raw: &str, username: &str) -> bool {
    match serde_json::from_str::<StoredSudo>(raw) {
        Ok(saved) => saved.username == username,
        Err(_) => true,
    }
}

/// 记住用户亲手输入的 sudo 密码。存不下只记日志：这一条命令已经能跑，不该因此失败。
fn remember_password(conn: &SshConnection, username: &str, password: &Zeroizing<String>) {
    let Some(slot) = sudo_slot(conn) else {
        return;
    };
    let saved = StoredSudo {
        host: conn.host.clone(),
        port: conn.port,
        username: username.to_string(),
        password: password.to_string(),
    };
    match serde_json::to_string(&saved) {
        Ok(raw) => {
            if let Err(error) = keychain::set(&slot, &raw) {
                log::warn!("保存 sudo 密码到密钥链失败：{}", error);
            }
        }
        Err(error) => log::warn!("序列化 sudo 密码失败：{}", error),
    }
}

/// 密码被服务器拒了：把这一份从密钥链里删掉，否则下次会重放同一个错密码。
/// 存的要是别的账户的密码（这台机器配了 targetpw），不动它。
fn forget_password(conn: &SshConnection, username: &str) {
    let Some(slot) = sudo_slot(conn) else {
        return;
    };
    let raw = match keychain::get(&slot) {
        Ok(Some(raw)) => raw,
        _ => return,
    };
    if !should_clear_stored(&raw, username) {
        return;
    }
    if let Err(error) = keychain::delete(&slot) {
        log::warn!("清除已保存的 sudo 密码失败：{}", error);
    }
}

async fn open(conn: &SshConnection) -> Result<SshChannel, AppError> {
    conn.handle
        .lock()
        .await
        .channel_open_session()
        .await
        .map_err(remote_error)
}

fn wrapped_command(command: &str, dir: &str) -> String {
    let (_, command) = super::sudo_script::prepare(command, Some(dir));
    let script = format!(
        "PATH={dir}:\"$PATH\"; SUDO_ASKPASS={askpass}; export PATH SUDO_ASKPASS; exec \"${{SHELL:-/bin/sh}}\" -c {command}",
        dir = shell_words::quote(dir), askpass = shell_words::quote(&format!("{dir}/askpass")),
        command = shell_words::quote(&command),
    );
    format!("sh -c {}", shell_words::quote(&script))
}

pub(crate) async fn run<O: OutputSink>(
    ssh: &SshManager,
    ticket: &CommandTicket,
    app: Option<&AppHandle>,
    output: O,
    cancel: Option<&watch::Receiver<CancelReason>>,
) -> Result<ExecOutcome<O::Output>, AppError> {
    let conn = ssh
        .get_connection(&ticket.session_id)
        .await
        .ok_or_else(|| AppError::Ssh("SSH 连接已断开".into()))?;
    if let (Some(app), Some(id)) = (app, &conn.connection_id) {
        let state = app.state::<crate::AppState>();
        let is_windows = state
            .connection_store
            .read()
            .await
            .get_by_id(id)
            .is_some_and(|c| {
                c.remote_platform == Some(crate::config::connections::RemotePlatform::Windows)
            });
        if is_windows {
            let streaming = ticket
                .streaming
                .as_ref()
                .map(|s| (app, s.event_name.as_str(), s.stream_id.as_str()));
            return executor::run_raw(
                ssh,
                &ticket.session_id,
                &ticket.command,
                ticket.timeout,
                streaming,
                output,
                cancel,
            )
            .await;
        }
    }
    let dir = format!("/tmp/marcel-sudo-{}", uuid::Uuid::new_v4().simple());
    let bridge = include_str!("sudo_bridge.sh").replace("\r\n", "\n");
    let bootstrap = format!(
        "sh -c {} marcel {}",
        shell_words::quote(&bridge),
        shell_words::quote(&dir)
    );
    let mut control = open(&conn).await?;
    if let Some(reason) = executor::send_exec(&mut control, &bootstrap, cancel)
        .await
        .map_err(remote_error)?
    {
        return Ok(ExecOutcome::Cancelled { reason });
    }
    let ready = tokio::select! {
        biased;
        reason = executor::wait_cancel(cancel) => {
            executor::graceful_close(&mut control).await;
            return Ok(ExecOutcome::Cancelled { reason });
        }
        ready = tokio::time::timeout(Duration::from_secs(15), read_ready(&mut control)) => ready,
    };
    let dir = match ready {
        Ok(Ok(dir)) => dir,
        other => {
            let _ = control.eof().await;
            let _ = control.close().await;
            return Err(match other {
                Ok(Err(error)) => error,
                _ => remote_error("初始化超时，原命令尚未执行"),
            });
        }
    };
    let command = wrapped_command(&ticket.command, &dir);
    let mut channel = match open(&conn).await {
        Ok(channel) => channel,
        Err(error) => {
            let _ = control.eof().await;
            let _ = control.close().await;
            return Err(error);
        }
    };
    match executor::send_exec(&mut channel, &command, cancel).await {
        Ok(None) => {}
        Ok(Some(reason)) => {
            executor::graceful_close(&mut control).await;
            return Ok(ExecOutcome::Cancelled { reason });
        }
        Err(error) => {
            let _ = control.eof().await;
            let _ = control.close().await;
            return Err(remote_error(error));
        }
    }
    let (stop_tx, stop_rx) = watch::channel(false);
    let worker = {
        let conn = conn.clone();
        let ssh = ssh.clone();
        let ticket = ticket.clone();
        let app = app.cloned();
        tokio::spawn(async move {
            let mut stopped = stop_rx.clone();
            let result = tokio::select! {
                biased;
                _ = stopped.changed() => Ok(()),
                result = serve(&ssh, &conn, &ticket, app.as_ref(), &dir, &mut control, stop_rx) => result,
            };
            ticket.auth_wait.set(false);
            let _ = control.eof().await;
            let _ = control.close().await;
            result
        })
    };
    let mut worker = worker;
    let streaming = ticket
        .streaming
        .as_ref()
        .and_then(|s| app.map(|app| (app, s.event_name.as_str(), s.stream_id.as_str())));
    let result = tokio::select! {
        biased;
        result = &mut worker => {
            executor::graceful_close(&mut channel).await;
            if matches!(result, Ok(Err(AppError::Cancelled(_)))) {
                return Ok(ExecOutcome::Cancelled { reason: CancelReason::User });
            }
            return Err(match result {
                Ok(Err(error)) => error,
                _ => remote_error("密码通道已关闭；命令可能已部分执行，请勿整段重试"),
            });
        },
        result = executor::read_channel_paused(&mut channel, ticket.timeout, streaming, output, cancel, &ticket.auth_wait) => result,
    };
    stop_tx.send_replace(true);
    let _ = worker.await;
    result
}

async fn read_ready(control: &mut SshChannel) -> Result<String, AppError> {
    let mut decoder = Utf8Carry::default();
    let mut message = String::new();
    loop {
        match control.wait().await {
            Some(ChannelMsg::Data { data }) => {
                message.push_str(&decoder.decode(&data));
                if let Some(path) = message
                    .strip_prefix("READY ")
                    .and_then(|value| value.strip_suffix('\n'))
                    .and_then(decode_hex)
                {
                    if path.starts_with('/') {
                        return Ok(path);
                    }
                }
                if message.contains('\n') {
                    return Err(remote_error("服务器无法启用 sudo 密码输入，原命令尚未执行"));
                }
                if message.len() > 16384 {
                    return Err(remote_error("无效的初始化响应"));
                }
            }
            Some(ChannelMsg::Close | ChannelMsg::Eof) | None => {
                return Err(remote_error(
                    "服务器需要可用的 sudo、sh 和可执行的临时目录，原命令尚未执行",
                ))
            }
            _ => {}
        }
    }
}

#[derive(Debug, PartialEq)]
struct Request {
    pid: u32,
    call: u32,
    username: String,
}

fn parse_request(line: &str) -> Option<Request> {
    let mut parts = line.split_whitespace();
    let pid = parts.next()?.parse::<u32>().ok()?;
    let call = parts.next()?.parse::<u32>().ok()?;
    let hex = parts.next()?;
    if pid == 0 || call == 0 || parts.next().is_some() || hex.len() % 2 != 0 {
        return None;
    }
    let username = decode_hex(hex)?;
    Some(Request {
        pid,
        call,
        username,
    })
}

fn decode_hex(hex: &str) -> Option<String> {
    if hex.len() % 2 != 0 {
        return None;
    }
    let bytes: Option<Vec<u8>> = hex
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let digit = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
            Some(digit(pair[0])? * 16 + digit(pair[1])?)
        })
        .collect();
    String::from_utf8(bytes?).ok()
}

async fn serve(
    ssh: &SshManager,
    conn: &Arc<SshConnection>,
    ticket: &CommandTicket,
    app: Option<&AppHandle>,
    dir: &str,
    control: &mut SshChannel,
    mut stop: watch::Receiver<bool>,
) -> Result<(), AppError> {
    let mut decoder = Utf8Carry::default();
    let mut pending = String::new();
    let mut tried = HashSet::new();
    loop {
        let msg = tokio::select! {
            biased;
            _ = stop.changed() => return Ok(()),
            msg = control.wait() => msg,
        };
        match msg {
            Some(ChannelMsg::Data { data }) => {
                pending.push_str(&decoder.decode(&data));
                while let Some(end) = pending.find('\n') {
                    let line: String = pending.drain(..=end).collect();
                    let request =
                        parse_request(&line).ok_or_else(|| remote_error("无效的密码请求"))?;
                    ticket.auth_wait.set(true);
                    let rejected = !tried.insert((request.call, request.username.clone()));
                    let result =
                        answer(ssh, conn, ticket, app, dir, &request, rejected, &mut stop).await;
                    ticket.auth_wait.set(false);
                    result?;
                }
                if pending.len() > 65536 {
                    return Err(remote_error("无效的密码请求"));
                }
            }
            Some(ChannelMsg::Close | ChannelMsg::Eof) | None => {
                return Err(remote_error("密码通道已断开"))
            }
            _ => {}
        }
    }
}

async fn answer(
    ssh: &SshManager,
    conn: &SshConnection,
    ticket: &CommandTicket,
    app: Option<&AppHandle>,
    dir: &str,
    request: &Request,
    rejected: bool,
    stop: &mut watch::Receiver<bool>,
) -> Result<(), AppError> {
    // Open the writer first so dropping/closing SSH also releases the remote askpass reader.
    let path = format!("{dir}/reply-{}", request.pid);
    let mut closing = ReplyChannel(Some(open(conn).await?));
    let reply = closing.0.as_mut().expect("reply channel is open");
    reply
        .exec(true, format!("cat > {}", shell_words::quote(&path)))
        .await
        .map_err(remote_error)?;
    let outcome = async {
        let headless_mcp = ticket.source == CommandSource::ExternalMcp && app.is_none();
        if rejected {
            // 这一份已经被服务器拒了：内存和密钥链里都别留着，否则下次会重放同一个错密码。
            forget_password(conn, &request.username);
        }
        let mut password = if rejected {
            conn.sudo_passwords.lock().remove(&request.username);
            None
        } else {
            conn.sudo_passwords.lock().get(&request.username).cloned()
        };
        if password.is_none() && !rejected {
            // 用户亲手输入过的那份优先：它是专门为 sudo 问的，比借来的登录密码准。
            password = stored_password(conn, &request.username);
        }
        if password.is_none() && !rejected && request.username == conn.username {
            if headless_mcp {
                // 密码来自已经连上的目标会话，天然属于当前 host/account；临时 MCP
                // 连接也能用，且不依赖 GUI 配置快照。私钥口令不进入这个字段。
                password = with_login_fallback(password, conn, &request.username);
            } else if let (Some(app), Some(id)) = (app, &conn.connection_id) {
                // A saved connection can be edited while its old session is still open.
                let state = app.state::<crate::AppState>();
                let same_target = state
                    .connection_store
                    .read()
                    .await
                    .get_by_id(id)
                    .is_some_and(|c| {
                        c.host == conn.host && c.port == conn.port && c.username == conn.username
                    });
                if same_target {
                    password = keychain::get(&SecretSlot::SshPassword(id.clone()))
                        .ok()
                        .flatten()
                        .map(Zeroizing::new);
                }
            }
        }
        if password.is_none() && (app.is_none() || !ticket.interactive_sudo) {
            // 无界面时不会弹窗；密码被拒后也不重放。GUI 的交互 Agent 仍可重新输入。
            return Err(AppError::SudoAuthRequired);
        }
        let mut typed = false;
        if password.is_none() {
            let Some(app) = app else {
                return Err(AppError::SudoAuthRequired);
            };
            let state = app.state::<crate::AppState>();
            password = tokio::select! {
                biased;
                _ = stop.changed() => None,
                password = state.agent_interaction.request_credential(app,
                    ticket.task_id.clone().unwrap_or_default(), ticket.session_id.clone(),
                    ticket.owner_conversation_id.clone().unwrap_or_default(),
                    CredentialDetail {
                        username: request.username.clone(),
                        command: ticket.display_command.clone(),
                        rejected,
                        persist: conn.connection_id.is_some(),
                    },
                ) => password,
            };
            typed = password.is_some();
        }
        let Some(password) = password else {
            return Err(AppError::Cancelled(
                "已取消 sudo 密码输入；命令不会自动重试".into(),
            ));
        };
        if *stop.borrow()
            || !ssh
                .is_generation_active(&ticket.session_id, conn.generation)
                .await
        {
            return Err(AppError::Cancelled("SSH 连接已变化，未发送密码".into()));
        }
        let mut bytes = Zeroizing::new(password.as_bytes().to_vec());
        bytes.push(b'\n');
        reply.data(bytes.as_slice()).await.map_err(remote_error)?;
        if typed {
            // 只记用户亲手输入的那份；从登录密码借来的不复制（它自己就在 SshPassword 里）。
            remember_password(conn, &request.username, &password);
        }
        conn.sudo_passwords
            .lock()
            .insert(request.username.clone(), password);
        Ok(())
    }
    .await;
    let _ = reply.eof().await;
    // Let cat flush the pipe before closing the channel; never read password data back.
    // On cancellation there are no bytes to flush. Report it before sudo's
    // resulting EOF can be mistaken for an ordinary command completion.
    if outcome.is_ok() {
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(message) = reply.wait().await {
                if matches!(message, ChannelMsg::Close | ChannelMsg::Eof) {
                    break;
                }
            }
        })
        .await;
    }
    let _ = reply.close().await;
    closing.0.take();
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::time::Duration;

    use crate::ssh::connection::{SshConnection, SshManager};
    use crate::ssh::sudo_test_support::{auto_fill_once, expect_no_credential, Channels, Commands};

    async fn headless_connection(
        login_password: Option<&str>,
    ) -> (SshManager, Arc<SshConnection>, Channels, Commands) {
        let manager = SshManager::new();
        let (connection, channels, commands) = manager
            .register_exec_loopback_session("s1", login_password)
            .await;
        (manager, connection, channels, commands)
    }

    async fn next_exec(
        channels: &mut Channels,
        commands: &mut Commands,
    ) -> (russh::Channel<russh::server::Msg>, String) {
        let channel = channels.recv().await.expect("server channel");
        let (id, command) = commands.recv().await.expect("exec request");
        assert_eq!(channel.id(), id);
        (channel, String::from_utf8(command).expect("UTF-8 command"))
    }

    fn external_ticket() -> CommandTicket {
        CommandTicket::new("s1", "sudo id", CommandSource::ExternalMcp)
            .timeout(Duration::from_secs(10))
    }

    async fn expect_close(mut channel: Channel<russh::server::Msg>) {
        while let Some(message) = channel.wait().await {
            if matches!(message, ChannelMsg::Eof | ChannelMsg::Close) {
                let _ = channel.close().await;
                return;
            }
        }
        panic!("没有收到通道关闭请求");
    }

    #[tokio::test]
    async fn cancel_before_exec_while_waiting_for_ssh_handle() {
        use super::executor::{ExecTransport, SshExecTransport};
        for command in ["echo probe", "sudo id"] {
            let (ssh, connection, mut channels, mut commands) = headless_connection(None).await;
            let transport = SshExecTransport { ssh };
            let ticket = CommandTicket::new("s1", command, CommandSource::Agent);
            let (tx, rx) = watch::channel(CancelReason::User);
            let lock = connection.handle.lock().await;
            let pending = transport.exec(&ticket, None, Some(&rx));
            tokio::pin!(pending);
            assert!(futures::poll!(&mut pending).is_pending());
            tx.send(CancelReason::Task).unwrap();
            drop(lock);
            let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(pending, async {
                    expect_close(channels.recv().await.unwrap()).await;
                })
            })
            .await
            .unwrap();
            assert!(matches!(
                result.unwrap(),
                ExecOutcome::Cancelled {
                    reason: CancelReason::Task
                }
            ));
            assert!(commands.try_recv().is_err(), "停止后发送了 {command}");
        }
    }

    #[tokio::test]
    async fn cancel_before_exec_after_sudo_bridge_ready() {
        let (ssh, connection, mut channels, mut commands) = headless_connection(None).await;
        let ticket = CommandTicket::new("s1", "sudo id", CommandSource::Agent);
        let (tx, rx) = watch::channel(CancelReason::User);
        let pending = run(&ssh, &ticket, None, String::new(), Some(&rx));
        tokio::pin!(pending);
        let server = async {
            // 初始 User 不是取消，允许先启动桥接。阻塞下一次开通道，再发 READY。
            let (control, _) = next_exec(&mut channels, &mut commands).await;
            let lock = connection.handle.lock().await;
            assert_eq!(tx.receiver_count(), 2);
            control
                .data(&b"READY 2f746d702f7375646f2d74657374\n"[..])
                .await
                .unwrap();
            // 等 READY 阶段的取消订阅退出，确保测试命中原命令的开通道阶段。
            while tx.receiver_count() > 1 {
                tokio::task::yield_now().await;
            }
            tx.send(CancelReason::Task).unwrap();
            drop(lock);
            expect_close(channels.recv().await.unwrap()).await;
            expect_close(control).await;
            assert!(
                commands.try_recv().is_err(),
                "停止后发送了包装好的 sudo 命令"
            );
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(pending, server)
        })
        .await
        .unwrap();
        assert!(matches!(
            result.unwrap(),
            ExecOutcome::Cancelled {
                reason: CancelReason::Task
            }
        ));
    }

    #[tokio::test]
    async fn external_mcp_uses_current_login_password_without_an_app() {
        let (manager, _connection, mut channels, mut commands) =
            headless_connection(Some("login-secret")).await;
        let server = tokio::spawn(async move {
            assert_eq!(
                auto_fill_once(&mut channels, &mut commands, "tester", "sudo id").await,
                "login-secret\n"
            );
        });

        let outcome = run(&manager, &external_ticket(), None, String::new(), None)
            .await
            .expect("无 AppHandle 也应自动填登录密码");
        match outcome {
            ExecOutcome::Completed { output, exit } => {
                assert_eq!(output, "sudo ok\n");
                assert_eq!(exit.code, Some(0));
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        server.await.unwrap();
    }

    #[tokio::test]
    async fn external_mcp_rejected_password_is_not_sent_twice() {
        let (manager, connection, mut channels, mut commands) =
            headless_connection(Some("wrong-secret")).await;
        let server = tokio::spawn(async move {
            let hex = |value: &str| {
                value
                    .as_bytes()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            };
            let (control, _) = next_exec(&mut channels, &mut commands).await;
            control
                .data(format!("READY {}\n", hex("/tmp/sudo-test")).as_bytes())
                .await
                .unwrap();
            let (_command, _) = next_exec(&mut channels, &mut commands).await;
            let request = format!("41 7 {}\n", hex("tester"));
            control.data(request.as_bytes()).await.unwrap();
            let (mut reply, _) = next_exec(&mut channels, &mut commands).await;
            let mut password = Vec::new();
            while let Some(message) = reply.wait().await {
                match message {
                    ChannelMsg::Data { data } => password.extend_from_slice(&data),
                    ChannelMsg::Eof | ChannelMsg::Close => break,
                    _ => {}
                }
            }
            assert_eq!(password, b"wrong-secret\n");
            reply.eof().await.unwrap();
            reply.close().await.unwrap();
            control.data(request.as_bytes()).await.unwrap();
            let (mut second, _) = next_exec(&mut channels, &mut commands).await;
            while let Some(message) = second.wait().await {
                assert!(!matches!(message, ChannelMsg::Data { .. }), "密码不得重放");
                if matches!(message, ChannelMsg::Eof | ChannelMsg::Close) {
                    break;
                }
            }
            second.eof().await.unwrap();
            second.close().await.unwrap();
            control.eof().await.unwrap();
            control.close().await.unwrap();
        });

        let error = run(&manager, &external_ticket(), None, String::new(), None)
            .await
            .expect_err("密码被拒后必须停止，而不是重试");
        assert!(matches!(error, AppError::SudoAuthRequired));
        assert!(!error.to_string().contains("wrong-secret"));
        assert!(connection.sudo_passwords.lock().is_empty());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn external_mcp_private_key_only_connection_has_no_password_fallback() {
        let (manager, _connection, mut channels, mut commands) = headless_connection(None).await;
        let server = tokio::spawn(async move {
            expect_no_credential(&mut channels, &mut commands, "tester").await;
        });

        let error = run(&manager, &external_ticket(), None, String::new(), None)
            .await
            .expect_err("没有密码时应明确报告需要凭据");
        assert!(matches!(error, AppError::SudoAuthRequired));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn external_mcp_uses_sudo_cache_before_login_password() {
        let (manager, connection, mut channels, mut commands) =
            headless_connection(Some("login-secret")).await;
        connection.sudo_passwords.lock().insert(
            "tester".into(),
            Zeroizing::new("dedicated-sudo-secret".into()),
        );
        let server = tokio::spawn(async move {
            assert_eq!(
                auto_fill_once(&mut channels, &mut commands, "tester", "sudo id").await,
                "dedicated-sudo-secret\n"
            );
        });

        let outcome = run(&manager, &external_ticket(), None, String::new(), None)
            .await
            .expect("专用 sudo 密码应优先于登录密码");
        assert!(matches!(outcome, ExecOutcome::Completed { .. }));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn external_mcp_never_borrows_login_password_for_another_sudo_account() {
        let (manager, _connection, mut channels, mut commands) =
            headless_connection(Some("login-secret")).await;
        let server = tokio::spawn(async move {
            expect_no_credential(&mut channels, &mut commands, "root").await;
        });

        let error = run(&manager, &external_ticket(), None, String::new(), None)
            .await
            .expect_err("targetpw 账户不匹配时不能借登录密码");
        assert!(matches!(error, AppError::SudoAuthRequired));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn cancelled_password_future_closes_its_reply_channel() {
        let (_client, channel, mut peer) = crate::ssh::test_support::test_channels().await;
        drop(ReplyChannel(Some(channel)));
        tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(message) = peer.wait().await {
                if matches!(message, ChannelMsg::Eof | ChannelMsg::Close) {
                    return;
                }
            }
            panic!("reply disappeared without EOF");
        })
        .await
        .expect("cancelled reply must close");
    }
    #[test]
    fn protocol_rejects_paths_and_preserves_account_identity() {
        assert_eq!(
            parse_request("10 9 726f6f74\n"),
            Some(Request {
                pid: 10,
                call: 9,
                username: "root".into()
            })
        );
        for malformed in ["../x 9 61", "0 9 61", "1 2 6", "1 2 zz", "1 2 61 extra"] {
            assert!(parse_request(malformed).is_none());
        }
    }
    #[test]
    fn command_keeps_original_script_as_one_shell_argument() {
        let original = "printf '%s' 'a b' | sudo -u root tee /tmp/x; echo done";
        let wrapped = wrapped_command(original, "/tmp/marcel-test");
        let outer = shell_words::split(&wrapped).unwrap();
        assert_eq!(outer[0..2], ["sh", "-c"]);
        let rewritten = original.replace("sudo -u", "/tmp/marcel-test/sudo -u");
        assert!(outer[2].ends_with(&format!("-c {}", shell_words::quote(&rewritten))));
        assert!(!wrapped.contains("sudo -S"));
    }

    #[test]
    fn only_sudo_invocations_enable_the_bridge() {
        use super::super::CommandSource;
        for command in [
            "echo sudo",
            "cat /etc/sudoers",
            "printf 'sudo ls'",
            "grep sudo log",
        ] {
            assert!(
                !needed(&CommandTicket::new("s", command, CommandSource::Agent)),
                "{command}"
            );
        }
        for command in [
            "sudo ls",
            "echo before; sudo ls",
            "A=1 sudo -u root ls",
            "printf x | sudo tee file",
            "sh -c 'sudo ls'",
            "/usr/bin/sudo ls",
        ] {
            assert!(
                needed(&CommandTicket::new("s", command, CommandSource::Agent)),
                "{command}"
            );
        }
    }

    #[test]
    fn stored_sudo_only_matches_its_own_machine_and_account() {
        let saved = StoredSudo {
            host: "10.0.0.1".into(),
            port: 22,
            username: "deploy".into(),
            password: "secret".into(),
        };
        assert!(matches_target(&saved, "10.0.0.1", 22, "deploy"));
        // 改了地址 / 端口 / 用户名（或换了 sudo 用户），旧密码都不许再拿去试
        assert!(!matches_target(&saved, "10.0.0.2", 22, "deploy"));
        assert!(!matches_target(&saved, "10.0.0.1", 2222, "deploy"));
        assert!(!matches_target(&saved, "10.0.0.1", 22, "root"));
        // 值能原样往返；字段不全就不认（不猜默认值）
        let raw = serde_json::to_string(&saved).unwrap();
        let parsed: StoredSudo = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed.password, "secret");
        assert!(serde_json::from_str::<StoredSudo>(r#"{"host":"h"}"#).is_err());
    }

    #[tokio::test]
    async fn saved_sudo_password_is_decoded_without_touching_the_real_keychain() {
        let (_manager, connection, _channels, _commands) = headless_connection(None).await;
        let raw = serde_json::to_string(&StoredSudo {
            host: "127.0.0.1".into(),
            port: 22,
            username: "tester".into(),
            password: "saved-sudo-secret".into(),
        })
        .unwrap();
        let resolved = stored_password_with(&connection, "tester", |_| Some(raw))
            .expect("匹配的已保存 sudo 密码应可用");
        assert_eq!(resolved.as_str(), "saved-sudo-secret");

        for (host, port, username) in [
            ("10.0.0.2", 22, "tester"),
            ("127.0.0.1", 2222, "tester"),
            ("127.0.0.1", 22, "root"),
        ] {
            let raw = serde_json::to_string(&StoredSudo {
                host: host.into(),
                port,
                username: username.into(),
                password: "must-not-be-used".into(),
            })
            .unwrap();
            assert!(stored_password_with(&connection, "tester", |_| Some(raw)).is_none());
        }
    }

    #[test]
    fn rejection_clears_only_the_rejected_accounts_password() {
        let raw = serde_json::to_string(&StoredSudo {
            host: "10.0.0.1".into(),
            port: 22,
            username: "deploy".into(),
            password: "secret".into(),
        })
        .unwrap();
        assert!(should_clear_stored(&raw, "deploy"));
        // targetpw：另一个账户的密码被拒，不该顺手把 deploy 那份删了
        assert!(!should_clear_stored(&raw, "dbadmin"));
        // 坏数据留着没用，直接清
        assert!(should_clear_stored("not json", "deploy"));
    }
}
