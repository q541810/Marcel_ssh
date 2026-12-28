//! 共享单文件 SFTP 传输。调用方负责校验路径、打开文件和会话、登记取消。

use std::path::Path;
use std::time::Duration;

use russh_sftp::protocol::OpenFlags;
use serde_json::json;
use tauri::AppHandle;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::sftp_atomic::{
    commit_new_file, prepare_upload_target, remote_parent_path, remote_sidecar_path,
    MAX_READ_FILE_BYTES,
};
use crate::emit_event;
use crate::error::AppError;
#[cfg(not(target_os = "android"))]
use crate::util::{open_content_uri_file, ContentOpenMode};

/// 进度事件节流阈值：距上次推送至少 100ms、或新增至少 1MB 才再推一次。
/// 一次 2GB 的传输按 128KB 一次会推 ~1.6 万次事件、每次都写前端 store；节流只影响
/// 中间进度，完成 / 失败 / 取消的收尾事件照旧发送，终态不会漏。
const PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(100);
const PROGRESS_MIN_BYTES: u64 = 1024 * 1024;

/// 节流判定（拆成纯函数便于测试）：间隔够久或新增字节够多才该发。
fn progress_due(elapsed: Duration, last_written: u64, written: u64) -> bool {
    elapsed >= PROGRESS_MIN_INTERVAL || written.saturating_sub(last_written) >= PROGRESS_MIN_BYTES
}

/// 单个传输实例的进度节流器：第一次调用立即放行（进度条马上出现），
/// 之后按 [`progress_due`] 判定。
pub(crate) struct ProgressThrottle {
    last_emit: std::time::Instant,
    last_written: u64,
    emitted: bool,
}

impl ProgressThrottle {
    pub(crate) fn new() -> Self {
        Self {
            last_emit: std::time::Instant::now(),
            last_written: 0,
            emitted: false,
        }
    }

    pub(crate) fn should_emit(&mut self, written: u64) -> bool {
        let now = std::time::Instant::now();
        let due = progress_due(
            now.duration_since(self.last_emit),
            self.last_written,
            written,
        );
        if !self.emitted || due {
            self.emitted = true;
            self.last_emit = now;
            self.last_written = written;
            true
        } else {
            false
        }
    }
}

/// 下载预取的并发 READ 数（与上传写并发同档：russh-sftp 默认 8）。
const DOWNLOAD_PREFETCH_CONCURRENCY: usize = 8;

/// 一次在途预取块的结果；`eof` = 服务器返回 SSH_FX_EOF。
struct PrefetchedChunk {
    offset: u64,
    requested: u32,
    data: Vec<u8>,
    eof: bool,
}

/// 补读仍属于原先的块。前一块迟迟没到时，后面每块至多保留一个缓冲，
/// 避免服务器每次只回几个字节就往等待队列里再塞一个对象。
fn queue_chunk(
    ready: &mut std::collections::BTreeMap<u64, Vec<u8>>,
    offset: u64,
    data: Vec<u8>,
    read_chunk: u32,
) {
    let base = offset - offset % u64::from(read_chunk);
    if offset != base {
        if let Some(prefix) = ready.get_mut(&base) {
            // 同一块的补读只在前一段返回后发出，块内不会乱序。
            debug_assert_eq!(base + prefix.len() as u64, offset);
            prefix.extend_from_slice(&data);
            return;
        }
    }
    // 前半块可能已写出，这时按真实偏移入队即可。
    ready.insert(offset, data);
}

/// content:// 目标的失败清理：SAF 文档无法从应用侧删除，退化为截断到 0，
/// 避免留下半截内容被误当作完整文件。
struct DocumentTarget {
    file: tokio::fs::File,
    #[cfg(target_os = "android")]
    _owner: crate::android_native::DocumentClose,
}

