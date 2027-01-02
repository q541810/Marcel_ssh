//! File-system tools (read / write / edit / list).
//!
//! 分页 / 字节预算 / 匹配替换 / 展示元数据等**纯逻辑**与「文件从哪来」无关；
//! 真正的 IO 只有三件事（整读 / 整写 / 列目录），全部收在 [`FileBackend`] 后面。
//! 当前实现是 [`SftpBackend`]（经 SSH 会话的 SFTP 子系统，binary-safe）；
//! 本机文件工具实现同一个 trait 即可复用这里的全部纯逻辑。

use async_trait::async_trait;
use russh_sftp::protocol::OpenFlags;
use serde_json::json;
use tokio::io::AsyncWriteExt;

use crate::agent::risk::Disposition;
use crate::agent::tools::{truncate_output, AgentTool, ToolContext, ToolOutput};
use crate::error::AppError;
use crate::ssh::sftp_atomic::read_editable_file;
pub(crate) use crate::ssh::sftp_atomic::MAX_READ_FILE_BYTES;
use crate::util::{format_truncated, output_cut};

pub(crate) const MAX_READ_BYTES: usize = 16_000;
pub(crate) const MAX_LIST_BYTES: usize = 8_000;
pub(crate) const MAX_FILE_WRITE_BYTES: usize = 1_000_000;
pub(crate) const DEFAULT_READ_MAX_LINES: usize = 200;
pub(crate) const MAX_READ_MAX_LINES: usize = 2_000;
pub(crate) const DEFAULT_LIST_LIMIT: usize = 200;
pub(crate) const MAX_LIST_LIMIT: usize = 2_000;

pub(crate) struct ReadView {
    pub(crate) body: String,
    pub(crate) total_lines: usize,
    pub(crate) start_line: usize,
    pub(crate) end_line: usize,
    pub(crate) returned_lines: usize,
    pub(crate) next_line: Option<usize>,
    pub(crate) truncated: bool,
    pub(crate) lossy_utf8: bool,
}

#[derive(serde::Serialize)]
struct DirectoryEntryView {
    name: String,
    kind: &'static str,
    size: u64,
    permissions: u32,
    permissions_text: String,
}

pub(crate) struct DirectoryView {
    body: String,
    total_entries: usize,
    returned_entries: usize,
    offset: usize,
    limit: usize,
    next_offset: Option<usize>,
    entries: Vec<DirectoryEntryView>,
}

impl DirectoryView {
    pub(crate) fn into_output(self, path: &str) -> ToolOutput {
        ToolOutput::ok(
            format!(
                "list {} ({} of {} entries)",
                path, self.returned_entries, self.total_entries
            ),
            self.body,
        )
        .with_metadata(json!({
            "path": path,
            "total_entries": self.total_entries,
            "returned_entries": self.returned_entries,
            "offset": self.offset,
            "limit": self.limit,
            "next_offset": self.next_offset,
            "entries": self.entries
        }))
    }
}

#[derive(Clone, Copy)]
pub(crate) enum DirectorySortBy {
    Name,
    Size,
    Type,
}

// ───────────────────── Shared SFTP helpers ─────────────────────

fn format_size_mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

/// 超限则返回给模型的失败文案（`None` = 可以整读）。
pub(crate) fn read_size_limit_error(path: &str, size: u64) -> Option<String> {
    (size > MAX_READ_FILE_BYTES).then(|| {
        format!(
            "{}: file is {} (limit {}); refusing to load the whole file into memory. \
             Read it in parts with bash instead — e.g. `head -n 200 {}`, \
             `sed -n '1000,1200p' {}`, or `grep -n` to locate the section you need.",
            path,
            format_size_mb(size),
            format_size_mb(MAX_READ_FILE_BYTES),
            path,
            path
        )
    })
}

/// sidecar 临时路径要求路径里必须有 `/`；裸相对文件名（`notes.txt`）补成 `./notes.txt`。
/// 两者对 SFTP 服务端解析到同一位置，只是为了能算出同目录的临时文件名。
pub(crate) fn with_dot_slash(path: &str) -> String {
    if path.contains('/') {
        path.to_string()
    } else {
        format!("./{}", path)
    }
}

// ───────────────────── File access backend ─────────────────────

/// 声明顺序也是按名称和类型排序时的先后顺序：目录、文件、符号链接。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum EntryKind {
    Dir,
    File,
    Symlink,
}

impl EntryKind {
    /// 与列表渲染 / 条目元数据一致的 kind 字符串。
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            EntryKind::Dir => "directory",
            EntryKind::File => "file",
            EntryKind::Symlink => "symlink",
        }
    }
}

/// 后端返回的原始目录条目（名字 / 类型 / 大小 / mode），不含任何展示加工。
#[derive(Clone, Debug)]
pub(crate) struct RawEntry {
    pub(crate) name: String,
    pub(crate) kind: EntryKind,
    pub(crate) size: u64,
    /// 原始 mode（后端给不出权限时为 `0`）。
    pub(crate) mode: u32,
}

/// 文件访问后端：远端 SFTP 与本机文件系统共用的最小接口。
///
/// 只有这三个方法——分页 / 字节预算 / 匹配替换 / 展示元数据全在后端之上的
/// 纯逻辑里，后端之间不得有行为分歧（错误文案即面向模型的输出）。
#[async_trait]
pub(crate) trait FileBackend: Send + Sync {
    /// 读整个文件（含大小预检与错误文案）。
    async fn read(&self, path: &str) -> Result<Vec<u8>, String>;
    /// 原子写整个文件（临时文件 + rename；目标已存在时按后端语义处理）。
    async fn write(&self, path: &str, bytes: &[u8]) -> Result<(), String>;
    /// 列目录（返回原始条目：名字 / 类型 Dir|File|Symlink / 大小 / mode）。
    async fn list(&self, path: &str) -> Result<Vec<RawEntry>, String>;
}

/// 远端后端：经 SSH 会话的 SFTP 子系统读写。
pub(crate) struct SftpBackend<'a> {
    ssh: &'a crate::ssh::connection::SshManager,
    session_id: &'a str,
}

impl<'a> SftpBackend<'a> {
    pub(crate) fn new(ssh: &'a crate::ssh::connection::SshManager, session_id: &'a str) -> Self {
        Self { ssh, session_id }
    }
}

#[async_trait]
impl FileBackend for SftpBackend<'_> {
    /// 读取远端文件全文。
    ///
    /// 读之前先用 `metadata` 预检大小：`SftpSession::read` 是 `open` + `read_to_end`，
    /// 整个文件进内存，移动端拿到超大文件会被 LMK 杀掉。
    async fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        let sftp = self
            .ssh
            .open_sftp(self.session_id)
            .await
            .map_err(|e| format!("SFTP unavailable: {}", e))?;
        let metadata = sftp
            .metadata(path)
            .await
            .map_err(|e| format!("SFTP stat failed: {}", e))?;
        if let Some(err) = read_size_limit_error(path, metadata.len()) {
            return Err(err);
        }
        let (data, size) = read_editable_file(&sftp, path, metadata.len())
            .await
            .map_err(|e| format!("SFTP read failed: {}", e))?;
        // 兜底：stat 与 read 之间文件可能被追加，服务端报的大小也可能失真
        if let Some(err) = read_size_limit_error(path, size) {
            return Err(err);
        }
        Ok(data)
    }

    /// 写入远端文件：先写同目录 sidecar，再原子提交（rename）到目标。
    ///
    /// 之前这里是 `CREATE | TRUNCATE | WRITE` 直开目标文件：写出错 / 超时 / 任务被取消时
    /// 远端原文件已被截断成半成品，无法恢复。人类编辑器
    /// （`commands::sftp::sftp_write_file`）与上传走的都是 sidecar + rename，
    /// 这里复用同一对共享实现（`remote_sidecar_path` / `commit_remote_temp_file`）。
    /// 取舍：目标若是符号链接，会被整体替换成普通文件（与人类编辑器路径行为一致）。
    async fn write(&self, path: &str, bytes: &[u8]) -> Result<(), String> {
        let sftp = self
            .ssh
            .open_sftp(self.session_id)
            .await
            .map_err(|e| format!("SFTP unavailable: {}", e))?;
        let target = with_dot_slash(path);
        let temp_path = crate::ssh::sftp_atomic::remote_sidecar_path(&target, "edit")
            .map_err(|e| format!("temp path failed: {}", e))?;
        let mut file = sftp
            .open_with_flags(
                &temp_path,
                OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
            )
            .await
            .map_err(|e| format!("open failed: {}", e))?;
        if let Err(e) = file.write_all(bytes).await {
            drop(file);
            let _ = sftp.remove_file(&temp_path).await;
            return Err(format!("write failed: {}", e));
        }
        if let Err(e) = file.flush().await {
            drop(file);
            let _ = sftp.remove_file(&temp_path).await;
            return Err(format!("flush failed: {}", e));
        }
        drop(file);
        if let Err(e) =
            crate::ssh::sftp_atomic::commit_remote_temp_file(&sftp, &temp_path, &target, true).await
        {
            // commit 内部多数分支已清理临时文件，这里兜底（含 rename 失败那条）
            let _ = sftp.remove_file(&temp_path).await;
            return Err(format!("commit failed: {}", e));
        }
        Ok(())
    }

    async fn list(&self, path: &str) -> Result<Vec<RawEntry>, String> {
        let sftp = self
            .ssh
            .open_sftp(self.session_id)
            .await
            .map_err(|e| format!("SFTP unavailable: {}", e))?;
        let mut dir = sftp
            .read_dir(path)
            .await
            .map_err(|e| format!("SFTP list failed: {}", e))?;

        let mut entries = Vec::new();
        while let Some(entry) = dir.next() {
            let metadata = entry.metadata();
            let name = entry.file_name();
            let size = metadata.len();
            let mode = metadata.permissions.unwrap_or(0);
            let kind = if metadata.is_dir() {
                EntryKind::Dir
            } else if metadata.is_symlink() {
                EntryKind::Symlink
            } else {
                EntryKind::File
            };
            entries.push(RawEntry {
                name,
                kind,
                size,
                mode,
            });
        }
        Ok(entries)
    }
}

