//! 在监听握手成功的 SSH 连接上，临时查询对话增量的目录项或批量读密文。
//! 远端不接触解密密钥，路径、顺序、验密和进度始终由客户端决定。
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::time::timeout;

use super::{join_abs, InFlight, SftpStorage, PARALLEL_READS};
use crate::sync::core::format::is_valid_device_id;
use crate::sync::store::StreamName;
use crate::util::shell_escape;

const HELLO: &[u8] = b"MSYNC-READ-1\n";
const DONE: &[u8] = b"DONE\n";
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_FILES: usize = 1024;
/// 清单每项固定 16 字节，最多 1 MiB。超限必须回退，不截断或只取目录开头。
const MAX_LISTING: u32 = 65_536;

enum ReaderRequest {
    Listing,
    Ciphertext,
}

impl ReaderRequest {
    async fn run<T>(self, ready: &AtomicBool, fetch: impl Future<Output = Option<T>>) -> Option<T> {
        if !ready.load(Ordering::Acquire) {
            return None;
        }
        let reply = timeout(Duration::from_secs(15), fetch).await.ok().flatten();
        // 目录缺失、超限或通道临时不可用只回退这一份清单。保留原有批量读失败时
        // 暂停到下一次监听握手的行为，避免同一轮重试大量有问题的密文批次。
        if reply.is_none() && matches!(self, Self::Ciphertext) {
            ready.store(false, Ordering::Release);
        }
        reply
    }
}

fn eligible(device: &str, segments: &[(u64, u64)]) -> bool {
    // 少量小段直接并发 SFTP 就够了，避免启动新通道的固定开销。
    if !(2 * PARALLEL_READS..=MAX_FILES).contains(&segments.len()) || !is_valid_device_id(device) {
        return false;
    }
    let mut remaining = MAX_BYTES;
    for &(_, size) in segments {
        if size == 0 || size > remaining {
            return false;
        }
        remaining -= size;
    }
    true
}

impl SftpStorage {
    pub(crate) async fn read_segment_batch(
        &self,
        stream: StreamName,
        device: &str,
        segments: &[(u64, u64)],
    ) -> Option<Vec<Vec<u8>>> {
        if !eligible(device, segments) {
            return None;
        }
        self.with_reader(
            ReaderRequest::Ciphertext,
            stream,
            device,
            |s, dir| async move { exchange(s, &dir, segments).await },
        )
        .await
    }

    pub(crate) async fn list_conv_segments(
        &self,
        device: &str,
        after: u64,
    ) -> Option<Vec<(u64, u64)>> {
        // 对端从未发过对话时连目录都可能不存在，无需尝试额外通道。
        if after == 0 || !is_valid_device_id(device) {
            return None;
        }
        self.with_reader(
            ReaderRequest::Listing,
            StreamName::Conv,
            device,
            |s, dir| async move { exchange_listing(s, &dir, after).await },
        )
        .await
    }

    async fn with_reader<T, F: Future<Output = Option<T>>>(
        &self,
        request: ReaderRequest,
        stream: StreamName,
        device: &str,
        read: impl FnOnce(russh::ChannelStream<russh::client::Msg>, String) -> F,
    ) -> Option<T> {
        let inner = &self.inner;
        let _flight = InFlight::new(inner);
        // 只借当前同步连接。绝不为加速尝试一次额外登录，也不对仅允许 SFTP 的机器探测 exec。
        let session = inner.state.lock().await.session.borrow().clone()?;
        if *inner.control.lock().stopping.borrow() != 0 {
            return None;
        }
        let dir = join_abs(&session.root, &stream.remote_dir(device));
        let fetch = async {
            let conn = inner.ssh.get_connection(&session.id).await?;
            let channel = conn.handle.lock().await.channel_open_session().await.ok()?;
            let program = shell_escape(include_str!("read_batch.py"));
            let command = format!("python3 -I -S -u -c {program}");
            channel.exec(true, command.as_bytes()).await.ok()?;
            read(channel.into_stream(), dir).await
        };
        let reply = request.run(&session.batch_ready, fetch).await;
        inner.touch().await;
        reply
    }
}

async fn request(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    dir: &str,
    args: impl serde::Serialize,
) -> Option<()> {
    let mut hello = [0; HELLO.len()];
    stream.read_exact(&mut hello).await.ok()?;
    if hello != HELLO {
        return None;
    }
    let mut request = serde_json::to_vec(&(dir, args)).ok()?;
    request.push(b'\n');
    stream.write_all(&request).await.ok()
}

