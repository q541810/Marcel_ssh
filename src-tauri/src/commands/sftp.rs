use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::OpenFlags;
use serde::Serialize;
use serde_json::json;
use std::path::Path;
use std::time::Duration;
use tauri::{AppHandle, Manager, State};
use tokio::io::AsyncWriteExt;

use crate::command_exec::{CancelReason, CommandSource, CommandTicket, SubmitOutcome};
use crate::data::DataSourceId;
use crate::emit_event;
use crate::error::AppError;
use crate::ssh::connection::SshManager;
use crate::ssh::sftp_atomic::{
    commit_remote_temp_file, create_new_remote_file, has_utf8_bom, remote_sidecar_path,
    MAX_READ_FILE_BYTES,
};
use crate::ssh::sftp_transfer::{
    read_editor_contents, stream_download_single_file, stream_to_document,
    stream_upload_single_file,
};
use crate::util::{is_content_uri, shell_escape, validate_local_path, validate_sftp_remote_path};
use crate::AppState;

// 「用系统方式打开」(sysopen) 子系统与文件夹上传引擎整体外迁到 commands/ 下的
// 平级文件；共享单文件流式传输由 ssh::sftp_transfer 提供。
// 模块挂在 sftp.rs 之下（#[path] 指向平级文件），commands/mod.rs 无需改动。
#[path = "sftp_folder_upload.rs"]
mod sftp_folder_upload;
#[path = "sftp_paste.rs"]
mod sftp_paste;
#[path = "sftp_preview.rs"]
mod sftp_preview;
#[path = "sftp_sysopen.rs"]
mod sftp_sysopen;

pub(crate) use sftp_sysopen::cleanup_session_sysopen;
pub use sftp_sysopen::OpenWithSystemResult;

/// 远端长任务（压缩 / 解压）的显式超时。
/// 解压大文件夹/大压缩包可能远超命令执行默认的 120s（见
/// [`crate::command_exec::ticket::DEFAULT_EXEC_TIMEOUT`]），停留在默认值
/// 会让 UI 在任务中途误报「命令在 120 秒后超时」。与压缩路径共用同一上限。
const REMOTE_TASK_TIMEOUT: Duration = Duration::from_secs(1800);

/// 远端命令的「成功标记」判定：`echo OK` 必须**独占一行**。
///
/// 不能用 `contains("OK")`：命令输出里任何含 "OK" 的路径/文件名（解压冲突时的
/// `CONFLICT: OK.txt`、远端报错里的目录名）都会被误判成成功 —— 解压其实没做，
/// 界面却报完成。解压还会用 extract_reported_ok 单独检查末行。
fn command_reported_ok(output: &str) -> bool {
    output.lines().any(|line| line.trim() == "OK")
}

#[derive(Debug, Serialize)]
pub struct FileEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_file: bool,
    pub is_symlink: bool,
    pub size: u64,
    // 旧调用仍使用数值大小；排序要能区分服务端省略属性与真正的空文件。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub size_unknown: bool,
    pub mode: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtime: Option<u32>,
}

// 列目录、建目录、删除单个文件、重命名、取 mtime 等短操作走共享的 SFTP 会话
// （`SshManager::with_shared_sftp`），省掉每次现开通道的三个往返。递归删除、
// 传输与文件正文读写仍各自独占通道（`open_sftp`），互不挤占。

/// A user retry of an Agent transfer keeps the original file access policy.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub struct LinuxTransferEndpoint {
    linux_id: String,
    #[serde(default)]
    from_agent: bool,
}

#[cfg(target_os = "android")]
async fn other_endpoint(
    current: &str,
    path: &str,
    linux: Option<LinuxTransferEndpoint>,
    peer: Option<String>,
) -> Result<Option<crate::ssh::sftp_device::DeviceFile>, AppError> {
    use crate::ssh::sftp_device::DeviceFile;
    match (linux, peer) {
        (None, None) => Ok(None),
        (Some(endpoint), None) => {
            let guest = crate::linux_runtime::environment(Some(&endpoint.linux_id)).await?;
            DeviceFile::linux(guest, path, endpoint.from_agent).map(Some)
        }
        (None, Some(id)) => DeviceFile::peer(current, id, path).map(Some),
        _ => Err(AppError::Ssh("请选择一个文件位置".into())),
    }
}

#[cfg(not(target_os = "android"))]
fn reject_unsupported_linux<T>(id: Option<T>) -> Result<(), AppError> {
    if id.is_some() {
        Err(AppError::Ssh("此设备不支持本机 Linux 运行组件".into()))
    } else {
        Ok(())
    }
}

#[tauri::command]
pub async fn sftp_list_dir(
    linux_id: Option<String>,
    state: State<'_, AppState>,
    session_id: String,
    path: String,
) -> Result<Vec<FileEntry>, AppError> {
    let path = validate_sftp_remote_path(&path)?;
    #[cfg(target_os = "android")]
    let session_id = if let Some(id) = linux_id {
        let guest = crate::linux_runtime::environment(Some(&id)).await?;
        state.ssh_manager.open_linux(&guest, None, None).await?
    } else {
        session_id
    };
    #[cfg(not(target_os = "android"))]
    reject_unsupported_linux(linux_id)?;
    state
        .ssh_manager
        .with_shared_sftp(&session_id, |sftp| {
            let path = path.clone();
            async move {
                let dir = sftp.read_dir(&path).await?;
                let mut entries = Vec::new();
                for entry in dir {
                    let (name, metadata) = entry.into_parts();
                    entries.push(FileEntry {
                        name,
                        is_dir: metadata.is_dir(),
                        is_file: metadata.is_regular(),
                        is_symlink: metadata.is_symlink(),
                        size: metadata.len(),
                        size_unknown: metadata.size.is_none(),
                        mode: metadata.permissions.unwrap_or(0),
                        mtime: metadata.mtime,
                    });
                }
                Ok(entries)
            }
        })
        .await?
        .map_err(|e| AppError::Ssh(format!("读取目录失败: {}", e)))
}

#[tauri::command]
pub async fn sftp_mkdir(
    state: State<'_, AppState>,
    session_id: String,
    path: String,
) -> Result<(), AppError> {
    let path = validate_sftp_remote_path(&path)?;
    state
        .ssh_manager
        .with_shared_sftp(&session_id, |sftp| {
            let path = path.clone();
            async move { sftp.create_dir(path).await }
        })
        .await?
        .map_err(|e| AppError::Ssh(format!("创建目录失败: {}", e)))
        .inspect(|_| state.ssh_manager.files_changed())
}

fn remove_file_error(error: SftpError) -> AppError {
    AppError::Ssh(format!("删除文件失败: {error}"))
}

async fn sftp_remove_recursive(
    sftp: &russh_sftp::client::SftpSession,
    path: &str,
    is_dir: bool,
) -> Result<(), AppError> {
    if is_dir {
        let mut dir = sftp
            .read_dir(path)
            .await
            .map_err(|e| AppError::Ssh(format!("读取目录失败: {}", e)))?;
        while let Some(entry) = dir.next() {
            let name = entry.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let child = format!("{}/{}", path.trim_end_matches('/'), name);
            let child_meta = entry.metadata();
            // 目录项自身是符号链接时按文件删（删链接本身），绝不进链接目标递归。
            let mut child_is_dir = child_meta.is_dir() && !child_meta.is_symlink();
            // READDIR 给的属性不保证是 lstat 的：有的服务端按跟随链接后的样子报，
            // 指向目录的链接看着就是个目录。真要递归进去之前再用 LSTAT 问一次
            // （STAT 会跟随链接，LSTAT 不会）——这一步才是「绝不进链接目标」的保证。
            if child_is_dir {
                match sftp.symlink_metadata(&child).await {
                    Ok(meta) => child_is_dir = meta.is_dir() && !meta.is_symlink(),
                    // 问不到就保留原判断，让后面的 OPENDIR 报出真实原因
                    Err(_) => {}
                }
            }
            Box::pin(sftp_remove_recursive(sftp, &child, child_is_dir)).await?;
        }
        sftp.remove_dir(path)
            .await
            .map_err(|e| AppError::Ssh(format!("删除目录失败: {}", e)))?;
    } else {
        sftp.remove_file(path).await.map_err(remove_file_error)?;
    }
    Ok(())
}