// ────────────────────────────── Parse helpers ──────────────────────────────

pub(crate) struct EditParams {
    pub(crate) path: String,
    pub(crate) old_content: String,
    pub(crate) new_content: String,
    pub(crate) replace_all: bool,
}

pub(crate) fn parse_edit_params(params: &serde_json::Value) -> Result<EditParams, String> {
    let path = params
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'path' parameter")?;
    let old_content = params
        .get("old_content")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'old_content' parameter")?;
    let new_content = params
        .get("new_content")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'new_content' parameter")?;
    let replace_all = params
        .get("replace_all")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if path.is_empty() {
        return Err("empty path".into());
    }
    if old_content.is_empty() {
        return Err("old_content must not be empty".into());
    }
    Ok(EditParams {
        path: path.to_string(),
        old_content: old_content.to_string(),
        new_content: new_content.to_string(),
        replace_all,
    })
}

pub(crate) const EDIT_DISPLAY_MAX_BYTES: usize = 16_000;
pub(crate) const EDIT_DISPLAY_CONTEXT_LINES: usize = 30;

fn line_breaks(text: &str) -> usize {
    text.as_bytes().iter().filter(|&&b| b == b'\n').count()
}

/// 行号从 1 开始。行内命中仍属于当前行，只有换行符才让行号前进。
fn match_line_positions(content: &str, target: &str) -> Vec<usize> {
    if target.is_empty() {
        return Vec::new();
    }
    let (mut cursor, mut line) = (0, 1);
    content
        .match_indices(target)
        .map(|(pos, _)| {
            line += line_breaks(&content[cursor..pos]);
            cursor = pos;
            line
        })
        .collect()
}

/// 每侧的片段已按位置合并且互不重叠，顺序读过一次即可。保留空行，CRLF 与
/// 原预览一样只展示 LF。未命中的片段之间的空隙不会进入审批或历史记录。
fn preview_reader(content: &str) -> impl FnMut(usize, usize) -> String + '_ {
    let mut lines = content.lines();
    let mut cursor = 0;
    move |start, end| {
        let mut result = String::new();
        let range = lines.by_ref().skip(start - cursor).take(end - start);
        for (i, line) in range.enumerate() {
            if i > 0 {
                result.push('\n');
            }
            result.push_str(line);
        }
        cursor = end;
        result
    }
}

/// 匹配失败时的统一文案。行尾差异已自动处理，剩下的只可能是内容本身不一致，
/// 所以强调「逐字符一致（含缩进）」，不再让模型只是"重读一遍"却毫无线索。
pub(crate) const EDIT_NOT_FOUND: &str =
    "old_content not found in file. Read the file again to refresh, then copy the exact \
     characters (indentation included; LF/CRLF differences are handled automatically).";

/// 命中处文件实际使用的行尾（只区分 LF / CRLF，孤立的 `\r` 不参与转换）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum LineEnding {
    Lf,
    Crlf,
}

impl LineEnding {
    /// 把文本换行统一成该风格（先归一成 LF 再展开，幂等）。
    fn normalize(self, text: &str) -> String {
        let lf = text.replace("\r\n", "\n");
        match self {
            LineEnding::Lf => lf,
            LineEnding::Crlf => lf.replace('\n', "\r\n"),
        }
    }
}

/// 实际落地的替换对：`old` 是命中的那份，`new` 与它行尾一致。
pub(crate) struct ResolvedEditText {
    pub(crate) old: String,
    pub(crate) new: String,
    /// 是否靠行尾互换才命中（模型给的行尾与文件不一致）。
    pub(crate) line_ending_converted: bool,
}

/// 解析真正用于匹配/替换的 (old, new)：先按模型给的原样精确匹配，失败再试行尾互换。
///
/// 必须补这一步的原因：读取视图用 `str::lines()` 分行，CRLF 的 `\r` 在给模型看之前
/// 就被吃掉了，模型照抄读到的 `old_content` 只有 LF，对 CRLF 文件**永远**匹配不上，
/// 报错还让它 "Read the file again" —— 重读依旧是 LF，死循环。
///
/// 命中转换后的候选时 `new_content` 一并转换，免得写回去的文件一半 CRLF 一半 LF。
/// 取舍：宁可跟随文件既有行尾，也不保留模型在归一化视图里写出的行尾；只有原样
/// 匹配失败（即文件里根本不存在模型给的那串字节）才会走到这里。
pub(crate) fn resolve_edit_text(
    current: &str,
    old_content: &str,
    new_content: &str,
) -> Option<ResolvedEditText> {
    if current.contains(old_content) {
        return Some(ResolvedEditText {
            old: old_content.to_string(),
            new: new_content.to_string(),
            line_ending_converted: false,
        });
    }
    for eol in [LineEnding::Crlf, LineEnding::Lf] {
        let candidate = eol.normalize(old_content);
        if candidate != old_content && current.contains(&candidate) {
            return Some(ResolvedEditText {
                old: candidate,
                new: eol.normalize(new_content),
                line_ending_converted: true,
            });
        }
    }
    None
}

/// 在已解析好 (old, new) 的前提下执行替换（计数语义与非重叠左到右切分一致）。
pub(crate) fn apply_edit(
    current: &str,
    resolved: &ResolvedEditText,
    replace_all: bool,
) -> Result<(String, usize), String> {
    let occurrences = current.matches(resolved.old.as_str()).count();
    if occurrences == 0 {
        return Err(EDIT_NOT_FOUND.into());
    }
    if occurrences > 1 && !replace_all {
        return Err(format!(
            "old_content matches {} times; pass replace_all=true or supply more context",
            occurrences
        ));
    }
    // matches 与 replace 使用相同的非重叠匹配。先算最终字节数，避免短词批量
    // 替换成长文本时先分配远超写入上限的结果，再把它丢掉。
    let updated_len = (current.len() - resolved.old.len() * occurrences) as u128
        + resolved.new.len() as u128 * occurrences as u128;
    if updated_len > MAX_FILE_WRITE_BYTES as u128 {
        return Err(format!(
            "result exceeds size limit ({} bytes; limit {})",
            updated_len, MAX_FILE_WRITE_BYTES
        ));
    }
    let updated = if replace_all {
        current.replace(resolved.old.as_str(), resolved.new.as_str())
    } else {
        current.replacen(resolved.old.as_str(), resolved.new.as_str(), 1)
    };
    Ok((updated, occurrences))
}

/// `resolve_edit_text` + `apply_edit` 的组合体，供单测直接驱动整条匹配逻辑。
/// 生产路径要保留命中的文本对去渲染 diff 元数据，所以分两步调用，不走这里。
#[cfg(test)]
fn try_replace(
    current: &str,
    old_content: &str,
    new_content: &str,
    replace_all: bool,
) -> Result<(String, usize), String> {
    let resolved = resolve_edit_text(current, old_content, new_content)
        .ok_or_else(|| EDIT_NOT_FOUND.to_string())?;
    apply_edit(current, &resolved, replace_all)
}

/// Summary + message for failed edit (same strings as `EditFileTool::execute`).
///
/// `pub` 而不是 `pub(crate)`：`AgentTool` 的两个默认方法（`target_exists` /
/// `preview_write`）是 `pub trait` 的一部分，本机工具要复用它；否则 trait 里
/// 一出现这个名字就要挂 `#[allow(private_interfaces)]`。
pub struct EditPreviewError {
    pub summary: String,
    pub message: String,
}

