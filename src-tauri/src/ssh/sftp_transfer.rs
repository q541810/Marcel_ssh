//! 共享单文件 SFTP 传输。调用方负责校验路径、打开文件和会话、登记取消。

use std::path::Path;
use std::time::Duration;

use russh_sftp::protocol::OpenFlags;
use serde_json::json;
use tauri::AppHandle;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::sftp_atomic::{commit_remote_temp_file, remote_parent_path, remote_sidecar_path};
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
    total: u64,
) -> Result<(), AppError> {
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
        if written != total {
            return Err(AppError::Ssh(format!(
                "下载不完整：预期 {} 字节，实际写入 {} 字节",
                total, written
            )));
        }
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
        check_cancelled(cancel_rx, "下载已取消")
    }
    .await;
    drop(target);
    if let Err(e) = result {
        if let Ok(empty) = open_destination(app, local_path).await {
            let _ = empty.file.sync_all().await;
        }
        return Err(e);
    }
    emit_event(
        app,
        "sftp-download-done",
        json!({ "downloadId": download_id }),
    );
    Ok(())
}

pub(crate) async fn stream_remote_to_local_file(
    app: Option<&AppHandle>,
    raw: std::sync::Arc<russh_sftp::client::RawSftpSession>,
    remote_handle: &str,
    read_chunk: u32,
    local: &mut tokio::fs::File,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    download_id: &str,
    total: u64,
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
/// **滑动窗口预取**：高层 `fs::File` 的读是串行的，吞吐被「一个 RTT 一个块」
/// 硬顶；这里在独占的裸 SFTP 会话上并发发 [`DOWNLOAD_PREFETCH_CONCURRENCY`]
/// 个不同 offset 的 READ，按 offset 有序落盘（`RawSftpSession` 按 id 配对
/// 响应，并发安全）。短读（服务器单次返回不足请求量）自动补读剩余段；
/// EOF 早于预期时正常收束，由调用方的「写入 < 起始大小」校验兜底报错
/// （与串行版一致）。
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
    total: u64,
    on_progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
) -> Result<u64, AppError> {
    const EOF_STATUS: russh_sftp::protocol::StatusCode = russh_sftp::protocol::StatusCode::Eof;
    let mut written: u64 = 0;
    let mut throttle = ProgressThrottle::new();
    let mut inflight: tokio::task::JoinSet<Result<PrefetchedChunk, AppError>> = Default::default();
    // offset → 数据：乱序完成的块按 offset 排好，等前驱到齐再落盘。
    let mut ready: std::collections::BTreeMap<u64, Vec<u8>> = Default::default();
    let mut next_issue: u64 = 0;
    let mut next_write: u64 = 0;
    let mut eof_seen = false;

    // 发出一个 READ（offset, len）；预取与短读补读共用。
    let issue = |inflight: &mut tokio::task::JoinSet<Result<PrefetchedChunk, AppError>>,
                 offset: u64,
                 len: u32| {
        let raw = raw.clone();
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
                Err(e) => Err(AppError::Ssh(format!("读取远程文件失败: {}", e))),
            }
        });
    };

    loop {
        check_cancelled(cancel_rx, "下载已取消")?;

        // 窗口补位；EOF 后不再发新读（等在途的排干）。
        while !eof_seen
            && inflight.len() + ready.len() < DOWNLOAD_PREFETCH_CONCURRENCY
            && next_issue < total
        {
            let offset = next_issue;
            let len = (total - offset).min(u64::from(read_chunk)) as u32;
            next_issue += len as u64;
            issue(&mut inflight, offset, len);
        }

        if inflight.is_empty() {
            break;
        }

        let joined = tokio::select! {
            res = inflight.join_next() => res.expect("inflight 非空"),
            _ = cancel_rx.changed() => return Err(AppError::Cancelled("下载已取消".into())),
        };
        let chunk = joined.map_err(|e| AppError::Ssh(format!("下载任务失败: {}", e)))??;

        if chunk.eof {
            // 源文件比开始时小：与串行版一致地「读到 EOF 就收」，缺口由调用方
            // 的完整性校验报错；在途的更高 offset 请求同样会以 EOF 回来。
            eof_seen = true;
            continue;
        }
        let requested = chunk.requested as u64;
        let got = chunk.data.len() as u64;
        if got == 0 {
            break;
        }
        ready.insert(chunk.offset, chunk.data);
        if got < requested && !eof_seen {
            // 短读：服务器单次返回不足请求量，剩余段立即补读。
            issue(&mut inflight, chunk.offset + got, (requested - got) as u32);
        }

        // 按序落盘。
        while let Some(data) = ready.remove(&next_write) {
            check_cancelled(cancel_rx, "下载已取消")?;
            tokio::select! {
                result = local.write_all(&data) => {
                    result.map_err(|e| AppError::Ssh(format!("写入本地文件失败: {}", e)))?;
                }
                _ = cancel_rx.changed() => return Err(AppError::Cancelled("下载已取消".into())),
            }
            let n = data.len() as u64;
            written += n;
            next_write += n;

            // 增长检测：实际写入一旦超过下载开始时的大小，说明源文件正在被
            // 程序写入/追加（如活跃日志），立即停止。预取按起始大小封顶后，
            // 此检查作为记账异常的兜底保险保留（检查放在进度事件之前，
            // 避免 UI 闪现超 100% 的进度）。
            if written > total {
                return Err(AppError::Ssh(format!(
                    "下载后大小与预期不一致：预期 {} 字节，实际写入 {} 字节，可能有程序正在更改此文件",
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
                        "sftp-download-progress",
                        json!({ "downloadId": download_id, "written": written, "total": total }),
                    );
                }
            }
        }
    }

    tokio::select! {
        result = local.flush() => {
            result.map_err(|e| AppError::Ssh(format!("刷新本地文件失败: {}", e)))?;
        }
        _ = cancel_rx.changed() => return Err(AppError::Cancelled("下载已取消".into())),
    }

    // 落盘：.part 接着要被 rename 成目标文件，先把数据 sync 到磁盘，
    // 避免断电/崩溃后在目标路径留下「文件在但内容空/半截」的假象
    // （content:// 路径同样需要这道保险）。
    let _ = raw.close(remote_handle).await;

    Ok(written)
}

