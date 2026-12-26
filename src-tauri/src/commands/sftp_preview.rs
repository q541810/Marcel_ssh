//! 图片预览的临时文件只在下载成功后交给查看器，其余路径由 TempDir 回收。

use std::path::{Path, PathBuf};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::sync::watch;

use super::sftp_sysopen::sanitize_sysopen_component;
use crate::error::AppError;
use crate::ssh::sftp_transfer::{check_cancelled, ProgressThrottle};

pub(super) async fn download(
    mut remote: impl AsyncRead + Unpin,
    total: u64,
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
    let mut written = 0;
    let mut buf = vec![0u8; 128 * 1024];
    let result = loop {
        let n = tokio::select! {
            biased;
            _ = cancel.changed() => break Err(AppError::Cancelled("预览已取消".into())),
            result = remote.read(&mut buf) => match result {
                Ok(0) => break Ok(()),
                Ok(n) => n,
                Err(e) => break Err(AppError::Ssh(format!("读取远程文件失败: {e}"))),
            },
        };
        written += n as u64;
        // 仍读到 EOF 才算成功，源文件追加时不写入超出预期的字节，也不报超过 100% 的进度。
        if written > total {
            break Err(AppError::Ssh(format!(
                "下载后大小与预期不一致：预期 {total} 字节，实际 {written} 字节，可能有程序正在更改此文件"
            )));
        }
        if let Err(e) = local.write_all(&buf[..n]).await {
            break Err(AppError::Ssh(format!("写入本地文件失败: {e}")));
        }
        if written == total || throttle.should_emit(written) {
            progress(written, total);
        }
    };
    // 即使取消也等 Tokio 交还文件句柄，避免 Windows 上后台写入与目录回收并发。
    let flush = local.flush().await;
    drop(local);
    result?;
    flush.map_err(|e| AppError::Ssh(format!("刷新本地文件失败: {e}")))?;
    check_cancelled(cancel, "预览已取消")?;
    if written < total {
        return Err(AppError::Ssh(format!(
            "下载不完整：预期 {total} 字节，实际 {written} 字节"
        )));
    }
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
    use std::time::Duration;

    #[tokio::test]
    async fn close_interrupts_a_stalled_read_and_removes_only_its_own_directory() {
        let root = tempfile::tempdir().unwrap();
        let other = root.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let registry = CancellationRegistry::new();
        let registration = registry.try_register("preview-a").unwrap();
        let _save = registry.try_register("save-a").unwrap();
        let mut cancel = registration.receiver();
        let (mut writer, reader) = tokio::io::duplex(64);
        writer.write_all(b"part").await.unwrap();
        let (ready, mut first_part) = tokio::sync::mpsc::unbounded_channel();
        let transfer = download(reader, 10, root.path(), "a.png", &mut cancel, |n, total| {
            ready.send((n, total)).unwrap();
        });
        tokio::pin!(transfer);
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                result = &mut transfer => panic!("提前返回: {result:?}"),
                item = first_part.recv() => assert_eq!(item, Some((4, 10))),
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
        for expected in [0, 2, 10] {
            let result = download(
                &b"image"[..],
                expected,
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
    async fn complete_preview_keeps_original_bytes_and_first_and_last_progress() {
        let root = tempfile::tempdir().unwrap();
        let (_sender, mut cancel) = watch::channel(false);
        let bytes = vec![17u8; 1024 * 1024 + 73];
        let size = bytes.len() as u64;
        let mut events = Vec::new();
        let path = download(
            &bytes[..],
            size,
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