pub(crate) fn build_edit_display_metadata(
    path: &str,
    current: &str,
    updated: &str,
    old_content: &str,
    new_content: &str,
    occurrences: usize,
) -> serde_json::Value {
    let match_lines = match_line_positions(current, old_content);
    let line_position = match_lines.first().copied().unwrap_or(1);
    let line_count = updated.lines().count();
    let old_breaks = line_breaks(old_content);
    let new_breaks = line_breaks(new_content);
    let small_enough =
        current.len() <= EDIT_DISPLAY_MAX_BYTES && updated.len() <= EDIT_DISPLAY_MAX_BYTES;

    if small_enough {
        return json!({
            "path": path,
            "occurrences": occurrences,
            "old_bytes": current.len(),
            "new_bytes": updated.len(),
            "line_position": line_position,
            "line_count": line_count,
            "match_line_positions": match_lines,
            "match_line_delta": new_breaks as isize - old_breaks as isize,
            "before": current,
            "after": updated,
            // Compat for older FileChangeView fallback
            "file_content": updated,
        });
    }

    // 一次 replace_all 的每处替换都增减同样多的换行。两次命中之间未变的
    // 行数在两侧相同，所以只要在原文合并相交的上下文，就能同时消除两侧
    // 的重复。单行拆成数千行、反过来合并数千行也各只保留一份正文。
    let old_count = current.lines().count();
    let delta = new_breaks as isize - old_breaks as isize;
    let after_row = |i: usize| (match_lines[i] - 1).saturating_add_signed(i as isize * delta);
    let mut read_before = preview_reader(current);
    let mut read_after = preview_reader(updated);
    let context = EDIT_DISPLAY_CONTEXT_LINES;
    let mut hunks = Vec::new();
    let mut first = 0;
    while first < match_lines.len() {
        let mut last = first;
        while last + 1 < match_lines.len()
            && match_lines[last + 1] - match_lines[last] <= old_breaks + 2 * context
        {
            last += 1;
        }
        let start = (match_lines[first] - 1).saturating_sub(context);
        let end = (match_lines[last] + old_breaks + context).min(old_count);
        let after_start = after_row(first).saturating_sub(context);
        let after_end = (after_row(last) + 1 + new_breaks + context).min(line_count);
        let mut hunk = json!({
            "startLine": start + 1,
            "afterStartLine": after_start + 1,
            "beforeLines": end - start,
            "afterLines": after_end - after_start,
        });
        if last > first {
            hunk["repeat"] = (last - first + 1).into();
        }
        hunk["before"] = read_before(start, end).into();
        hunk["after"] = read_after(after_start, after_end).into();
        hunks.push(hunk);
        first = last + 1;
    }

    let first_after = hunks
        .first()
        .and_then(|h| h.get("after"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    // 旧客户端的 file_content 只展示第一处，不能让合并后的大段在这里再复制一次。
    // 按原来的上下文行数取前缀，单行无论多长都保留完整。
    let first_after = if first_after.len() > EDIT_DISPLAY_MAX_BYTES {
        let end = first_after
            .match_indices('\n')
            .nth(context + new_breaks)
            .map_or(first_after.len(), |(pos, _)| pos);
        &first_after[..end]
    } else {
        first_after
    };

    let mut metadata = json!({
        "path": path,
        "occurrences": occurrences,
        "old_bytes": current.len(),
        "new_bytes": updated.len(),
        "line_position": line_position,
        "line_count": line_count,
        "match_line_positions": match_lines,
        "match_line_delta": delta,
        "hunks": null,
        "file_content": first_after,
    });
    metadata["hunks"] = serde_json::Value::Array(hunks);
    metadata
}

/// Read remote file and validate the edit would succeed (no write).
/// Used before human approval so the dialog can show full-file context diff.
pub(crate) async fn preview_edit_for_approval(
    ssh: &crate::ssh::connection::SshManager,
    session_id: &str,
    params: &serde_json::Value,
) -> Result<serde_json::Value, EditPreviewError> {
    let edit = parse_edit_params(params).map_err(|e| EditPreviewError {
        summary: "edit_file".into(),
        message: e,
    })?;

    let current_bytes = SftpBackend::new(ssh, session_id)
        .read(&edit.path)
        .await
        .map_err(|e| EditPreviewError {
            summary: format!("edit {}", edit.path),
            message: e,
        })?;

    let current = String::from_utf8(current_bytes).map_err(|_| EditPreviewError {
        summary: format!("edit {}", edit.path),
        message: "file is not valid UTF-8; edit_file requires text files".into(),
    })?;

    let resolved =
        resolve_edit_text(&current, &edit.old_content, &edit.new_content).ok_or_else(|| {
            EditPreviewError {
                summary: format!("edit {}", edit.path),
                message: EDIT_NOT_FOUND.into(),
            }
        })?;

    let (updated, occurrences) =
        apply_edit(&current, &resolved, edit.replace_all).map_err(|e| EditPreviewError {
            summary: format!("edit {}", edit.path),
            message: e,
        })?;

    Ok(build_edit_display_metadata(
        &edit.path,
        &current,
        &updated,
        &resolved.old,
        &resolved.new,
        occurrences,
    ))
}

/// 写工具（`write_file` / `local_write_file`）的展示 metadata 唯一出口。
///
/// 写入不像编辑有「命中哪一段」：它是整份内容替换（新建时 `before` 为空）。
/// 小文件直接复用 [`build_edit_display_metadata`]（`old_content = before` 即一处
/// 整文件命中），大文件则只给一份**按字节截断**的首部对照 —— 否则新内容可能顶到
/// 1 MB 上限，把审批事件撑成大包，对话框也滚不完。
pub(crate) fn build_write_display_metadata(
    path: &str,
    before: &str,
    after: &str,
) -> serde_json::Value {
    if before.len() + after.len() <= EDIT_DISPLAY_MAX_BYTES {
        return build_edit_display_metadata(path, before, after, before, after, 1);
    }

    let before_display = head_within_bytes(before, EDIT_DISPLAY_MAX_BYTES);
    let after_display = head_within_bytes(after, EDIT_DISPLAY_MAX_BYTES);
    json!({
        "path": path,
        "occurrences": 1,
        "old_bytes": before.len(),
        "new_bytes": after.len(),
        "line_position": 1,
        "line_count": after.lines().count(),
        "match_line_positions": [1],
        "hunks": [{
            "startLine": 1,
            "before": before_display,
            "after": after_display,
        }],
        "file_content": after_display,
        "truncated": true,
    })
}

/// 按**字符边界**截取文本首部；尽量停在完整行上，避免 diff 显示半行。
fn head_within_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let head = &text[..end];
    match head.rfind('\n') {
        Some(i) if i > 0 => head[..=i].to_string(),
        _ => head.to_string(),
    }
}

/// 写工具审批前的预演：只读旧内容，不改盘。
///
/// 与编辑预演的失败口径不同：**旧内容读不到不算这次写失败**（新建、无读权限、
/// 非 UTF-8、超过读取上限都可能仍然可写），只是没有 `before`。参数不合格
/// （缺 path/content、超过写入上限）仍然返回错误，让 dispatcher 直接失败，
/// 不弹一个注定失败的审批。
pub(crate) async fn preview_write_for_approval(
    ssh: &crate::ssh::connection::SshManager,
    session_id: &str,
    params: &serde_json::Value,
) -> Result<serde_json::Value, EditPreviewError> {
    let path = params
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if path.trim().is_empty() {
        return Err(EditPreviewError {
            summary: "write_file".into(),
            message: "Missing 'path' parameter".into(),
        });
    }
    let content = params
        .get("content")
        .and_then(|v| v.as_str())
        .ok_or_else(|| EditPreviewError {
            summary: format!("write {}", path),
            message: "Missing 'content' parameter".into(),
        })?;
    if content.len() > MAX_FILE_WRITE_BYTES {
        return Err(EditPreviewError {
            summary: format!("write {}", path),
            message: format!(
                "content too large: {} bytes (limit {} bytes). Split the write.",
                content.len(),
                MAX_FILE_WRITE_BYTES
            ),
        });
    }

    let before = match SftpBackend::new(ssh, session_id).read(&path).await {
        Ok(bytes) => String::from_utf8(bytes).unwrap_or_default(),
        Err(_) => String::new(),
    };
    Ok(build_write_display_metadata(&path, &before, content))
}

pub struct ReadFileTool;

impl ReadFileTool {
    pub fn new() -> Self {
        Self
    }
}
impl Default for ReadFileTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentTool for ReadFileTool {
    fn name(&self) -> &str {
        "read_file"
    }

    fn task_directory_input(&self) -> Option<super::TaskDirectoryInput> {
        Some(super::TaskDirectoryInput::File)
    }

    fn description(&self) -> &str {
        "Read a text file from the remote server with line numbers and pagination. \
         Use start_line and max_lines to continue through long files. Non-UTF-8 \
         bytes are replaced and reported in metadata. Files over 2 MB are rejected \
         outright — read those in parts with bash (head / sed / grep)."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Absolute path to the file" },
                "start_line": { "type": "integer", "description": "1-based first line to return (default: 1)", "default": 1 },
                "max_lines": { "type": "integer", "description": "Maximum lines to return (default: 200, max: 2000)", "default": 200 },
                "show_line_numbers": { "type": "boolean", "description": "Prefix each returned line with its line number (default: true)", "default": true }
            },
            "required": ["path"]
        })
    }

    fn disposition(&self) -> Disposition {
        Disposition::Allow
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, AppError> {
        let path = params
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| AppError::Agent("Missing 'path' parameter".into()))?;
        if path.is_empty() {
            return Ok(ToolOutput::fail("read_file", "empty path"));
        }
        let start_line = params
            .get("start_line")
            .and_then(|v| v.as_u64())
            .unwrap_or(1)
            .max(1) as usize;
        let max_lines = params
            .get("max_lines")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_READ_MAX_LINES as u64)
            .clamp(1, MAX_READ_MAX_LINES as u64) as usize;
        let show_line_numbers = params
            .get("show_line_numbers")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        let bytes = match SftpBackend::new(&ctx.ssh, &ctx.session_id).read(path).await {
            Ok(data) => data,
            Err(e) => {
                return Ok(ToolOutput::fail(format!("read {}", path), e));
            }
        };

        let n = bytes.len();
        let read_view = build_read_view(&bytes, start_line, max_lines, show_line_numbers);
        let summary = format!(
            "read {} (lines {}-{} of {}, {} bytes)",
            path, read_view.start_line, read_view.end_line, read_view.total_lines, n
        );
        Ok(
            ToolOutput::ok(summary, read_view.body).with_metadata(json!({
                "path": path,
                "bytes": n,
                "total_lines": read_view.total_lines,
                "start_line": read_view.start_line,
                "end_line": read_view.end_line,
                "returned_lines": read_view.returned_lines,
                "next_line": read_view.next_line,
                "truncated": read_view.truncated,
                "lossy_utf8": read_view.lossy_utf8,
                "show_line_numbers": show_line_numbers
            })),
        )
    }
}