/// 清掉同一目标路径的历史 `.marcel-download-*.part` / `.backup` 残留。
/// 下载 id 每次唯一，进程被杀（或崩溃）后这些文件再无人认领，会永久占盘；
/// 新传输开始时顺手扫掉同目标、同命名模式的残留即可（只匹配本应用生成的
/// 名字，绝不碰目标文件本身）。同一目标的并发下载本来就会互相覆盖目标文件，
/// 这里不做额外保护。
async fn cleanup_stale_download_temp_files(local_path: &str, current_id: &str) {
    let target = Path::new(local_path);
    let (Some(parent), Some(file_name)) =
        (target.parent(), target.file_name().and_then(|n| n.to_str()))
    else {
        return;
    };
    let prefix = format!("{}.marcel-download-", file_name);
    let current_prefix = format!("{}.marcel-download-{}.", file_name, current_id);

    let Ok(mut entries) = tokio::fs::read_dir(parent).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with(&prefix) || name.starts_with(&current_prefix) {
            continue;
        }
        let rest = &name[prefix.len()..];
        if !(rest.ends_with(".part") || rest.ends_with(".backup")) {
            continue;
        }
        let _ = tokio::fs::remove_file(entry.path()).await;
    }
}

/// 单文件流式下载的**共享实现**：远端 → 本地 .part 临时文件 → 原子替换。
/// 用户 SFTP 面板（sftp_download_stream）与 Agent 传输工具共用，避免两套实现。
///
/// 事件协议：进度发 `sftp-download-progress{downloadId,written,total}`，完成发
/// `sftp-download-done{downloadId}`——`download_id` 由调用方给定（Agent 用
/// `agent-transfer-*` 前缀即可复用前端传输中心的监听与取消按钮）。
/// 取消：`cancel_rx` 被置位即中止并清理 .part；调用方负责把 sender 注册进
/// `AppState::download_cancel`（前端 `sftp_cancel_download` 按 id 触发）。
/// `app` 为 `None` 时跳过进度/完成事件——无头调用方（MCP server）没有前端可通知。
pub(crate) async fn stream_download_single_file(
    app: Option<&AppHandle>,
    raw: std::sync::Arc<russh_sftp::client::RawSftpSession>,
    remote_handle: &str,
    read_chunk: u32,
    total: u64,
    local_path: &str,
    download_id: &str,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    allow_replace: bool,
    on_progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
) -> Result<(), AppError> {
    let temp_local_path = format!("{}.marcel-download-{}.part", local_path, download_id);
    let backup_local_path = format!("{}.marcel-download-{}.backup", local_path, download_id);

    cleanup_stale_download_temp_files(local_path, download_id).await;

    let mut local = tokio::fs::File::create(&temp_local_path)
        .await
        .map_err(|e| AppError::Ssh(format!("创建本地文件失败: {}", e)))?;

    let result = stream_remote_to_local_file(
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
    .await;

    let written = match result {
        Ok(written) => written,
        Err(e) => {
            let _ = tokio::fs::remove_file(&temp_local_path).await;
            return Err(e);
        }
    };

    // 下载完整性收尾校验：写入少于下载开始时的大小才是中途真的断了
    // （增长场景已在循环内拦截并报错，不会走到这里）。
    if written < total {
        let _ = tokio::fs::remove_file(&temp_local_path).await;
        return Err(AppError::Ssh(format!(
            "下载不完整：预期 {} 字节，实际写入 {} 字节",
            total, written
        )));
    }

    if let Err(e) = check_cancelled(cancel_rx, "下载已取消") {
        let _ = tokio::fs::remove_file(&temp_local_path).await;
        return Err(e);
    }

    let had_existing = match tokio::fs::metadata(local_path).await {
        Ok(meta) => {
            if meta.is_dir() {
                let _ = tokio::fs::remove_file(&temp_local_path).await;
                return Err(AppError::Ssh("保存路径已存在同名目录".into()));
            }
            if !allow_replace {
                let _ = tokio::fs::remove_file(&temp_local_path).await;
                return Err(AppError::Ssh("本地文件已存在（未允许覆盖）".into()));
            }
            true
        }
        Err(_) => false,
    };

    if had_existing {
        let _ = tokio::fs::remove_file(&backup_local_path).await;
        if let Err(e) = tokio::fs::rename(local_path, &backup_local_path).await {
            let _ = tokio::fs::remove_file(&temp_local_path).await;
            return Err(AppError::Ssh(format!("备份已有文件失败: {}", e)));
        }
    }

    if let Err(e) = tokio::fs::rename(&temp_local_path, local_path).await {
        if had_existing {
            // 「备份 → 替换」之间失败：目标此刻是空的，恢复失败就等于把用户
            // 原文件藏进了 .backup。重试一次（重命名失败常常是瞬时占用），
            // 仍失败就把备份路径写进错误文案，并保留备份文件不删。
            let mut restored = tokio::fs::rename(&backup_local_path, local_path)
                .await
                .is_ok();
            if !restored {
                restored = tokio::fs::rename(&backup_local_path, local_path)
                    .await
                    .is_ok();
            }
            if !restored {
                let _ = tokio::fs::remove_file(&temp_local_path).await;
                return Err(AppError::Ssh(format!(
                    "保存下载文件失败: {}；原文件已备份到 {}，请手动改回原文件名",
                    e, backup_local_path
                )));
            }
        }
        let _ = tokio::fs::remove_file(&temp_local_path).await;
        return Err(AppError::Ssh(format!("保存下载文件失败: {}", e)));
    }

    if had_existing {
        let _ = tokio::fs::remove_file(&backup_local_path).await;
    }

    if let Some(app) = app {
        emit_event(
            app,
            "sftp-download-done",
            json!({ "downloadId": download_id }),
        );
    }

    Ok(())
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
    let temp_remote_path = remote_sidecar_path(remote_path, "upload")?;

    let remote_file = sftp
        .open_with_flags(
            &temp_remote_path,
            OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE,
        )
        .await;

    let mut remote_file = match remote_file {
        Ok(file) => file,
        Err(error) => return Err(upload_open_error(sftp, remote_path, error).await),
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

            tokio::select! {
                result = tokio::io::AsyncWriteExt::write_all(&mut remote_file, &buf[..n]) => {
                    result.map_err(|e| AppError::Ssh(format!("写入远程文件失败: {}", e)))?;
                }
                _ = cancel_rx.changed() => return Err(AppError::Cancelled("上传已取消".into())),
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

        tokio::select! {
            result = remote_file.flush() => {
                result.map_err(|e| AppError::Ssh(format!("刷新远程文件失败: {}", e)))?;
            }
            _ = cancel_rx.changed() => return Err(AppError::Cancelled("上传已取消".into())),
        }

        Ok(())
    }
    .await;

    // SFTP FLUSH 只同步内容，不会释放文件。等 CLOSE 返回再重命名或清理，
    // 否则 Windows 服务端会拒绝提交，取消时还会留下临时文件。
    let close = remote_file
        .shutdown()
        .await
        .map_err(|e| AppError::Ssh(format!("关闭远程文件失败: {}", e)));
    if let Err(e) = result.and(close) {
        let _ = sftp.remove_file(&temp_remote_path).await;
        return Err(e);
    }

    if size_known && written != total {
        let _ = sftp.remove_file(&temp_remote_path).await;
        return Err(AppError::Ssh(format!(
            "上传不完整：预期 {} 字节，实际上传 {} 字节",
            total, written
        )));
    }

    if let Err(e) = check_cancelled(cancel_rx, "上传已取消") {
        let _ = sftp.remove_file(&temp_remote_path).await;
        return Err(e);
    }
    commit_remote_temp_file(sftp, &temp_remote_path, remote_path, false).await?;

    if let Some(app) = app {
        emit_event(app, "sftp-upload-done", json!({ "uploadId": upload_id }));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        cleanup_stale_download_temp_files, progress_due, upload_open_error, Duration, Path,
        PROGRESS_MIN_BYTES, PROGRESS_MIN_INTERVAL,
    };
    use russh_sftp::client::error::Error as SftpError;
    use russh_sftp::client::SftpSession;
    use russh_sftp::protocol::{Attrs, FileAttributes, Handle, OpenFlags, Status, StatusCode};
    use russh_sftp::server;

    #[derive(Default)]
    struct ExclusiveWriter {
        open: bool,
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
            Ok(success(id))
        }
        async fn close(&mut self, id: u32, _: String) -> Result<Status, Self::Error> {
            self.open = false;
            Ok(success(id))
        }
        async fn lstat(&mut self, _: u32, _: String) -> Result<Attrs, Self::Error> {
            Err(StatusCode::NoSuchFile)
        }
        async fn rename(&mut self, id: u32, _: String, _: String) -> Result<Status, Self::Error> {
            if self.open {
                return Err(StatusCode::PermissionDenied);
            }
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

    #[tokio::test]
    async fn upload_closes_writer_before_rename_on_exclusive_servers() {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        server::run(server_io, ExclusiveWriter::default()).await;
        let sftp = SftpSession::new(client_io).await.unwrap();
        #[cfg(target_os = "android")]
        let sftp = super::super::sftp_atomic::SftpSession {
            inner: sftp,
            mount: None,
        };
        let (_cancel, mut rx) = tokio::sync::watch::channel(false);
        let mut input = &b"abc"[..];
        super::stream_upload_single_file(
            None,
            &sftp,
            &mut input,
            3,
            true,
            "/file.txt",
            "upload",
            &mut rx,
            None,
        )
        .await
        .unwrap();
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

    #[tokio::test]
    async fn clears_only_stale_download_temp_files_of_same_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("data.bin");
        std::fs::write(&target, b"keep").unwrap();
        let stale_part = format!("{}.marcel-download-old-id.part", target.display());
        let stale_backup = format!("{}.marcel-download-old-id.backup", target.display());
        let other = dir.path().join("other.bin.marcel-download-old-id.part");
        std::fs::write(&stale_part, b"half").unwrap();
        std::fs::write(&stale_backup, b"old").unwrap();
        std::fs::write(&other, b"other").unwrap();

        cleanup_stale_download_temp_files(&target.to_string_lossy(), "new-id").await;

        assert!(
            !Path::new(&stale_part).exists(),
            "同目标 .part 残留应被清理"
        );
        assert!(
            !Path::new(&stale_backup).exists(),
            "同目标 .backup 残留应被清理"
        );
        assert!(other.exists(), "别的目标的残留不属于本次清理范围");
        assert!(target.exists(), "目标文件本身绝不能动");
    }
}
