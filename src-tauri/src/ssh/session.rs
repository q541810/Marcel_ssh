use std::sync::Arc;

use russh::client;
use russh::{Channel, ChannelMsg};
use tauri::AppHandle;
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::client::Client;
use crate::emit_event;
use crate::utf8_carry::Utf8Carry;

/// Commands sent to the per-session driver task.
pub(crate) enum SessionCommand {
    OutputReady,
    Input(Vec<u8>),
    Resize { cols: u32, rows: u32 },
    Disconnect,
}

/// An active SSH session. The session is owned by a single driver task that
/// services both incoming channel data and outgoing user commands. The manager
/// communicates with the driver task via an mpsc channel — this avoids any
/// locking on the russh `Channel`, which cannot be used concurrently for both
/// reads and writes.
pub struct SshConnection {
    pub id: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub connection_id: Option<String>,
    /// 无头会话（`connect_headless` 建的）：没有终端、不是用户打开的会话——MCP 外部调用与跨设备
    /// 同步的 SFTP 存储都用它。**对外「有哪些会话」的列表（前端、插件 API）一律不含它**，
    /// 否则插件的 `session.active` 会把同步的后台连接当成用户正在用的终端。
    pub headless: bool,
    /// Monotonic generation counter — incremented each time a new connection
    /// is created for the same session_id (reconnect). Used by cleanup to
    /// prevent a stale driver task from removing a newer connection.
    pub generation: u64,
    /// 当前目标连接认证成功后保留的登录密码。只从目标主机的密码认证取得，
    /// 不取跳板机或私钥口令；供无头 sudo 回退使用，断线后随连接一起清零。
    pub(crate) login_password: Option<zeroize::Zeroizing<String>>,
    /// 仅当前连接有效；按 sudo 实际索取密码的账户分开，断线后随连接一起清零。
    pub(crate) sudo_passwords:
        parking_lot::Mutex<std::collections::HashMap<String, zeroize::Zeroizing<String>>>,
    /// Sender to the per-session driver task (for the interactive shell).
    pub(crate) cmd_tx: mpsc::UnboundedSender<SessionCommand>,
    /// Shared russh Handle — used to open additional exec channels for
    /// Agent tool calls (separate from the interactive PTY channel).
    pub(crate) handle: Arc<tokio::sync::Mutex<client::Handle<Client>>>,
    /// Jump host handle kept alive for the lifetime of the target session so
    /// the direct-tcpip tunnel does not close. `None` for direct connections.
    #[allow(dead_code)]
    pub(crate) jump_handle: Option<Arc<tokio::sync::Mutex<client::Handle<Client>>>>,
    /// 元数据 SFTP 会话的共享槽位（`list_dir` / `mkdir` / `rename` 等短操作复用，
    /// 省掉每次现开通道的三个往返）。随连接一起生灭，见 `sftp_shared`。
    pub(crate) sftp_meta: super::sftp_shared::SharedSlot<super::sftp_shared::MetadataSession>,
    #[cfg(target_os = "android")]
    pub(crate) phone_mount: Option<crate::linux_runtime::PhoneMount>,
}

/// 把一块终端输出发给前端；空块（解码器把半截字符暂存时）不发事件。
fn emit_output(app: &AppHandle, event_name: &str, text: &str) {
    if !text.is_empty() {
        emit_event(app, event_name, text);
    }
}

/// 输出微批窗口：空闲期后的第一个包立即发（交互回显延迟不变），其后窗口期内
/// 到达的包合并成一条事件；窗口到期即发出并解除，静默期后的下一包又是立即发。
/// 远端刷屏（`cat` 大文件等）时 SSH 包到得比渲染快，逐包 emit = 每包一次
/// JSON 序列化 + WebView eval，这里是每秒数百次的纯开销。
const OUTPUT_BATCH_WINDOW: std::time::Duration = std::time::Duration::from_millis(10);
/// 单条合并事件的大小上限：攒满即提前发出（窗口保持，重负荷流继续攒下一批）。
const OUTPUT_BATCH_BYTES: usize = 256 * 1024;
/// 刷屏期间复用缓冲，空闲后释放大块分配，小回显不额外唤醒驱动。
const OUTPUT_RECLAIM_BYTES: usize = 32 * 1024;
const OUTPUT_RECLAIM_DELAY: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Default)]
struct OutputBatch {
    pending: String,
    deadline: Option<Instant>,
    reclaim_at: Option<Instant>,
}