// ────────────────────────────── WriteFileTool ──────────────────────────────

pub struct WriteFileTool;
impl WriteFileTool {
    pub fn new() -> Self {
        Self
    }
}
impl Default for WriteFileTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentTool for WriteFileTool {
    fn name(&self) -> &str {
        "write_file"
    }

    fn task_directory_input(&self) -> Option<super::TaskDirectoryInput> {
        Some(super::TaskDirectoryInput::File)
    }

    fn description(&self) -> &str {
        "Write UTF-8 text to a file on the remote server via SFTP, creating or \
         overwriting it. Maximum size: 1 MB per call; split larger writes. \
         Prefer absolute paths. Pass plain text content (not base64-encoded)."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path":    { "type": "string", "description": "Absolute path to the file" },
                "content": { "type": "string", "description": "UTF-8 content to write" }
            },
            "required": ["path", "content"]
        })
    }

    fn disposition(&self) -> Disposition {
        Disposition::Approval
    }

    /// 审批前预演：审批面板据此渲染「旧内容 → 新内容」的整文件对照，
    /// 与 `edit_file` 的 diff 同形（见 [`build_write_display_metadata`]）。
    async fn preview_write(
        &self,
        ctx: &ToolContext,
        params: &serde_json::Value,
    ) -> Option<Result<serde_json::Value, EditPreviewError>> {
        Some(preview_write_for_approval(&ctx.ssh, &ctx.session_id, params).await)
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, AppError> {
        let path = params
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| AppError::Agent("Missing 'path' parameter".into()))?;
        let content = params
            .get("content")
            .and_then(|v| v.as_str())
            .ok_or_else(|| AppError::Agent("Missing 'content' parameter".into()))?;
        if path.is_empty() {
            return Ok(ToolOutput::fail("write_file", "empty path"));
        }
        if content.len() > MAX_FILE_WRITE_BYTES {
            return Ok(ToolOutput::fail(
                format!("write {}", path),
                format!(
                    "content too large: {} bytes (limit {} bytes). Split the write.",
                    content.len(),
                    MAX_FILE_WRITE_BYTES
                ),
            ));
        }

        let bytes = content.as_bytes();
        match SftpBackend::new(&ctx.ssh, &ctx.session_id)
            .write(path, bytes)
            .await
        {
            Ok(()) => {
                let lines = content.lines().count();
                Ok(ToolOutput::ok(
                    format!("write {} ({} lines)", path, lines),
                    format!("wrote {} bytes to {}", bytes.len(), path),
                )
                .with_metadata(json!({
                    "path": path,
                    "bytes_sent": bytes.len(),
                })))
            }
            Err(e) => Ok(ToolOutput::fail(format!("write {}", path), e)),
        }
    }
}

// ────────────────────────────── EditFileTool ──────────────────────────────

pub struct EditFileTool;
impl EditFileTool {
    pub fn new() -> Self {
        Self
    }
}
impl Default for EditFileTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentTool for EditFileTool {
    fn name(&self) -> &str {
        "edit_file"
    }

    fn task_directory_input(&self) -> Option<super::TaskDirectoryInput> {
        Some(super::TaskDirectoryInput::File)
    }

    fn description(&self) -> &str {
        "Precisely edit a file on the remote server by replacing an exact occurrence \
         of `old_content` with `new_content`. Fails if `old_content` is missing or \
         appears more than once (unless `replace_all` is true). Always read the file \
         first to obtain `old_content` verbatim. LF/CRLF differences are tolerated \
         and the file's existing line endings are preserved."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path":        { "type": "string", "description": "Absolute path to the file" },
                "old_content": { "type": "string", "description": "Exact text currently in the file" },
                "new_content": { "type": "string", "description": "Replacement text" },
                "replace_all": { "type": "boolean", "description": "Replace all occurrences (default: false)", "default": false }
            },
            "required": ["path", "old_content", "new_content"]
        })
    }

    fn disposition(&self) -> Disposition {
        Disposition::Approval
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, AppError> {
        let edit = match parse_edit_params(&params) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::fail("edit_file", e)),
        };

        let current_bytes = match SftpBackend::new(&ctx.ssh, &ctx.session_id)
            .read(&edit.path)
            .await
        {
            Ok(data) => data,
            Err(e) => return Ok(ToolOutput::fail(format!("edit {}", edit.path), e)),
        };

        let current = match String::from_utf8(current_bytes) {
            Ok(s) => s,
            Err(_) => {
                return Ok(ToolOutput::fail(
                    format!("edit {}", edit.path),
                    "file is not valid UTF-8; edit_file requires text files",
                ));
            }
        };

        let resolved = match resolve_edit_text(&current, &edit.old_content, &edit.new_content) {
            Some(r) => r,
            None => {
                return Ok(ToolOutput::fail(
                    format!("edit {}", edit.path),
                    EDIT_NOT_FOUND,
                ))
            }
        };

        let (updated, occurrences) = match apply_edit(&current, &resolved, edit.replace_all) {
            Ok(result) => result,
            Err(e) => return Ok(ToolOutput::fail(format!("edit {}", edit.path), e)),
        };

        let metadata = build_edit_display_metadata(
            &edit.path,
            &current,
            &updated,
            &resolved.old,
            &resolved.new,
            occurrences,
        );

        match SftpBackend::new(&ctx.ssh, &ctx.session_id)
            .write(&edit.path, updated.as_bytes())
            .await
        {
            Ok(()) => Ok(ToolOutput::ok(
                format!(
                    "edit {} ({} replacement{})",
                    edit.path,
                    occurrences,
                    if occurrences == 1 { "" } else { "s" }
                ),
                format!(
                    "replaced {} occurrence(s) in {} ({} -> {} bytes){}",
                    occurrences,
                    edit.path,
                    current.len(),
                    updated.len(),
                    if resolved.line_ending_converted {
                        " [line endings normalized to the file's existing style]"
                    } else {
                        ""
                    }
                ),
            )
            .with_metadata(metadata)),
            Err(e) => Ok(ToolOutput::fail(format!("edit {}", edit.path), e)),
        }
    }
}

// ────────────────────────────── ListDirectoryTool ──────────────────────────────

pub struct ListDirectoryTool;
impl ListDirectoryTool {
    pub fn new() -> Self {
        Self
    }
}
impl Default for ListDirectoryTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentTool for ListDirectoryTool {
    fn name(&self) -> &str {
        "list_directory"
    }

    fn task_directory_input(&self) -> Option<super::TaskDirectoryInput> {
        Some(super::TaskDirectoryInput::Directory("path"))
    }

