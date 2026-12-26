//! 图片预览的临时文件只在下载成功后交给查看器，其余路径由 TempDir 回收。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use russh_sftp::client::{error::Error as SftpError, RawSftpSession};
use russh_sftp::protocol::{FileAttributes, OpenFlags, StatusCode};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

use super::sftp_sysopen::sanitize_sysopen_component;
use super::MAX_PREVIEW_IMAGE_BYTES;
use crate::error::AppError;
use crate::ssh::sftp_transfer::{check_cancelled, copy_remote_contents, ProgressThrottle};

pub(super) struct RemoteImage {
    raw: Arc<RawSftpSession>,
    handle: String,
    read_chunk: u32,
    total: u64,
}

pub(super) async fn open(
    raw: RawSftpSession,
    path: &str,
    read_chunk: u32,
) -> Result<RemoteImage, AppError> {
    let metadata = raw
        .stat(path)
        .await
        .map_err(|e| AppError::Ssh(format!("读取文件信息失败: {e}")))?
        .attrs;
    if !metadata.is_regular() {
        return Err(AppError::Ssh("只能预览普通文件".into()));
    }
    let total = metadata.len();
    if total > MAX_PREVIEW_IMAGE_BYTES {
        return Err(AppError::Ssh(format!(
            "图片过大 ({} MB)，预览上限为 {} MB，请使用下载功能",
            total / (1024 * 1024),
            MAX_PREVIEW_IMAGE_BYTES / (1024 * 1024)
        )));
    }
    // 与 SftpSession::open_with_flags 一致。Default 会附带目录权限、属主等属性。
    let handle = raw
        .open(path, OpenFlags::READ, FileAttributes::empty())
        .await
        .map_err(|e| AppError::Ssh(format!("打开远程文件失败: {e}")))?
        .handle;
    Ok(RemoteImage {
        raw: Arc::new(raw),
        handle,
        read_chunk,
        total,
    })
}