async fn exchange_listing(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    dir: &str,
    after: u64,
) -> Option<Vec<(u64, u64)>> {
    let args = serde_json::json!({"after": after, "limit": MAX_LISTING});
    request(&mut stream, dir, args).await?;
    let mut reader = BufReader::new(stream);
    let count = reader.read_u32().await.ok()?;
    if count > MAX_LISTING {
        return None;
    }
    let mut entries = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let seq = reader.read_u64().await.ok()?;
        let size = reader.read_u64().await.ok()?;
        if seq <= after {
            return None;
        }
        entries.push((seq, size));
    }
    let mut end = [0; DONE.len()];
    reader.read_exact(&mut end).await.ok()?;
    (end == DONE).then_some(entries)
}

async fn exchange(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    dir: &str,
    segments: &[(u64, u64)],
) -> Option<Vec<Vec<u8>>> {
    request(&mut stream, dir, segments).await?;

    // 按本地有界长度拆包。完整结束标记到达前，不把其中任何一段交给引擎。
    let mut reader = BufReader::new(stream);
    let mut result = Vec::with_capacity(segments.len());
    for &(_, len) in segments {
        let mut bytes = vec![0; len as usize];
        reader.read_exact(&mut bytes).await.ok()?;
        result.push(bytes);
    }
    let mut end = [0; DONE.len()];
    reader.read_exact(&mut end).await.ok()?;
    (end == DONE).then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncBufReadExt;

    #[test]
    fn batches_only_use_valid_device_ids_and_bounded_sizes() {
        let mut inputs = vec![(1, 64); PARALLEL_READS * 2];
        assert!(eligible("peer-01", &inputs));
        assert!(!eligible("../other", &inputs));
        assert!(!eligible("peer", &inputs[..1]));
        assert!(!eligible("peer", &vec![(1, 1); MAX_FILES + 1]));
        for len in [0, MAX_BYTES, u64::MAX] {
            inputs[1].1 = len;
            assert!(!eligible("peer", &inputs));
        }
    }

    async fn simulate(data: &[u8]) -> Option<Vec<Vec<u8>>> {
        let (client, mut server) = tokio::io::duplex(1024);
        let dir = "/tmp/资料 ' $HOME\n/devices/abc/sec";
        let segments = [(7, 2), (10, 3)];
        let reply = async {
            server.write_all(HELLO).await.unwrap();
            let mut request = String::new();
            BufReader::new(&mut server)
                .read_line(&mut request)
                .await
                .unwrap();
            let (folder, numbers): (String, Vec<(u64, u64)>) =
                serde_json::from_str(&request).unwrap();
            assert_eq!(folder, dir);
            assert_eq!(numbers, segments);
            server.write_all(data).await.unwrap();
            server.shutdown().await.unwrap();
        };
        let (received, ()) = tokio::join!(exchange(client, dir, &segments), reply);
        received
    }

    #[tokio::test]
    async fn reply_requires_complete_bodies_and_final_marker() {
        assert_eq!(
            simulate(b"ab\0cdDONE\n").await.unwrap(),
            [b"ab".to_vec(), b"\0cd".to_vec()]
        );
        for invalid in [&b"ab"[..], b"ab\0cDONE\n", b"ab\0cd", b"ab\0cdNOPE\n"] {
            assert!(simulate(invalid).await.is_none());
        }
    }

    async fn listing_reply(data: &[u8]) -> Option<Vec<(u64, u64)>> {
        let (client, mut server) = tokio::io::duplex(1024);
        let dir = "/srv/空 格/it's $HOME\nsync/devices/peer/conv";
        let reply = async {
            server.write_all(HELLO).await.unwrap();
            let mut request = String::new();
            BufReader::new(&mut server)
                .read_line(&mut request)
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&request).unwrap(),
                serde_json::json!([dir, {"after":9734, "limit":MAX_LISTING}])
            );
            server.write_all(data).await.unwrap();
            server.shutdown().await.unwrap();
        };
        tokio::join!(exchange_listing(client, dir, 9734), reply).0
    }

    #[tokio::test]
    async fn oversized_listing_does_not_disable_other_peers_or_later_reads() {
        let ready = AtomicBool::new(true);
        let oversized = (MAX_LISTING + 1).to_be_bytes();
        assert!(ReaderRequest::Listing
            .run(&ready, listing_reply(&oversized))
            .await
            .is_none());
        for request in [ReaderRequest::Ciphertext, ReaderRequest::Listing] {
            assert_eq!(request.run(&ready, async { Some(1) }).await, Some(1));
        }
        ReaderRequest::Ciphertext
            .run(&ready, async { None::<()> })
            .await;
        assert!(!ready.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn listing_requires_bounded_count_new_sequences_and_a_complete_frame() {
        let mut data = 0u32.to_be_bytes().to_vec();
        data.extend(DONE);
        assert_eq!(listing_reply(&data).await, Some(vec![]));
        let mut data = 2u32.to_be_bytes().to_vec();
        for n in [9742u64, 5, 9736, 3] {
            data.extend(n.to_be_bytes());
        }
        data.extend(DONE);
        assert_eq!(listing_reply(&data).await, Some(vec![(9742, 5), (9736, 3)]));
        for n in [0, 3, 10, data.len() - 1] {
            assert_eq!(listing_reply(&data[..n]).await, None);
        }
        data[4..12].copy_from_slice(&9734u64.to_be_bytes());
        assert_eq!(listing_reply(&data).await, None);
        assert_eq!(listing_reply(&u32::MAX.to_be_bytes()).await, None);
    }

    #[tokio::test]
    async fn never_send_the_directory_to_an_unrecognized_command() {
        let (client, mut server) = tokio::io::duplex(1024);
        server.write_all(&[0; HELLO.len()]).await.unwrap();
        assert!(exchange(client, "/test", &[(1, 1)]).await.is_none());
        assert_eq!(server.read(&mut [0]).await.unwrap(), 0);
    }

    #[cfg(target_os = "linux")]
    fn start_helper() -> Option<(tokio::process::Child, impl AsyncRead + AsyncWrite + Unpin)> {
        use std::process::Stdio;
        use tokio::process::Command;
        let child = Command::new("python3")
            .args(["-I", "-S", "-u", "-c", include_str!("read_batch.py")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn();
        if matches!(&child,Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
            return None;
        }
        let mut child = child.unwrap();
        let stream = tokio::io::join(child.stdout.take().unwrap(), child.stdin.take().unwrap());
        Some((child, stream))
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn listing_only_includes_new_segments_and_never_follows_links() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("目录 ' 空格");
        std::fs::create_dir(&path).unwrap();
        let file = path.join("seg-000000009736.msync");
        std::fs::write(&file, b"abc").unwrap();
        std::fs::write(path.join("seg-000000009734.msync"), b"old").unwrap();
        std::fs::write(path.join(".seg-000000009737.msync"), b"staged").unwrap();
        std::fs::write(path.join("snap-000000009739.msync"), b"old").unwrap();
        std::fs::create_dir(path.join("checkpoint-000000009740")).unwrap();
        symlink(&path, tmp.path().join("alias")).unwrap();
        for (dir, linked_file, expected) in [
            (path.clone(), false, Some(vec![(9736, 3)])),
            (tmp.path().join("alias"), false, None),
            (path.clone(), true, None),
        ] {
            if linked_file {
                symlink(&file, path.join("seg-000000009738.msync")).unwrap();
            }
            let Some((mut child, stream)) = start_helper() else {
                return;
            };
            let result = timeout(
                Duration::from_secs(5),
                exchange_listing(stream, dir.to_str().unwrap(), 9734),
            )
            .await
            .unwrap();
            assert_eq!(result, expected);
            assert!(child.wait().await.unwrap().success());
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn helper_uses_only_regular_files_under_the_requested_directory() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("空 格 ' 同步");
        std::fs::create_dir(&path).unwrap();
        let file = path.join("seg-000000000001.msync");
        std::fs::write(&file, b"ab").unwrap();
        symlink(&file, path.join("seg-000000000002.msync")).unwrap();
        symlink(&path, tmp.path().join("alias")).unwrap();
        for (dir, seq, len, success) in [
            (path.clone(), 1, 2, true),
            (path.clone(), 2, 2, false),
            (path.clone(), 1, 1, false),
            (path.clone(), 3, 2, false),
            (tmp.path().join("alias"), 1, 2, false),
        ] {
            let Some((mut child, stream)) = start_helper() else {
                return;
            };
            let result = timeout(
                Duration::from_secs(5),
                exchange(stream, dir.to_str().unwrap(), &[(seq, len)]),
            )
            .await
            .unwrap();
            assert_eq!(result, success.then(|| vec![b"ab".to_vec()]));
            assert!(child.wait().await.unwrap().success());
        }
    }
}