impl OutputBatch {
    fn push(&mut self, app: &AppHandle, event_name: &str, text: &str) {
        if text.is_empty() {
            return;
        }
        // 首包立即发，只记窗口截止时间。没有第二包就不必为关闭空窗口唤醒一次。
        if self.pending.is_empty() && self.deadline.is_none_or(|at| Instant::now() >= at) {
            emit_event(app, event_name, text);
            self.deadline = Some(Instant::now() + OUTPUT_BATCH_WINDOW);
            return;
        }
        self.pending.push_str(text);
        if self.pending.len() >= OUTPUT_BATCH_BYTES {
            self.flush(app, event_name);
        }
    }

    fn flush(&mut self, app: &AppHandle, event_name: &str) {
        if !self.pending.is_empty() {
            emit_event(app, event_name, self.pending.as_str());
            self.pending.clear();
            if self.pending.capacity() >= OUTPUT_RECLAIM_BYTES {
                self.reclaim_at = Some(Instant::now() + OUTPUT_RECLAIM_DELAY);
            }
        }
    }

    fn wake_at(&self) -> Option<Instant> {
        if self.pending.is_empty() {
            self.reclaim_at
        } else {
            self.deadline
        }
    }

    fn on_timer(&mut self, app: &AppHandle, event_name: &str) {
        if self.pending.is_empty() {
            // 只回收分配，不能影响刚刚由首包开启的新窗口。
            self.pending = String::new();
            self.reclaim_at = None;
        } else {
            self.flush(app, event_name);
            self.deadline = None;
        }
    }
}

/// Drive a single SSH session: multiplex incoming channel messages
/// and outgoing user commands on the same task. This guarantees there is
/// exactly one owner of the channel and avoids any locking deadlocks.
///
/// Returns a user-facing disconnect reason for the status event.
///
/// 泛型于 handler 只为测试：`handle` 在这里只用来收尾断开，生产里恒为
/// `Handle<Client>`，测试可以塞一个不依赖 known_hosts 的最小 handler。
pub(crate) async fn drive_session<H: client::Handler>(
    session_id: String,
    mut channel: Channel<russh::client::Msg>,
    handle: Arc<tokio::sync::Mutex<client::Handle<H>>>,
    mut cmd_rx: mpsc::UnboundedReceiver<SessionCommand>,
    app: AppHandle,
    wait_for_output: bool,
) -> String {
    let event_name = format!("ssh://output/{}", session_id);
    // 终端输出按字节流逐包到达，一个汉字（3 字节）可能被包边界切成两半：
    // 逐包 lossy 解码会把它变成两个 U+FFFD，所以半截前缀要留到下一包再解。
    // stdout / stderr 各持一份，互不粘连。
    let mut stdout_decoder = Utf8Carry::default();
    let mut stderr_decoder = Utf8Carry::default();
    // 输出微批状态：stdout / stderr 解码后的文本按到达顺序共用一条缓冲
    // （两路本就转发到同一事件流，共用缓冲天然保序）。
    let mut batch = OutputBatch::default();
    // 每个连接复用一个定时器，同一批内逐包 select 不重复注册、注销。
    let mut timer = std::pin::pin!(tokio::time::sleep(OUTPUT_BATCH_WINDOW));
    // 移动端只有拿到真实会话 id 后才能挂上 WebView 输出监听。先让通道
    // 自身做背压，仍可响应调整窗口和断开，不另存一份终端历史。
    let mut attached = !wait_for_output;
    let reason = loop {
        let wake_at = batch.wake_at();
        if let Some(at) = wake_at {
            if timer.deadline() != at {
                timer.as_mut().reset(at);
            }
        }
        tokio::select! {
            // Incoming data from the SSH server
            msg = channel.wait(), if attached => {
                match msg {
                    Some(ChannelMsg::Data { data }) => {
                        batch.push(&app, &event_name, &stdout_decoder.decode(&data));
                    }
                    Some(ChannelMsg::ExtendedData { data, .. }) => {
                        // stderr — forward to same stream
                        batch.push(&app, &event_name, &stderr_decoder.decode(&data));
                    }
                    Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) => {
                        log::info!("SSH session {} closed by remote", session_id);
                        break "远程关闭了连接".to_string();
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        log::info!(
                            "SSH session {} shell exited with status {}",
                            session_id,
                            exit_status
                        );
                    }
                    Some(_) => { /* ignore other messages */ }
                    None => {
                        // Channel ended
                        break "连接已关闭".to_string();
                    }
                }
            }

            // Outgoing commands from the user
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(SessionCommand::OutputReady) => attached = true,
                    Some(SessionCommand::Input(data)) => {
                        if let Err(e) = channel.data(&data[..]).await {
                            log::warn!("写入 SSH 通道失败: {:?}", e);
                            break format_io_reason(&e);
                        }
                    }
                    Some(SessionCommand::Resize { cols, rows }) => {
                        if let Err(e) = channel.window_change(cols, rows, 0, 0).await {
                            log::warn!("调整窗口大小失败: {:?}", e);
                        }
                    }
                    Some(SessionCommand::Disconnect) => {
                        log::info!("SSH session {} disconnect requested", session_id);
                        let _ = channel.eof().await;
                        let _ = channel.close().await;
                        break "已主动断开连接".to_string();
                    }
                    None => {
                        // All senders dropped — connection was force-removed
                        log::info!("SSH session {} command channel closed", session_id);
                        break "已主动断开连接".to_string();
                    }
                }
            }

            _ = &mut timer, if wake_at.is_some() => {
                batch.on_timer(&app, &event_name);
            }
        }
    };
    // 断开前缓冲里还压着未发的尾货，先发出去再走解码器收尾——不能丢字。
    batch.flush(&app, &event_name);
    // 流结束时解码器里若还留着半截前缀，按 lossy 交出去而不是吞掉。
    emit_output(&app, &event_name, &stdout_decoder.flush());
    emit_output(&app, &event_name, &stderr_decoder.flush());
    // Best-effort: close the underlying SSH session
    let _ = handle
        .lock()
        .await
        .disconnect(russh::Disconnect::ByApplication, "client disconnect", "")
        .await;
    reason
}

