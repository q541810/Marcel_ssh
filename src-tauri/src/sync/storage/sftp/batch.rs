//! 大量小段的读取：在已验证、能执行监听程序的 SSH 连接上另开一个短命通道。
//! 原 SFTP 列表决定路径、顺序和长度。远端只串接密文，既不参与解密也不决定进度。
use std::sync::atomic::Ordering;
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
        let inner = &self.inner;
        let _flight = InFlight::new(inner);
        // 只借当前同步连接。绝不为加速尝试一次额外登录，也不对仅允许 SFTP 的机器探测 exec。
        let session = inner.state.lock().await.session.borrow().clone()?;
        if !session.batch_ready.load(Ordering::Acquire) {
            return None;
        }
        let dir = join_abs(&session.root, &stream.remote_dir(device));
        let fetch = async {
            let conn = inner.ssh.get_connection(&session.id).await?;
            let channel = conn.handle.lock().await.channel_open_session().await.ok()?;
            let program = shell_escape(include_str!("read_batch.py"));
            let command = format!("python3 -I -S -u -c {program}");
            channel.exec(true, command.as_bytes()).await.ok()?;
            exchange(channel.into_stream(), &dir, segments).await
        };
        let reply = timeout(Duration::from_secs(15), fetch).await.ok().flatten();
        if reply.is_none() {
            // 拒绝执行、通道不足、目录有链接、文件被压缩清理或回复不完整，均不改变同步结果。
            // 本次连接先退回普通读，直到监听重新握手成功。
            session.batch_ready.store(false, Ordering::Release);
        }
        inner.touch().await;
        reply
    }
}

async fn exchange(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    dir: &str,
    segments: &[(u64, u64)],
) -> Option<Vec<Vec<u8>>> {
    let mut hello = [0; HELLO.len()];
    stream.read_exact(&mut hello).await.ok()?;
    if hello != HELLO {
        return None;
    }
    let mut request = serde_json::to_vec(&(dir, segments)).ok()?;
    request.push(b'\n');
    stream.write_all(&request).await.ok()?;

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

    #[tokio::test]
    async fn never_send_the_directory_to_an_unrecognized_command() {
        let (client, mut server) = tokio::io::duplex(1024);
        server.write_all(&[0; HELLO.len()]).await.unwrap();
        assert!(exchange(client, "/test", &[(1, 1)]).await.is_none());
        assert_eq!(server.read(&mut [0]).await.unwrap(), 0);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn helper_uses_only_regular_files_under_the_requested_directory() {
        use std::os::unix::fs::symlink;
        use std::process::Stdio;
        use tokio::process::Command;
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
            let child = Command::new("python3")
                .args(["-I", "-S", "-u", "-c", include_str!("read_batch.py")])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn();
            if matches!(&child,Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
                return;
            }
            let mut child = child.unwrap();
            let stream = tokio::io::join(child.stdout.take().unwrap(), child.stdin.take().unwrap());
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