async fn open_destination(_app: &AppHandle, uri: &str) -> Result<DocumentTarget, AppError> {
    #[cfg(target_os = "android")]
    {
        let uri = uri.to_owned();
        let (file, owner) =
            tokio::task::spawn_blocking(move || crate::android_native::document_output(&uri))
                .await
                .ok()
                .flatten()
                .ok_or_else(|| AppError::Ssh("无法创建手机文档，请重新选择保存位置".into()))?;
        Ok(DocumentTarget {
            file: tokio::fs::File::from_std(file),
            _owner: owner,
        })
    }
    #[cfg(not(target_os = "android"))]
    Ok(DocumentTarget {
        file: open_content_uri_file(_app, uri.to_owned(), ContentOpenMode::WriteTruncate).await?,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn stream_to_document(
    app: &AppHandle,
    local_path: &str,
    raw: std::sync::Arc<russh_sftp::client::RawSftpSession>,
    remote_handle: &str,
    read_chunk: u32,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    download_id: &str,
    total: Option<u64>,
) -> Result<u64, AppError> {
    check_cancelled(cancel_rx, "下载已取消")?;
    let mut target = open_destination(app, local_path).await?;
    let result = async {
        let written = stream_remote_to_writer(
            Some(app),
            raw,
            remote_handle,
            read_chunk,
            &mut target.file,
            cancel_rx,
            download_id,
            total,
            None,
        )
        .await?;
        // 云盘提供的写端可能是管道。普通文件在交还给 Android 前显式同步。
        if target
            .file
            .metadata()
            .await
            .is_ok_and(|meta| meta.is_file())
        {
            target
                .file
                .sync_all()
                .await
                .map_err(|e| AppError::Ssh(format!("同步手机文件失败: {e}")))?;
        }
        check_cancelled(cancel_rx, "下载已取消")?;
        Ok(written)
    }
    .await;
    drop(target);
    let written = match result {
        Ok(written) => written,
        Err(e) => {
            if let Ok(empty) = open_destination(app, local_path).await {
                let _ = empty.file.sync_all().await;
            }
            return Err(e);
        }
    };
    emit_event(
        app,
        "sftp-download-done",
        json!({ "downloadId": download_id, "written": written }),
    );
    Ok(written)
}

pub(crate) async fn stream_remote_to_local_file(
    app: Option<&AppHandle>,
    raw: std::sync::Arc<russh_sftp::client::RawSftpSession>,
    remote_handle: &str,
    read_chunk: u32,
    local: &mut tokio::fs::File,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    download_id: &str,
    total: Option<u64>,
    on_progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
) -> Result<u64, AppError> {
    let written = stream_remote_to_writer(
        app,
        raw,
        remote_handle,
        read_chunk,
        local,
        cancel_rx,
        download_id,
        total,
        on_progress,
    )
    .await?;
    tokio::select! {
        result = local.sync_all() => {
            result.map_err(|e| AppError::Ssh(format!("同步本地文件失败: {}", e)))?;
        }
        _ = cancel_rx.changed() => return Err(AppError::Cancelled("下载已取消".into())),
    }

    Ok(written)
}

/// 远程 → 本地文件的分块拷贝循环（含取消、进度事件、结尾 flush）。
/// 返回实际写入字节数；上层负责对目标文件做失败清理。
/// 普通文件下载与移动端内容 URI 下载复用同一流式实现。
///
/// `app` 为 `None` 时跳过进度事件——无头调用方（MCP server）没有前端可通知，
/// 但仍要复用同一份分块/预取/取消/完整性校验逻辑。
pub(crate) async fn stream_remote_to_writer(
    app: Option<&AppHandle>,
    raw: std::sync::Arc<russh_sftp::client::RawSftpSession>,
    remote_handle: &str,
    read_chunk: u32,
    local: &mut (impl tokio::io::AsyncWrite + Unpin),
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    download_id: &str,
    total: Option<u64>,
    on_progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
) -> Result<u64, AppError> {
    let mut throttle = ProgressThrottle::new();
    let written = copy_remote_contents(
        &raw,
        remote_handle,
        read_chunk,
        local,
        cancel_rx,
        total,
        |written| {
            if throttle.should_emit(written) {
                if let Some(callback) = on_progress {
                    callback(written, total.unwrap_or_default());
                }
                if let Some(app) = app {
                    emit_event(
                        app,
                        "sftp-download-progress",
                        json!({ "downloadId": download_id, "written": written, "total": total }),
                    );
                }
            }
        },
    )
    .await?;
    let _ = raw.close(remote_handle).await;
    Ok(written)
}

/// 独占 SFTP 会话上并发预取不同 offset，按序写出，短读自动补齐。
/// 已知长度时恰好读到该长度，未知长度时只发一个 READ，直到服务端明确返回 EOF。
/// 保留读句柄给调用方收尾，图片预览还须在同一文件上检查有无追加。
pub(crate) async fn copy_remote_contents(
    raw: &std::sync::Arc<russh_sftp::client::RawSftpSession>,
    remote_handle: &str,
    read_chunk: u32,
    local: &mut (impl tokio::io::AsyncWrite + Unpin),
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    total: Option<u64>,
    progress: impl FnMut(u64),
) -> Result<u64, AppError> {
    copy_remote_stream(
        raw,
        remote_handle,
        read_chunk,
        local,
        cancel_rx,
        ReadSize::Download(total),
        progress,
    )
    .await
}

enum ReadSize {
    Download(Option<u64>),
    EditorHint(u64),
}

/// 编辑器用 stat 估算并发预取范围，最终以同一文件句柄读到的 EOF 为准。
/// 只保留上限 + 1 字节，调用方仍须检查实际大小，再解码全文。
pub(crate) async fn read_editor_contents(
    raw: russh_sftp::client::RawSftpSession,
    path: &str,
    read_chunk: u32,
    reported_len: u64,
) -> Result<(Vec<u8>, u64), AppError> {
    let handle = raw
        .open(
            path,
            OpenFlags::READ,
            russh_sftp::protocol::FileAttributes::empty(),
        )
        .await
        .map_err(|e| AppError::Ssh(format!("读取文件失败: {e}")))?
        .handle;
    let raw = std::sync::Arc::new(raw);
    let hint = reported_len.min(MAX_READ_FILE_BYTES);
    let mut data = Vec::with_capacity(hint.max(32) as usize + 1);
    let (_tx, mut cancel) = tokio::sync::watch::channel(false);
    let size = copy_remote_stream(
        &raw,
        &handle,
        read_chunk,
        &mut data,
        &mut cancel,
        ReadSize::EditorHint(hint),
        |_| {},
    )
    .await;
    // 这条独占会话只读一次。出错时在途任务也可能短暂持有它。
    let _ = raw.close_session();
    Ok((data, size?))
}

async fn copy_remote_stream(
    raw: &std::sync::Arc<russh_sftp::client::RawSftpSession>,
    remote_handle: &str,
    read_chunk: u32,
    local: &mut (impl tokio::io::AsyncWrite + Unpin),
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    size: ReadSize,
    mut progress: impl FnMut(u64),
) -> Result<u64, AppError> {
    const EOF_STATUS: russh_sftp::protocol::StatusCode = russh_sftp::protocol::StatusCode::Eof;
    if read_chunk == 0 {
        return Err(AppError::Ssh("无效的下载分块大小".into()));
    }
    let editor = matches!(size, ReadSize::EditorHint(_));
    let mut total = match size {
        ReadSize::Download(total) => total,
        // 单块文件直接顺读，避免大小少报时先发一个很小的 READ。
        ReadSize::EditorHint(hint) => (hint > u64::from(read_chunk)).then_some(hint),
    };
    let mut written: u64 = 0;
    let mut inflight: tokio::task::JoinSet<Result<PrefetchedChunk, AppError>> = Default::default();
    // offset → 数据：乱序完成的块按 offset 排好，等前驱到齐再落盘。
    let mut ready: std::collections::BTreeMap<u64, Vec<u8>> = Default::default();
    let mut next_issue: u64 = 0;
    let mut eof_seen = false;

    // 发出一个 READ（offset, len）；预取与短读补读共用。
    let issue = |inflight: &mut tokio::task::JoinSet<Result<PrefetchedChunk, AppError>>,
                 offset: u64,
                 len: u32| {
        let raw = std::sync::Arc::clone(raw);
        let handle = remote_handle.to_string();
        inflight.spawn(async move {
            let result = raw.read(&handle, offset, len).await;
            match result {
                Ok(data) => Ok(PrefetchedChunk {
                    offset,
                    requested: len,
                    data: data.data,
                    eof: false,
                }),
                Err(russh_sftp::client::error::Error::Status(status))
                    if status.status_code == EOF_STATUS =>
                {
                    Ok(PrefetchedChunk {
                        offset,
                        requested: len,
                        data: Vec::new(),
                        eof: true,
                    })
                }
                Err(e) if editor => Err(AppError::Ssh(format!("读取文件失败: I/O: {e}"))),
                Err(e) => Err(AppError::Ssh(format!("读取远程文件失败: {}", e))),
            }
        });
    };

    loop {
        check_cancelled(cancel_rx, "下载已取消")?;

        if let Some(expected) = total {
            // 已知长度：窗口补位；EOF 后不再发新读（等在途的排干）。
            while !eof_seen
                && inflight.len() + ready.len() < DOWNLOAD_PREFETCH_CONCURRENCY
                && next_issue < expected
            {
                let len = (expected - next_issue).min(u64::from(read_chunk)) as u32;
                issue(&mut inflight, next_issue, len);
                next_issue += u64::from(len);
            }
        } else if !eof_seen {
            // 不知道 EOF 位置时只保留一个 READ，避免高 offset 先到的 EOF
            // 让前面尚未补齐的短读漏掉数据。
            let len = if editor && written <= MAX_READ_FILE_BYTES {
                (MAX_READ_FILE_BYTES + 1 - written).min(u64::from(read_chunk)) as u32
            } else {
                read_chunk
            };
            issue(&mut inflight, written, len);
        }

        if inflight.is_empty() {
            if editor && total.is_some() {
                // 高偏移的 EOF 可能比前面的数据先到，此后文件还可能追加。
                // 即使前缀已齐，也必须从连续前缀末端顺读，在原句柄上重新确认 EOF。
                total = None;
                ready.clear();
                eof_seen = false;
                continue;
            }
            break;
        }

        let joined = tokio::select! {
            res = inflight.join_next() => res.expect("inflight 非空"),
            _ = cancel_rx.changed() => return Err(AppError::Cancelled("下载已取消".into())),
        };
        let chunk = joined.map_err(|e| AppError::Ssh(format!("下载任务失败: {}", e)))??;

        if chunk.eof || (editor && chunk.data.is_empty()) {
            // 仅编辑器延续 AsyncRead 对空 DATA 的兼容。下载仍严格校验长度及 EOF。
            eof_seen = true;
            continue;
        }
        let requested = chunk.requested as u64;
        let got = chunk.data.len() as u64;
        if got == 0 || got > requested {
            return Err(AppError::Ssh(format!(
                "远程读取返回无效数据：请求 {requested} 字节，实际 {got} 字节"
            )));
        }
        queue_chunk(&mut ready, chunk.offset, chunk.data, read_chunk);
        if total.is_some() && got < requested && !eof_seen {
            // 短读：服务器单次返回不足请求量，剩余段立即补读。
            issue(&mut inflight, chunk.offset + got, (requested - got) as u32);
        }

        // 只消费连续前缀。
        while let Some(data) = ready.remove(&written) {
            check_cancelled(cancel_rx, "下载已取消")?;
            // 编辑器超限后只计数，仍须报告尾部 I/O 错误。
            if !editor || written <= MAX_READ_FILE_BYTES {
                tokio::select! {
                    result = local.write_all(&data) => {
                        result.map_err(|e| AppError::Ssh(format!("写入本地文件失败: {}", e)))?;
                    }
                    _ = cancel_rx.changed() => return Err(AppError::Cancelled("下载已取消".into())),
                }
            }
            written += data.len() as u64;
            progress(written);
        }
    }

    if let Some(expected) = total {
        if written != expected {
            return Err(AppError::Ssh(format!(
                "下载不完整：预期 {expected} 字节，实际写入 {written} 字节"
            )));
        }
    } else if !eof_seen {
        return Err(AppError::Ssh("下载未收到文件结束标记".into()));
    }

    tokio::select! {
        result = local.flush() => {
            result.map_err(|e| AppError::Ssh(format!("刷新本地文件失败: {}", e)))?;
        }
        _ = cancel_rx.changed() => return Err(AppError::Cancelled("下载已取消".into())),
    }

    Ok(written)
}

/// 每次传输只拥有自己独占创建的临时文件。旧版的 .backup 可能是原文件的
/// 唯一副本，别的 .part 也可能仍在写入；绝不能按文件名扫描和清除它们。
async fn new_download_temp(
    target: &Path,
) -> Result<(tokio::fs::File, tempfile::TempPath), AppError> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_owned();
    let temp = tokio::task::spawn_blocking(move || {
        tempfile::Builder::new()
            .prefix(".marcel-download-")
            .suffix(".part")
            .tempfile_in(parent)
    })
    .await
    .map_err(|e| AppError::Ssh(format!("创建下载临时文件任务失败: {e}")))?
    .map_err(|e| AppError::Ssh(format!("创建下载临时文件失败: {e}")))?;
    let (file, path) = temp.into_parts();
    Ok((tokio::fs::File::from_std(file), path))
}

/// 在同一目录一次提交。不先移走原文件，因此失败或在提交前退出都不需要回滚。
/// 不允许覆盖时由文件系统在提交点判定，不能仅靠事先检查是否存在。
async fn commit_local_download(
    part: tempfile::TempPath,
    target: &Path,
    allow_replace: bool,
    cancel_rx: &tokio::sync::watch::Receiver<bool>,
) -> Result<(), AppError> {
    let target = target.to_owned();
    let cancel = cancel_rx.clone();
    tokio::task::spawn_blocking(move || {
        match std::fs::symlink_metadata(&target) {
            Ok(meta) if meta.is_dir() => {
                return Err(AppError::Ssh("保存路径已存在同名目录".into()))
            }
            Ok(meta) if !meta.is_file() => {
                return Err(AppError::Ssh("保存路径不是普通文件".into()))
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(AppError::Ssh(format!("检查保存路径失败: {e}")));
            }
            _ => {}
        }
        check_cancelled(&cancel, "下载已取消")?;
        if allow_replace {
            part.persist(&target)
        } else {
            part.persist_noclobber(&target)
        }
        .map_err(|e| {
            if !allow_replace && e.error.kind() == std::io::ErrorKind::AlreadyExists {
                AppError::Ssh("本地文件已存在（未允许覆盖）".into())
            } else {
                AppError::Ssh(format!("保存下载文件失败: {}", e.error))
            }
        })?;

        #[cfg(unix)]
        if let Some(parent) = target.parent() {
            if let Ok(dir) = std::fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| AppError::Ssh(format!("保存下载文件任务失败: {e}")))?
}

/// 单文件流式下载的**共享实现**：远端 → 本地 .part 临时文件 → 原子替换。
/// 用户 SFTP 面板（sftp_download_stream）与 Agent 传输工具共用，避免两套实现。
///
/// 事件协议：进度发 `sftp-download-progress{downloadId,written,total}`，完成发
/// `sftp-download-done{downloadId,written}`——`download_id` 由调用方给定（Agent 用
/// `agent-transfer-*` 前缀即可复用前端传输中心的监听与取消按钮）。
/// 取消：`cancel_rx` 被置位即中止并清理 .part；调用方负责把 sender 注册进
/// `AppState::download_cancel`（前端 `sftp_cancel_download` 按 id 触发）。
/// `app` 为 `None` 时跳过进度/完成事件——无头调用方（MCP server）没有前端可通知。
pub(crate) async fn stream_download_single_file(
    app: Option<&AppHandle>,
    raw: std::sync::Arc<russh_sftp::client::RawSftpSession>,
    remote_handle: &str,
    read_chunk: u32,
    total: Option<u64>,
    local_path: &str,
    download_id: &str,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    allow_replace: bool,
    on_progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
) -> Result<u64, AppError> {
    check_cancelled(cancel_rx, "下载已取消")?;
    let target = Path::new(local_path);
    let (mut local, part) = new_download_temp(target).await?;
    let written = stream_remote_to_local_file(
        app,
        raw,
        remote_handle,
        read_chunk,
        &mut local,
        cancel_rx,
        download_id,
        total,
        on_progress,
    )
    .await?;
    drop(local);
    commit_local_download(part, target, allow_replace, cancel_rx).await?;

    // 未知长度到提交时才能报告总量；已知空文件没有中途进度，
    // 也要通知 MCP 已提交 0/0，否则后台任务的字节数字段会一直缺失。
    if matches!(total, None | Some(0)) {
        if let Some(callback) = on_progress {
            callback(written, written);
        }
    }
    if let Some(app) = app {
        emit_event(
            app,
            "sftp-download-done",
            json!({ "downloadId": download_id, "written": written }),
        );
    }

    Ok(written)
}

/// 取消检查：watch 已被置位则返回取消错误。
/// 单文件传输、内容 URI 下载和文件夹上传共用统一取消协议。
pub(crate) fn check_cancelled(
    cancel_rx: &tokio::sync::watch::Receiver<bool>,
    message: &str,
) -> Result<(), AppError> {
    if *cancel_rx.borrow() {
        Err(AppError::Cancelled(message.into()))
    } else {
        Ok(())
    }
}

/// 跨端下载不跟随末端链接。目标检查可取消，第一次改名发出后以提交结果为准。
#[cfg(any(target_os = "android", test))]
pub(super) async fn commit_download_temp_file(
    sftp: &super::sftp_atomic::SftpSession,
    temp_path: &str,
    target: &str,
    overwrite: bool,
    cancel: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<(), AppError> {
    use super::sftp_atomic::{check_commit_target, commit_checked_temp_file};

    let existing = tokio::select! {
        biased;
        _ = cancel.changed() => return Err(AppError::Cancelled("下载已取消".into())),
        result = check_commit_target(sftp, target, overwrite) => result?,
    };
    check_cancelled(cancel, "下载已取消")?;
    commit_checked_temp_file(sftp, temp_path, target, existing).await
}

/// 创建上传 sidecar 失败时补查目标目录：部分服务器会把「目录存在但不可写」
/// 也回成 No such file，只透传这一句无法判断下一步该怎么处理。
async fn upload_open_error(
    sftp: &russh_sftp::client::SftpSession,
    remote_path: &str,
    error: russh_sftp::client::error::Error,
) -> AppError {
    let parent = remote_parent_path(remote_path).unwrap_or("<未知目录>");
    let detail = match sftp.metadata(parent).await {
        Ok(metadata) if !metadata.is_dir() => {
            format!("目标路径的父级不是目录：{parent}")
        }
        Ok(_) => {
            format!("目标目录 {parent} 存在，但无法在其中创建文件；请检查目录写权限和磁盘空间")
        }
        Err(stat_error) => format!("目标目录 {parent} 不存在或当前不可访问（{stat_error}）"),
    };
    AppError::Ssh(format!("打开远程文件失败：{error}；{detail}"))
}

// 取消或失败后，关闭文件和删除临时文件各有一次短暂的收尾机会。
const UPLOAD_CLEANUP_STEP: Duration = Duration::from_secs(1);

async fn close_upload_writer(
    mut file: russh_sftp::client::fs::File,
    copy_result: Result<(), AppError>,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<(), AppError> {
    // Windows 服务端要求 CLOSE 确认后才能改名或删除。成功路径必须拿到确认。
    let close = file.shutdown();
    tokio::pin!(close);
    let error = match copy_result {
        Ok(()) => tokio::select! {
            biased;
            _ = cancel_rx.changed() => AppError::Cancelled("上传已取消".into()),
            result = &mut close => {
                return result.map_err(|e| AppError::Ssh(format!("关闭远程文件失败: {e}")));
            }
        },
        Err(error) => error,
    };
    // russh-sftp 的 shutdown 会先等未确认的 WRITE，断线时这些应答可能永远不到。
    // 沿用同一个关闭请求，超时就释放句柄，不让收尾阻塞后续传输或盖掉原始错误。
    let _ = tokio::time::timeout(UPLOAD_CLEANUP_STEP, close).await;
    Err(error)
}

/// 单文件流式上传的**共享实现**：本地文件 → 远端 sidecar 临时文件 → 原子提交。
/// 用户 SFTP 面板（sftp_upload_stream）与 Agent 传输工具共用，避免两套实现。
///
/// 事件协议：进度发 `sftp-upload-progress{uploadId,written,total}`，完成发
/// `sftp-upload-done{uploadId}`——`upload_id` 由调用方给定（Agent 用
/// `agent-transfer-*` 前缀即可复用前端传输中心的监听与取消按钮）。
/// 取消：`cancel_rx` 被置位即中止并清理 sidecar（调用方负责把 sender 注册进
/// `AppState::upload_cancel`，前端 `sftp_cancel_upload` 按 id 触发）。
/// `app` 为 `None` 时跳过进度/完成事件——无头调用方（MCP server）没有前端可通知。
pub(crate) async fn stream_upload_single_file(
    app: Option<&AppHandle>,
    sftp: &super::sftp_atomic::SftpSession,
    local_file: &mut (impl tokio::io::AsyncRead + Unpin + ?Sized),
    total: u64,
    size_known: bool,
    remote_path: &str,
    upload_id: &str,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    on_progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
) -> Result<(), AppError> {
    check_cancelled(cancel_rx, "上传已取消")?;
    let temp_remote_path = remote_sidecar_path(remote_path, "upload")?;

    let remote_file = sftp
        .open_with_flags(
            &temp_remote_path,
            OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE,
        )
        .await;

    let mut remote_file = match remote_file {
        Ok(file) => file,
        Err(error) => {
            return tokio::select! {
                biased;
                _ = cancel_rx.changed() => Err(AppError::Cancelled("上传已取消".into())),
                error = upload_open_error(sftp, remote_path, error) => Err(error),
            };
        }
    };

    let mut buf = vec![0u8; 131072];
    let mut written: u64 = 0;
    let mut throttle = ProgressThrottle::new();

    let result: Result<(), AppError> = async {
        loop {
            check_cancelled(cancel_rx, "上传已取消")?;

            let n = tokio::select! {
                result = local_file.read(&mut buf) => {
                    result.map_err(|e| AppError::Ssh(format!("读取本地文件失败: {}", e)))?
                }
                _ = cancel_rx.changed() => return Err(AppError::Cancelled("上传已取消".into())),
            };

            if n == 0 {
                break;
            }

            // write_all 和 flush 都可能连续等多个 WRITE 确认，不能给整批设超时。
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => return Err(AppError::Cancelled("上传已取消".into())),
                result = remote_file.write_all(&buf[..n]) => {
                    result.map_err(|e| AppError::Ssh(format!("写入远程文件失败: {e}")))?;
                }
            }

            written += n as u64;

            // 增长检测（与下载侧同构）：实际读取一旦超过开始时的 stat 大小，
            // 说明本地文件正被程序追加（如活跃日志）。继续读会一路追着增长的
            // EOF 上传、进度字节数超过 total，最后报一句无意义的「上传不完整」。
            // 检查放在进度事件之前，避免 UI 闪现超 100% 的进度。
            // size_known=false（如 content:// 的 pipe provider）时 total 不可信，跳过。
            if size_known && written > total {
                return Err(AppError::Ssh(format!(
                    "上传后大小与预期不一致：预期 {} 字节，实际 {} 字节，可能有程序正在更改此文件",
                    total, written
                )));
            }

            if throttle.should_emit(written) {
                if let Some(callback) = on_progress {
                    callback(written, total);
                }
                if let Some(app) = app {
                    emit_event(
                        app,
                        "sftp-upload-progress",
                        json!({ "uploadId": upload_id, "written": written, "total": total }),
                    );
                }
            }
        }

        if size_known && written != total {
            return Err(AppError::Ssh(format!(
                "上传不完整：预期 {} 字节，实际上传 {} 字节",
                total, written
            )));
        }
        tokio::select! {
            biased;
            _ = cancel_rx.changed() => Err(AppError::Cancelled("上传已取消".into())),
            result = remote_file.flush() => {
                result.map_err(|e| AppError::Ssh(format!("刷新远程文件失败: {e}")))
            }
        }
    }
    .await;

    let result = async {
        close_upload_writer(remote_file, result, cancel_rx).await?;
        let target = tokio::select! {
            biased;
            _ = cancel_rx.changed() => return Err(AppError::Cancelled("上传已取消".into())),
            target = prepare_upload_target(sftp, remote_path) => target?,
        };
        // RENAME 一旦发出就必须以其实际结果为准，不能把已提交的文件报成取消。
        check_cancelled(cancel_rx, "上传已取消")?;
        commit_new_file(sftp, &temp_remote_path, &target).await
    }
    .await;
    if let Err(e) = result {
        let _ =
            tokio::time::timeout(UPLOAD_CLEANUP_STEP, sftp.remove_file(&temp_remote_path)).await;
        return Err(e);
    }

    if let Some(app) = app {
        emit_event(app, "sftp-upload-done", json!({ "uploadId": upload_id }));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        commit_local_download, new_download_temp, progress_due, upload_open_error, Duration,
        PROGRESS_MIN_BYTES, PROGRESS_MIN_INTERVAL,
    };
    use crate::ssh::sftp_device::{sftp_source, Source};
    use russh_sftp::client::error::Error as SftpError;
    use russh_sftp::client::SftpSession;
    use russh_sftp::protocol::{Attrs, FileAttributes, Handle, OpenFlags, Status, StatusCode};
    use russh_sftp::server;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Step {
        Write,
        Close,
        Check,
        Rename,
        Remove,
    }

    #[derive(Default)]
    struct ExclusiveWriter {
        open: bool,
        existing: bool,
        cancel: Option<(Step, tokio::sync::watch::Sender<bool>)>,
        stall: Option<Step>,
        write_delay: Duration,
        steps: std::sync::Arc<std::sync::Mutex<Vec<Step>>>,
    }

    impl ExclusiveWriter {
        async fn received(&mut self, step: Step) {
            self.steps.lock().unwrap().push(step);
            if let Some((when, tx)) = &self.cancel {
                if *when == step {
                    tx.send(true).unwrap();
                }
            }
            if self.stall == Some(step) {
                // 服务端收到了真实请求，但永远不回包。WRITE 应答不会自行超时。
                std::future::pending::<()>().await;
            }
        }
    }

    impl server::Handler for ExclusiveWriter {
        type Error = StatusCode;
        fn unimplemented(&self) -> Self::Error {
            StatusCode::OpUnsupported
        }
        async fn open(
            &mut self,
            id: u32,
            _: String,
            _: OpenFlags,
            _: FileAttributes,
        ) -> Result<Handle, Self::Error> {
            self.open = true;
            Ok(Handle {
                id,
                handle: "test".into(),
            })
        }
        async fn write(
            &mut self,
            id: u32,
            _: String,
            _: u64,
            _: Vec<u8>,
        ) -> Result<Status, Self::Error> {
            self.received(Step::Write).await;
            if !self.write_delay.is_zero() {
                tokio::time::sleep(self.write_delay).await;
            }
            Ok(success(id))
        }
        async fn close(&mut self, id: u32, _: String) -> Result<Status, Self::Error> {
            self.received(Step::Close).await;
            self.open = false;
            Ok(success(id))
        }
        async fn lstat(&mut self, id: u32, _: String) -> Result<Attrs, Self::Error> {
            self.received(Step::Check).await;
            if self.existing {
                return Ok(Attrs {
                    id,
                    attrs: FileAttributes::empty(),
                });
            }
            Err(StatusCode::NoSuchFile)
        }
        async fn rename(&mut self, id: u32, _: String, _: String) -> Result<Status, Self::Error> {
            self.received(Step::Rename).await;
            if self.open {
                return Err(StatusCode::PermissionDenied);
            }
            Ok(success(id))
        }
        async fn remove(&mut self, id: u32, path: String) -> Result<Status, Self::Error> {
            assert!(!self.open);
            assert!(
                path.starts_with("/.file.txt.marcel-upload-")
                    || path.starts_with("/.file.txt.marcel-backup-")
            );
            self.received(Step::Remove).await;
            Ok(success(id))
        }
    }

    fn success(id: u32) -> Status {
        Status {
            id,
            status_code: StatusCode::Ok,
            error_message: String::new(),
            language_tag: String::new(),
        }
    }

    async fn upload_with_mock(
        cancel: Option<Step>,
        stall: Option<Step>,
        total: u64,
    ) -> (Result<(), super::AppError>, Vec<Step>) {
        let source = Source {
            reader: Box::new(&b"abc"[..]),
            size: total,
            known: true,
        };
        upload_source_with_mock(cancel, stall, source).await
    }

    async fn upload_source_with_mock(
        cancel: Option<Step>,
        stall: Option<Step>,
        mut source: Source,
    ) -> (Result<(), super::AppError>, Vec<Step>) {
        let (tx, mut rx) = tokio::sync::watch::channel(false);
        let writer = ExclusiveWriter {
            cancel: cancel.map(|step| (step, tx.clone())),
            stall,
            ..Default::default()
        };
        let steps = writer.steps.clone();
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        server::run(server_io, writer).await;
        let sftp = SftpSession::new(client_io).await.unwrap();
        #[cfg(target_os = "android")]
        let sftp = super::super::sftp_atomic::SftpSession {
            inner: sftp,
            mount: None,
        };
        let result = super::stream_upload_single_file(
            None,
            &sftp,
            &mut source.reader,
            source.size,
            source.known,
            "/file.txt",
            "upload",
            &mut rx,
            None,
        )
        .await;
        let seen = steps.lock().unwrap().clone();
        (result, seen)
    }

    #[tokio::test]
    async fn upload_closes_writer_before_rename_on_exclusive_servers() {
        let (result, _) = upload_with_mock(None, None, 3).await;
        result.unwrap();
    }

    #[tokio::test]
    async fn device_upload_distinguishes_missing_size_from_empty_and_changed_files() {
        for (path, bytes, expected_error) in [
            ("/missing-size", b"hello".as_slice(), None),
            ("/zero", b"", None),
            ("/zero", b"hello", Some("预期 0 字节")),
            ("/five", b"hello", None),
            ("/five", b"hi", Some("上传不完整")),
        ] {
            let (client, peer) = tokio::io::duplex(64 * 1024);
            let reader = ShortReader {
                bytes: bytes.to_vec(),
                empty_instead_of_eof: false,
            };
            server::run(peer, reader).await;
            let sftp = SftpSession::new(client).await.unwrap();
            let source = sftp_source(&sftp, path, false, "所选会话").await.unwrap();
            let (result, steps) = upload_source_with_mock(None, None, source).await;
            if let Some(message) = expected_error {
                assert!(result.unwrap_err().to_string().contains(message));
                assert_eq!(steps.last(), Some(&Step::Remove));
                assert!(!steps.contains(&Step::Rename));
            } else {
                result.unwrap();
                assert_eq!(steps.contains(&Step::Write), !bytes.is_empty());
                assert_eq!(steps.last(), Some(&Step::Rename));
            }
        }
    }

    async fn upload_with_slow_acks(
        config: russh_sftp::client::Config,
        len: usize,
        write_delay: Duration,
    ) -> (Duration, usize) {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let writer = ExclusiveWriter {
            write_delay,
            ..Default::default()
        };
        let steps = writer.steps.clone();
        server::run(server_io, writer).await;
        let sftp = SftpSession::new_with_config(client_io, config)
            .await
            .unwrap();
        #[cfg(target_os = "android")]
        let sftp = super::super::sftp_atomic::SftpSession {
            inner: sftp,
            mount: None,
        };
        let (_tx, mut rx) = tokio::sync::watch::channel(false);
        let bytes = vec![7u8; len];
        let start = tokio::time::Instant::now();
        super::stream_upload_single_file(
            None,
            &sftp,
            &mut bytes.as_slice(),
            bytes.len() as u64,
            true,
            "/file.txt",
            "slow",
            &mut rx,
            None,
        )
        .await
        .unwrap();
        let writes = steps
            .lock()
            .unwrap()
            .iter()
            .filter(|&&s| s == Step::Write)
            .count();
        (start.elapsed(), writes)
    }

    #[tokio::test(start_paused = true)]
    async fn upload_keeps_making_progress_across_slow_short_writes() {
        // 单次 write_all 会被切成很多小包，即使前面的确认一直在到也可能耗时很久。
        let config = russh_sftp::client::Config {
            max_packet_len: 1024,
            ..Default::default()
        };
        let (elapsed, _) = upload_with_slow_acks(config, 64 * 1024, Duration::from_secs(3)).await;
        assert!(elapsed > Duration::from_secs(120));
    }

    #[tokio::test(start_paused = true)]
    async fn upload_flush_waits_for_every_ack_in_a_slow_final_batch() {
        // 最后一批 8 个 WRITE 都能入队，flush 每 12 秒等到一个确认，合计 96 秒。
        let (elapsed, writes) =
            upload_with_slow_acks(Default::default(), 8 * 128 * 1024, Duration::from_secs(12))
                .await;
        assert_eq!(writes, 8);
        assert!(elapsed >= Duration::from_secs(96));
    }

    #[tokio::test(start_paused = true)]
    async fn upload_cancellation_bounds_unacknowledged_writes_close_and_remove() {
        use Step::*;
        for (cancel, stall) in [(Write, Write), (Close, Close), (Close, Remove)] {
            let (result, steps) = tokio::time::timeout(
                Duration::from_secs(3),
                upload_with_mock(Some(cancel), Some(stall), 3),
            )
            .await
            .expect("取消不能一直等服务器确认");
            assert!(matches!(result, Err(super::AppError::Cancelled(_))));
            assert!(steps.contains(&stall));
            assert!(!steps.contains(&Rename));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn upload_failure_keeps_its_reason_when_write_ack_is_lost() {
        let (result, steps) = tokio::time::timeout(
            Duration::from_secs(3),
            upload_with_mock(None, Some(Step::Write), 4),
        )
        .await
        .expect("本地文件已变短，不再阻塞等待写入");
        assert!(result.unwrap_err().to_string().contains("上传不完整"));
        assert_eq!(steps, [Step::Write]);
    }

    #[tokio::test(start_paused = true)]
    async fn upload_refuses_to_commit_if_close_is_unconfirmed() {
        let (result, steps) = tokio::time::timeout(
            Duration::from_secs(15),
            upload_with_mock(None, Some(Step::Close), 3),
        )
        .await
        .expect("等待 CLOSE 应服从会话请求超时");
        assert!(result.unwrap_err().to_string().contains("关闭远程文件失败"));
        assert_eq!(steps, [Step::Write, Step::Close]);
    }

    #[tokio::test(start_paused = true)]
    async fn upload_cancellation_before_rename_cleans_up_but_never_undoes_commit() {
        use Step::*;
        for cancel in [Close, Check] {
            let (result, steps) = upload_with_mock(Some(cancel), None, 3).await;
            assert!(matches!(result, Err(super::AppError::Cancelled(_))));
            assert_eq!(steps.last(), Some(&Remove));
            assert!(!steps.contains(&Rename));
        }

        let (result, steps) = upload_with_mock(Some(Rename), None, 3).await;
        result.unwrap();
        assert_eq!(steps.last(), Some(&Rename));
    }

    #[tokio::test]
    async fn device_download_cancels_until_first_rename_then_completes_commit() {
        use Step::*;
        for existing in [false, true] {
            for cancel in [Check, Rename] {
                let (tx, mut rx) = tokio::sync::watch::channel(false);
                let writer = ExclusiveWriter {
                    existing,
                    cancel: Some((cancel, tx)),
                    ..Default::default()
                };
                let steps = writer.steps.clone();
                let (client_io, server_io) = tokio::io::duplex(64 * 1024);
                server::run(server_io, writer).await;
                let sftp = SftpSession::new(client_io).await.unwrap();
                #[cfg(target_os = "android")]
                let sftp = super::super::sftp_atomic::SftpSession {
                    inner: sftp,
                    mount: None,
                };
                super::check_cancelled(&rx, "下载已取消").unwrap();
                let result = super::commit_download_temp_file(
                    &sftp,
                    "/.temp",
                    "/file.txt",
                    existing,
                    &mut rx,
                )
                .await;
                let seen = steps.lock().unwrap().clone();
                assert!(*rx.borrow());
                if cancel == Check {
                    assert!(matches!(result, Err(super::AppError::Cancelled(_))));
                    assert_eq!(seen, [Check]);
                } else {
                    result.unwrap();
                    if existing {
                        // 首次改名是备份，仍要提交新文件并移除备份。
                        assert_eq!(seen, [Check, Rename, Rename, Remove]);
                    } else {
                        assert_eq!(seen, [Check, Rename]);
                    }
                }
            }
        }
    }

    struct DirectoryState {
        exists: bool,
    }

    impl server::Handler for DirectoryState {
        type Error = StatusCode;

        fn unimplemented(&self) -> Self::Error {
            StatusCode::OpUnsupported
        }

        fn stat(
            &mut self,
            id: u32,
            _path: String,
        ) -> impl std::future::Future<Output = Result<Attrs, Self::Error>> + Send {
            let result = if self.exists {
                Ok(Attrs {
                    id,
                    attrs: FileAttributes {
                        permissions: Some(0o040755),
                        ..FileAttributes::default()
                    },
                })
            } else {
                Err(StatusCode::NoSuchFile)
            };
            async move { result }
        }
    }

    async fn directory_state_session(exists: bool) -> SftpSession {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        server::run(server_io, DirectoryState { exists }).await;
        SftpSession::new(client_io).await.expect("SFTP 握手")
    }

    #[tokio::test]
    async fn upload_open_error_distinguishes_missing_and_unwritable_directory() {
        let open_error = SftpError::Status(russh_sftp::protocol::Status {
            id: 1,
            status_code: StatusCode::NoSuchFile,
            error_message: "No such file".into(),
            language_tag: String::new(),
        });

        let missing = directory_state_session(false).await;
        let message = upload_open_error(&missing, "/gone/file.txt", open_error.clone())
            .await
            .to_string();
        assert!(
            message.contains("目标目录 /gone 不存在或当前不可访问"),
            "{message}"
        );
        assert!(message.contains("No such file"), "{message}");

        let unwritable = directory_state_session(true).await;
        let message = upload_open_error(&unwritable, "/readonly/file.txt", open_error)
            .await
            .to_string();
        assert!(message.contains("目标目录 /readonly 存在"), "{message}");
        assert!(message.contains("请检查目录写权限和磁盘空间"), "{message}");
    }

    #[test]
    fn throttles_progress_until_interval_or_bytes_are_reached() {
        // 未满 100ms 且新增不足 1MB：不推
        assert!(!progress_due(
            Duration::from_millis(99),
            0,
            PROGRESS_MIN_BYTES - 1
        ));
        // 新增满 1MB：推（哪怕只有 1ms）
        assert!(progress_due(
            Duration::from_millis(1),
            0,
            PROGRESS_MIN_BYTES
        ));
        // 距上次满 100ms：推（哪怕只新增 1 字节）
        assert!(progress_due(PROGRESS_MIN_INTERVAL, 1024, 1025));
        // 第二次起 written 单调递增，saturating_sub 不会溢出
        assert!(!progress_due(
            Duration::from_millis(0),
            PROGRESS_MIN_BYTES,
            PROGRESS_MIN_BYTES - 1
        ));
    }

    #[test]
    fn out_of_order_short_reads_keep_one_buffer_per_block() {
        let mut ready = std::collections::BTreeMap::new();
        // 第 0 块没返回，后续每块由服务器每次只吐一个字节。
        for byte in 0..4096 {
            for block in 1..super::DOWNLOAD_PREFETCH_CONCURRENCY as u64 {
                let offset = block * 4096 + byte;
                super::queue_chunk(&mut ready, offset, vec![(offset % 251) as u8], 4096);
            }
        }
        assert_eq!(ready.len(), super::DOWNLOAD_PREFETCH_CONCURRENCY - 1);
        for (offset, bytes) in ready {
            assert_eq!(bytes.len(), 4096);
            for (i, b) in bytes.iter().enumerate() {
                assert_eq!(*b, ((offset + i as u64) % 251) as u8);
            }
        }
    }

    struct ShortReader {
        bytes: Vec<u8>,
        empty_instead_of_eof: bool,
    }

    impl server::Handler for ShortReader {
        type Error = StatusCode;
        fn unimplemented(&self) -> StatusCode {
            StatusCode::OpUnsupported
        }
        async fn realpath(
            &mut self,
            id: u32,
            path: String,
        ) -> Result<russh_sftp::protocol::Name, StatusCode> {
            Ok(russh_sftp::protocol::Name {
                id,
                files: vec![russh_sftp::protocol::File::dummy(path)],
            })
        }
        async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
            let mut attrs = FileAttributes::empty();
            attrs.set_regular(true);
            attrs.size = match path.as_str() {
                "/missing-size" => None,
                "/zero" => Some(0),
                "/five" => Some(5),
                _ => return Err(StatusCode::NoSuchFile),
            };
            Ok(Attrs { id, attrs })
        }
        async fn open(
            &mut self,
            id: u32,
            path: String,
            flags: OpenFlags,
            attrs: FileAttributes,
        ) -> Result<Handle, StatusCode> {
            assert_eq!(flags.bits(), OpenFlags::READ.bits());
            assert!(attrs.size.is_none() && attrs.permissions.is_none());
            if path == "/denied" {
                return Err(StatusCode::PermissionDenied);
            }
            Ok(Handle { id, handle: path })
        }
        async fn read(
            &mut self,
            id: u32,
            handle: String,
            offset: u64,
            len: u32,
        ) -> Result<russh_sftp::protocol::Data, StatusCode> {
            if handle == "/broken" && offset > super::MAX_READ_FILE_BYTES {
                return Err(StatusCode::Failure);
            }
            if handle == "/failed-block" && offset == 4096 {
                // 顺读按 317 字节推进，只有并发窗口才会直接读到第二块开头。
                return Err(StatusCode::PermissionDenied);
            }
            if handle == "/append" && offset == 4096 && self.bytes.len() == 4096 {
                // 第二个预取块得到 EOF 后才有追加。顺读到同一位置时已能读到。
                self.bytes.extend_from_slice(b"tail");
                return Err(StatusCode::Eof);
            }
            let remaining = self.bytes.get(offset as usize..).unwrap_or_default();
            if remaining.is_empty() && !self.empty_instead_of_eof {
                return Err(StatusCode::Eof);
            }
            // 刻意短读；即使不足一个请求，后面也可能还有内容。
            let cap = if matches!(handle.as_str(), "/large" | "/broken" | "/append") {
                32 * 1024
            } else {
                317
            };
            let n = remaining.len().min(len as usize).min(cap);
            Ok(russh_sftp::protocol::Data {
                id,
                data: remaining[..n].to_vec(),
            })
        }
        async fn close(&mut self, id: u32, _: String) -> Result<Status, StatusCode> {
            Ok(success(id))
        }
    }

    async fn editor_from_mock(
        path: &str,
        bytes: &[u8],
        hint: u64,
        empty_instead_of_eof: bool,
    ) -> Result<(Vec<u8>, u64), crate::error::AppError> {
        let (client, peer) = tokio::io::duplex(64 * 1024);
        let reader = ShortReader {
            bytes: bytes.to_vec(),
            empty_instead_of_eof,
        };
        server::run(peer, reader).await;
        let raw = russh_sftp::client::RawSftpSession::new(client);
        raw.init().await.unwrap();
        let chunk = if bytes.len() >= super::MAX_READ_FILE_BYTES as usize {
            128 * 1024
        } else {
            4096
        };
        super::read_editor_contents(raw, path, chunk, hint).await
    }

    #[tokio::test]
    async fn editor_reads_actual_bytes_when_stat_is_wrong_or_short_reads_precede_eof() {
        // 多字节字符、BOM 与 CRLF 保留原字节，直到编辑器拿到全文再解码。
        let bytes = format!("\u{feff}{}", "测试🙂\r\n".repeat(2057)).into_bytes();
        for empty in [false, true] {
            for hint in [0, 123, 8101, bytes.len() as u64, 65536] {
                let (data, size) = editor_from_mock("/text", &bytes, hint, empty)
                    .await
                    .unwrap();
                assert_eq!(size, bytes.len() as u64);
                assert_eq!(data, bytes);
            }
            let result = editor_from_mock("/text", &[], 65536, empty).await.unwrap();
            assert_eq!(result, (vec![], 0));
        }
    }

    #[tokio::test]
    async fn editor_rechecks_prefetched_eof_after_the_file_grows() {
        let mut bytes = vec![b'x'; 4096];
        let (data, size) = editor_from_mock("/append", &bytes, 8192, false)
            .await
            .unwrap();
        bytes.extend_from_slice(b"tail");
        assert_eq!(size, 4100);
        assert_eq!(data, bytes);
    }

    #[tokio::test]
    async fn editor_counts_past_the_limit_and_propagates_open_window_and_tail_errors() {
        let limit = super::MAX_READ_FILE_BYTES;
        let bytes = vec![b'x'; limit as usize + 1000];
        for size in [limit, limit + 1000] {
            let (data, actual) = editor_from_mock("/large", &bytes[..size as usize], limit, false)
                .await
                .unwrap();
            assert_eq!(actual, size);
            assert_eq!(data.len() as u64, size.min(limit + 1));
            assert!(data.iter().all(|&byte| byte == b'x'));
        }
        for (path, len) in [
            ("/denied", 0),
            ("/failed-block", 9000),
            ("/broken", bytes.len()),
        ] {
            let err = editor_from_mock(path, &bytes[..len], limit, false)
                .await
                .unwrap_err();
            assert!(
                matches!(err, crate::error::AppError::Ssh(message) if message.starts_with("读取文件失败: "))
            );
        }
    }

    async fn download_from_mock(
        reader: ShortReader,
        expected: Option<u64>,
        target: &std::path::Path,
        progress: &(dyn Fn(u64, u64) + Send + Sync),
    ) -> Result<u64, crate::error::AppError> {
        let (client, peer) = tokio::io::duplex(64 * 1024);
        server::run(peer, reader).await;
        let raw = russh_sftp::client::RawSftpSession::new(client);
        raw.init().await.unwrap();
        let (_tx, mut rx) = tokio::sync::watch::channel(false);
        super::stream_download_single_file(
            None,
            std::sync::Arc::new(raw),
            "sample",
            4096,
            expected,
            target.to_str().unwrap(),
            "test",
            &mut rx,
            true,
            Some(progress),
        )
        .await
    }

    #[tokio::test]
    async fn known_and_unknown_sizes_commit_the_exact_bytes_across_short_reads() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("sample.bin");
        for size in [0, 1, 50000] {
            let bytes: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            for expected in [None, Some(size)] {
                let seen = std::sync::Mutex::new(Vec::new());
                let reader = ShortReader {
                    bytes: bytes.clone(),
                    empty_instead_of_eof: false,
                };
                let written = download_from_mock(reader, expected, &target, &|n, total| {
                    seen.lock().unwrap().push((n, total));
                })
                .await
                .unwrap();
                assert_eq!(written, size);
                assert_eq!(std::fs::read(&target).unwrap(), bytes);
                let seen = seen.into_inner().unwrap();
                if size == 0 {
                    assert_eq!(seen, vec![(0, 0)], "空文件只在提交后报告一次 0/0");
                } else if expected.is_none() {
                    assert_eq!(seen.last(), Some(&(size, size)));
                    assert!(seen[..seen.len() - 1].iter().all(|(_, total)| *total == 0));
                }
            }
        }
    }

    #[tokio::test]
    async fn an_empty_data_packet_or_premature_eof_is_not_a_completed_download() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("sample.bin");
        std::fs::write(&target, b"previous").unwrap();
        for expected in [None, Some(100)] {
            let reader = ShortReader {
                bytes: b"sample".to_vec(),
                empty_instead_of_eof: expected.is_none(),
            };
            assert!(download_from_mock(reader, expected, &target, &|_, _| {})
                .await
                .is_err());
            assert_eq!(std::fs::read(&target).unwrap(), b"previous");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[tokio::test]
    async fn local_commit_preserves_unowned_files_and_only_replaces_with_permission() {
        use std::fs;
        use tokio::io::AsyncWriteExt;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("data.bin");
        let backup = dir.path().join("data.bin.marcel-download-old-id.backup");
        let other = dir.path().join("data.bin.marcel-download-other-id.part");
        fs::write(&backup, b"original").unwrap();
        fs::write(&other, b"active").unwrap();
        let (tx, rx) = tokio::sync::watch::channel(false);

        let stage = |bytes: &'static [u8]| {
            let target = &target;
            async move {
                let (mut file, path) = new_download_temp(target).await.unwrap();
                file.write_all(bytes).await.unwrap();
                file.flush().await.unwrap();
                file.sync_all().await.unwrap();
                path
            }
        };
        let abandoned = stage(b"partial").await;
        let name = abandoned.to_path_buf();
        drop(abandoned);
        assert!(!name.exists());
        assert!(!target.exists());
        assert_eq!(fs::read(&backup).unwrap(), b"original");

        commit_local_download(stage(b"first").await, &target, false, &rx)
            .await
            .unwrap();
        let conflict = commit_local_download(stage(b"second").await, &target, false, &rx)
            .await
            .unwrap_err();
        assert!(conflict.to_string().contains("未允许覆盖"));
        assert_eq!(fs::read(&target).unwrap(), b"first");

        commit_local_download(stage(b"third").await, &target, true, &rx)
            .await
            .unwrap();
        tx.send(true).unwrap();
        assert!(
            commit_local_download(stage(b"cancelled").await, &target, true, &rx)
                .await
                .is_err()
        );
        assert_eq!(fs::read(&target).unwrap(), b"third");
        assert_eq!(fs::read(&backup).unwrap(), b"original");
        assert_eq!(fs::read(&other).unwrap(), b"active");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }
}