    fn description(&self) -> &str {
        "List a remote directory with pagination, sorting, and structured metadata. \
         Defaults to the current directory and returns directories first by name."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Directory path; absolute paths are preferred, default: '.'", "default": "." },
                "offset": { "type": "integer", "description": "Number of sorted entries to skip (default: 0)", "default": 0 },
                "limit": { "type": "integer", "description": "Maximum entries to return (default: 200, max: 2000)", "default": 200 },
                "sort_by": { "type": "string", "enum": ["name", "size", "type"], "description": "Sort entries by name, size, or type (default: name)", "default": "name" }
            },
            "required": []
        })
    }

    fn disposition(&self) -> Disposition {
        Disposition::Allow
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, AppError> {
        let path = params.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let limit = params
            .get("limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_LIST_LIMIT as u64)
            .clamp(1, MAX_LIST_LIMIT as u64) as usize;
        let sort_by = parse_directory_sort_by(params.get("sort_by").and_then(|v| v.as_str()));

        match SftpBackend::new(&ctx.ssh, &ctx.session_id).list(path).await {
            Ok(entries) => {
                Ok(build_directory_view(entries, offset, limit, sort_by).into_output(path))
            }
            Err(e) => Ok(ToolOutput::fail(format!("list {}", path), e)),
        }
    }
}

/// 后端原始条目 → 展示条目。kind 字符串与权限文本在这里定型，两个后端共用。
fn entry_view(raw: &mut RawEntry) -> DirectoryEntryView {
    DirectoryEntryView {
        name: std::mem::take(&mut raw.name),
        kind: raw.kind.as_str(),
        size: raw.size,
        permissions: raw.mode,
        permissions_text: format_permissions(raw.mode),
    }
}

pub(crate) fn format_permissions(mode: u32) -> String {
    let perms = [
        if mode & 0o400 != 0 { 'r' } else { '-' },
        if mode & 0o200 != 0 { 'w' } else { '-' },
        if mode & 0o100 != 0 { 'x' } else { '-' },
        if mode & 0o040 != 0 { 'r' } else { '-' },
        if mode & 0o020 != 0 { 'w' } else { '-' },
        if mode & 0o010 != 0 { 'x' } else { '-' },
        if mode & 0o004 != 0 { 'r' } else { '-' },
        if mode & 0o002 != 0 { 'w' } else { '-' },
        if mode & 0o001 != 0 { 'x' } else { '-' },
    ];
    let mut result = String::with_capacity(9);
    result.extend(perms.iter());
    result
}

/// 拼装读取视图，`[next: ...]` 指针钉在**实际写出**的位置上。
///
/// 旧实现先按 `max_lines` 切页、再 `truncate_output` 截 body：长行文件
/// （minified JS、宽表）16 KB 预算只装得下 ~148 行，却提示 `start_line=201 to continue`，
/// 中间那几十行对模型**静默消失**（metadata 不进模型上下文）。
/// 现在改成写之前卡预算：谁的预算不够就从谁开始停，指针 = 第一条没整行写出的行。
pub(crate) fn build_read_view(
    bytes: &[u8],
    start_line: usize,
    max_lines: usize,
    show_line_numbers: bool,
) -> ReadView {
    let lossy_utf8 = std::str::from_utf8(bytes).is_err();
    let text = String::from_utf8_lossy(bytes);
    let total_lines = text.lines().count();

    let start_index = start_line.saturating_sub(1).min(total_lines);

    let mut body = String::new();
    if lossy_utf8 {
        body.push_str("[warning: file contains non-UTF-8 bytes; invalid bytes were replaced]\n\n");
    }

    // 已在 body 里整段写出的行数（首行被截断时也记 1 行）。续读指针恒为
    // `start_index + emitted + 1`，即第一条没整行写出的行 —— 翻页首尾相接、不漏行。
    let mut emitted = 0usize;
    let mut single_line_cut = false;
    for (i, line) in text.lines().skip(start_index).take(max_lines).enumerate() {
        let line_no = start_index + i + 1;
        let mut prefix = if show_line_numbers {
            format!("{:>6}: ", line_no)
        } else {
            String::new()
        };
        let rendered_len = prefix.len() + line.len() + 1;
        if body.len() + rendered_len <= MAX_READ_BYTES {
            body.push_str(&prefix);
            body.push_str(line);
            body.push('\n');
            emitted += 1;
            continue;
        }
        if emitted == 0 {
            // 首行自己就吃掉整个预算（minified bundle）：给出前缀并**明说该行被切断**。
            // 按行翻页取不回同一行的后半段，只能靠 bash，所以不能只留个截断标记。
            let budget = MAX_READ_BYTES.saturating_sub(body.len());
            let cut = output_cut(line, budget.saturating_sub(prefix.len()));
            prefix.push_str(&line[..cut]);
            body.push_str(&format_truncated(&prefix, rendered_len));
            body.push_str(&format!(
                "\n[line {} is {} bytes; only its first {} bytes are shown — read the rest \
                 of this line with bash (sed / cut)]\n",
                line_no,
                line.len(),
                budget
            ));
            emitted = 1;
            single_line_cut = true;
        }
        break;
    }

    if emitted == 0 {
        // 空体必须给一句解释，否则模型会把「没输出」当成「文件是空的」
        if total_lines == 0 {
            body.push_str("[file is empty]\n");
        } else {
            body.push_str(&format!(
                "[start_line {} is past the end of the file ({} lines)]\n",
                start_line, total_lines
            ));
        }
    }

    let next_line = (start_index + emitted < total_lines).then_some(start_index + emitted + 1);
    let truncated = single_line_cut || next_line.is_some();
    if let Some(next) = next_line {
        body.push_str(&format!(
            "\n[next: call read_file with start_line={} to continue]",
            next
        ));
    }

    ReadView {
        body,
        total_lines,
        start_line,
        end_line: start_index + emitted,
        returned_lines: emitted,
        next_line,
        truncated,
        lossy_utf8,
    }
}

pub(crate) fn parse_directory_sort_by(sort_by: Option<&str>) -> DirectorySortBy {
    match sort_by
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("size") => DirectorySortBy::Size,
        Some("type") => DirectorySortBy::Type,
        _ => DirectorySortBy::Name,
    }
}

/// 只选出本页的下标，避免每翻一页都完整排序大目录。原始下标作为最后的
/// 排序键，保证大小、类型或 ASCII 折叠后的名字相同时与稳定排序逐项一致。
fn directory_page_indices(
    entries: &[RawEntry],
    start: usize,
    end: usize,
    sort_by: DirectorySortBy,
) -> Vec<usize> {
    let compare = |a: &RawEntry, b: &RawEntry| {
        let order = match sort_by {
            DirectorySortBy::Name | DirectorySortBy::Type => a.kind.cmp(&b.kind),
            DirectorySortBy::Size => b.size.cmp(&a.size),
        };
        order.then_with(|| {
            a.name
                .bytes()
                .map(|c| c.to_ascii_lowercase())
                .cmp(b.name.bytes().map(|c| c.to_ascii_lowercase()))
        })
    };
    if start == end || entries.is_sorted_by(|a, b| compare(a, b).is_le()) {
        return (start..end).collect();
    }

    let by_index = |&i: &usize, &j: &usize| compare(&entries[i], &entries[j]).then(i.cmp(&j));
    let mut indices: Vec<_> = (0..entries.len()).collect();
    if end < indices.len() {
        indices.select_nth_unstable_by(end, by_index);
        indices.truncate(end);
    }
    if start > 0 {
        indices.select_nth_unstable_by(start, by_index);
        indices.drain(..start);
    }
    indices.sort_unstable_by(by_index);
    indices
}

pub(crate) fn build_directory_view(
    mut entries: Vec<RawEntry>,
    offset: usize,
    limit: usize,
    sort_by: DirectorySortBy,
) -> DirectoryView {
    let total_entries = entries.len();
    let start = offset.min(total_entries);
    let end = start.saturating_add(limit).min(total_entries);
    let indices = directory_page_indices(&entries, start, end, sort_by);

    // 与 read_file 同理：先在 8 KB 预算内挑出真正写得出的行，`next_offset` 只推进到那里。
    // 旧实现无条件按 limit 算下一页（如 offset=200），而预算只装得下前 ~120 行，
    // 中间那批条目对模型**静默消失**。
    let mut body = String::new();
    body.push_str("TYPE       PERMISSIONS     SIZE NAME\n");
    let mut page_entries = Vec::new();
    for index in indices {
        let entry = entry_view(&mut entries[index]);
        let line = format!(
            "{:<10} {} {:>8} {}\n",
            entry.kind, entry.permissions_text, entry.size, entry.name
        );
        if body.len() + line.len() > MAX_LIST_BYTES {
            if page_entries.is_empty() {
                // 单行就超预算（异常长的文件名）：至少截一段出去，保证 offset 能前进
                body.push_str(&truncate_output(
                    line,
                    MAX_LIST_BYTES.saturating_sub(body.len()),
                ));
                page_entries.push(entry);
            }
            break;
        }
        body.push_str(&line);
        page_entries.push(entry);
    }

    let emitted = page_entries.len();
    let next_offset = (start + emitted < total_entries).then_some(start + emitted);
    if emitted == 0 {
        // 空目录 / offset 越界：body 只剩表头，得说一句，别让模型去猜是哪种
        if total_entries == 0 {
            body.push_str("[directory is empty]\n");
        } else {
            body.push_str(&format!(
                "[offset {} is past the end of the listing ({} entries)]\n",
                start, total_entries
            ));
        }
    }
    if let Some(next) = next_offset {
        body.push_str(&format!(
            "\n[next: call list_directory with offset={} to continue]",
            next
        ));
    }

    DirectoryView {
        body,
        total_entries,
        returned_entries: page_entries.len(),
        offset: start,
        limit,
        next_offset,
        entries: page_entries,
    }
}