/// 递归删除入口，SFTP 面板与 MCP server 共用。
///
/// 调用方说它是目录时，先用 LSTAT 问服务端（STAT 会跟随链接）再决定怎么删：
/// - 是符号链接：降级成「删链接本身」，绝不走进链接目标递归；
/// - 其实是普通文件：按文件删（调用方的 `is_dir` 只是列表给的标注，可能不准）；
/// - LSTAT 失败：保留调用方的判断，让后面的操作报出真实原因。
///
/// 两个入口发起递归删除都必须走这里。MCP 那边曾自己另抄一份递归删除：顶层不问 LSTAT，
/// `sftp_delete(recursive=true)` 打到指向目录的链接上，会跟着链接进去删光目标。
pub(crate) async fn sftp_remove_tree(
    sftp: &russh_sftp::client::SftpSession,
    path: &str,
    is_dir: bool,
) -> Result<(), AppError> {
    let is_dir = if is_dir {
        match sftp.symlink_metadata(path).await {
            Ok(meta) => meta.is_dir() && !meta.is_symlink(),
            Err(_) => true,
        }
    } else {
        false
    };
    sftp_remove_recursive(sftp, path, is_dir).await
}

#[tauri::command]
pub async fn sftp_remove(
    state: State<'_, AppState>,
    session_id: String,
    path: String,
    is_dir: bool,
) -> Result<(), AppError> {
    remove_entry(&state.ssh_manager, &session_id, &path, is_dir).await
}

async fn remove_entry(
    ssh: &SshManager,
    session_id: &str,
    path: &str,
    is_dir: bool,
) -> Result<(), AppError> {
    let path = validate_sftp_remote_path(path)?;
    if is_dir {
        // 递归中途断线时，前面的删除可能已经生效，不能重跑整棵树。
        let sftp = ssh.open_sftp(session_id).await?;
        return sftp_remove_tree(&sftp, &path, true)
            .await
            .inspect(|_| ssh.files_changed());
    }
    let path = path.as_str();
    ssh.with_shared_sftp(
        session_id,
        |sftp| async move { sftp.remove_file(path).await },
    )
    .await?
    .map_err(remove_file_error)
    .inspect(|_| ssh.files_changed())
}

#[tauri::command]
pub async fn sftp_remove_via_shell(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    path: String,
    is_dir: bool,
) -> Result<(), AppError> {
    let path = validate_sftp_remote_path(&path)?;
    if !is_dir {
        return Err(AppError::Ssh("快速删除仅支持目录".into()));
    }
    let command = format!("rm -rf -- {}", shell_escape(&path));
    // 「快速删除」是长周期系统任务（几十万个小文件远超默认 120s，`ticket.rs`
    // 明确点名它必须覆写默认超时），否则 UI 会在删除中途误报超时。
    // 超时只关闭本机 exec 通道、不会杀远端 `rm`，所以文案必须说明服务器
    // 可能仍在继续删除，别让用户以为失败就等于没删。
    let ticket = CommandTicket::new(&session_id, &command, CommandSource::SystemTask)
        .timeout(REMOTE_TASK_TIMEOUT);
    match state.command_exec.submit(&app, ticket).await {
        SubmitOutcome::Completed { exit, .. } => {
            if exit.is_success() {
                state.ssh_manager.files_changed();
            }
            Ok(())
        }
        SubmitOutcome::TimedOut { .. } => Err(AppError::Ssh(format!(
            "快速删除等待超时（{} 分钟）：本机已停止等待，远端删除可能仍在继续，请稍后刷新确认",
            REMOTE_TASK_TIMEOUT.as_secs() / 60
        ))),
        SubmitOutcome::Cancelled { .. } => Err(AppError::Ssh("快速删除已取消（会话断开）".into())),
        SubmitOutcome::Failed { error } => Err(error),
    }
}

#[tauri::command]
pub async fn sftp_rename(
    state: State<'_, AppState>,
    session_id: String,
    old_path: String,
    new_path: String,
) -> Result<(), AppError> {
    let old_path = validate_sftp_remote_path(&old_path)?;
    let new_path = validate_sftp_remote_path(&new_path)?;
    state
        .ssh_manager
        .with_shared_sftp(&session_id, |sftp| {
            let (old_path, new_path) = (old_path.clone(), new_path.clone());
            async move { sftp.rename(old_path, new_path).await }
        })
        .await?
        .map_err(|e| AppError::Ssh(format!("重命名失败: {}", e)))
        .inspect(|_| state.ssh_manager.files_changed())
}

/// 文件管理器「复制 / 剪切 + 粘贴」：把 `src_path` 搬进 `dest_dir`，返回最终名字
/// （重名时自动加序号，不覆盖）。逐项调用，由前端聚合每项的成败。
#[tauri::command]
pub async fn sftp_paste_entry(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    src_path: String,
    dest_dir: String,
    cut: bool,
) -> Result<String, AppError> {
    sftp_paste::paste_entry(&app, &state, &session_id, &src_path, &dest_dir, cut)
        .await
        .inspect(|_| state.ssh_manager.files_changed())
}

