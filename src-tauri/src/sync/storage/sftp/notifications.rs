//! SSH 通知只是一条旁路。复用已校验的同步连接，独占自己的 exec 通道。
//! 正常同步不等待它、不订阅 stderr，也不根据通知里的数据修改账本。
use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::watch;
use tokio::time::{sleep_until, timeout, Instant};

use super::{join_abs, Inner, Session, SftpStorage};
use crate::sync::backends::RemoteUpdates;
use crate::sync::core::format::DEVICES_DIR;
use crate::sync::store::StreamName;
use crate::util::shell_escape;

const HELLO: &[u8] = b"MSYNC-WATCH-1\n";
const START_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const PROBE_INTERVAL: Duration = Duration::from_secs(300);

impl SftpStorage {
    pub(crate) fn watch_changes(&self, device: &str) -> watch::Receiver<RemoteUpdates> {
        let (events, rx) = watch::channel(RemoteUpdates::default());
        tokio::spawn(supervise(
            Arc::downgrade(&self.inner),
            device.to_owned(),
            events,
        ));
        rx
    }
}

/// 只跟随正常同步建立的会话，永远不为监听单独登录。换会话立即丢弃旧通道。
async fn supervise(inner: Weak<Inner>, device: String, events: watch::Sender<RemoteUpdates>) {
    let mut sessions = {
        let Some(storage) = inner.upgrade() else {
            return;
        };
        let state = storage.state.lock().await;
        state.session.subscribe()
    };
    let mut next_probe = Instant::now();
    let mut retry = Duration::from_secs(5);
    loop {
        let current = sessions.borrow_and_update().clone();
        let monitor = async {
            let Some(session) = current else {
                return std::future::pending::<()>().await;
            };
            sleep_until(next_probe).await;
            // 有的服务器会在拒绝命令时断掉整条连接。同步重连时不要立刻再探测。
            next_probe = Instant::now() + PROBE_INTERVAL;
            let Ok(Some(mut stream)) =
                timeout(START_TIMEOUT, open(&inner, &session, &device)).await
            else {
                return;
            };
            events.send_modify(|s| s.listening = true);
            receive(&mut stream, &events).await;
        };
        tokio::select! {
            biased;
            _ = events.closed() => return,
            result = sessions.changed() => {
                if result.is_err() { return; }
            }
            _ = monitor => {}
        }
        if events.send_if_modified(|s| std::mem::take(&mut s.listening)) {
            // 已经成功监听过，意外断开后尽快恢复。频繁断开时逐步放慢。
            if Instant::now() >= next_probe {
                retry = Duration::from_secs(5);
            }
            next_probe = Instant::now() + retry;
            retry = (retry * 2).min(PROBE_INTERVAL);
        }
    }
}

async fn open(
    source: &Weak<Inner>,
    session: &Session,
    device: &str,
) -> Option<impl AsyncRead + AsyncWrite + Unpin> {
    let inner = source.upgrade()?;
    // 元数据通道在登录时已经打开。先给正文留好它的通道，名额紧张时只能放弃监听。
    inner.body_channel(session).await.ok()?;
    let conn = inner.ssh.get_connection(&session.id).await?;
    drop(inner);
    let channel = conn.handle.lock().await.channel_open_session().await.ok()?;
    activate(channel, &join_abs(&session.root, DEVICES_DIR), device).await
}

async fn activate(
    channel: russh::Channel<russh::client::Msg>,
    dir: &str,
    device: &str,
) -> Option<impl AsyncRead + AsyncWrite + Unpin> {
    // 固定程序。同步码里的路径、设备标识等外部输入只在握手后经 stdin 传递。
    let command = format!(
        "python3 -I -S -u -c {}",
        shell_escape(include_str!("watch.py"))
    );
    channel.exec(true, command.as_bytes()).await.ok()?;
    // ChannelStream 在被取消或丢弃时关闭这一个通道，不关闭 SFTP 所在的 SSH 连接。
    let mut stream = channel.into_stream();
    handshake(&mut stream, dir, device).await?;
    Some(stream)
}

async fn handshake(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    dir: &str,
    device: &str,
) -> Option<()> {
    let mut hello = [0; HELLO.len()];
    stream.read_exact(&mut hello).await.ok()?;
    if hello != HELLO {
        return None;
    }
    let mut args = serde_json::to_vec(&(dir, device)).ok()?;
    args.push(b'\n');
    stream.write_all(&args).await.ok()?;
    (stream.read_u8().await.ok()? == b'R').then_some(())
}