fn format_io_reason(err: &impl std::fmt::Display) -> String {
    let msg = err.to_string();
    let lower = msg.to_lowercase();
    if lower.contains("connection reset")
        || lower.contains("broken pipe")
        || lower.contains("forcibly closed")
        || lower.contains("connection aborted")
    {
        "网络连接已中断".to_string()
    } else if lower.contains("timed out") || lower.contains("timeout") {
        "连接超时".to_string()
    } else if lower.contains("not connected") || lower.contains("disconnected") {
        "连接已断开".to_string()
    } else if msg.chars().count() > 120 {
        format!("{}…", msg.chars().take(120).collect::<String>())
    } else {
        msg
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use parking_lot::Mutex;
    use tauri::Listener;

    use super::*;
    use crate::ssh::test_support::test_channels;

    enum Packet {
        Stdout(Vec<u8>),
        Stderr(Vec<u8>),
    }

    /// 起一个无窗口的 Tauri 宿主，把 `packets` 逐个作为 SSH 数据包喂给真实的
    /// `drive_session`，返回前端会依次收到的终端输出事件和断连原因。
    fn drive_with_packets(packets: Vec<Packet>) -> (Vec<String>, String) {
        let app = crate::test_app_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("windowless Tauri host");
        let events: Arc<Mutex<Vec<String>>> = Arc::default();
        let captured = events.clone();
        app.listen("ssh://output/terminal-test", move |event| {
            captured.lock().push(
                serde_json::from_str::<String>(event.payload()).expect("终端输出事件是一个字符串"),
            );
        });
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let reason = runtime.block_on(async {
            let (client, channel, peer) = test_channels().await;
            let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
            let driver = tokio::spawn(drive_session(
                "terminal-test".to_string(),
                channel,
                Arc::new(tokio::sync::Mutex::new(client)),
                cmd_rx,
                app.handle().clone(),
                true,
            ));
            for packet in packets {
                match packet {
                    Packet::Stdout(bytes) => peer.data(&bytes[..]).await.unwrap(),
                    Packet::Stderr(bytes) => peer.extended_data(1, &bytes[..]).await.unwrap(),
                }
            }
            peer.eof().await.unwrap();
            tokio::task::yield_now().await;
            assert!(events.lock().is_empty());
            cmd_tx.send(SessionCommand::OutputReady).unwrap();
            driver.await.unwrap()
        });
        let received = events.lock().clone();
        (received, reason)
    }

    /// 回归：中文输出被 SSH 数据包边界切在汉字中间时，前端收到的必须是完整的字，
    /// 而不是两个 U+FFFD。
    #[test]
    fn a_chinese_character_split_across_packets_reaches_the_frontend_whole() {
        let you = "你".as_bytes();
        let (events, reason) = drive_with_packets(vec![
            Packet::Stdout([b"a".as_slice(), &you[..1]].concat()),
            Packet::Stdout([&you[1..], b"b".as_slice()].concat()),
        ]);
        assert_eq!(reason, "远程关闭了连接");
        assert_eq!(events.concat(), "a你b");
        assert!(
            events.iter().all(|chunk| !chunk.is_empty()),
            "半截字符暂存期间不应向前端发空事件：{events:?}"
        );
    }

    /// stdout 与 stderr 交错时，各自的半截字符不能粘到对方身上。
    #[test]
    fn split_characters_on_stdout_and_stderr_do_not_mix() {
        let you = "你".as_bytes();
        let hao = "好".as_bytes();
        let (events, _) = drive_with_packets(vec![
            Packet::Stdout(you[..2].to_vec()),
            Packet::Stderr(hao[..1].to_vec()),
            Packet::Stdout(you[2..].to_vec()),
            Packet::Stderr(hao[1..].to_vec()),
        ]);
        assert_eq!(events.concat(), "你好");
    }

    /// 连接在多字节字符中间结束：残缺尾巴按 lossy 交出去，不被吞掉。
    #[test]
    fn a_session_ending_mid_character_flushes_the_tail() {
        let (events, _) = drive_with_packets(vec![Packet::Stdout("你".as_bytes()[..2].to_vec())]);
        assert_eq!(events.concat(), "\u{fffd}");
    }

    /// 合批：空闲期首包必须立即单独发出（交互回显延迟不变），其后窗口期内
    /// 到达的包合并成一条事件，窗口到期发出且不丢内容。
    /// 时钟用 `start_paused` 定步：所有「等一等再喂下一包」都不耗真实时间。
    #[test]
    fn first_packet_is_immediate_and_followups_batch_into_one_event() {
        let app = crate::test_app_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("windowless Tauri host");
        let events: Arc<Mutex<Vec<String>>> = Arc::default();
        let captured = events.clone();
        app.listen("ssh://output/batch-test", move |event| {
            captured.lock().push(
                serde_json::from_str::<String>(event.payload()).expect("终端输出事件是一个字符串"),
            );
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (client, channel, peer) = test_channels().await;
            let (_cmd_tx, cmd_rx) = mpsc::unbounded_channel();
            let driver = tokio::spawn(drive_session(
                "batch-test".to_string(),
                channel,
                Arc::new(tokio::sync::Mutex::new(client)),
                cmd_rx,
                app.handle().clone(),
                false,
            ));
            // 首包：让 driver 处理完（立即发 + 开窗）再喂后续
            peer.data(&b"first"[..]).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            assert_eq!(
                events.lock().clone(),
                vec!["first".to_string()],
                "空闲期首包必须立即单独发出，不能进批"
            );
            // 窗口内连到两包：只进缓冲，不各自成事件
            peer.data(&b"-second"[..]).await.unwrap();
            peer.data(&b"-third"[..]).await.unwrap();
            // 等窗口到期（自动推进），合并批应已作为一条事件发出
            tokio::time::sleep(OUTPUT_BATCH_WINDOW + std::time::Duration::from_millis(1)).await;
            assert_eq!(
                events.lock().clone(),
                vec!["first".to_string(), "-second-third".to_string()],
                "窗口内的包必须合并成一条事件且不丢不重"
            );
            // 孤立回显没有等待中的定时器。静默后首包仍须立即发，随后再用同一个定时器。
            peer.data(&b"single"[..]).await.unwrap();
            tokio::time::sleep(OUTPUT_BATCH_WINDOW * 2).await;
            peer.data(&b"again"[..]).await.unwrap();
            peer.data(&b"-last"[..]).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            assert_eq!(&events.lock()[2..], &["single", "again"]);
            tokio::time::sleep(OUTPUT_BATCH_WINDOW).await;
            assert_eq!(&events.lock()[2..], &["single", "again", "-last"]);
            peer.eof().await.unwrap();
            driver.await.unwrap();
            // 断开后没有多出来的事件
            assert_eq!(
                events.lock().as_slice(),
                &["first", "-second-third", "single", "again", "-last"]
            );
        });
    }

    /// 合批缓冲攒满大小上限时立即发出，不等窗口到期，且窗口保持（后续包继续攒）。
    /// 直接钉 `OutputBatch` 的状态机：russh 会把大写入拆成多个通道包，
    /// 走回环集成测的话上限边界对不上一个确定的事件切分。
    #[test]
    fn batch_buffer_flushes_early_when_size_cap_reached() {
        let app = crate::test_app_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("windowless Tauri host");
        let events: Arc<Mutex<Vec<String>>> = Arc::default();
        let captured = events.clone();
        app.listen("ssh://output/cap-test", move |event| {
            captured.lock().push(
                serde_json::from_str::<String>(event.payload()).expect("终端输出事件是一个字符串"),
            );
        });

        let ev = "ssh://output/cap-test";
        let mut batch = OutputBatch::default();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap();
        let _guard = runtime.enter();

        // 空闲首包：立即发 + 开窗
        batch.push(app.handle(), ev, "head");
        let deadline = batch.deadline.expect("首包必须开窗");
        assert_eq!(batch.wake_at(), None, "首包已经发出，不应定时空唤醒");
        assert_eq!(events.lock().clone(), vec!["head".to_string()]);

        // 攒到「上限减一」：还差一字节，不提前发
        batch.push(app.handle(), ev, &"x".repeat(OUTPUT_BATCH_BYTES - 1));
        assert_eq!(batch.wake_at(), Some(deadline));
        assert_eq!(events.lock().len(), 1, "未达上限不得提前发，仍攒在缓冲里");

        // 再进一段跨过上限：整条缓冲立即发出，窗口保持
        let over = format!("{}yyy", "x".repeat(OUTPUT_BATCH_BYTES - 1));
        batch.push(app.handle(), ev, "yyy");
        assert_eq!(
            events.lock().clone(),
            vec!["head".to_string(), over],
            "攒满上限必须整条立即发出、内容一字不差"
        );
        assert_eq!(batch.deadline, Some(deadline), "上限触发的发送不得关窗");
        assert_eq!(batch.wake_at(), Some(Instant::now() + OUTPUT_RECLAIM_DELAY));

        // 窗口内又有待发内容，优先按原定时间发出，不能被回收计时推迟。
        batch.push(app.handle(), ev, "tail");
        assert_eq!(batch.wake_at(), Some(deadline));
        assert_eq!(events.lock().len(), 2, "窗口内的后续包不得各自成事件");
        runtime.block_on(tokio::time::advance(OUTPUT_BATCH_WINDOW));
        batch.on_timer(app.handle(), ev);
        assert_eq!(events.lock()[2], "tail");
        assert!(batch.pending.capacity() >= OUTPUT_BATCH_BYTES);

        // 回收计时和新窗口可能交错。首包立即发出，回收不应关闭新窗口。
        runtime.block_on(tokio::time::advance(OUTPUT_RECLAIM_DELAY));
        batch.push(app.handle(), ev, "next");
        let next = batch.deadline;
        batch.on_timer(app.handle(), ev);
        assert_eq!(batch.pending.capacity(), 0);
        assert_eq!(batch.wake_at(), None);
        assert_eq!(batch.deadline, next);
        batch.push(app.handle(), ev, "more");
        assert_eq!(batch.wake_at(), next);
        runtime.block_on(tokio::time::advance(OUTPUT_BATCH_WINDOW));
        batch.on_timer(app.handle(), ev);
        assert_eq!(&events.lock()[3..], &["next", "more"]);
        assert_eq!(batch.wake_at(), None);
    }

    /// 断开发生在批缓冲非空时：缓冲尾货必须先于断开原因事件发出，不丢字。
    #[test]
    fn pending_batch_is_flushed_when_remote_closes() {
        let (events, reason) = drive_with_packets(vec![
            Packet::Stdout(b"a".to_vec()),
            Packet::Stdout(b"tail-in-batch".to_vec()),
        ]);
        assert_eq!(reason, "远程关闭了连接");
        assert_eq!(
            events,
            vec!["a".to_string(), "tail-in-batch".to_string()],
            "EOF 紧跟到达时批缓冲必须整条交出"
        );
    }
}