/// 把解压命令的输出翻成给用户的错误文案。
/// - 冲突标记 `CONFLICT: <rel>` 是远端给机器看的，原样拼出来是
///   「解压失败: CONFLICT: foo.txt」，这里翻成可读句；
/// - 其余失败透传远端输出（空输出给个兜底），保留诊断信息；
/// - 本函数不加「解压失败：」前缀，前缀由前端统一加一次。
fn extract_failure_message(output: &str) -> String {
    let trimmed = output.trim();
    let trimmed = trimmed
        .strip_suffix("\nFAILED")
        .unwrap_or(trimmed)
        .trim_end();
    if trimmed == "FAILED" {
        return "远端未能完成解压或冲突检查".into();
    }
    if let Some(rel) = trimmed
        .lines()
        .find_map(|line| line.trim().strip_prefix("CONFLICT:"))
    {
        return format!(
            "目标目录已存在同名条目「{}」，已取消解压以免覆盖",
            rel.trim()
        );
    }
    if trimmed.is_empty() {
        "解压命令未返回预期结果".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 有的 SSH 服务在 EOF 前不报告退出码，只有这种情况才允许单独依赖末行标记。
fn check_extract_output(
    output: &str,
    exit: &crate::command_exec::ExecExit,
) -> Result<(), AppError> {
    if !crate::ssh::sftp_extract::extract_reported_ok(output) {
        return Err(AppError::Ssh(extract_failure_message(output)));
    }
    if exit.is_known() && !exit.is_success() {
        return Err(AppError::Ssh(format!(
            "远端解压命令异常结束：{}",
            exit.describe()
        )));
    }
    Ok(())
}

/// 文件夹上传与手动解压共用同一判据；exec_simple 会丢掉退出码和终止信号。
async fn run_extract(
    app: &AppHandle,
    state: &AppState,
    session_id: &str,
    command: String,
) -> Result<(), AppError> {
    let ticket = CommandTicket::new(session_id, command, CommandSource::SystemTask)
        .timeout(REMOTE_TASK_TIMEOUT);
    match state.command_exec.submit(app, ticket).await {
        SubmitOutcome::Completed { output, exit } => {
            check_extract_output(&output, &exit).inspect(|_| state.ssh_manager.files_changed())
        }
        SubmitOutcome::TimedOut { .. } => Err(AppError::Ssh("远端解压超时（30 分钟）".into())),
        SubmitOutcome::Cancelled { .. } => Err(AppError::Cancelled("远端解压已取消".into())),
        SubmitOutcome::Failed { error } => Err(error),
    }
}

/// 按需在文本前加 UTF-8 BOM：读端剥掉 BOM 后用 `hasBom` 单独回传，
/// 写端按参数还原，避免「打开-保存」静默改掉原文件字节。
fn encode_file_content(content: &str, bom: bool) -> [&[u8]; 2] {
    [if bom { b"\xEF\xBB\xBF" } else { b"" }, content.as_bytes()]
}

#[tauri::command]
pub async fn sftp_extract_archive(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    remote_path: String,
    target_dir: String,
) -> Result<(), AppError> {
    let remote_path = validate_sftp_remote_path(&remote_path)?;
    let target_dir = validate_sftp_remote_path(&target_dir)?;

    let filename = remote_path.rsplit('/').next().unwrap_or(&remote_path);

    let kind = crate::ssh::sftp_extract::get_archive_type(filename).ok_or_else(|| {
        AppError::Ssh(
            "不支持的压缩格式，仅支持 .zip、.tar、.tar.gz、.tgz、.tar.bz2、.tar.xz".into(),
        )
    })?;

    let check_cmd = match kind {
        crate::ssh::sftp_extract::ArchiveType::Zip => {
            crate::ssh::sftp_extract::build_unzip_check_cmd()
        }
        _ => crate::ssh::sftp_extract::build_tar_check_cmd(),
    };
    let check_output = state
        .command_exec
        .exec_simple(&app, &session_id, check_cmd, CommandSource::SystemTask)
        .await?;
    if !crate::ssh::sftp_extract::has_tool(&check_output) {
        let tool = match kind {
            crate::ssh::sftp_extract::ArchiveType::Zip => "unzip",
            _ => "tar",
        };
        return Err(AppError::Ssh(format!(
            "远端服务器缺少 {}，无法解压。请安装后重试。",
            tool
        )));
    }

    let cmd = crate::ssh::sftp_extract::build_extract_to_dir_cmd(&remote_path, &target_dir, kind);
    run_extract(&app, &state, &session_id, cmd).await
}

/// 系统目录黑名单：禁止压缩这些目录，防止意外打包整个系统或敏感数据。
/// 本表按「前缀匹配」生效（连同子目录一起挡），适合 /usr、/var/log 这类
/// 整棵子树都不该被单独打包的目录。
/// `/opt` 保持前缀匹配：它是系统级第三方应用安装区，打包其中任意子目录
/// 都属于本次修复不打算放宽的范围（最小修正只补家目录等缺口）。
const SYSTEM_PATH_BLACKLIST: &[&str] = &[
    "/",
    "/usr",
    "/usr/local",
    "/var",
    "/var/log",
    "/var/lib",
    "/var/lib/docker",
    "/proc",
    "/sys",
    "/dev",
    "/etc",
    "/bin",
    "/sbin",
    "/lib",
    "/lib64",
    "/boot",
    "/run",
    "/snap",
    "/opt",
];

/// 仅精确匹配的黑名单：这些根目录本身被整体打包时是「打包所有人/整个服务数据」的
/// 危险操作，但它们的子目录正是用户日常要压缩的对象（如 /home/user/docs），
/// 前缀匹配会把功能整个挡死，所以只挡根本身。
const SYSTEM_PATH_EXACT_BLACKLIST: &[&str] = &["/home", "/root", "/srv", "/mnt", "/media"];

/// 检查路径是否在系统目录黑名单内（精确匹配或前缀匹配）。
fn is_system_path(path: &str) -> bool {
    let normalized = path.trim_end_matches('/');
    if normalized.is_empty() {
        return true; // 根目录
    }
    if SYSTEM_PATH_EXACT_BLACKLIST.contains(&normalized) {
        return true;
    }
    SYSTEM_PATH_BLACKLIST
        .iter()
        .any(|blocked| *blocked == normalized || normalized.starts_with(&format!("{}/", blocked)))
}

/// 压缩远程目录为 tar.gz 或 zip 归档。
///
/// 安全：
/// - 源路径和目标路径均经过 `validate_sftp_remote_path` 校验（拒绝 `..`、空字节）
/// - 源路径经过系统目录黑名单过滤（拒绝 `/`、`/usr`、`/proc` 等）
/// - 目标路径不能在源目录内（避免递归包含）
/// - 所有路径用 `shell_escape` 转义，防命令注入
/// - 执行前检查 `tar` / `zip` 工具是否存在
///
/// 进度：通过 `ssh-long-output` 事件实时透传 tar/zip 输出，通过 `task_id` 路由。
/// 取消：前端调 `ssh_exec_long_cancel(task_id)` 即可取消。
#[tauri::command]
pub async fn sftp_compress_archive(
    state: State<'_, AppState>,
    app: AppHandle,
    session_id: String,
    remote_dir: String,
    format: String,
    target_path: String,
    overwrite: bool,
    task_id: String,
) -> Result<(), AppError> {
    let remote_dir = validate_sftp_remote_path(&remote_dir)?;
    let target_path = validate_sftp_remote_path(&target_path)?;

    // 系统目录黑名单
    if is_system_path(&remote_dir) {
        return Err(AppError::Ssh(format!(
            "拒绝压缩系统目录「{}」，请选择用户目录下的文件夹",
            remote_dir
        )));
    }

    // 递归包含检测：目标路径不能在源目录内
    // 例如 source=/home/user/foo, target=/home/user/foo/bar.tar.gz 应拒绝
    let remote_dir_normalized = remote_dir.trim_end_matches('/');
    let target_normalized = target_path.trim_end_matches('/');
    if target_normalized.starts_with(&format!("{}/", remote_dir_normalized)) {
        return Err(AppError::Ssh(format!(
            "目标路径「{}」位于源目录「{}」内，会导致递归压缩，请改用其他路径",
            target_path, remote_dir
        )));
    }

    // 格式校验 + 工具检查
    let kind = match format.as_str() {
        "tar.gz" => crate::ssh::sftp_extract::ArchiveType::TarGz,
        "zip" => crate::ssh::sftp_extract::ArchiveType::Zip,
        other => {
            return Err(AppError::Ssh(format!(
                "不支持的压缩格式「{}」，仅支持 tar.gz 和 zip",
                other
            )));
        }
    };

    let check_cmd = match kind {
        crate::ssh::sftp_extract::ArchiveType::Zip => {
            crate::ssh::sftp_extract::build_zip_check_cmd()
        }
        _ => crate::ssh::sftp_extract::build_tar_check_cmd(),
    };
    let check_output = state
        .command_exec
        .exec_simple(&app, &session_id, check_cmd, CommandSource::SystemTask)
        .await?;
    if !crate::ssh::sftp_extract::has_tool(&check_output) {
        let tool = match kind {
            crate::ssh::sftp_extract::ArchiveType::Zip => "zip",
            _ => "tar",
        };
        return Err(AppError::Ssh(format!(
            "远端服务器缺少 {}，无法压缩。请安装后重试。",
            tool
        )));
    }

    // 目标已存在检查（不 overwrite 时拒绝）
    // 用 shell test 检查，瞬时返回，120s 超时足够
    if !overwrite {
        let target_esc = shell_escape(&target_path);
        let check_cmd = format!("test -e {} && echo EXISTS || echo MISSING", target_esc);
        let check_output = state
            .command_exec
            .exec_simple(&app, &session_id, &check_cmd, CommandSource::SystemTask)
            .await?;
        if check_output.trim().contains("EXISTS") {
            return Err(AppError::Ssh(format!(
                "目标文件「{}」已存在。请勾选「覆盖」或修改目标路径",
                target_path
            )));
        }
    }

    // 构造压缩命令
    let cmd =
        crate::ssh::sftp_extract::build_compress_to_archive_cmd(&remote_dir, &target_path, kind)
            .map_err(|e| AppError::Ssh(e.to_string()))?;

    // 经 command_exec 统一管理器执行（30 分钟超时 + 取消注册 + 流式输出，
    // 事件用 task_id 路由）；本函数只映射回旧的 ssh-long-* 事件协议。
    let ticket = CommandTicket::new(&session_id, &cmd, CommandSource::SystemTask)
        .timeout(REMOTE_TASK_TIMEOUT)
        .cancellable(task_id.clone(), "压缩已取消")
        .streaming("ssh-long-output", task_id.clone());

    match state.command_exec.submit(&app, ticket).await {
        SubmitOutcome::Completed { output, exit } => {
            // 检查 OK/FAILED 标记（整行匹配，判据只有 `command_reported_ok` 一处）
            if command_reported_ok(&output) {
                if !exit.is_known() || exit.is_success() {
                    state.ssh_manager.files_changed();
                }
                emit_event(&app, "ssh-long-done", &json!({ "taskId": &task_id }));
                Ok(())
            } else {
                let trimmed = output.trim();
                let preview: String = trimmed.chars().take(500).collect();
                let preview = if preview.len() < trimmed.len() {
                    format!("{}...", preview)
                } else {
                    preview
                };
                emit_event(
                    &app,
                    "ssh-long-error",
                    &json!({ "taskId": &task_id, "message": preview }),
                );
                Err(AppError::Ssh(format!("压缩失败: {}", preview)))
            }
        }
        SubmitOutcome::TimedOut { .. } => {
            emit_event(
                &app,
                "ssh-long-error",
                &json!({ "taskId": &task_id, "message": "压缩超时（30 分钟）" }),
            );
            Err(AppError::Ssh("压缩超时，文件夹可能过大".into()))
        }
        SubmitOutcome::Cancelled { reason } => match reason {
            CancelReason::User
            | CancelReason::Agent
            | CancelReason::Task
            | CancelReason::RuntimeRestart => {
                emit_event(&app, "ssh-long-cancelled", &json!({ "taskId": &task_id }));
                Err(AppError::Ssh("压缩已取消".into()))
            }
            CancelReason::Disconnected => {
                emit_event(
                    &app,
                    "ssh-long-error",
                    &json!({ "taskId": &task_id, "message": "SSH 连接已断开" }),
                );
                Err(AppError::Ssh("SSH 连接已断开，压缩已中止".into()))
            }
        },
        SubmitOutcome::Failed { error } => {
            emit_event(
                &app,
                "ssh-long-error",
                &json!({ "taskId": &task_id, "message": error.to_string() }),
            );
            Err(error)
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadFileResult {
    pub content: String,
    pub mtime: u64,
    /// 原文件是否带 UTF-8 BOM。读时 BOM 被剥掉（编辑器不该显示它），
    /// 保存时必须原样写回，否则一次「打开-保存」就会静默改掉文件头字节。
    pub has_bom: bool,
}

fn check_editor_size(size: u64) -> Result<(), AppError> {
    if size > MAX_READ_FILE_BYTES {
        return Err(AppError::Ssh(format!(
            "文件过大 ({} MB)，编辑器限制为 2 MB",
            size as f64 / 1_048_576.0
        )));
    }
    Ok(())
}

fn decode_file_content(mut data: Vec<u8>, mtime: u64) -> Result<ReadFileResult, AppError> {
    let has_bom = has_utf8_bom(&data);
    if has_bom {
        data.drain(..3);
    }
    let content = String::from_utf8(data)
        .map_err(|_| AppError::Ssh("无法解码文件，可能为二进制文件或使用了不支持的编码".into()))?;
    Ok(ReadFileResult {
        content,
        mtime,
        has_bom,
    })
}

#[tauri::command]
pub async fn sftp_read_file(
    state: State<'_, AppState>,
    session_id: String,
    path: String,
) -> Result<ReadFileResult, AppError> {
    let path = validate_sftp_remote_path(&path)?;
    let (raw, read_chunk) = state.ssh_manager.open_sftp_raw_strict(&session_id).await?;
    let metadata = raw
        .stat(&path)
        .await
        .map_err(|e| AppError::Ssh(format!("读取文件信息失败: {}", e)))?
        .attrs;

    if metadata.is_dir() {
        return Err(AppError::Ssh("无法编辑目录".into()));
    }

    let mtime = metadata.mtime.unwrap_or(0) as u64;

    check_editor_size(metadata.len())?;
    let (data, size) = read_editor_contents(raw, &path, read_chunk, metadata.len()).await?;
    check_editor_size(size)?;
    decode_file_content(data, mtime)
}

/// 登录用户的家目录（SFTP 服务器对 `.` 的规范化结果，即 OpenSSH `sftp` 一登录就落脚的
/// 目录）。文件管理器在「默认的 `/` 读不了」时用它兜底：serv00 这类共享主机的普通用户
/// 没有根目录的读权限，从 `/` 起步只会得到 Permission denied。
#[tauri::command]
pub async fn sftp_home_dir(
    state: State<'_, AppState>,
    session_id: String,
) -> Result<String, AppError> {
    state
        .ssh_manager
        .with_shared_sftp(
            &session_id,
            |sftp| async move { sftp.canonicalize(".").await },
        )
        .await?
        .map_err(|e| AppError::Ssh(format!("获取家目录失败: {}", e)))
}

#[tauri::command]
pub async fn sftp_get_mtime(
    state: State<'_, AppState>,
    session_id: String,
    path: String,
) -> Result<u64, AppError> {
    let path = validate_sftp_remote_path(&path)?;
    let metadata = state
        .ssh_manager
        .with_shared_sftp(&session_id, |sftp| {
            let path = path.clone();
            async move { sftp.metadata(path).await }
        })
        .await?
        .map_err(|e| AppError::Ssh(format!("读取文件信息失败: {}", e)))?;

    if metadata.is_dir() {
        return Err(AppError::Ssh("路径是目录，不是文件".into()));
    }

    Ok(metadata.mtime.unwrap_or(0) as u64)
}

#[tauri::command]
pub async fn sftp_create_file(
    state: State<'_, AppState>,
    session_id: String,
    path: String,
) -> Result<(), AppError> {
    let path = validate_sftp_remote_path(&path)?;
    let sftp = state.ssh_manager.open_sftp(&session_id).await?;
    create_new_remote_file(&sftp, &path)
        .await
        .inspect(|_| state.ssh_manager.files_changed())
}

#[tauri::command]
pub async fn sftp_write_file(
    state: State<'_, AppState>,
    session_id: String,
    path: String,
    content: String,
    bom: Option<bool>,
) -> Result<(), AppError> {
    let path = validate_sftp_remote_path(&path)?;
    let sftp = state.ssh_manager.open_sftp(&session_id).await?;
    let temp_path = remote_sidecar_path(&path, "edit")?;

    let mut file = sftp
        .open_with_flags(
            &temp_path,
            OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
        )
        .await
        .map_err(|e| AppError::Ssh(format!("打开远程文件失败: {}", e)))?;

    for part in encode_file_content(&content, bom.unwrap_or(false)) {
        if let Err(e) = file.write_all(part).await {
            let _ = sftp.remove_file(&temp_path).await;
            return Err(AppError::Ssh(format!("写入远程文件失败: {}", e)));
        }
    }
    drop(content);

    if let Err(e) = file.flush().await {
        let _ = sftp.remove_file(&temp_path).await;
        return Err(AppError::Ssh(format!("刷新远程文件失败: {}", e)));
    }

    drop(file);
    commit_remote_temp_file(&sftp, &temp_path, &path, true).await?;
    state.ssh_manager.files_changed();

    Ok(())
}

#[tauri::command]
pub async fn sftp_download_stream(
    linux: Option<LinuxTransferEndpoint>,
    peer: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    remote_path: String,
    local_path: String,
    download_id: String,
) -> Result<(), AppError> {
    let remote_path = validate_sftp_remote_path(&remote_path)?;
    let local_path = validate_local_path(&local_path)?;

    // 注册取消通道；guard 随本函数存活，函数返回即自动注销（原来靠
    // TransferCancelGuard 手写这件事，现在由 Registration 在 Drop 里做）。
    let _cancel_registration = state.download_cancel.register(&download_id);
    let mut cancel_rx = _cancel_registration.receiver();

    // 直存时，预检与并发读取共用本次下载的独占通道。
    let (raw, read_chunk) = state.ssh_manager.open_sftp_raw_strict(&session_id).await?;
    let metadata = raw
        .stat(&remote_path)
        .await
        .map_err(|e| AppError::Ssh(format!("获取文件信息失败: {}", e)))?
        .attrs;

    if !metadata.is_regular() {
        return Err(AppError::Ssh("只能下载普通文件".into()));
    }

    let total = metadata.size;

    #[cfg(target_os = "android")]
    if let Some(target) = other_endpoint(&session_id, &local_path, linux, peer).await? {
        // 跨端传输要先解析设备，再由 DeviceFile 另开源通道。
        drop(raw);
        return target
            .download(
                &state.ssh_manager,
                &app,
                &session_id,
                &remote_path,
                &download_id,
                total,
                false,
                &mut cancel_rx,
            )
            .await
            .inspect(|_| state.ssh_manager.files_changed())
            .map(|_| ());
    }
    #[cfg(not(target_os = "android"))]
    reject_unsupported_linux(linux.map(|_| ()).or(peer.map(|_| ())))?;

    let raw = std::sync::Arc::new(raw);
    let remote_handle = raw
        .open(
            &remote_path,
            OpenFlags::READ,
            russh_sftp::protocol::FileAttributes::default(),
        )
        .await
        .map_err(|e| AppError::Ssh(format!("打开远程文件失败: {}", e)))?
        .handle;

    if is_content_uri(&local_path) {
        return stream_to_document(
            &app,
            &local_path,
            raw,
            &remote_handle,
            read_chunk,
            &mut cancel_rx,
            &download_id,
            total,
        )
        .await
        .map(|_| ());
    }

    // 普通路径：流式下载逻辑与 Agent 传输工具共用同一实现
    // （stream_download_single_file，含同目录 .part 原子提交 + 取消 + 完整性 + done 事件）。
    stream_download_single_file(
        Some(&app),
        raw,
        &remote_handle,
        read_chunk,
        total,
        &local_path,
        &download_id,
        &mut cancel_rx,
        true,
        None,
    )
    .await
    .map(|_| ())
}

#[tauri::command]
pub async fn sftp_cancel_upload(
    state: State<'_, AppState>,
    upload_id: String,
) -> Result<(), AppError> {
    state.upload_cancel.cancel(&upload_id);
    Ok(())
}

#[tauri::command]
pub async fn sftp_cancel_download(
    state: State<'_, AppState>,
    download_id: String,
) -> Result<(), AppError> {
    state.download_cancel.cancel(&download_id);
    Ok(())
}

pub(crate) use crate::util::{open_content_uri_file, ContentOpenMode};

/// 解析本地文件的展示名：content:// URI 查 ContentResolver DISPLAY_NAME
/// （失败退化为 URI 最后一段解码），普通路径取 basename。
/// 供移动端上传前确定远端文件名。
#[tauri::command]
pub async fn sftp_local_file_name(path: String) -> Result<String, AppError> {
    crate::util::local_file_name(path).await
}

#[tauri::command]
pub async fn sftp_upload_stream(
    linux: Option<LinuxTransferEndpoint>,
    peer: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    remote_path: String,
    local_path: String,
    upload_id: String,
) -> Result<(), AppError> {
    let remote_path = validate_sftp_remote_path(&remote_path)?;
    let local_path = validate_local_path(&local_path)?;

    let _cancel_registration = state.upload_cancel.register(&upload_id);
    let mut cancel_rx = _cancel_registration.receiver();

    let sftp = state.ssh_manager.open_sftp(&session_id).await?;

    // content:// URI（Android SAF）：经 fs 插件按 fd 打开，大小从 fd 的 metadata 取
    // （ContentResolver 通常返回真实文件 fd，fstat 可得 size；个别 provider 返回
    // pipe，size 恒为 0，此时视为总量未知，跳过完整性校验，前端进度条降级隐藏）。
    // 普通路径保持原逻辑。
    #[cfg(target_os = "android")]
    if let Some(source) = other_endpoint(&session_id, &local_path, linux, peer).await? {
        let mut src = source.source(&state.ssh_manager, &app).await?;
        return stream_upload_single_file(
            Some(&app),
            &sftp,
            &mut src.reader,
            src.size,
            src.known,
            &remote_path,
            &upload_id,
            &mut cancel_rx,
            None,
        )
        .await
        .inspect(|_| state.ssh_manager.files_changed());
    }
    #[cfg(not(target_os = "android"))]
    reject_unsupported_linux(linux.map(|_| ()).or(peer.map(|_| ())))?;
    let (mut local_file, total, size_known) = if is_content_uri(&local_path) {
        let file = open_content_uri_file(&app, local_path.clone(), ContentOpenMode::Read)
            .await
            .map_err(|e| AppError::Ssh(format!("打开本地文件失败: {}", e)))?;
        let size = file.metadata().await.map(|m| m.len()).unwrap_or(0);
        (file, size, size > 0)
    } else {
        let local_meta = tokio::fs::metadata(&local_path)
            .await
            .map_err(|e| AppError::Ssh(format!("无法读取本地文件信息: {}", e)))?;

        if local_meta.is_dir() {
            return Err(AppError::Ssh("请使用文件夹上传功能上传目录".into()));
        }

        let file = tokio::fs::File::open(&local_path)
            .await
            .map_err(|e| AppError::Ssh(format!("打开本地文件失败: {}", e)))?;
        (file, local_meta.len(), true)
    };

    // 不设体积上限：与大文件下载对齐，能传多大由磁盘和源文件决定。

    // 普通路径：流式上传逻辑与 Agent 传输工具共用同一实现
    // （stream_upload_single_file，含 sidecar + 取消 + 完整性校验 + done 事件）。
    stream_upload_single_file(
        Some(&app),
        &sftp,
        &mut local_file,
        total,
        size_known,
        &remote_path,
        &upload_id,
        &mut cancel_rx,
        None,
    )
    .await
    .inspect(|_| state.ssh_manager.files_changed())
}

/// 文件夹上传命令薄壳：引擎与编排见 [`sftp_folder_upload`]（整体外迁）。
#[tauri::command]
pub async fn sftp_upload_folder_stream(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    local_path: String,
    remote_path: String,
    upload_id: String,
    flat: bool,
) -> Result<(), AppError> {
    sftp_folder_upload::upload_folder_stream(
        app,
        state.inner(),
        session_id,
        local_path,
        remote_path,
        upload_id,
        flat,
    )
    .await
}

/// 递归复制本地目录（拖拽上传的暂存复制）。
/// 跳过符号链接，只复制普通文件，防止带入目录外的敏感数据。
fn copy_dir_recursive(src: &Path, dest: &Path) -> Result<(), AppError> {
    std::fs::create_dir_all(dest)
        .map_err(|e| AppError::Ssh(format!("创建目录失败 {}: {}", dest.display(), e)))?;

    for entry in std::fs::read_dir(src)
        .map_err(|e| AppError::Ssh(format!("读取目录失败 {}: {}", src.display(), e)))?
    {
        let entry = entry.map_err(|e| AppError::Ssh(format!("读取目录条目失败: {}", e)))?;
        let path = entry.path();
        let file_name = entry.file_name();
        let dest_path = dest.join(file_name);

        if path.is_symlink() {
            continue;
        }

        if path.is_dir() {
            copy_dir_recursive(&path, &dest_path)?;
        } else if path.is_file() {
            std::fs::copy(&path, &dest_path)
                .map_err(|e| AppError::Ssh(format!("复制文件失败 {}: {}", path.display(), e)))?;
        }
    }

    Ok(())
}

/// 取 AppError 的「人话」部分：`thiserror` 的 Display 会带 `SSH error: ` 之类
/// 前缀，拼进给用户看的 failures 列表里是噪声，这里只取内层文案。
fn error_text(err: &AppError) -> String {
    match err {
        AppError::Ssh(message)
        | AppError::Agent(message)
        | AppError::Llm(message)
        | AppError::Config(message)
        | AppError::Update(message)
        | AppError::Network(message)
        | AppError::Cancelled(message)
        | AppError::Other(message) => message.clone(),
        AppError::Sftp { message, .. } => message.clone(),
        AppError::KeyAuth { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

/// 拖拽上传的准备结果。复制失败的文件通过 `failures`（"路径: 原因"）显式回传，
/// 前端必须展示出来——原来只 `log::warn` 就返回临时目录，用户看到的是
/// 「上传完成」，但少了的文件无人知晓。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DragUploadPrepare {
    pub temp_dir: String,
    pub failures: Vec<String>,
}

#[tauri::command]
pub async fn sftp_prepare_drag_upload(
    file_paths: Vec<String>,
) -> Result<DragUploadPrepare, AppError> {
    if file_paths.is_empty() {
        return Err(AppError::Ssh("没有提供文件路径".into()));
    }

    let temp_id = uuid::Uuid::new_v4();
    let temp_dir = std::env::temp_dir().join(format!("marcel-drag-{}", temp_id));
    std::fs::create_dir_all(&temp_dir)
        .map_err(|e| AppError::Ssh(format!("创建临时目录失败: {}", e)))?;

    let mut errors: Vec<String> = Vec::new();

    for path_str in &file_paths {
        let validated = match validate_local_path(path_str) {
            Ok(p) => p,
            Err(e) => {
                errors.push(format!("{}: {}", path_str, error_text(&e)));
                continue;
            }
        };
        let src = Path::new(&validated);

        if !src.exists() {
            errors.push(format!("{}: 文件不存在", path_str));
            continue;
        }

        let file_name = match src.file_name() {
            Some(n) => n,
            None => {
                errors.push(format!("{}: 无效的文件路径", path_str));
                continue;
            }
        };
        let dest = temp_dir.join(file_name);

        let result = if src.is_symlink() {
            Ok(())
        } else if src.is_dir() {
            copy_dir_recursive(src, &dest)
        } else if src.is_file() {
            std::fs::copy(src, &dest)
                .map(|_| ())
                .map_err(|e| AppError::Ssh(format!("复制文件失败: {}", e)))
        } else {
            Ok(())
        };

        if let Err(e) = result {
            errors.push(format!("{}: {}", path_str, error_text(&e)));
        }
    }

    if !errors.is_empty() {
        log::warn!("拖拽上传部分文件复制失败: {:?}", errors);
    }

    Ok(DragUploadPrepare {
        temp_dir: temp_dir.to_string_lossy().to_string(),
        failures: errors,
    })
}

#[tauri::command]
pub async fn sftp_cleanup_temp_dir(temp_dir: String) -> Result<(), AppError> {
    let path = Path::new(&temp_dir);
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if !name.starts_with("marcel-drag-") {
            return Err(AppError::Ssh("拒绝清理非 marcel 临时目录".into()));
        }
    } else {
        return Err(AppError::Ssh("无效的临时目录路径".into()));
    }

    if path.exists() {
        std::fs::remove_dir_all(path)
            .map_err(|e| AppError::Ssh(format!("清理临时目录失败: {}", e)))?;
    }

    Ok(())
}

// ──────────── 图片预览（下载到临时目录后由 WebView 通过 asset 协议加载） ────────────

use crate::util::MAX_PREVIEW_IMAGE_BYTES;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewImageResult {
    pub local_path: String,
}

/// 预览用独占临时目录和自己的进度事件，与普通下载共用按 ID 取消的通道。
#[tauri::command]
pub async fn sftp_preview_image(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    remote_path: String,
    preview_id: String,
) -> Result<PreviewImageResult, AppError> {
    let remote_path = validate_sftp_remote_path(&remote_path)?;

    // 取远端 basename 并 sanitize，防止路径穿越与非法字符
    let remote_basename = Path::new(&remote_path)
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_string())
        .ok_or_else(|| AppError::Ssh("无法解析远端文件名".into()))?;
    // basename 不允许包含路径分隔符或空字节（file_name 已剥离目录，这里二次防御）
    if remote_basename.contains('/')
        || remote_basename.contains('\\')
        || remote_basename.contains('\0')
        || remote_basename == "."
        || remote_basename == ".."
    {
        return Err(AppError::Ssh("远端文件名包含非法字符".into()));
    }

    let registration = state
        .download_cancel
        .try_register(&preview_id)
        .ok_or_else(|| AppError::Ssh("下载编号已在使用".into()))?;
    let mut cancel = registration.receiver();
    let progress = |written: u64, total: u64| {
        emit_event(
            &app,
            "sftp-preview-progress",
            json!({ "previewId": &preview_id, "written": written, "total": total }),
        );
    };
    // 0/0 只确认已登记，关闭比登记先到时前端可补发取消。
    progress(0, 0);
    // SSH 通道握手须完整收尾，等待期间的取消会在第一个远程操作前生效。
    let (raw, read_chunk) = state.ssh_manager.open_sftp_raw_strict(&session_id).await?;
    let remote = tokio::select! {
        biased;
        _ = cancel.changed() => return Err(AppError::Cancelled("预览已取消".into())),
        result = sftp_preview::open(raw, &remote_path, read_chunk) => result?,
    };

    let app_data = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Ssh(format!("获取 app_data_dir 失败: {}", e)))?;
    let temp_root = DataSourceId::Previews.path(&app_data);
    let local_path =
        sftp_preview::download(remote, &temp_root, &remote_basename, &mut cancel, progress).await?;

    let local_path_str = local_path.to_string_lossy().to_string();
    log::info!(
        "[sftp_preview_image] preview_id={} local_path={}",
        preview_id,
        local_path_str
    );

    emit_event(
        &app,
        "sftp-preview-done",
        json!({ "previewId": &preview_id }),
    );

    Ok(PreviewImageResult {
        local_path: local_path_str,
    })
}

/// 清理预览临时文件。
/// - 传入 `local_path`：仅清理该文件及其所在的 `marcel-previews/{uuid}` 目录
/// - 不传：扫描 `app_data_dir/marcel-previews/` 下所有子目录全部清理（应用启动时调用）
#[tauri::command]
pub async fn sftp_preview_cleanup(
    app: AppHandle,
    local_path: Option<String>,
) -> Result<(), AppError> {
    let app_data = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Ssh(format!("获取 app_data_dir 失败: {}", e)))?;
    let temp_root = DataSourceId::Previews.path(&app_data);

    if let Some(p) = local_path {
        let path = Path::new(&p);
        // 校验：文件必须位于 marcel-previews 根下，避免被诱导删除任意文件
        let canonical = path
            .canonicalize()
            .map_err(|e| AppError::Ssh(format!("路径解析失败: {}", e)))?;
        let canonical_root = temp_root
            .canonicalize()
            .map_err(|e| AppError::Ssh(format!("预览根目录解析失败: {}", e)))?;
        if !canonical.starts_with(&canonical_root) {
            return Err(AppError::Ssh("拒绝清理预览目录之外的路径".into()));
        }

        if path.exists() {
            tokio::fs::remove_file(path)
                .await
                .map_err(|e| AppError::Ssh(format!("清理预览文件失败: {}", e)))?;
        }

        // 清理所在 {uuid} 目录（若已空）
        if let Some(parent) = path.parent() {
            if parent != temp_root.as_path() {
                let _ = tokio::fs::remove_dir(parent).await;
            }
        }
        return Ok(());
    }

    // 无参：扫描整个 marcel-previews 根
    if temp_root.exists() {
        let mut entries = tokio::fs::read_dir(&temp_root)
            .await
            .map_err(|e| AppError::Ssh(format!("读取预览根目录失败: {}", e)))?;
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|e| AppError::Ssh(format!("遍历预览根目录失败: {}", e)))?
        {
            let _ = tokio::fs::remove_dir_all(entry.path()).await;
        }
    }
    Ok(())
}

/// 「用系统方式打开」：命令薄壳，实现整体外迁见 [`sftp_sysopen`]（签名、参数、
/// 错误与 `sftp-sysopen-state` 事件协议全部不变）。
#[tauri::command]
pub async fn sftp_open_with_system(
    app: AppHandle,
    state: State<'_, crate::AppState>,
    session_id: String,
    remote_path: String,
    task_id: String,
    download_id: String,
    upload_id: String,
) -> Result<OpenWithSystemResult, AppError> {
    sftp_sysopen::open_with_system(
        app,
        state.inner(),
        session_id,
        remote_path,
        task_id,
        download_id,
        upload_id,
    )
    .await
}

/// 取消 sysopen 任务：命令薄壳（只发取消信号，实现见 [`sftp_sysopen`]）。
#[tauri::command]
pub async fn sftp_cancel_sysopen(
    state: State<'_, crate::AppState>,
    task_id: String,
) -> Result<(), AppError> {
    sftp_sysopen::cancel_sysopen(state.inner(), &task_id).await
}

#[cfg(test)]
mod tests {
    use super::{
        decode_file_content, encode_file_content, error_text, extract_failure_message,
        is_system_path, remove_entry, sftp_remove_tree, AppError, SshManager,
        MAX_PREVIEW_IMAGE_BYTES, MAX_READ_FILE_BYTES,
    };
    use crate::ssh::known_hosts::KnownHostsStore;
    use russh_sftp::client::SftpSession;
    use russh_sftp::protocol::{Attrs, File, FileAttributes, Handle, Name, Status, StatusCode};
    use russh_sftp::server;
    use std::sync::{Arc, Mutex};

    /// 只记账、不碰真实文件系统的最小 SFTP 服务端，用来钉住递归删除的语义。
    ///
    /// 虚拟布局：
    /// - `/tree/`：`file.txt`、`realdir/`（内含 `inside.txt`）、`link`（指向 `/elsewhere` 的
    ///   符号链接，目标里有一个 `victim.txt`）
    /// - `/tree-link`：本身是指向目录的符号链接
    ///
    /// `follow_symlinks_in_readdir` 模拟「READDIR 按跟随链接后的样子报属性」的服务端：
    /// `link` 被报成目录，对它 OPENDIR 会成功并列出目标里的 `victim.txt`。
    ///
    /// 每条 OPENDIR / REMOVE / RMDIR 按发生顺序记进 `ops`，测试断言的就是这份账。
    #[derive(Default)]
    struct DeleteTreeState {
        next_handle: u32,
        /// 句柄 → 它打开的是哪个目录
        open_dirs: Vec<(String, String)>,
        drained: std::collections::HashSet<String>,
        follow_symlinks_in_readdir: bool,
        ops: Vec<String>,
    }

    /// `std::sync::Mutex` 而非 tokio 锁：服务端被 `server::run` 搬进 spawned 任务，
    /// 测试这边留一份克隆来读账；锁只在同步代码段里持有，不跨 await。
    #[derive(Clone, Default)]
    struct DeleteTreeFs(std::sync::Arc<std::sync::Mutex<DeleteTreeState>>);

    impl DeleteTreeFs {
        /// READDIR 按跟随链接后的样子报属性的服务端
        fn following_symlinks() -> Self {
            Self(std::sync::Arc::new(std::sync::Mutex::new(
                DeleteTreeState {
                    follow_symlinks_in_readdir: true,
                    ..DeleteTreeState::default()
                },
            )))
        }
    }

    const S_IFLNK: u32 = 0o120000;

    fn entry(name: &str, permissions: u32) -> File {
        File {
            filename: name.to_string(),
            longname: String::new(),
            attrs: FileAttributes {
                permissions: Some(permissions),
                ..FileAttributes::default()
            },
        }
    }

    fn ok_status(id: u32) -> Status {
        Status {
            id,
            status_code: StatusCode::Ok,
            error_message: "Ok".into(),
            language_tag: "en-US".into(),
        }
    }

    impl server::Handler for DeleteTreeFs {
        type Error = StatusCode;

        fn unimplemented(&self) -> Self::Error {
            StatusCode::OpUnsupported
        }

        async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
            let mut state = self.0.lock().unwrap();
            let listing = match path.as_str() {
                "/tree" => Some(path.clone()),
                "/tree/realdir" => Some(path.clone()),
                // 跟随链接的服务端：对链接 OPENDIR 会成功，列出的是目标目录
                "/tree/link" if state.follow_symlinks_in_readdir => Some(path.clone()),
                _ => None,
            };
            let Some(path) = listing else {
                return Err(StatusCode::NoSuchFile);
            };
            state.ops.push(format!("opendir {path}"));
            state.next_handle += 1;
            let handle = format!("dir-{}", state.next_handle);
            state.open_dirs.push((handle.clone(), path));
            Ok(Handle { id, handle })
        }

        async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
            let mut state = self.0.lock().unwrap();
            if !state.drained.insert(handle.clone()) {
                return Err(StatusCode::Eof);
            }
            let files = match state.open_dirs.iter().find(|(h, _)| h == &handle) {
                Some((_, path)) if path == "/tree" => vec![
                    entry("file.txt", 0o100644),
                    if state.follow_symlinks_in_readdir {
                        entry("link", 0o040755)
                    } else {
                        entry("link", S_IFLNK | 0o777)
                    },
                    entry("realdir", 0o040755),
                ],
                Some((_, path)) if path == "/tree/link" => vec![entry("victim.txt", 0o100644)],
                Some(_) => vec![entry("inside.txt", 0o100644)],
                None => return Err(StatusCode::Failure),
            };
            Ok(Name { id, files })
        }

        async fn close(&mut self, id: u32, _handle: String) -> Result<Status, Self::Error> {
            Ok(ok_status(id))
        }

        async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
            let permissions = match path.as_str() {
                "/tree" | "/tree/realdir" => 0o040755,
                "/tree-link" | "/tree/link" => S_IFLNK | 0o777,
                p if p.ends_with(".txt") => 0o100644,
                _ => return Err(StatusCode::NoSuchFile),
            };
            Ok(Attrs {
                id,
                attrs: FileAttributes {
                    permissions: Some(permissions),
                    ..FileAttributes::default()
                },
            })
        }

        async fn remove(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
            self.0
                .lock()
                .unwrap()
                .ops
                .push(format!("remove {filename}"));
            match filename.as_str() {
                "/denied" => Err(StatusCode::PermissionDenied),
                "/lost" => Err(StatusCode::ConnectionLost),
                _ => Ok(ok_status(id)),
            }
        }

        async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, Self::Error> {
            self.0.lock().unwrap().ops.push(format!("rmdir {path}"));
            Ok(ok_status(id))
        }
    }

    async fn delete_tree_session(fs: DeleteTreeFs) -> SftpSession {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        server::run(server_io, fs).await;
        SftpSession::new(client_io).await.expect("SFTP 握手")
    }

    fn ops(fs: &DeleteTreeFs) -> Vec<String> {
        fs.0.lock().unwrap().ops.clone()
    }

    #[tokio::test]
    async fn remove_entry_reuses_one_channel_across_files_and_permission_errors() {
        use crate::ssh::connection::Activity;
        let ssh = SshManager::with_known_hosts(KnownHostsStore::in_memory());
        let events = Arc::new(Mutex::new(Vec::new()));
        let output = events.clone();
        ssh.observe_activity(move |event| output.lock().unwrap().push(event));
        let channels = Arc::new(Mutex::new(Vec::new()));
        let fs = DeleteTreeFs::default();
        let server = fs.clone();
        ssh.register_loopback_sftp_session("s", move || server.clone(), channels.clone())
            .await;

        assert!(remove_entry(&ssh, "s", "/a/../b", false).await.is_err());
        assert!(channels.lock().unwrap().is_empty());
        remove_entry(&ssh, "s", "//first", false).await.unwrap();
        let denied = remove_entry(&ssh, "s", "/denied", false).await.unwrap_err();
        assert!(matches!(denied, AppError::Ssh(msg) if msg.starts_with("删除文件失败: ")));
        remove_entry(&ssh, "s", "/last", false).await.unwrap();
        assert_eq!(channels.lock().unwrap().len(), 1);
        assert_eq!(
            ops(&fs),
            ["remove /first", "remove /denied", "remove /last"]
        );

        // 服务端已收到请求，连接丢失时只能让下一项重建，不能重发本项。
        assert!(remove_entry(&ssh, "s", "/lost", false).await.is_err());
        assert_eq!(channels.lock().unwrap().len(), 1);
        remove_entry(&ssh, "s", "/next", false).await.unwrap();
        assert_eq!(channels.lock().unwrap().len(), 2);
        assert_eq!(&ops(&fs)[3..], ["remove /lost", "remove /next"]);
        // 只通知三次实际成功的操作，拒绝、断线和无效路径不产生通知。
        assert_eq!(*events.lock().unwrap(), vec![Activity::FilesChanged; 3]);
    }

    #[tokio::test]
    async fn remove_entry_keeps_directories_dedicated_and_never_follows_links() {
        let ssh = SshManager::with_known_hosts(KnownHostsStore::in_memory());
        let channels = Arc::new(Mutex::new(Vec::new()));
        let fs = DeleteTreeFs::following_symlinks();
        let server = fs.clone();
        ssh.register_loopback_sftp_session("s", move || server.clone(), channels.clone())
            .await;

        remove_entry(&ssh, "s", "/first", false).await.unwrap();
        remove_entry(&ssh, "s", "/tree-link", true).await.unwrap();
        assert_eq!(channels.lock().unwrap().len(), 2);
        remove_entry(&ssh, "s", "/tree", true).await.unwrap();
        assert_eq!(channels.lock().unwrap().len(), 3);
        remove_entry(&ssh, "s", "/last", false).await.unwrap();
        assert_eq!(channels.lock().unwrap().len(), 3);
        assert_eq!(
            ops(&fs),
            [
                "remove /first",
                "remove /tree-link",
                "opendir /tree",
                "remove /tree/file.txt",
                "remove /tree/link",
                "opendir /tree/realdir",
                "remove /tree/realdir/inside.txt",
                "rmdir /tree/realdir",
                "rmdir /tree",
                "remove /last",
            ]
        );
    }

    /// READDIR 如实报出链接的服务端（OpenSSH 这类）：完整的一次递归删除长什么样。
    /// 链接走 remove（删链接本身），从不 OPENDIR；先删孩子再删目录。
    #[tokio::test]
    async fn recursive_delete_treats_symlinked_children_as_files() {
        let fs = DeleteTreeFs::default();
        let sftp = delete_tree_session(fs.clone()).await;

        sftp_remove_tree(&sftp, "/tree", true)
            .await
            .expect("删除成功");

        assert_eq!(
            ops(&fs),
            vec![
                "opendir /tree",
                "remove /tree/file.txt",
                "remove /tree/link",
                "opendir /tree/realdir",
                "remove /tree/realdir/inside.txt",
                "rmdir /tree/realdir",
                "rmdir /tree",
            ]
        );
    }

    /// READDIR 按跟随后的样子报属性的服务端：`link` 看着就是个目录，只看目录列表
    /// 一定会钻进去把目标里的 `victim.txt` 删掉。递归前那次 LSTAT 是唯一的防线。
    #[tokio::test]
    async fn recursive_delete_does_not_follow_symlinks_hidden_by_followed_attributes() {
        let fs = DeleteTreeFs::following_symlinks();
        let sftp = delete_tree_session(fs.clone()).await;

        sftp_remove_tree(&sftp, "/tree", true)
            .await
            .expect("删除成功");

        let ops = ops(&fs);
        assert!(
            !ops.iter().any(|op| op.starts_with("opendir /tree/link")),
            "钻进了链接目标：{ops:?}"
        );
        assert!(
            !ops.iter().any(|op| op.contains("victim.txt")),
            "链接目标里的文件被删了：{ops:?}"
        );
        assert_eq!(
            ops.last().map(String::as_str),
            Some("rmdir /tree"),
            "{ops:?}"
        );
    }

    /// 顶层路径本身是符号链接：降级成删链接本身，一次 OPENDIR 都不该有。
    #[tokio::test]
    async fn recursive_delete_downgrades_a_symlinked_top_level_path() {
        let fs = DeleteTreeFs::default();
        let sftp = delete_tree_session(fs.clone()).await;

        sftp_remove_tree(&sftp, "/tree-link", true)
            .await
            .expect("删除成功");

        assert_eq!(ops(&fs), vec!["remove /tree-link"]);
    }

    /// 调用方说是目录、其实是普通文件：按文件删，不去 OPENDIR 一个文件。
    /// MCP 的 `sftp_delete(recursive=true)` 打到单个文件上走的就是这条路。
    #[tokio::test]
    async fn recursive_delete_of_a_plain_file_removes_the_file() {
        let fs = DeleteTreeFs::default();
        let sftp = delete_tree_session(fs.clone()).await;

        sftp_remove_tree(&sftp, "/tree/file.txt", true)
            .await
            .expect("删除成功");

        assert_eq!(ops(&fs), vec!["remove /tree/file.txt"]);
    }

    #[test]
    fn system_path_blacklist_blocks_home_roots_but_not_their_children() {
        // 新增的精确匹配：根本身禁止整体打包
        for path in ["/home", "/home/", "/root", "/srv", "/mnt", "/media"] {
            assert!(is_system_path(path), "应拦截: {}", path);
        }
        // 子目录是用户日常压缩对象，必须放行
        for path in [
            "/home/user/docs",
            "/root/backup",
            "/srv/app/data",
            "/mnt/disk1/photos",
        ] {
            assert!(!is_system_path(path), "应放行: {}", path);
        }
        // 原有前缀匹配保持
        assert!(is_system_path("/etc"));
        assert!(is_system_path("/etc/nginx"));
        assert!(is_system_path("/opt/app"));
        assert!(is_system_path("/"));
        assert!(is_system_path("///"));
    }

    #[test]
    fn extraction_requires_a_success_marker_and_no_reported_failure() {
        use crate::command_exec::ExecExit;
        let mut exit = ExecExit::default();
        assert!(super::check_extract_output("OK\n", &exit).is_ok());
        assert!(super::check_extract_output("OK\nFAILED\n", &exit).is_err());
        exit.code = Some(0);
        assert!(super::check_extract_output("OK\n", &exit).is_ok());
        assert!(super::check_extract_output("", &exit).is_err());
        exit.code = Some(1);
        assert!(super::check_extract_output("OK\n", &exit).is_err());
        exit.signal = Some("TERM".into());
        exit.code = None;
        assert!(super::check_extract_output("OK\n", &exit).is_err());
    }

    #[test]
    fn extract_conflict_marker_becomes_readable_sentence() {
        let message = extract_failure_message("CONFLICT: foo.txt\n");
        assert_eq!(
            message,
            "目标目录已存在同名条目「foo.txt」，已取消解压以免覆盖"
        );
        // 前缀由前端统一加：后端文案里不许再出现「解压失败」
        assert!(!message.contains("解压失败"));
        // 其他失败原样透传（保留远端诊断），空输出给兜底
        assert_eq!(extract_failure_message("booom\n"), "booom");
        assert_eq!(extract_failure_message("booom\nFAILED\n"), "booom");
        assert_eq!(extract_failure_message("  \n"), "解压命令未返回预期结果");
    }

    #[test]
    fn bom_is_preserved_through_encode_and_detect() {
        for input in ["", "你好\r\n", "\u{feff}", "\u{feff}\u{feff}起始字符\n"] {
            let bytes = input.as_bytes().to_vec();
            let ptr = bytes.as_ptr();
            let decoded = decode_file_content(bytes, 7).unwrap();
            assert_eq!(decoded.mtime, 7);
            assert_eq!(decoded.content.as_ptr(), ptr);
            assert_eq!(decoded.has_bom, input.starts_with('\u{feff}'));
            assert_eq!(
                decoded.content,
                input.strip_prefix('\u{feff}').unwrap_or(input)
            );
            let parts = encode_file_content(&decoded.content, decoded.has_bom);
            assert_eq!(parts[1].as_ptr(), decoded.content.as_ptr());
            assert_eq!(parts.concat(), input.as_bytes());
        }
    }

    #[test]
    fn editor_rejects_invalid_or_oversize_input() {
        assert!(decode_file_content(vec![0xEF, 0xBB], 0).is_err());
        assert!(super::check_editor_size(MAX_READ_FILE_BYTES).is_ok());
        assert!(super::check_editor_size(MAX_READ_FILE_BYTES + 1)
            .unwrap_err()
            .to_string()
            .contains("文件过大"));
    }

    #[test]
    fn drag_upload_error_text_drops_enum_prefix() {
        assert_eq!(
            error_text(&AppError::Ssh("文件不存在".into())),
            "文件不存在"
        );
        assert_eq!(
            error_text(&AppError::Sftp {
                message: "权限不足".into(),
                code: 3
            }),
            "权限不足"
        );
    }

    #[test]
    fn preview_image_size_limit_is_50mb() {
        assert_eq!(MAX_PREVIEW_IMAGE_BYTES, 50 * 1024 * 1024);
    }

    #[test]
    fn preview_temp_dir_prefix_is_stable() {
        assert_eq!(
            crate::data::DataSourceId::Previews.rel_path(),
            "marcel-previews"
        );
    }
}