// ────────────────────────────── tests ──────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::base64;

    // ── edit display metadata ──

    #[test]
    fn edit_positions_track_non_overlapping_matches_inside_lines() {
        assert_eq!(match_line_positions("aa aa aa", "aa"), [1, 1, 1]);
        assert_eq!(match_line_positions("aaa\r\n\r\n二aa\naa", "aa"), [1, 3, 4]);
        assert_eq!(match_line_positions("a\nb\nc\n", "\n"), [1, 2, 3]);
        assert!(match_line_positions("", "").is_empty());
    }

    #[test]
    fn edit_windows_preserve_blank_lines_crlf_and_eof() {
        let mut read = preview_reader("a\r\n\r\n二\n\n尾\r\n");
        assert_eq!(read(1, 4), "\n二\n");
        assert_eq!(read(4, 5), "尾");
        assert_eq!(preview_reader("")(0, 0), "");
        assert_eq!(preview_reader("a\n\n二\n尾")(0, 3), "a\n\n二");
    }

    #[test]
    fn repeated_single_line_edits_share_the_exact_preview_but_keep_all_positions() {
        let current = format!("foo{};", "x".repeat(96)).repeat(1000);
        let (updated, n) = try_replace(&current, "foo", "新", true).unwrap();
        let meta = build_edit_display_metadata("/big", &current, &updated, "foo", "新", n);
        let hunks = meta["hunks"].as_array().unwrap();
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0]["repeat"], 1000);
        assert_eq!(hunks[0]["before"], current);
        assert_eq!(hunks[0]["after"], updated);
        assert_eq!(meta["file_content"], updated);
        assert_eq!(meta["occurrences"], 1000);
        assert_eq!(meta["match_line_positions"].as_array().unwrap().len(), 1000);
        assert!(serde_json::to_vec(&meta).unwrap().len() < 4 * current.len());
    }

    #[test]
    fn repeated_preview_keeps_both_contexts_when_replacements_change_lines() {
        let pad = "行\r\n".repeat(4000);
        for (old, new) in [("foo", "新\n"), ("foo\n", ""), ("foo", "")] {
            let current = format!("{pad}{}{pad}", old.repeat(4));
            let (updated, n) = try_replace(&current, old, new, true).unwrap();
            let meta = build_edit_display_metadata("/big", &current, &updated, old, new, n);
            let hunks = meta["hunks"].as_array().unwrap();
            assert_eq!(hunks.len(), 1);
            let h = &hunks[0];
            assert_eq!(h["repeat"], n);
            assert_eq!(h["startLine"], 3971);
            assert_eq!(h["afterStartLine"], 3971);
            for (side, pattern) in [("before", old), ("after", new)] {
                let expected = format!(
                    "{}{}{}",
                    "行\n".repeat(30),
                    pattern.repeat(4),
                    "行\n".repeat(31)
                );
                assert_eq!(h[side], expected.trim_end_matches('\n'));
            }
            for i in 0..n {
                let row = 4001 + i * line_breaks(old);
                assert_eq!(meta["match_line_positions"][i], row);
                let delta = meta["match_line_delta"].as_i64().unwrap();
                assert_eq!(
                    row as i64 + i as i64 * delta,
                    (4001 + i * line_breaks(new)) as i64
                );
            }
        }
    }

    #[test]
    fn splitting_or_joining_a_megabyte_never_repeats_the_long_side() {
        for (old, new) in [(";", "\n"), ("\n", ";")] {
            let current = format!("{}{old}", "x".repeat(199)).repeat(5000);
            let (updated, n) = try_replace(&current, old, new, true).unwrap();
            let meta = build_edit_display_metadata("/big", &current, &updated, old, new, n);
            let hunks = meta["hunks"].as_array().unwrap();
            assert_eq!(hunks.len(), 1);
            assert_eq!(hunks[0]["repeat"], 5000);
            assert_eq!(hunks[0]["before"], current.trim_end_matches('\n'));
            assert_eq!(hunks[0]["after"], updated.trim_end_matches('\n'));
            assert_eq!(hunks[0]["beforeLines"], current.lines().count());
            assert_eq!(hunks[0]["afterLines"], updated.lines().count());
            assert!(serde_json::to_vec(&meta).unwrap().len() < 3_100_000);
        }
    }

    #[test]
    fn dense_edits_preserve_every_change_without_repeating_context() {
        let current = "x\n".repeat(50_000);
        let (updated, n) = try_replace(&current, "x", "y", true).unwrap();
        let meta = build_edit_display_metadata("/big", &current, &updated, "x", "y", n);
        assert_eq!(meta["hunks"].as_array().unwrap().len(), 1);
        assert_eq!(meta["hunks"][0]["repeat"], n);
        assert_eq!(meta["hunks"][0]["beforeLines"], n);
        assert_eq!(meta["match_line_positions"][n - 1], n);
        assert_eq!(meta["file_content"].as_str().unwrap().lines().count(), 31);
        assert!(serde_json::to_vec(&meta).unwrap().len() < 650_000);
    }

    #[test]
    fn edit_size_check_uses_final_utf8_bytes_and_keeps_error_priority() {
        let current = "甲".repeat(10_000);
        let new = "字".repeat(50);
        assert_eq!(
            try_replace(&current, "甲", &new, false).unwrap_err(),
            "old_content matches 10000 times; pass replace_all=true or supply more context"
        );
        assert_eq!(
            try_replace(&current, "甲", &new, true).unwrap_err(),
            "result exceeds size limit (1500000 bytes; limit 1000000)"
        );
        assert_eq!(
            try_replace(&current, "乙", &new, true).unwrap_err(),
            EDIT_NOT_FOUND
        );
        let allowed = "a".repeat(100);
        let (result, _) = try_replace(&current, "甲", &allowed, true).unwrap();
        assert_eq!(result.len(), MAX_FILE_WRITE_BYTES);
    }

    #[test]
    fn read_view_long_utf8_line_preserves_truncation_marker_and_hint() {
        let line = "中".repeat(12_345);
        let text = format!("{line}\r\n尾\n");
        for numbered in [true, false] {
            let prefix = if numbered { "     1: " } else { "" };
            let expected = truncate_output(format!("{prefix}{line}\n"), MAX_READ_BYTES);
            let view = build_read_view(text.as_bytes(), 1, 2, numbered);
            assert!(view.body.starts_with(&expected));
            assert_eq!(view.total_lines, 2);
            assert_eq!(view.next_line, Some(2));
        }
    }

    #[test]
    fn build_metadata_small_file_has_before_after() {
        let current = "x\nfoo\ny\nfoo\nz\n";
        let (updated, n) = try_replace(current, "foo", "bar", true).unwrap();
        assert_eq!(n, 2);
        let meta = build_edit_display_metadata("/t", current, &updated, "foo", "bar", n);
        assert_eq!(meta["occurrences"], 2);
        assert_eq!(meta["before"], current);
        assert_eq!(meta["after"], updated);
        let lines = meta["match_line_positions"].as_array().unwrap();
        assert_eq!(lines.len(), 2);
        assert!(meta.get("hunks").is_none());
    }

    #[test]
    fn build_metadata_large_file_emits_hunks() {
        let pad = "line\n".repeat(4000); // ~20k
        let gap = "gap\n".repeat(60);
        let current = format!("{pad}TARGET\n{gap}private\n{gap}TARGET\n{pad}");
        let (updated, n) = try_replace(&current, "TARGET", "DONE", true).unwrap();
        assert_eq!(n, 2);
        assert!(current.len() > EDIT_DISPLAY_MAX_BYTES);
        let meta = build_edit_display_metadata("/big", &current, &updated, "TARGET", "DONE", n);
        let hunks = meta["hunks"].as_array().expect("hunks");
        assert_eq!(hunks.len(), 2);
        assert!(hunks[0]["before"].as_str().unwrap().contains("TARGET"));
        assert!(hunks[0]["after"].as_str().unwrap().contains("DONE"));
        assert!(hunks[1]["before"].as_str().unwrap().contains("TARGET"));
        assert!(!meta.to_string().contains("private"));
        assert!(meta.get("before").is_none());
    }

    #[test]
    fn build_write_metadata_new_file_has_after_only() {
        let meta = build_write_display_metadata("/new.txt", "", "hello\nworld\n");
        assert_eq!(meta["before"], "");
        assert_eq!(meta["after"], "hello\nworld\n");
        assert_eq!(meta["old_bytes"], 0);
        assert_eq!(meta["occurrences"], 1);
        assert!(meta.get("truncated").is_none());
    }

    #[test]
    fn build_write_metadata_truncates_large_payload() {
        let after = "0123456789abcdef\n".repeat(2000); // ~34k > 16k
        assert!(after.len() > EDIT_DISPLAY_MAX_BYTES);
        let meta = build_write_display_metadata("/big.txt", "", &after);

        assert_eq!(meta["truncated"], true);
        let hunks = meta["hunks"].as_array().expect("hunks");
        assert_eq!(hunks.len(), 1);
        let shown = hunks[0]["after"].as_str().unwrap();
        assert!(shown.len() <= EDIT_DISPLAY_MAX_BYTES);
        assert!(after.starts_with(shown), "只应截掉尾部，不能改写内容");
        // 旧内容为空时也必须给出一处 hunk，否则前端拿不到任何可渲染内容。
        assert_eq!(meta["new_bytes"], after.len());
    }

    // ── try_replace tests ──

    #[test]
    fn try_replace_single_occurrence() {
        let result = try_replace("hello world", "world", "there", false);
        assert!(result.is_ok());
        let (updated, occurrences) = result.unwrap();
        assert_eq!(updated, "hello there");
        assert_eq!(occurrences, 1);
    }

    #[test]
    fn try_replace_all() {
        let result = try_replace("a a a", "a", "b", true);
        let (updated, occurrences) = result.unwrap();
        assert_eq!(updated, "b b b");
        assert_eq!(occurrences, 3);
    }

    #[test]
    fn try_replace_not_found() {
        let result = try_replace("hello", "world", "x", false);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("not found"));
    }

    #[test]
    fn try_replace_multiple_without_replace_all() {
        let result = try_replace("hello hello", "hello", "x", false);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("matches 2 times"));
    }

    #[test]
    fn try_replace_result_too_large() {
        // File is just under the limit, replacing a small sentinel pushes it over
        let sentinel = "START";
        let pad = "a".repeat((MAX_FILE_WRITE_BYTES - 20).max(1));
        let current = format!("{}{}END", sentinel, pad);
        assert!(current.len() < MAX_FILE_WRITE_BYTES);
        let result = try_replace(&current, sentinel, &"b".repeat(30), false);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("exceeds size limit"));
    }

    #[test]
    fn try_replace_new_content_can_be_empty() {
        let result = try_replace("hello world", " world", "", false);
        let (updated, occurrences) = result.unwrap();
        assert_eq!(updated, "hello");
        assert_eq!(occurrences, 1);
    }

    // ── parse_edit_params tests ──

    fn edit_json(path: &str, old: &str, new: &str) -> serde_json::Value {
        json!({"path": path, "old_content": old, "new_content": new})
    }

    #[test]
    fn parse_edit_params_all_fields() {
        let params = edit_json("/a.txt", "old", "new");
        let p = parse_edit_params(&params).unwrap();
        assert_eq!(p.path, "/a.txt");
        assert_eq!(p.old_content, "old");
        assert_eq!(p.new_content, "new");
        assert!(!p.replace_all);
    }

    #[test]
    fn parse_edit_params_replace_all_true() {
        let mut params = edit_json("/a.txt", "old", "new");
        params["replace_all"] = json!(true);
        let p = parse_edit_params(&params).unwrap();
        assert!(p.replace_all);
    }

    #[test]
    fn parse_edit_params_missing_path() {
        let params = json!({"old_content": "x", "new_content": "y"});
        assert!(parse_edit_params(&params).is_err());
    }

    #[test]
    fn parse_edit_params_missing_old_content() {
        let params = json!({"path": "/a", "new_content": "y"});
        assert!(parse_edit_params(&params).is_err());
    }

    #[test]
    fn parse_edit_params_empty_path() {
        let params = edit_json("", "old", "new");
        assert!(parse_edit_params(&params).is_err());
    }

    #[test]
    fn parse_edit_params_empty_old_content() {
        let params = edit_json("/a.txt", "", "new");
        assert!(parse_edit_params(&params).is_err());
    }

    // ── existing tests ──

    #[test]
    fn cmd_helpers_quote_path() {
        let c = base64::cmd_encode_file("'/etc/foo bar'");
        assert!(c.contains("'/etc/foo bar'"));
        let w = base64::cmd_decode_to_file("'/tmp/x'", "AAAA");
        assert!(w.contains("MARCEL_B64_EOF"));
        assert!(w.contains("AAAA"));
    }

    #[test]
    fn build_read_view_adds_line_numbers_and_next_hint() {
        let bytes = b"one\ntwo\nthree\nfour\n";
        let view = build_read_view(bytes, 2, 2, true);

        assert_eq!(view.total_lines, 4);
        assert_eq!(view.start_line, 2);
        assert_eq!(view.end_line, 3);
        assert_eq!(view.returned_lines, 2);
        assert_eq!(view.next_line, Some(4));
        assert!(view.truncated);
        assert!(view.body.contains("     2: two"), "{}", view.body);
        assert!(view.body.contains("     3: three"), "{}", view.body);
        assert!(view.body.contains("start_line=4"), "{}", view.body);
    }

    #[test]
    fn build_read_view_reports_lossy_utf8() {
        let bytes = [0xff, b'\n', b'o', b'k'];
        let view = build_read_view(&bytes, 1, 10, true);

        assert!(view.lossy_utf8);
        assert!(view.body.contains("non-UTF-8"), "{}", view.body);
    }

    fn raw_entry(name: &str, kind: EntryKind, size: u64, mode: u32) -> RawEntry {
        RawEntry {
            name: name.to_string(),
            kind,
            size,
            mode,
        }
    }

    #[test]
    fn build_directory_view_sorts_directories_first_and_paginates() {
        let entries = vec![
            raw_entry("z.txt", EntryKind::File, 10, 0o100644),
            raw_entry("app", EntryKind::Dir, 0, 0o040755),
            raw_entry("a.txt", EntryKind::File, 1, 0o100644),
        ];

        let view = build_directory_view(entries, 0, 2, DirectorySortBy::Name);

        assert_eq!(view.total_entries, 3);
        assert_eq!(view.returned_entries, 2);
        assert_eq!(view.next_offset, Some(2));
        assert_eq!(view.entries[0].name, "app");
        assert_eq!(view.entries[1].name, "a.txt");
        assert!(view.body.contains("TYPE"), "{}", view.body);
        assert!(view.body.contains("offset=2"), "{}", view.body);
    }

    #[test]
    fn directory_output_keeps_page_metadata_permissions_and_symlinks() {
        let entries = vec![
            raw_entry("链接", EntryKind::Symlink, 9, 0o120777),
            raw_entry("file.txt", EntryKind::File, 42, 0o100644),
            raw_entry("app", EntryKind::Dir, 0, 0o040755),
        ];
        let page = build_directory_view(entries, 1, 10, DirectorySortBy::Type).into_output("/test");
        assert_eq!(page.summary, "list /test (2 of 3 entries)");
        assert_eq!(
            page.output,
            "TYPE       PERMISSIONS     SIZE NAME\nfile       rw-r--r--       42 file.txt\nsymlink    rwxrwxrwx        9 链接\n"
        );
        assert_eq!(
            page.metadata.unwrap(),
            json!({
                "path": "/test", "total_entries": 3, "returned_entries": 2,
                "offset": 1, "limit": 10, "next_offset": null,
                "entries": [
                    {"name":"file.txt", "kind":"file", "size":42, "permissions":0o100644, "permissions_text":"rw-r--r--"},
                    {"name":"链接", "kind":"symlink", "size":9, "permissions":0o120777, "permissions_text":"rwxrwxrwx"}
                ]
            })
        );
    }

    #[test]
    fn directory_sort_is_stable_across_pages_and_only_folds_ascii() {
        let entries = vec![
            raw_entry("ä", EntryKind::File, 1, 0),
            raw_entry("a", EntryKind::File, 3, 0),
            raw_entry("Z", EntryKind::Dir, 2, 0),
            raw_entry("A", EntryKind::File, 3, 0),
            raw_entry(".foo", EntryKind::Symlink, 3, 0),
            raw_entry("Ä", EntryKind::File, 2, 0),
        ];
        for (order, names) in [
            (DirectorySortBy::Name, ["Z", "a", "A", "Ä", "ä", ".foo"]),
            (DirectorySortBy::Type, ["Z", "a", "A", "Ä", "ä", ".foo"]),
            (DirectorySortBy::Size, [".foo", "a", "A", "Z", "Ä", "ä"]),
        ] {
            for (offset, name) in names.into_iter().enumerate() {
                let page = build_directory_view(entries.clone(), offset, 1, order);
                assert_eq!(page.entries[0].name, name);
                assert_eq!(page.entries[0].permissions_text, "---------");
                assert_eq!(
                    page.next_offset,
                    (offset + 1 < names.len()).then_some(offset + 1)
                );
            }
        }
    }

    #[test]
    fn directory_pages_match_stable_sort_with_ties_and_byte_cuts() {
        let entries: Vec<_> = (0..1027)
            .map(|i| {
                let kind = [EntryKind::File, EntryKind::Dir, EntryKind::Symlink][i % 3];
                let prefix = if i % 2 == 0 { "Report" } else { "report" };
                let name = format!("{prefix}-{:02}-天气记录.log", i * 17 % 29);
                // 用唯一的 mode 辨认同名同大小的条目，确保跨页时无遗漏、重复或乱序。
                raw_entry(&name, kind, (i % 5) as u64, i as u32)
            })
            .collect();
        for order in [
            DirectorySortBy::Name,
            DirectorySortBy::Type,
            DirectorySortBy::Size,
        ] {
            let mut expected = entries.clone();
            expected.sort_by_key(|e| {
                let primary = match order {
                    DirectorySortBy::Name | DirectorySortBy::Type => e.kind as u64,
                    DirectorySortBy::Size => u64::MAX - e.size,
                };
                (primary, e.name.to_ascii_lowercase())
            });
            let mut offset = 0;
            loop {
                let page = build_directory_view(entries.clone(), offset, DEFAULT_LIST_LIMIT, order);
                let end = offset + page.returned_entries;
                assert!(end > offset);
                assert!(page
                    .entries
                    .iter()
                    .map(|e| e.permissions)
                    .eq(expected[offset..end].iter().map(|e| e.mode)));
                assert_eq!(page.next_offset, (end < entries.len()).then_some(end));
                let Some(next) = page.next_offset else { break };
                offset = next;
            }
        }
    }

    #[test]
    fn directory_page_moves_names_and_keeps_long_first_entry_in_metadata() {
        let huge = "中文".repeat(MAX_LIST_BYTES / 6 + 1);
        let entries = vec![
            raw_entry("next", EntryKind::File, 1, 0),
            raw_entry(&huge, EntryKind::Dir, 1, 0),
        ];
        let ptr = entries[1].name.as_ptr();
        let page = build_directory_view(entries, 0, 2, DirectorySortBy::Name);
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].name.as_ptr(), ptr);
        assert_eq!(page.entries[0].name, huge);
        assert_eq!(page.next_offset, Some(1));
        assert!(page.body.contains("offset=1"));
        assert!(!page.body.contains(&huge));
    }

    #[test]
    fn directory_page_preserves_empty_and_past_end_notices() {
        let empty = build_directory_view(vec![], 0, 10, DirectorySortBy::Name);
        assert!(empty.body.ends_with("[directory is empty]\n"));
        assert!(empty.next_offset.is_none());
        let past = build_directory_view(dir_entries(10, 6), usize::MAX, 10, DirectorySortBy::Size);
        assert!(past
            .body
            .ends_with("[offset 10 is past the end of the listing (10 entries)]\n"));
        assert_eq!(past.offset, 10);
        assert!(past.entries.is_empty() && past.next_offset.is_none());
    }

    // ── 读取上限预检 ──

    #[test]
    fn read_size_limit_error_accepts_small_and_rejects_large() {
        assert!(read_size_limit_error("/var/log/app.log", 0).is_none());
        assert!(read_size_limit_error("/var/log/app.log", MAX_READ_FILE_BYTES).is_none());

        let err = read_size_limit_error("/var/log/app.log", MAX_READ_FILE_BYTES + 1).unwrap();
        assert!(err.contains("/var/log/app.log"), "{}", err);
        assert!(err.contains("bash"), "{}", err);
        assert!(err.contains("head -n 200"), "{}", err);
    }

    // ── sidecar 路径 ──

    #[test]
    fn sidecar_path_accepts_normalized_relative_name() {
        // 裸相对名（无 '/'）算不出 sidecar → 调用点先用 with_dot_slash 补上
        assert!(
            crate::ssh::sftp_atomic::remote_sidecar_path(&with_dot_slash("notes.txt"), "edit")
                .is_ok()
        );
    }

    #[test]
    fn with_dot_slash_normalizes_relative_names() {
        assert_eq!(with_dot_slash("notes.txt"), "./notes.txt");
        assert_eq!(with_dot_slash("./notes.txt"), "./notes.txt");
        assert_eq!(with_dot_slash("/etc/foo"), "/etc/foo");
        assert_eq!(with_dot_slash("sub/foo.txt"), "sub/foo.txt");
    }

    // ── CRLF / LF 匹配 ──

    #[test]
    fn resolve_edit_text_prefers_exact_match() {
        // 模型给的 old 本身就是 CRLF → 原样匹配，不做任何转换
        let current = "a\r\nfoo\r\nb\r\n";
        let r = resolve_edit_text(current, "foo\r\n", "bar\r\n").unwrap();
        assert_eq!(r.old, "foo\r\n");
        assert_eq!(r.new, "bar\r\n");
        assert!(!r.line_ending_converted);
    }

    #[test]
    fn resolve_edit_text_falls_back_to_crlf_for_lf_old() {
        // read_file 用 str::lines() 分行，CRLF 的 \r 在给模型看之前就没了：
        // 模型照抄的 old_content 只有 LF，必须能命中 CRLF 文件
        let current = "a\r\nfoo\r\nb\r\n";
        let r = resolve_edit_text(current, "a\nfoo\n", "x\n").unwrap();
        assert!(r.line_ending_converted);
        assert_eq!(r.old, "a\r\nfoo\r\n");
        // new_content 一并转换，写回去不会一半 CRLF 一半 LF
        assert_eq!(r.new, "x\r\n");

        let (updated, n) = try_replace(current, "a\nfoo\n", "x\n", false).unwrap();
        assert_eq!(n, 1);
        assert_eq!(updated, "x\r\nb\r\n");
    }

    #[test]
    fn try_replace_matches_crlf_old_in_lf_file() {
        let current = "a\nfoo\nb\n";
        let (updated, n) = try_replace(current, "a\r\nfoo\r\n", "x\r\ny\r\n", false).unwrap();
        assert_eq!(n, 1);
        assert_eq!(updated, "x\ny\nb\n");
    }

    #[test]
    fn try_replace_all_after_eol_conversion_counts_all() {
        let current = "foo\r\nmid\r\nfoo\r\n";
        let (updated, n) = try_replace(current, "foo\n", "bar\n", true).unwrap();
        assert_eq!(n, 2);
        assert_eq!(updated, "bar\r\nmid\r\nbar\r\n");

        // 多处匹配仍按转换后的候选计数并拒绝
        let err = try_replace(current, "foo\n", "bar\n", false).unwrap_err();
        assert!(err.contains("matches 2 times"), "{}", err);
    }

    #[test]
    fn try_replace_still_reports_missing_content() {
        let err = try_replace("hello\nworld\n", "world\n\n", "x\n", false).unwrap_err();
        assert!(err.contains("not found"), "{}", err);
        // 无换行的 old 不受行尾转换影响
        assert!(try_replace("hello", "HELLO", "x", false).is_err());
    }

    // ── 字节预算下的续读指针 ──

    #[test]
    fn build_read_view_retargets_next_line_when_byte_budget_cuts_page() {
        // 300 行 × ~100 字节 ≈ 30 KB，一页 200 行远超 16 KB 输出预算
        let mut src = String::new();
        for i in 1..=300 {
            src.push_str(&format!("line{}-{}\n", i, "x".repeat(90)));
        }

        let view = build_read_view(src.as_bytes(), 1, 200, true);

        assert!(
            view.returned_lines > 0 && view.returned_lines < 200,
            "returned {}",
            view.returned_lines
        );
        assert_eq!(view.end_line, view.returned_lines);
        // 指针必须指向第一条没整行写出的行，而不是请求页的末尾（否则中间的行静默丢失）
        assert_eq!(view.next_line, Some(view.returned_lines + 1));
        assert!(view.truncated);
        assert!(view.body.contains(&format!(
            "{:>6}: line{}",
            view.returned_lines, view.returned_lines
        )));
        assert!(!view.body.contains(&format!(
            "{:>6}: line{}",
            view.returned_lines + 1,
            view.returned_lines + 1
        )));

        // 从指针处续读，第一条就是紧接着的下一行（首尾相接，不跳段）
        let next = view.next_line.unwrap();
        let cont = build_read_view(src.as_bytes(), next, 3, true);
        assert_eq!(cont.start_line, next);
        assert!(
            cont.body.contains(&format!("line{}", next)),
            "{}",
            cont.body
        );
    }

    #[test]
    fn build_read_view_marks_cut_single_long_line_and_advances() {
        let mut src = "a".repeat(30_000);
        src.push_str("\nsecond\n");

        let view = build_read_view(src.as_bytes(), 1, 10, true);

        assert_eq!(view.total_lines, 2);
        assert_eq!(view.returned_lines, 1);
        assert_eq!(view.end_line, 1);
        // 长行被切在预算处，并且**明说**后半段要用 bash 取
        assert!(view.body.contains("only its first"), "{}", view.body);
        assert!(view.body.contains("30000 bytes"), "{}", view.body);
        assert!(view.truncated);
        // 指针绕过这一行，避免"再读一次还是同一行"的死循环
        assert_eq!(view.next_line, Some(2));
        assert!(
            view.body.len() < MAX_READ_BYTES + 300,
            "{}",
            view.body.len()
        );

        let cont = build_read_view(src.as_bytes(), 2, 10, true);
        assert!(cont.body.contains("second"), "{}", cont.body);
    }

    #[test]
    fn build_read_view_explains_empty_and_past_eof() {
        let empty = build_read_view(b"", 1, 10, true);
        assert_eq!(empty.total_lines, 0);
        assert_eq!(empty.returned_lines, 0);
        assert_eq!(empty.next_line, None);
        assert!(!empty.truncated);
        assert!(empty.body.contains("file is empty"), "{}", empty.body);

        // 起点越界：不能只给一段空体让模型以为文件是空的
        let past = build_read_view(b"a\nb\nc\n", 99, 10, true);
        assert_eq!(past.total_lines, 3);
        assert_eq!(past.returned_lines, 0);
        assert_eq!(past.end_line, 3);
        assert_eq!(past.next_line, None);
        assert!(
            past.body.contains("past the end of the file"),
            "{}",
            past.body
        );
        assert!(past.body.contains("99"), "{}", past.body);
    }

    fn dir_entries(count: usize, name_len: usize) -> Vec<RawEntry> {
        (0..count)
            .map(|i| RawEntry {
                name: format!("file-{:04}-{}", i, "n".repeat(name_len)),
                kind: EntryKind::File,
                size: 1,
                mode: 0o100644,
            })
            .collect()
    }

    #[test]
    fn build_directory_view_retargets_next_offset_when_byte_budget_cuts_page() {
        let view = build_directory_view(dir_entries(300, 40), 0, 200, DirectorySortBy::Name);

        assert!(
            view.returned_entries > 0 && view.returned_entries < 200,
            "returned {}",
            view.returned_entries
        );
        assert_eq!(view.entries.len(), view.returned_entries);
        // 指针只推进到真正写出的条目数，而不是请求页的末尾
        assert_eq!(view.next_offset, Some(view.returned_entries));
        assert!(view
            .body
            .contains(&format!("offset={}", view.returned_entries)));
        let last = view.entries.last().unwrap();
        assert!(view.body.contains(&last.name), "{}", view.body);
        assert!(!view
            .body
            .contains(&format!("file-{:04}-", view.returned_entries)));

        // 续读页的第一条正好是没写出的那一条（不跳段）
        let next = build_directory_view(
            dir_entries(300, 40),
            view.next_offset.unwrap(),
            5,
            DirectorySortBy::Name,
        );
        assert_eq!(next.offset, view.returned_entries);
        assert_eq!(
            next.entries[0].name,
            format!("file-{:04}-{}", view.returned_entries, "n".repeat(40))
        );
    }
}
