//! 文件夹上传引擎 —— 自 `commands/sftp.rs` 整体外迁。
//!
//! 本地目录收集条目 → 打包 zip（可取消、带进度）→ 流式上传到远端 /tmp →
//! 远端 unzip 解压。阶段进度经 `sftp-folder-upload-status` 事件推送，
//! 字节进度复用 `sftp-upload-progress`，完成复用 `sftp-upload-done`。

use russh_sftp::protocol::OpenFlags;
use serde_json::json;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::AppHandle;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::command_exec::CommandSource;
use crate::emit_event;
use crate::error::AppError;
use crate::ssh::sftp_transfer::{check_cancelled, ProgressThrottle};
use crate::util::{shell_escape, validate_local_path, validate_sftp_remote_path};

use super::{command_reported_ok, run_extract};

fn folder_upload_percent(phase: &str, written: u64, total: u64) -> u8 {
    let ratio = if total > 0 {
        (written.min(total) as f64 / total as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };

    match phase {
        "checking" => 5,
        "zipping" => (5.0 + ratio * 30.0).round() as u8,
        "uploading" => (35.0 + ratio * 50.0).round() as u8,
        "extracting" => 90,
        _ => 0,
    }
}

/// 打包时传输中心只显示整数百分比。首项、末项和每次显示变化都通知，
/// 其余条目照常检查取消和打包，省掉重复的跨端事件和界面更新。
fn zip_progress_events(mut emit: impl FnMut(u64, u64)) -> impl FnMut(u64, u64) {
    let mut last_percent = None;
    move |written, total| {
        let percent = folder_upload_percent("zipping", written, total);
        if last_percent != Some(percent) || written == total {
            last_percent = Some(percent);
            emit(written, total);
        }
    }
}

fn emit_folder_upload_status(
    app: &AppHandle,
    upload_id: &str,
    phase: &str,
    written: u64,
    total: u64,
) {
    emit_event(
        app,
        "sftp-folder-upload-status",
        json!({
            "uploadId": upload_id,
            "phase": phase,
            "written": written,
            "total": total,
            "percent": folder_upload_percent(phase, written, total),
        }),
    );
}

fn zip_local_folder<F>(
    local_path: &Path,
    compression_level: i64,
    cancelled: &AtomicBool,
    mut on_progress: F,
) -> Result<std::fs::File, AppError>
where
    F: FnMut(u64, u64),
{
    let tmp_dir = std::env::temp_dir().join("marcel-ssh-zip");
    std::fs::create_dir_all(&tmp_dir)
        .map_err(|e| AppError::Ssh(format!("创建临时目录失败: {}", e)))?;

    // 压缩和上传共用一个匿名临时文件，出错、取消或正常结束时随句柄关闭自动清理。
    let zip_file = tempfile::tempfile_in(&tmp_dir)
        .map_err(|e| AppError::Ssh(format!("创建本地zip文件失败: {}", e)))?;
    let mut zip_writer = zip::ZipWriter::new(zip_file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .compression_level(Some(compression_level));

    // 只保留本机路径。写入当前条目时再借用相对路径，已处理的路径随迭代释放。
    let mut entries = Vec::new();
    collect_dir_entries(local_path, &mut entries)?;
    let total_files = entries.len();
    let mut processed: usize = 0;

    for full_path in entries {
        if cancelled.load(Ordering::Relaxed) {
            return Err(AppError::Ssh("上传已取消".into()));
        }
        let rel_path = full_path
            .strip_prefix(local_path)
            .map_err(|e| AppError::Ssh(format!("获取本地相对路径失败: {e}")))?;
        if full_path.is_dir() {
            zip_writer
                .add_directory_from_path(rel_path, options)
                .map_err(|e| AppError::Ssh(format!("zip添加目录失败: {e}")))?;
        } else {
            let mut file = std::fs::File::open(&full_path).map_err(|e| {
                AppError::Ssh(format!("打开本地文件失败 {}: {e}", full_path.display()))
            })?;
            zip_writer
                .start_file_from_path(rel_path, options)
                .map_err(|e| AppError::Ssh(format!("zip添加文件失败: {e}")))?;
            std::io::copy(&mut file, &mut zip_writer)
                .map_err(|e| AppError::Ssh(format!("zip写入文件失败: {e}")))?;
        }
        processed += 1;
        on_progress(processed as u64, total_files as u64);
        log::debug!(
            "zip打包进度: {}/{} ({})",
            processed,
            total_files,
            rel_path.display()
        );
    }

    let mut file = zip_writer
        .finish()
        .map_err(|e| AppError::Ssh(format!("zip打包完成失败: {e}")))?;
    std::io::Seek::rewind(&mut file)
        .map_err(|e| AppError::Ssh(format!("重置zip读取位置失败: {e}")))?;
    Ok(file)
}

fn local_entries(
    dir: &Path,
) -> Result<impl Iterator<Item = Result<std::fs::DirEntry, AppError>>, AppError> {
    let entries = std::fs::read_dir(dir)
        .map_err(|e| AppError::Ssh(format!("读取本地目录失败 {}: {}", dir.display(), e)))?;
    Ok(entries.map(|entry| entry.map_err(|e| AppError::Ssh(format!("读取目录条目失败: {}", e)))))
}

fn collect_dir_entries(dir: &Path, entries: &mut Vec<PathBuf>) -> Result<(), AppError> {
    for entry in local_entries(dir)? {
        let entry = entry?;
        let file_type = entry
            .file_type()
            .map_err(|e| AppError::Ssh(format!("获取文件类型失败: {}", e)))?;

        if file_type.is_dir() {
            let full_path = entry.path();
            entries.push(full_path.clone());
            collect_dir_entries(&full_path, entries)?;
        } else if file_type.is_file() {
            entries.push(entry.path());
        }
    }
    Ok(())
}

fn local_folder_is_empty(dir: &Path) -> Result<bool, AppError> {
    // 仍检查每个条目的读取错误，不为判空保留整份文件名。
    let mut empty = true;
    for entry in local_entries(dir)? {
        entry?;
        empty = false;
    }
    Ok(empty)
}

fn find_name_collisions(
    mut local: HashSet<String>,
    remote: impl Iterator<Item = String>,
) -> Vec<String> {
    let mut collisions = Vec::new();
    for name in remote {
        if name != "." && name != ".." && local.remove(&name) {
            collisions.push(name);
        }
    }
    collisions.sort_unstable();
    collisions
}

/// 文件夹上传编排（`sftp_upload_folder_stream` 命令的实现主体，薄壳留在
/// sftp.rs，签名与错误不变）：校验 → 冲突预检 → 空目录特判 → zip 打包
/// （spawn_blocking，取消经 watch→AtomicBool 桥接）→ 流式上传 → 远端解压，
/// 收尾每条出口都删远端临时压缩包。
pub(super) async fn upload_folder_stream(
    app: AppHandle,
    state: &crate::AppState,
    session_id: String,
    local_path: String,
    remote_path: String,
    upload_id: String,
    flat: bool,
) -> Result<(), AppError> {
    let local_path = validate_local_path(&local_path)?;
    let remote_path = validate_sftp_remote_path(&remote_path)?;

    let _cancel_registration = state.upload_cancel.register(&upload_id);
    let mut cancel_rx = _cancel_registration.receiver();

    let local = Path::new(&local_path);
    if !local.is_dir() {
        return Err(AppError::Ssh("本地路径不是目录".into()));
    }

    check_cancelled(&cancel_rx, "上传已取消")?;
    emit_folder_upload_status(&app, &upload_id, "checking", 0, 1);

    let check_cmd = crate::ssh::sftp_extract::build_unzip_check_cmd();
    let check_output = state
        .command_exec
        .exec_simple(&app, &session_id, check_cmd, CommandSource::SystemTask)
        .await?;
    if !crate::ssh::sftp_extract::has_unzip(&check_output) {
        return Err(AppError::Ssh(
            "远端服务器缺少 unzip，无法解压文件夹上传包。请安装 unzip 后重试。".into(),
        ));
    }

    check_cancelled(&cancel_rx, "上传已取消")?;

    if flat {
        let local_names = local_entries(local)?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<Result<HashSet<_>, AppError>>()?;
        let sftp_check = state.ssh_manager.open_sftp(&session_id).await?;
        let remote = sftp_check
            .read_dir(&remote_path)
            .await
            .map_err(|e| AppError::Ssh(format!("读取远端目录失败: {}", e)))?;
        drop(sftp_check);
        let collisions = find_name_collisions(local_names, remote.map(|entry| entry.file_name()));
        if !collisions.is_empty() {
            return Err(AppError::Ssh(format!(
                "远端目录已存在同名条目：{}，请先处理后再上传",
                collisions.join("、")
            )));
        }
    } else {
        let sftp_check = state.ssh_manager.open_sftp(&session_id).await?;
        if sftp_check.metadata(&remote_path).await.is_ok() {
            return Err(AppError::Ssh(
                "远端已存在同名目录，请重命名或选择上传到当前目录".into(),
            ));
        }
    }

    check_cancelled(&cancel_rx, "上传已取消")?;

    // 空文件夹特判：zip 对空目录只能写出 22 字节的空归档，远端 unzip 大概率
    // 非 0 退出，整条 `&&` 链当场断掉——连目标目录都不会建（用户看到「上传失败」
    // 却也不知道其实什么都没传）。这里直接跳过 zip / 上传 / 解压：
    // 非 flat 模式只需在远端建出这个空目录；flat 模式目标目录已存在，无事可做。
    if local_folder_is_empty(local)? {
        if !flat {
            // 用 OK 标记判定成功：exec_simple 对非零退出码也返回 Ok(output)，
            // 只看是否 Err 会把「权限不足」当成功。
            let cmd = format!("mkdir -p {} && echo OK", shell_escape(&remote_path));
            let output = state
                .command_exec
                .exec_simple(&app, &session_id, &cmd, CommandSource::SystemTask)
                .await?;
            if !command_reported_ok(&output) {
                return Err(AppError::Ssh(format!(
                    "创建远端目录失败: {}",
                    output.trim()
                )));
            }
            state.ssh_manager.files_changed();
        }
        emit_event(&app, "sftp-upload-done", json!({ "uploadId": &upload_id }));
        return Ok(());
    }

    emit_folder_upload_status(&app, &upload_id, "zipping", 0, 1);

    let compression_level = state
        .settings
        .read()
        .await
        .folder_upload_compression_level
        .clamp(0, 9);

    let local_path_owned = local_path.clone();
    let zip_app = app.clone();
    let zip_upload_id = upload_id.clone();
    let cancelled = std::sync::Arc::new(AtomicBool::new(false));
    let cancelled_clone = cancelled.clone();
    let cancelled_weak = Arc::downgrade(&cancelled);

    // Background task: watch for cancellation signal and set the atomic flag
    {
        let mut rx = cancel_rx.clone();
        let weak = cancelled_weak;
        tokio::spawn(async move {
            loop {
                if rx.changed().await.is_err() {
                    break;
                }
                if *rx.borrow() {
                    if let Some(flag) = weak.upgrade() {
                        flag.store(true, Ordering::Relaxed);
                    }
                    break;
                }
            }
        });
    }

    let zip_file = tokio::task::spawn_blocking(move || {
        zip_local_folder(
            Path::new(&local_path_owned),
            compression_level,
            &cancelled_clone,
            zip_progress_events(|written, total| {
                emit_folder_upload_status(&zip_app, &zip_upload_id, "zipping", written, total);
            }),
        )
    })
    .await
    .map_err(|e| AppError::Ssh(format!("zip打包任务失败: {}", e)))??;

    let total = zip_file
        .metadata()
        .map_err(|e| AppError::Ssh(format!("读取zip文件信息失败: {e}")))?
        .len();
    let mut local_file = tokio::fs::File::from_std(zip_file);

    // 打包体积同样不设上限（压缩包大小由目录内容决定，超限与否不再由本机判定）。
    emit_folder_upload_status(&app, &upload_id, "uploading", 0, total);

    let sftp = state.ssh_manager.open_sftp(&session_id).await?;

    let tmp_remote = format!("/tmp/marcel-upload-{}.zip", uuid::Uuid::new_v4());

    let mut remote_file = sftp
        .open_with_flags(
            &tmp_remote,
            OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
        )
        .await
        .map_err(|e| AppError::Ssh(format!("创建远程临时文件失败: {e}")))?;

    let mut buf = vec![0u8; 131072];
    let mut written: u64 = 0;
    // 同一套进度节流：这段循环每个 chunk 会发两条事件（进度 + 阶段状态），
    // 一个 2GB 的包按 128KB 切是 3 万多次事件，全打给前端 store。
    let mut throttle = ProgressThrottle::new();

    let upload_result: Result<(), AppError> = async {
        loop {
            check_cancelled(&cancel_rx, "上传已取消")?;

            let n = tokio::select! {
                result = local_file.read(&mut buf) => {
                    result.map_err(|e| AppError::Ssh(format!("读取本地zip文件失败: {}", e)))?
                }
                _ = cancel_rx.changed() => return Err(AppError::Ssh("上传已取消".into())),
            };

            if n == 0 {
                break;
            }

            tokio::select! {
                result = tokio::io::AsyncWriteExt::write_all(&mut remote_file, &buf[..n]) => {
                    result.map_err(|e| AppError::Ssh(format!("写入远程文件失败: {}", e)))?;
                }
                _ = cancel_rx.changed() => return Err(AppError::Ssh("上传已取消".into())),
            }

            written += n as u64;

            if !throttle.should_emit(written) {
                continue;
            }

            emit_event(
                &app,
                "sftp-upload-progress",
                json!({ "uploadId": &upload_id, "written": written, "total": total }),
            );
            emit_folder_upload_status(&app, &upload_id, "uploading", written, total);
        }

        tokio::select! {
            result = remote_file.flush() => {
                result.map_err(|e| AppError::Ssh(format!("刷新远程文件失败: {}", e)))?;
            }
            _ = cancel_rx.changed() => return Err(AppError::Ssh("上传已取消".into())),
        }

        Ok(())
    }
    .await;

    drop(remote_file);
    drop(sftp);

    drop(local_file);

    // 收尾：上传之后的每条出口（上传失败/取消、字节数不符、解压失败、超时、
    // 成功）都必须删掉远端临时压缩包。原实现只在「上传失败」时删，成功或
    // 解压失败都会把整包 zip 永远留在 /tmp。
    let outcome: Result<(), AppError> = async {
        if upload_result.is_err() {
            return upload_result;
        }

        if written != total {
            return Err(AppError::Ssh(format!(
                "上传不完整：预期 {} 字节，实际上传 {} 字节",
                total, written
            )));
        }

        check_cancelled(&cancel_rx, "上传已取消")?;
        emit_folder_upload_status(&app, &upload_id, "extracting", 0, 1);

        let exec_cmd = crate::ssh::sftp_extract::build_extract_cmd(&tmp_remote, &remote_path);
        run_extract(&app, state, &session_id, exec_cmd).await?;

        emit_event(&app, "sftp-upload-done", json!({ "uploadId": &upload_id }));

        Ok(())
    }
    .await;

    if let Ok(sftp) = state.ssh_manager.open_sftp(&session_id).await {
        let _ = sftp.remove_file(&tmp_remote).await;
    }

    outcome
}

#[cfg(test)]
mod tests {
    use super::{
        find_name_collisions, folder_upload_percent, local_folder_is_empty, zip_local_folder,
        zip_progress_events,
    };
    use std::io::Read;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn zip_stream_preserves_paths_contents_progress_and_cancel() {
        let source = tempfile::tempdir().unwrap();
        let root = source.path().join(".");
        assert!(local_folder_is_empty(&root).unwrap());
        std::fs::create_dir_all(root.join("文件 夹/🙂")).unwrap();
        let bytes: Vec<_> = (0..=255u8).cycle().take(131073).collect();
        std::fs::write(root.join("文件 夹/.数据"), &bytes).unwrap();
        assert!(!local_folder_is_empty(&root).unwrap());
        let cancelled = AtomicBool::new(false);
        let mut progress = vec![];
        let file =
            zip_local_folder(&root, 6, &cancelled, |n, total| progress.push((n, total))).unwrap();
        assert_eq!(progress, [(1, 3), (2, 3), (3, 3)]);
        let mut archive = zip::ZipArchive::new(file).unwrap();
        assert_eq!(archive.len(), 3);
        assert_eq!(archive.by_index(0).unwrap().name(), "文件 夹/");
        assert!(archive.by_name("文件 夹/🙂/").unwrap().is_dir());
        let mut actual = vec![];
        archive
            .by_name("文件 夹/.数据")
            .unwrap()
            .read_to_end(&mut actual)
            .unwrap();
        assert_eq!(actual, bytes);
        let result = zip_local_folder(
            &root,
            6,
            &cancelled,
            zip_progress_events(|n, _| {
                assert_eq!(n, 1);
                cancelled.store(true, Ordering::Relaxed);
            }),
        );
        assert!(result.is_err());
    }

    #[test]
    fn zip_progress_keeps_first_last_and_all_visible_changes() {
        for total in [1, 2, 30, 60, 61, 10_000] {
            let mut events = Vec::new();
            {
                let mut progress = zip_progress_events(|n, count| events.push((n, count)));
                for n in 1..=total {
                    progress(n, total);
                }
            }
            assert_eq!(events.first(), Some(&(1, total)));
            assert_eq!(events.last(), Some(&(total, total)));
            let mut visible = (1..=total)
                .map(|n| folder_upload_percent("zipping", n, total))
                .collect::<Vec<_>>();
            visible.dedup();
            let mut reported = events
                .iter()
                .map(|&(n, count)| folder_upload_percent("zipping", n, count))
                .collect::<Vec<_>>();
            reported.dedup();
            assert_eq!(reported, visible);
            assert!(events.len() <= visible.len() + 1);
            if total == 10_000 {
                assert_eq!(events.len(), 32);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn zip_opens_native_filename_and_skips_symlinks() {
        use std::os::unix::{ffi::OsStrExt, fs::symlink};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(std::ffi::OsStr::from_bytes(b"a\xff"));
        std::fs::write(&path, b"original").unwrap();
        symlink(&path, dir.path().join("link")).unwrap();
        let file = zip_local_folder(dir.path(), 6, &AtomicBool::new(false), |_, _| {}).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        assert_eq!(archive.len(), 1);
        let mut data = vec![];
        archive
            .by_name("a\u{fffd}")
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(data, b"original");
    }

    #[test]
    fn anonymous_zip_is_ready_to_stream_and_supports_cancellation() {
        let source = tempfile::tempdir().unwrap();
        std::fs::write(source.path().join("test.txt"), b"hello").unwrap();
        let pack =
            |cancel| super::zip_local_folder(source.path(), 6, &AtomicBool::new(cancel), |_, _| {});
        assert!(pack(true).is_err());
        let mut file = pack(false).unwrap();
        assert_eq!(std::io::Seek::stream_position(&mut file).unwrap(), 0);
        let mut archive = zip::ZipArchive::new(file).unwrap();
        assert_eq!(archive.by_name("test.txt").unwrap().size(), 5);
    }

    #[test]
    fn maps_folder_upload_phases_to_overall_percent() {
        assert_eq!(folder_upload_percent("checking", 0, 0), 5);
        assert_eq!(folder_upload_percent("zipping", 0, 10), 5);
        assert_eq!(folder_upload_percent("zipping", 5, 10), 20);
        assert_eq!(folder_upload_percent("zipping", 10, 10), 35);
        assert_eq!(folder_upload_percent("uploading", 0, 100), 35);
        assert_eq!(folder_upload_percent("uploading", 50, 100), 60);
        assert_eq!(folder_upload_percent("uploading", 100, 100), 85);
        assert_eq!(folder_upload_percent("extracting", 0, 0), 90);
    }

    #[test]
    fn clamps_folder_upload_progress_ratio() {
        assert_eq!(folder_upload_percent("uploading", 150, 100), 85);
        assert_eq!(folder_upload_percent("unknown", 0, 0), 0);
    }

    #[test]
    fn collisions_are_sorted_unique_and_ignore_special_entries() {
        let check = |local: &[&str], remote: &[&str]| {
            find_name_collisions(
                local.iter().map(|s| s.to_string()).collect(),
                remote.iter().map(|s| s.to_string()),
            )
        };
        assert!(check(&[], &[]).is_empty());
        assert!(check(&["a.txt"], &[]).is_empty());
        assert!(check(&[], &["a.txt"]).is_empty());
        assert!(check(&["a.txt", "lib"], &["b.txt", "doc"]).is_empty());
        assert_eq!(
            check(
                &["z.txt", "z.txt", "lib", ".", ".."],
                &["z.txt", "lib", "other", "lib", ".", ".."]
            ),
            ["lib", "z.txt"]
        );
    }
}