async fn receive(stream: &mut (impl AsyncRead + Unpin), events: &watch::Sender<RemoteUpdates>) {
    let mut buf = [0u8; 256];
    while let Ok(Ok(n)) = timeout(IDLE_TIMEOUT, stream.read(&mut buf)).await {
        if n == 0 {
            return;
        }
        let mut changes = std::collections::BTreeSet::new();
        for byte in &buf[..n] {
            changes.insert(match byte {
                b'C' => StreamName::Config,
                b'D' => StreamName::Conv,
                b'S' => StreamName::Sec,
                b'.' => continue,
                _ => return,
            });
        }
        if !changes.is_empty() {
            events.send_modify(|s| {
                for stream in changes {
                    let rev = s.revisions.entry(stream).or_default();
                    *rev = rev.wrapping_add(1);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, BufReader};

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn linux_helper_reports_peer_commits_and_stops_on_eof() {
        use std::{fs, process::Stdio};
        use tokio::process::Command;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("带空格的 ' 同步目录");
        let peer = root.join("other");
        fs::create_dir_all(peer.join("conv")).unwrap();
        fs::create_dir_all(root.join("self")).unwrap();
        let child = Command::new("python3")
            .args(["-I", "-S", "-u", "-c", include_str!("watch.py")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn();
        if matches!(&child, Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
            return; // Python 并非应用运行或编译的必要条件。
        }
        let mut child = child.unwrap();
        let mut stream = tokio::io::join(child.stdout.take().unwrap(), child.stdin.take().unwrap());
        timeout(START_TIMEOUT, async {
            handshake(&mut stream, root.to_str().unwrap(), "self")
                .await
                .unwrap();
            fs::write(root.join("self/seg-1.msync"), b"own").unwrap();
            let staged = peer.join(".staged");
            fs::write(&staged, b"temporary").unwrap();
            // 自己的上传和临时文件都不应通知，第一条只能是对话流。
            fs::rename(&staged, peer.join("conv/seg-1.msync")).unwrap();
            assert_eq!(stream.read_u8().await.unwrap(), b'D');
            fs::write(&staged, b"link").unwrap();
            fs::hard_link(&staged, peer.join("seg-2.msync")).unwrap();
            assert_eq!(stream.read_u8().await.unwrap(), b'C');
            fs::create_dir(peer.join("sec")).unwrap();
            assert_eq!(stream.read_u8().await.unwrap(), b'S');
            fs::rename(&staged, peer.join("sec/seg-3.msync")).unwrap();
            assert_eq!(stream.read_u8().await.unwrap(), b'S');
            drop(stream);
            assert!(child.wait().await.unwrap().success());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn loopback_control_channel_keeps_paths_out_of_commands_and_handles_fragmentation() {
        let (client, mut channels, mut commands) =
            crate::ssh::test_support::test_connection().await;
        let channel = client.channel_open_session().await.unwrap();
        let dir = "/home/中文/it's $test\nsync/devices";
        let (tx, rx) = watch::channel(RemoteUpdates::default());
        let listener = tokio::spawn(async move {
            let mut stream = activate(channel, dir, "self").await.unwrap();
            receive(&mut stream, &tx).await;
        });
        timeout(Duration::from_secs(5), async {
            let mut peer = BufReader::new(channels.recv().await.unwrap().into_stream());
            let (_, command) = commands.recv().await.unwrap();
            assert!(!String::from_utf8(command).unwrap().contains("/home/"));
            for byte in HELLO {
                peer.write_all(&[*byte]).await.unwrap();
            }
            let mut line = String::new();
            peer.read_line(&mut line).await.unwrap();
            assert_eq!(
                serde_json::from_str::<(String, String)>(&line).unwrap(),
                (dir.into(), "self".into())
            );
            peer.write_all(b"R.CDDS.").await.unwrap();
            peer.shutdown().await.unwrap();
            listener.await.unwrap();
            assert_eq!(rx.borrow().revisions.len(), 3);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn missing_watcher_never_receives_the_directory_or_becomes_ready() {
        let (mut client, mut peer) = tokio::io::duplex(64);
        peer.write_all(b"unsupported command\n").await.unwrap();
        assert!(handshake(&mut client, "/private", "self").await.is_none());
        drop(client);
        let mut args = Vec::new();
        peer.read_to_end(&mut args).await.unwrap();
        assert!(args.is_empty());
    }
}