pub(super) async fn download(
    remote: RemoteImage,
    root: &Path,
    basename: &str,
    cancel: &mut watch::Receiver<bool>,
    mut progress: impl FnMut(u64, u64),
) -> Result<PathBuf, AppError> {
    check_cancelled(cancel, "预览已取消")?;
    tokio::fs::create_dir_all(root)
        .await
        .map_err(|e| AppError::Ssh(format!("创建预览临时根目录失败: {e}")))?;
    // 预览编号只路由事件和取消，不参与路径拼接。独占目录避免旧请求清理新图。
    let dir = tempfile::Builder::new()
        .prefix("preview-")
        .tempdir_in(root)
        .map_err(|e| AppError::Ssh(format!("创建预览临时目录失败: {e}")))?;
    let safe_name = sanitize_sysopen_component(basename, "preview");
    let target = dir.path().join(&safe_name);
    let part = dir.path().join(format!("{safe_name}.part"));
    let mut local = tokio::fs::File::create(&part)
        .await
        .map_err(|e| AppError::Ssh(format!("创建本地临时文件失败: {e}")))?;
    let mut throttle = ProgressThrottle::new();
    let total = remote.total;
    let result = copy_remote_contents(
        &remote.raw,
        &remote.handle,
        remote.read_chunk,
        &mut local,
        cancel,
        Some(total),
        |written| {
            if written == total || throttle.should_emit(written) {
                progress(written, total);
            }
        },
    )
    .await;
    if let Err(error) = result {
        // 被中断的预取任务可能短暂持有 Arc，主动关闭本次独占通道，不等远端 CLOSE 应答。
        let _ = remote.raw.close_session();
        // Windows 上等后台写入交还文件句柄，再由 TempDir 回收。
        let _ = local.flush().await;
        return Err(error);
    }
    drop(local);
    // 共享拷贝只读 stat 给出的长度。再从原句柄读一个字节确认 EOF，空文件也要查。
    tokio::select! {
        biased;
        _ = cancel.changed() => return Err(AppError::Cancelled("预览已取消".into())),
        result = remote.raw.read(&remote.handle, total, 1) => match result {
            Err(SftpError::Status(status)) if status.status_code == StatusCode::Eof => {}
            Err(e) => return Err(AppError::Ssh(format!("读取远程文件失败: {e}"))),
            // 部分服务器用空 DATA 表示结束。仅在收齐原长度后兼容原 AsyncRead 的行为。
            Ok(data) if data.data.is_empty() => {}
            Ok(_) => return Err(AppError::Ssh(format!(
                "下载后大小与预期不一致：预期 {total} 字节，实际超过预期，可能有程序正在更改此文件"
            ))),
        },
    }
    // 成功时所有预取任务都已回收，释放唯一持有者即关闭独占 SFTP 通道。
    drop(remote);
    tokio::fs::rename(&part, &target)
        .await
        .map_err(|e| AppError::Ssh(format!("保存预览文件失败: {e}")))?;
    check_cancelled(cancel, "预览已取消")?;
    let _ = dir.keep();
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::CancellationRegistry;
    use russh_sftp::{
        protocol::{Attrs, Data, Handle},
        server,
    };
    use std::time::Duration;

    enum End {
        Eof,
        Empty,
        Error,
        Stall(Arc<tokio::sync::Notify>),
    }

    struct Reader {
        bytes: Vec<u8>,
        total: u64,
        end: End,
    }

    impl server::Handler for Reader {
        type Error = StatusCode;
        fn unimplemented(&self) -> Self::Error {
            StatusCode::OpUnsupported
        }
        async fn stat(&mut self, id: u32, _: String) -> Result<Attrs, StatusCode> {
            Ok(Attrs {
                id,
                attrs: FileAttributes {
                    permissions: Some(0o100644),
                    size: Some(self.total),
                    ..FileAttributes::empty()
                },
            })
        }
        async fn open(
            &mut self,
            id: u32,
            _: String,
            flags: OpenFlags,
            attrs: FileAttributes,
        ) -> Result<Handle, StatusCode> {
            assert_eq!(flags.bits(), OpenFlags::READ.bits());
            assert!(attrs.size.is_none() && attrs.permissions.is_none());
            assert!(attrs.uid.is_none() && attrs.gid.is_none());
            assert!(attrs.atime.is_none() && attrs.mtime.is_none());
            Ok(Handle {
                id,
                handle: "original".into(),
            })
        }
        async fn read(
            &mut self,
            id: u32,
            handle: String,
            offset: u64,
            len: u32,
        ) -> Result<Data, StatusCode> {
            assert_eq!(handle, "original");
            let rest = self.bytes.get(offset as usize..).unwrap_or_default();
            if rest.is_empty() {
                return match &self.end {
                    End::Eof => Err(StatusCode::Eof),
                    End::Empty => Ok(Data { id, data: vec![] }),
                    End::Error => Err(StatusCode::Failure),
                    End::Stall(ready) => {
                        ready.notify_one();
                        std::future::pending().await
                    }
                };
            }
            Ok(Data {
                id,
                data: rest[..rest.len().min(len as usize)].to_vec(),
            })
        }
    }

    async fn image(bytes: Vec<u8>, total: u64, end: End) -> RemoteImage {
        let (client, peer) = tokio::io::duplex(64 * 1024);
        server::run(peer, Reader { bytes, total, end }).await;
        let raw = RawSftpSession::new(client);
        raw.init().await.unwrap();
        open(raw, "/image.png", 128 * 1024).await.unwrap()
    }

    #[tokio::test]
    async fn close_interrupts_a_stalled_read_and_removes_only_its_own_directory() {
        // 还需继续读正文，以及正文读完、正在确认 EOF 两种情况。
        for total in [10, 4] {
            cancel_stalled_preview(total).await;
        }
    }

    async fn cancel_stalled_preview(total: u64) {
        let root = tempfile::tempdir().unwrap();
        let other = root.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let registry = CancellationRegistry::new();
        let registration = registry.try_register("preview-a").unwrap();
        let _save = registry.try_register("save-a").unwrap();
        let mut cancel = registration.receiver();
        let stalled = Arc::new(tokio::sync::Notify::new());
        let reader = image(b"part".to_vec(), total, End::Stall(stalled.clone())).await;
        let transfer = download(reader, root.path(), "a.png", &mut cancel, |_, _| {});
        tokio::pin!(transfer);
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                result = &mut transfer => panic!("提前返回: {result:?}"),
                _ = stalled.notified() => {}
            }
            assert!(registry.cancel("preview-a"));
            assert!(matches!(transfer.await, Err(AppError::Cancelled(_))));
        })
        .await
        .expect("未等到 EOF 也应能取消");
        assert!(registry.is_registered("save-a"));
        assert!(other.is_dir());
        assert_eq!(root.path().read_dir().unwrap().count(), 1);
    }

    #[tokio::test]
    async fn changed_size_leaves_no_partial_preview() {
        let root = tempfile::tempdir().unwrap();
        let (_sender, mut cancel) = watch::channel(false);
        for (expected, end) in [
            (0, End::Eof),
            (2, End::Eof),
            (10, End::Eof),
            (10, End::Empty),
            (5, End::Error),
        ] {
            let result = download(
                image(b"image".to_vec(), expected, end).await,
                root.path(),
                "a.png",
                &mut cancel,
                |n, total| assert!(n <= total),
            )
            .await;
            assert!(matches!(result, Err(AppError::Ssh(_))));
            assert_eq!(root.path().read_dir().unwrap().count(), 0);
        }
    }

    #[tokio::test]
    async fn empty_data_after_exact_length_is_compatible_with_async_read() {
        let root = tempfile::tempdir().unwrap();
        let (_sender, mut cancel) = watch::channel(false);
        for bytes in [b"image".to_vec(), vec![]] {
            let path = download(
                image(bytes.clone(), bytes.len() as u64, End::Empty).await,
                root.path(),
                "a.png",
                &mut cancel,
                |_, _| {},
            )
            .await
            .unwrap();
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
    }

    #[tokio::test]
    async fn empty_file_requires_eof_without_fake_progress() {
        let root = tempfile::tempdir().unwrap();
        let (_sender, mut cancel) = watch::channel(false);
        let file = download(
            image(Vec::new(), 0, End::Eof).await,
            root.path(),
            "empty.png",
            &mut cancel,
            |_, _| panic!("空文件无正文进度"),
        )
        .await
        .unwrap();
        assert_eq!(file.metadata().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn complete_preview_keeps_original_bytes_and_first_and_last_progress() {
        let root = tempfile::tempdir().unwrap();
        let (_sender, mut cancel) = watch::channel(false);
        let bytes: Vec<u8> = (0..1024 * 1024 + 73).map(|i| (i % 251) as u8).collect();
        let size = bytes.len() as u64;
        let mut events = Vec::new();
        let path = download(
            image(bytes.clone(), size, End::Eof).await,
            root.path(),
            "s:1.png",
            &mut cancel,
            |n, total| events.push((n, total)),
        )
        .await
        .unwrap();
        assert_eq!(events.first(), Some(&(128 * 1024, size)));
        assert_eq!(events.last(), Some(&(size, size)));
        assert_eq!(path.file_name().unwrap(), "s_1.png");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(path.parent().unwrap().read_dir().unwrap().count(), 1);
    }
}
