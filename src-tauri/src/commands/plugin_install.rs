//! Plugin install / uninstall.
//!
//! `plugin_install` downloads a plugin's GitHub source archive (mirror-first,
//! see `commands::market`), extracts it with zip-slip protection into
//! `<config>/plugins/<id>/`, and refreshes the registry.
//!
//! Progress + cancellation: the install runs under a caller-provided
//! `install_id`. The backend emits `plugin-install-progress` events
//! (`phase: "downloading"` with bytes, `phase: "extracting"` with zip entries)
//! so the frontend can drive a progress overlay; the user can abort the
//! download, extraction or staging via `plugin_install_cancel(install_id)`.
//! An update's final rename/rollback phase cannot be cancelled. Only the
//! command's terminal result confirms whether the cancellation took effect.
//!
//! The frontend intentionally does **not** auto-refresh the plugin list after
//! install / uninstall (a restart guarantees a clean, consistent plugin
//! runtime), so these commands only update the backend registry — they do not
//! emit `plugin-registry-changed`. The plugin becomes fully loaded after an app
//! restart.
//!
//! `plugin_uninstall` removes the plugin directory and cleans up settings
//! residue (`disabled_plugins` / `authorized_capabilities`).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::{AppHandle, State};

use crate::commands::market::{download_first_with_progress, github_repo_parts, zip_urls};
use crate::data::DataSourceId;
use crate::emit_event;
use crate::error::AppError;
use crate::plugins::manifest::PluginManifest;
use crate::plugins::update;
use crate::AppState;

/// 解压后内容总大小上限（防 zip bomb）。
const MAX_EXTRACT_BYTES: u64 = 300 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginInstallResult {
    pub id: String,
    pub name: String,
    pub version: String,
    /// 安装后前端不自动刷新插件列表，重启应用后完整生效。
    pub restart_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// 插件 id 合法字符：字母、数字、连字符、下划线
/// （与插件目录命名约定一致，同时排除 `.`/`..` 穿越风险）。
fn validate_plugin_id(id: &str) -> Result<(), AppError> {
    if id.is_empty() {
        return Err(AppError::Other("插件 id 为空".into()));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(AppError::Other(format!("插件 id 含非法字符: {}", id)));
    }
    Ok(())
}

/// 将 zip 条目路径规范化为安全相对路径：拒绝绝对路径、Windows 盘符、
/// `..` 穿越。`\` 统一转 `/`；空段与 `.` 段跳过。
fn sanitize_zip_path(name: &str) -> Result<PathBuf, String> {
    let norm = name.replace('\\', "/");
    if norm.starts_with('/') {
        return Err(format!("绝对路径: {}", name));
    }
    if norm.contains("//") {
        return Err(format!("非法路径（双斜杠）: {}", name));
    }
    let bytes = norm.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        return Err(format!("盘符路径: {}", name));
    }
    let mut parts = Vec::new();
    for seg in norm.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(format!("路径穿越: {}", name));
        }
        if seg == ".marcel-shipped.json" || seg.starts_with(".marcel-shipped") {
            return Err(format!("非法路径（内部清单）: {}", name));
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return Err(format!("空路径: {}", name));
    }
    let joined = parts.join("/");
    // 复用 is_safe 互检（防止 shipped 等遗漏）
    if !crate::plugins::fs::is_safe_relative_path(&joined) {
        // is_safe 已拦截 shipped/遍历等，但 plugin.json 需放行（zip 必须含它）
        if joined != "plugin.json" && !joined.ends_with("/plugin.json") {
            return Err(format!("非法路径: {}", name));
        }
    }
    Ok(joined.into())
}

/// 解压 zip 到 dest：路径穿越防护 + 总量限制 + 进度回调 + 取消检查。
/// `on_progress(current_entry, total_entries)` 每处理若干个条目回调一次；
/// `is_cancelled` 返回 true 时立即中断（安装取消时用于清理半成品）。
fn extract_zip_archive_with(
    bytes: &[u8],
    dest: &Path,
    on_progress: impl Fn(u64, u64),
    is_cancelled: impl Fn() -> bool,
) -> Result<(), AppError> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| AppError::Other(format!("zip 解析失败: {}", e)))?;
    let mut total: u64 = 0;
    let entry_count = archive.len() as u64;
    for i in 0..archive.len() {
        if is_cancelled() {
            return Err(AppError::Cancelled("安装已取消".into()));
        }
        let mut entry = archive
            .by_index(i)
            .map_err(|e| AppError::Other(format!("zip 条目读取失败: {}", e)))?;
        let rel = sanitize_zip_path(entry.name())
            .map_err(|e| AppError::Other(format!("zip 条目路径非法（{}）: {}", entry.name(), e)))?;
        let out = dest.join(&rel);

        if entry.is_dir() {
            std::fs::create_dir_all(&out)
                .map_err(|e| AppError::Other(format!("创建目录失败 {}: {}", out.display(), e)))?;
        } else {
            total += entry.size();
            if total > MAX_EXTRACT_BYTES {
                return Err(AppError::Other("压缩包解压后超过大小上限".into()));
            }
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    AppError::Other(format!("创建目录失败 {}: {}", parent.display(), e))
                })?;
            }
            let mut file = std::fs::File::create(&out)
                .map_err(|e| AppError::Other(format!("写入文件失败 {}: {}", out.display(), e)))?;
            let written = std::io::copy(&mut entry, &mut file)
                .map_err(|e| AppError::Other(format!("解压失败 {}: {}", out.display(), e)))?;
            if written != entry.size() {
                return Err(AppError::Other(format!(
                    "解压文件长度异常: {}",
                    rel.display()
                )));
            }
            file.sync_all()?;
        }

        // 进度推送节流：目录条目秒回、文件条目可能耗时——每 5 个条目或末尾回调一次。
        if i % 5 == 0 || i + 1 == entry_count as usize {
            on_progress((i + 1) as u64, entry_count);
        }
    }
    Ok(())
}

/// GitHub archive zip 通常带一层 `{repo}-{branch}/` 根目录：若解压目录下
/// 只有一个子目录且没有直接文件，则使用该子目录作为插件根。
fn find_plugin_root(extract_dir: &Path) -> Result<PathBuf, AppError> {
    let mut dirs = Vec::new();
    let mut file_count = 0u32;
    for entry in std::fs::read_dir(extract_dir)
        .map_err(|e| AppError::Other(format!("读取临时目录失败: {}", e)))?
    {
        let entry = entry.map_err(|e| AppError::Other(format!("读取临时目录条目失败: {}", e)))?;
        let p = entry.path();
        if p.is_dir() {
            dirs.push(p);
        } else {
            file_count += 1;
        }
    }
    if file_count == 0 && dirs.len() == 1 {
        Ok(dirs.remove(0))
    } else {
        Ok(extract_dir.to_path_buf())
    }
}

/// 递归复制目录（跨卷 rename 失败时的回退方案）。
fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// 内部清单文件名：记录由本次安装包提供的相对路径，不把用户数据记作代码。
const SHIPPED_LIST_FILE: &str = ".marcel-shipped.json";

fn write_shipped_list(target: &Path, files: &[String]) -> Result<(), AppError> {
    let path = target.join(SHIPPED_LIST_FILE);
    let content = serde_json::to_string(files)
        .map_err(|e| AppError::Other(format!("序列化清单失败: {}", e)))?;
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| AppError::Other(format!("写入清单失败: {}", e)))?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

fn read_shipped_list(target: &Path) -> Result<Option<HashSet<String>>, AppError> {
    match fs::read_to_string(target.join(SHIPPED_LIST_FILE)) {
        Ok(content) => serde_json::from_str(&content)
            .map(Some)
            .map_err(|e| AppError::Other(format!("旧插件文件清单损坏，未更新: {}", e))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(AppError::Other(format!("读取旧插件文件清单失败: {}", e))),
    }
}

/// Inventory only regular entries. Never follow links, silently skip an
/// unreadable tree, or reinterpret a lossy path as a different user file.
#[derive(Default)]
struct Inventory {
    files: Vec<String>,
    empty_dirs: Vec<String>,
}

fn inventory(dir: &Path) -> Result<Inventory, AppError> {
    let mut tree = Inventory::default();
    let relative = |path: &Path| -> Result<String, AppError> {
        let rel = path.strip_prefix(dir).unwrap();
        let name = rel.to_str().ok_or_else(|| {
            AppError::Other(format!("文件名无法转换，请先处理 {}", rel.display()))
        })?;
        #[cfg(unix)]
        if name.contains('\\') {
            return Err(AppError::Other(format!(
                "文件名存在歧义，请先处理 {}",
                name
            )));
        }
        Ok(name.replace('\\', "/"))
    };
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let mut entries = fs::read_dir(&current)?.peekable();
        if current != dir && entries.peek().is_none() {
            tree.empty_dirs.push(relative(&current)?);
        }
        for entry in entries {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file() {
                let rel = relative(&path)?;
                if rel != SHIPPED_LIST_FILE {
                    tree.files.push(rel);
                }
            } else {
                return Err(AppError::Other(format!(
                    "不支持链接或特殊文件: {}",
                    path.display()
                )));
            }
        }
    }
    Ok(tree)
}

fn normalize_preserve_path(p: &str) -> String {
    p.replace('\\', "/")
}

/// 判断 `file_rel` 是否命中 `preserve` 声明。
/// - `preserve` 末尾含 `/` 或 `/**` 或 `/*` 视为目录前缀：`memories/` 命中 `memories/a.jsonl`
/// - 否则视为精确文件：`config.json` 仅命中 `config.json`
fn is_preserve_match(preserve: &str, file_rel: &str) -> bool {
    let norm_preserve = normalize_preserve_path(preserve);
    let norm_file = file_rel.replace('\\', "/");
    // Trim trailing /** or /* or / for prefix check
    let trimmed = norm_preserve
        .trim_end_matches("/**")
        .trim_end_matches("/*")
        .trim_end_matches('/');
    let is_dir = norm_preserve.ends_with('/')
        || norm_preserve.contains("**")
        || norm_preserve.contains("/*");
    if is_dir {
        if trimmed.is_empty() {
            return false;
        }
        norm_file == trimmed || norm_file.starts_with(&format!("{}/", trimmed))
    } else {
        // Exact file match (also handle that preserved file may be with directory prefix removed? No)
        let exact = norm_preserve.trim_end_matches('/');
        norm_file == exact
    }
}

fn union_preserve_paths(old: &[String], new: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for p in old.iter().chain(new.iter()) {
        let norm = normalize_preserve_path(p);
        if seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    // 硬编码：config.json 永远保留（即使未声明），覆盖云端自带模板被用户改后丢失的问题
    if !out.iter().any(|p| {
        let t = p
            .trim_end_matches('/')
            .trim_end_matches("/**")
            .trim_end_matches("/*");
        t == "config.json"
    }) {
        out.push("config.json".to_string());
    }
    out
}

/// 从已下载的 zip 字节安装插件：解压 → 校验 manifest → 移入插件目录。
/// 纯函数（不依赖 Tauri 运行时），可单测。返回 (id, name, version)。
/// 解压阶段回调 `on_progress(entry, total_entries)` 并轮询 `is_cancelled`
/// （取消时中断并清理临时目录）。
fn install_from_archive_with_progress(
    bytes: &[u8],
    config_dir: &Path,
    tmp_dir: &Path,
    on_progress: impl Fn(u64, u64),
    is_cancelled: impl Fn() -> bool,
) -> Result<(String, String, String), AppError> {
    std::fs::create_dir_all(tmp_dir)
        .map_err(|e| AppError::Other(format!("创建临时目录失败: {}", e)))?;
    let result = (|| -> Result<(String, String, String), AppError> {
        extract_zip_archive_with(bytes, tmp_dir, &on_progress, &is_cancelled)?;
        let root = find_plugin_root(tmp_dir)?;

        let manifest_path = root.join("plugin.json");
        let content = std::fs::read_to_string(&manifest_path)
            .map_err(|_| AppError::Other("压缩包内缺少 plugin.json".into()))?;
        let manifest: PluginManifest = serde_json::from_str(&content)
            .map_err(|e| AppError::Other(format!("plugin.json 解析失败: {}", e)))?;
        validate_plugin_id(&manifest.id)?;

        let plugins_dir = DataSourceId::Plugins.path(config_dir);
        let target = plugins_dir.join(&manifest.id);
        let lock = update::files(&manifest.id);
        let _guard = lock.blocking_write();
        update::check_no_backup(&target)?;
        if target.exists() {
            return Err(AppError::Other(format!(
                "插件 {} 已安装，请先卸载再安装",
                manifest.id
            )));
        }
        // 收集新包文件清单（用于后续更新时区分代码与用户数据）
        let new_shipped = inventory(&root)?.files;
        std::fs::create_dir_all(&plugins_dir)
            .map_err(|e| AppError::Other(format!("创建插件目录失败: {}", e)))?;
        // 优先 rename（同卷原子）；跨卷回退复制。
        if std::fs::rename(&root, &target).is_err() {
            copy_dir_recursive(&root, &target)
                .map_err(|e| AppError::Other(format!("安装插件失败: {}", e)))?;
            std::fs::remove_dir_all(&root).ok();
        }
        // 写入清单（失败仅 warn，不阻断安装）
        if let Err(e) = write_shipped_list(&target, &new_shipped) {
            log::warn!("写入插件清单失败 {}: {}", manifest.id, e);
        }
        Ok((
            manifest.id.clone(),
            manifest.name.clone(),
            manifest.version.clone(),
        ))
    })();
    std::fs::remove_dir_all(tmp_dir).ok();
    result
}

fn check_cancelled(is_cancelled: &impl Fn() -> bool) -> Result<(), AppError> {
    if is_cancelled() {
        return Err(AppError::Cancelled("更新已取消".into()));
    }
    Ok(())
}

/// Preserve each user file in the isolated candidate. An old file may
/// overwrite a template file, but never a directory (or vice versa).
fn preserve_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst.parent().unwrap())?;
    let mut source = fs::File::open(src)?;
    let meta = source.metadata()?;
    let mut staged = fs::File::create(dst)?;
    let copied = std::io::copy(&mut source, &mut staged)?;
    if copied != meta.len()
        || copied != source.metadata()?.len()
        || copied != staged.metadata()?.len()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "文件长度变化",
        ));
    }
    staged.set_permissions(meta.permissions())?;
    staged.sync_all()
}

fn update_from_archive_with_progress(
    bytes: &[u8],
    config_dir: &Path,
    expected_id: Option<&str>,
    on_progress: impl Fn(&str, u64, u64),
    is_cancelled: impl Fn() -> bool,
) -> Result<PluginInstallResult, AppError> {
    check_cancelled(&is_cancelled)?;
    let plugins = DataSourceId::Plugins.path(config_dir);
    // Nested, even for flat ZIPs: the registry must not see a second plugin.
    // Same volume as the target, so publication never falls back to copying.
    let stage = tempfile::Builder::new()
        .prefix(".marcel-stage-")
        .tempdir_in(&plugins)?;
    let unpack = stage.path().join("unpacked");
    fs::create_dir(&unpack)?;
    extract_zip_archive_with(
        bytes,
        &unpack,
        |n, total| on_progress("extracting", n, total),
        &is_cancelled,
    )?;
    check_cancelled(&is_cancelled)?;
    let root = find_plugin_root(&unpack)?;
    let manifest_file = root.join("plugin.json");
    let manifest_bytes = fs::read(&manifest_file)
        .map_err(|e| AppError::Other(format!("读取新包 plugin.json 失败: {}", e)))?;
    let manifest: PluginManifest = serde_json::from_slice(&manifest_bytes)?;
    validate_plugin_id(&manifest.id)?;
    if expected_id.is_some_and(|id| id != manifest.id) {
        return Err(AppError::Other("更新包与所选插件 id 不一致".into()));
    }
    manifest
        .validate_preserve_paths()
        .map_err(AppError::Other)?;
    let target = plugins.join(&manifest.id);
    let mut shipped = inventory(&root)?.files;

    // Download and extraction never block writes. From the snapshot onward,
    // serialize updates/uninstall and plugin writes only for this plugin.
    let lock = update::files(&manifest.id);
    let _guard = lock.blocking_write();
    check_cancelled(&is_cancelled)?;
    update::check_no_backup(&target)?;
    if !target.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(AppError::Other(format!(
            "插件 {} 未安装或目录不可用",
            manifest.id
        )));
    }
    let old = inventory(&target)?;
    let old_manifest: PluginManifest =
        serde_json::from_str(&fs::read_to_string(target.join("plugin.json"))?)?;
    if old_manifest.id != manifest.id {
        return Err(AppError::Other("旧插件清单 id 不一致，未更新".into()));
    }
    old_manifest
        .validate_preserve_paths()
        .map_err(AppError::Other)?;
    let patterns = union_preserve_paths(&old_manifest.preserve_paths, &manifest.preserve_paths);
    // Legacy versions have no list. Only in that case use the new package
    // as a proxy for old code; a broken/unreadable list is not "legacy".
    let previous = read_shipped_list(&target)?.unwrap_or_else(|| shipped.iter().cloned().collect());
    let preserve: HashSet<String> = old
        .files
        .into_iter()
        .filter(|rel| {
            rel != "plugin.json"
                && (!previous.contains(rel)
                    || patterns
                        .iter()
                        .any(|pattern| is_preserve_match(pattern, rel)))
        })
        .collect();
    // If a new template overlaps existing data, the actual file is still
    // user-owned. Do not accidentally reclassify it as code next update.
    shipped.retain(|rel| !preserve.contains(rel));

    let total = (preserve.len() + old.empty_dirs.len()) as u64;
    let mut done = 0;
    on_progress("merging", done, total);
    for rel in old.empty_dirs {
        check_cancelled(&is_cancelled)?;
        fs::create_dir_all(root.join(&rel)).map_err(|e| {
            AppError::Other(format!(
                "保留用户目录 {} 失败（路径冲突或不可写）: {}",
                rel, e
            ))
        })?;
        done += 1;
        on_progress("merging", done, total);
    }
    for rel in preserve {
        check_cancelled(&is_cancelled)?;
        preserve_file(&target.join(&rel), &root.join(&rel)).map_err(|e| {
            AppError::Other(format!(
                "保留用户文件 {} 失败（路径冲突或读写错误）: {}",
                rel, e
            ))
        })?;
        done += 1;
        on_progress("merging", done, total);
    }

    check_cancelled(&is_cancelled)?;
    // Also catches name aliases on case-insensitive volumes.
    if fs::read(&manifest_file)? != manifest_bytes {
        return Err(AppError::Other(
            "用户文件与新版 plugin.json 冲突，未更新".into(),
        ));
    }
    write_shipped_list(&root, &shipped)?;
    update::sync_tree(&root, &is_cancelled)?;
    // Last cancellation point. Once the swap starts, always finish it
    // or restore the old directory, irrespective of a late cancel request.
    let warning = update::publish(
        &root,
        &target,
        || {
            check_cancelled(&is_cancelled)?;
            on_progress("committing", 0, 0);
            Ok(())
        },
        |from, to| fs::rename(from, to),
    )?;
    Ok(PluginInstallResult {
        id: manifest.id,
        name: manifest.name,
        version: manifest.version,
        restart_required: true,
        warning,
    })
}

/// Download a plugin's source archive (mirror-first) and install it into the
/// plugins directory. Rejects if a plugin with the same id already exists.
///
/// Progress is pushed via `plugin-install-progress` events (`installId`,
/// `phase`, `received`, `total`); completion via `plugin-install-done`. The
/// user can abort at any point via `plugin_install_cancel(install_id)`, which
/// emits `plugin-install-cancelled` and leaves no partial state.
#[tauri::command]
pub async fn plugin_install(
    app: AppHandle,
    state: State<'_, AppState>,
    repo_url: String,
    mirror: Option<String>,
    install_id: String,
) -> Result<PluginInstallResult, AppError> {
    let Some((owner, repo)) = github_repo_parts(&repo_url) else {
        return Err(AppError::Other("非 GitHub 仓库无法自动安装".into()));
    };

    let _cancel_registration = state.plugin_install_cancel.register(&install_id);
    let mut cancel_rx = _cancel_registration.receiver();

    let urls = zip_urls(&owner, &repo, mirror.as_deref());
    let bytes = {
        let app_for_emit = app.clone();
        let install_id_for_emit = install_id.clone();
        let on_progress = move |received: u64, total: u64| {
            let _ = emit_event(
                &app_for_emit,
                "plugin-install-progress",
                serde_json::json!({
                    "installId": install_id_for_emit,
                    "phase": "downloading",
                    "received": received,
                    "total": total,
                }),
            );
        };
        match download_first_with_progress(&urls, &mut cancel_rx, on_progress).await {
            Ok(bytes) => bytes,
            Err(e @ AppError::Cancelled(_)) => {
                let _ = emit_event(
                    &app,
                    "plugin-install-cancelled",
                    serde_json::json!({ "installId": &install_id }),
                );
                return Err(e);
            }
            Err(e) => return Err(e),
        }
    };

    let config_dir = state.config_dir.clone();
    let tmp_dir = std::env::temp_dir().join(format!("marcel-plugin-{}", uuid::Uuid::new_v4()));

    let installed = {
        let config_dir = config_dir.clone();
        let tmp_dir = tmp_dir.clone();
        let app_for_emit = app.clone();
        let install_id_for_emit = install_id.clone();
        let cancel_rx_for_blocking = cancel_rx.clone();
        tokio::task::spawn_blocking(move || {
            let on_progress = move |current: u64, total: u64| {
                let _ = emit_event(
                    &app_for_emit,
                    "plugin-install-progress",
                    serde_json::json!({
                        "installId": install_id_for_emit,
                        "phase": "extracting",
                        "received": current,
                        "total": total,
                    }),
                );
            };
            let is_cancelled = move || *cancel_rx_for_blocking.borrow();
            install_from_archive_with_progress(
                &bytes,
                &config_dir,
                &tmp_dir,
                on_progress,
                is_cancelled,
            )
        })
        .await
        .map_err(|e| AppError::Other(format!("安装线程异常: {}", e)))?
    };
    let installed = match installed {
        Ok(r) => r,
        Err(e @ AppError::Cancelled(_)) => {
            let _ = emit_event(
                &app,
                "plugin-install-cancelled",
                serde_json::json!({ "installId": &install_id }),
            );
            return Err(e);
        }
        Err(e) => return Err(e),
    };

    // 更新 registry（内存与磁盘保持一致，已卸载插件实时从后端移除），
    // 但不 emit `plugin-registry-changed`——前端不自动刷新，重启后生效。
    let config_dir = state.config_dir.clone();
    let settings = state.settings.read().await.clone();
    let app_version = app.package_info().version.to_string();
    {
        let mut reg = state.plugin_registry.write().await;
        reg.reload(&config_dir, &settings, &app_version).await;
    }

    let _ = emit_event(
        &app,
        "plugin-install-done",
        serde_json::json!({ "installId": &install_id }),
    );

    Ok(PluginInstallResult {
        id: installed.0,
        name: installed.1,
        version: installed.2,
        restart_required: true,
        warning: None,
    })
}

/// Update an installed plugin (mirror-first, preserve user data).
/// Stage and merge all preserved data before the recoverable rename pair.
#[tauri::command]
pub async fn plugin_update(
    app: AppHandle,
    state: State<'_, AppState>,
    repo_url: String,
    mirror: Option<String>,
    install_id: String,
    plugin_id: Option<String>,
) -> Result<PluginInstallResult, AppError> {
    let Some((owner, repo)) = github_repo_parts(&repo_url) else {
        return Err(AppError::Other("非 GitHub 仓库无法自动更新".into()));
    };

    let _cancel_registration = state.plugin_install_cancel.register(&install_id);
    let mut cancel_rx = _cancel_registration.receiver();

    let urls = zip_urls(&owner, &repo, mirror.as_deref());
    let bytes = {
        let app_for_emit = app.clone();
        let install_id_for_emit = install_id.clone();
        let on_progress = move |received: u64, total: u64| {
            let _ = emit_event(
                &app_for_emit,
                "plugin-install-progress",
                serde_json::json!({
                    "installId": install_id_for_emit,
                    "phase": "downloading",
                    "received": received,
                    "total": total,
                }),
            );
        };
        match download_first_with_progress(&urls, &mut cancel_rx, on_progress).await {
            Ok(bytes) => bytes,
            Err(e @ AppError::Cancelled(_)) => {
                let _ = emit_event(
                    &app,
                    "plugin-install-cancelled",
                    serde_json::json!({ "installId": &install_id }),
                );
                return Err(e);
            }
            Err(e) => return Err(e),
        }
    };

    let config_dir = state.config_dir.clone();

    let updated = {
        let config_dir = config_dir.clone();
        let app_for_emit = app.clone();
        let install_id_for_emit = install_id.clone();
        let cancel_rx_for_blocking = cancel_rx.clone();
        tokio::task::spawn_blocking(move || {
            let on_progress = move |phase: &str, current: u64, total: u64| {
                if phase == "merging" && current != total && current % 32 != 0 {
                    return;
                }
                let _ = emit_event(
                    &app_for_emit,
                    "plugin-install-progress",
                    serde_json::json!({
                        "installId": install_id_for_emit,
                        "phase": phase,
                        "received": current,
                        "total": total,
                    }),
                );
            };
            let is_cancelled = move || *cancel_rx_for_blocking.borrow();
            update_from_archive_with_progress(
                &bytes,
                &config_dir,
                plugin_id.as_deref(),
                on_progress,
                is_cancelled,
            )
        })
        .await
        .map_err(|e| AppError::Other(format!("更新线程异常: {}", e)))?
    };
    let updated = match updated {
        Ok(r) => r,
        Err(e @ AppError::Cancelled(_)) => {
            let _ = emit_event(
                &app,
                "plugin-install-cancelled",
                serde_json::json!({ "installId": &install_id }),
            );
            return Err(e);
        }
        Err(e) => return Err(e),
    };

    // 更新 registry，但不 emit plugin-registry-changed，重启后生效
    let config_dir = state.config_dir.clone();
    let settings = state.settings.read().await.clone();
    let app_version = app.package_info().version.to_string();
    {
        let mut reg = state.plugin_registry.write().await;
        reg.reload(&config_dir, &settings, &app_version).await;
    }

    let _ = emit_event(
        &app,
        "plugin-install-done",
        serde_json::json!({ "installId": &install_id }),
    );

    Ok(updated)
}

/// Abort a running plugin install. The install loop notices the flag between
/// download chunks / during extraction, cleans up and returns `Cancelled`.
#[tauri::command]
pub async fn plugin_install_cancel(
    state: State<'_, AppState>,
    install_id: String,
) -> Result<(), AppError> {
    state.plugin_install_cancel.cancel(&install_id);
    Ok(())
}

/// Remove an installed plugin (directory + settings residue). The frontend
/// does not auto-refresh after this — the plugin's runtime is fully gone
/// after an app restart.
#[tauri::command]
pub async fn plugin_uninstall(
    app: AppHandle,
    state: State<'_, AppState>,
    plugin_id: String,
) -> Result<(), AppError> {
    validate_plugin_id(&plugin_id)?;

    let config_dir = state.config_dir.clone();
    let target = DataSourceId::Plugins.path(&config_dir).join(&plugin_id);
    let lock = update::files(&plugin_id);
    tokio::task::spawn_blocking(move || -> Result<(), AppError> {
        let _guard = lock.blocking_write();
        update::check_no_backup(&target)?;
        if !target.try_exists()? {
            return Err(AppError::Other("插件未安装".into()));
        }
        std::fs::remove_dir_all(&target)?;
        Ok(())
    })
    .await
    .map_err(|e| AppError::Other(format!("删除线程异常: {}", e)))?
    .map_err(|e| AppError::Other(format!("删除插件目录失败: {}", e)))?;

    // 清理设置残留（disabled_plugins / authorized_capabilities）并用更新后
    // 的快照 reload registry。落盘失败不阻断（残留记录对功能无影响，下次保存
    // 设置会补齐，也不主动触发云同步）。
    //
    // 先落盘再 reload：reload 用的是传入的 `updated_settings` 而不是读盘，顺序对结果
    // 没有影响。统一存储「先落盘成功才提交内存」，所以落盘失败时内存里也还留着残留
    // 记录（同样无害）；reload 仍按「已清理」的设置做，registry 里这个插件照旧消失。
    let updated_settings = {
        let mut update = state.settings.begin_update().await;
        let candidate = update.candidate_mut();
        candidate.disabled_plugins.retain(|id| id != &plugin_id);
        candidate.authorized_capabilities.remove(&plugin_id);
        let updated = update.candidate().clone();
        if let Err(e) = update.commit().await {
            log::warn!("卸载后设置落盘失败（残留无害，下次保存设置会补齐）: {}", e);
        }
        updated
    };

    let app_version = app.package_info().version.to_string();
    {
        let mut reg = state.plugin_registry.write().await;
        reg.reload(&config_dir, &updated_settings, &app_version)
            .await;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;
    use tempfile::TempDir;

    fn make_zip(files: &[(&str, &str)]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            let options = zip::write::SimpleFileOptions::default();
            for (name, content) in files {
                writer.start_file(*name, options).unwrap();
                writer.write_all(content.as_bytes()).unwrap();
            }
            writer.finish().unwrap();
        }
        buf
    }

    #[test]
    fn validates_plugin_ids() {
        assert!(validate_plugin_id("long-term-memory").is_ok());
        assert!(validate_plugin_id("marcel_pet2").is_ok());
        assert!(validate_plugin_id("").is_err());
        assert!(validate_plugin_id("..").is_err());
        assert!(validate_plugin_id("a/b").is_err());
        assert!(validate_plugin_id("a b").is_err());
        assert!(validate_plugin_id(".hidden").is_err());
        assert!(validate_plugin_id("中文").is_err());
    }

    #[test]
    fn sanitizes_zip_paths() {
        assert_eq!(
            sanitize_zip_path("repo-main/plugin.json").unwrap(),
            PathBuf::from("repo-main/plugin.json")
        );
        assert_eq!(
            sanitize_zip_path("repo-main/").unwrap(),
            PathBuf::from("repo-main")
        );
        assert_eq!(
            sanitize_zip_path("a\\b\\c.txt").unwrap(),
            PathBuf::from("a/b/c.txt")
        );
        assert!(sanitize_zip_path("../evil").is_err());
        assert!(sanitize_zip_path("a/../../evil").is_err());
        assert!(sanitize_zip_path("/abs/path").is_err());
        assert!(sanitize_zip_path("C:/evil").is_err());
        assert!(sanitize_zip_path("C:\\evil").is_err());
        assert!(sanitize_zip_path("").is_err());
    }

    #[test]
    fn extracts_zip_with_protection() {
        let tmp = TempDir::new().unwrap();
        let zip = make_zip(&[
            ("plug-main/plugin.json", "{}"),
            ("plug-main/index.html", "<html></html>"),
        ]);
        extract_zip_archive_with(&zip, tmp.path(), |_, _| {}, || false).unwrap();
        assert!(tmp.path().join("plug-main/plugin.json").exists());
        assert!(tmp.path().join("plug-main/index.html").exists());

        // 路径穿越条目必须被拒绝，且不产生越界文件
        let evil = make_zip(&[("plug-main/plugin.json", "{}"), ("../escaped.txt", "evil")]);
        assert!(extract_zip_archive_with(&evil, tmp.path(), |_, _| {}, || false).is_err());
        assert!(!tmp.path().parent().unwrap().join("escaped.txt").exists());
    }

    #[test]
    fn finds_plugin_root() {
        let tmp = TempDir::new().unwrap();
        // 单根目录（GitHub archive 形态）
        fs::create_dir_all(tmp.path().join("repo-main")).unwrap();
        let root = find_plugin_root(tmp.path()).unwrap();
        assert_eq!(root, tmp.path().join("repo-main"));

        // 多目录 + 直接文件：用解压目录本身
        fs::create_dir_all(tmp.path().join("second")).unwrap();
        let root = find_plugin_root(tmp.path()).unwrap();
        assert_eq!(root, tmp.path());
    }

    #[test]
    fn installs_plugin_from_archive() {
        let config = TempDir::new().unwrap();
        let tmp = TempDir::new().unwrap();
        let zip = make_zip(&[
            (
                "plug-main/plugin.json",
                r#"{"id":"plug-a","version":"1.0.0","name":"A","capabilities":[],"views":[],"agentTools":[]}"#,
            ),
            ("plug-main/index.html", "<html></html>"),
        ]);
        let (id, name, _ver) = install_from_archive_with_progress(
            &zip,
            config.path(),
            &tmp.path().join("work"),
            |_, _| {},
            || false,
        )
        .unwrap();
        assert_eq!(id, "plug-a");
        assert_eq!(name, "A");
        assert!(config.path().join("plugins/plug-a/index.html").exists());
        // 剥离了 GitHub archive 根目录层
        assert!(!config.path().join("plugins/plug-a/plug-main").exists());
        // 临时目录已清理
        assert!(!tmp.path().join("work").exists());
    }

    #[test]
    fn install_rejects_already_installed() {
        let config = TempDir::new().unwrap();
        let plugins_dir = config.path().join("plugins");
        fs::create_dir_all(plugins_dir.join("plug-a")).unwrap();
        let tmp = TempDir::new().unwrap();
        let zip = make_zip(&[(
            "plug-main/plugin.json",
            r#"{"id":"plug-a","version":"1.0.0","name":"A","capabilities":[],"views":[],"agentTools":[]}"#,
        )]);
        let err = install_from_archive_with_progress(
            &zip,
            config.path(),
            &tmp.path().join("work"),
            |_, _| {},
            || false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("已安装"));
    }

    #[test]
    fn install_rejects_missing_manifest() {
        let config = TempDir::new().unwrap();
        let tmp = TempDir::new().unwrap();
        let zip = make_zip(&[("plug-main/index.html", "<html></html>")]);
        let err = install_from_archive_with_progress(
            &zip,
            config.path(),
            &tmp.path().join("work"),
            |_, _| {},
            || false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("缺少 plugin.json"));
    }

    #[test]
    fn install_rejects_invalid_plugin_id() {
        let config = TempDir::new().unwrap();
        let tmp = TempDir::new().unwrap();
        let zip = make_zip(&[(
            "plug-main/plugin.json",
            r#"{"id":"../evil","version":"1.0.0","name":"E","capabilities":[],"views":[],"agentTools":[]}"#,
        )]);
        let err = install_from_archive_with_progress(
            &zip,
            config.path(),
            &tmp.path().join("work"),
            |_, _| {},
            || false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("非法字符"));
        assert!(!config.path().join("plugins").exists());
    }

    #[test]
    fn extract_reports_progress() {
        let tmp = TempDir::new().unwrap();
        let zip = make_zip(&[
            ("plug-main/plugin.json", "{}"),
            ("plug-main/a.js", "x"),
            ("plug-main/b.js", "y"),
            ("plug-main/c.js", "z"),
        ]);
        let events = std::cell::RefCell::new(Vec::new());
        extract_zip_archive_with(
            &zip,
            tmp.path(),
            |cur, total| {
                events.borrow_mut().push((cur, total));
            },
            || false,
        )
        .unwrap();
        let events = events.borrow();
        assert!(!events.is_empty(), "进度回调必须触发");
        assert_eq!(events.last().copied(), Some((4, 4)), "末尾回调需覆盖总量");
    }

    #[test]
    fn extract_cancels_mid_way() {
        let tmp = TempDir::new().unwrap();
        let zip = make_zip(&[
            ("plug-main/plugin.json", "{}"),
            ("plug-main/index.html", "<html></html>"),
        ]);
        let calls = std::cell::Cell::new(0u32);
        let is_cancelled = || {
            calls.set(calls.get() + 1);
            calls.get() >= 2
        };
        let err = extract_zip_archive_with(&zip, tmp.path(), |_, _| {}, is_cancelled).unwrap_err();
        assert!(matches!(err, AppError::Cancelled(_)));
    }

    #[test]
    fn install_with_progress_cancels_and_cleans_up() {
        let config = TempDir::new().unwrap();
        let tmp = TempDir::new().unwrap();
        let zip = make_zip(&[
            (
                "plug-main/plugin.json",
                r#"{"id":"plug-a","version":"1.0.0","name":"A","capabilities":[],"views":[],"agentTools":[]}"#,
            ),
            ("plug-main/index.html", "<html></html>"),
        ]);
        let calls = std::cell::Cell::new(0u32);
        let is_cancelled = || {
            calls.set(calls.get() + 1);
            calls.get() >= 2
        };
        let err = install_from_archive_with_progress(
            &zip,
            config.path(),
            &tmp.path().join("work"),
            |_, _| {},
            is_cancelled,
        )
        .unwrap_err();
        assert!(matches!(err, AppError::Cancelled(_)));
        // 取消后不落插件目录，临时目录已清理
        assert!(!config.path().join("plugins").exists());
        assert!(!tmp.path().join("work").exists());
    }

    #[test]
    fn preserve_match_logic() {
        assert!(is_preserve_match("config.json", "config.json"));
        assert!(!is_preserve_match("config.json", "other.json"));
        assert!(is_preserve_match("memories/", "memories/a.jsonl"));
        assert!(is_preserve_match("memories/", "memories/sub/b.txt"));
        assert!(!is_preserve_match("memories/", "other/a.txt"));
        assert!(is_preserve_match("data/**", "data/file.db"));
    }

    #[test]
    fn update_preserves_user_data_and_config() {
        let config = TempDir::new().unwrap();
        let tmp = TempDir::new().unwrap();
        // Install 1.0.0 with config.json shipped
        let zip1 = make_zip(&[
            (
                "plug-main/plugin.json",
                r#"{"id":"plug-a","version":"1.0.0","name":"A","preservePaths":["memories/"]}"#,
            ),
            ("plug-main/index.html", "v1"),
            ("plug-main/config.json", r#"{"default":true}"#),
        ]);
        install_from_archive_with_progress(
            &zip1,
            config.path(),
            &tmp.path().join("w1"),
            |_, _| {},
            || false,
        )
        .unwrap();
        // Simulate user data: modify config.json and create memories file
        fs::write(
            config.path().join("plugins/plug-a/config.json"),
            r#"{"user":true}"#,
        )
        .unwrap();
        fs::create_dir_all(config.path().join("plugins/plug-a/memories")).unwrap();
        fs::write(
            config.path().join("plugins/plug-a/memories/a.jsonl"),
            "user memory",
        )
        .unwrap();
        fs::write(config.path().join("plugins/plug-a/old.js"), "stale").unwrap();

        // Update to 1.1.0: index.html changed, config.json new default.
        let zip2 = make_zip(&[
            (
                "plug-main/plugin.json",
                r#"{"id":"plug-a","version":"1.1.0","name":"A","preservePaths":["memories/"]}"#,
            ),
            ("plug-main/index.html", "v2"),
            ("plug-main/config.json", r#"{"default":false,"newField":1}"#),
        ]);
        let result = update_from_archive_with_progress(
            &zip2,
            config.path(),
            Some("plug-a"),
            |_, _, _| {},
            || false,
        )
        .unwrap();
        assert_eq!(result.id, "plug-a");
        assert_eq!(result.version, "1.1.0");
        // Code updated
        assert_eq!(
            fs::read_to_string(config.path().join("plugins/plug-a/index.html")).unwrap(),
            "v2"
        );
        // User config preserved (not overwritten by new default)
        assert_eq!(
            fs::read_to_string(config.path().join("plugins/plug-a/config.json")).unwrap(),
            r#"{"user":true}"#
        );
        // Memories preserved
        assert_eq!(
            fs::read_to_string(config.path().join("plugins/plug-a/memories/a.jsonl")).unwrap(),
            "user memory"
        );
        // Added after install, so it is user data even though it ends in .js.
        assert_eq!(
            fs::read_to_string(config.path().join("plugins/plug-a/old.js")).unwrap(),
            "stale"
        );
        // At least new shipped list written
        assert!(config
            .path()
            .join("plugins/plug-a/.marcel-shipped.json")
            .exists());
    }

    #[test]
    fn update_legacy_preserves_extra_files() {
        let config = TempDir::new().unwrap();
        // Legacy install: manually create plugin without shipped list
        let plug_dir = config.path().join("plugins/plug-a");
        fs::create_dir_all(&plug_dir).unwrap();
        fs::write(
            plug_dir.join("plugin.json"),
            r#"{"id":"plug-a","version":"1.0.0","name":"A"}"#,
        )
        .unwrap();
        fs::write(plug_dir.join("index.html"), "v1").unwrap();
        fs::write(plug_dir.join("user_data.json"), "keep me").unwrap();
        assert!(!plug_dir.join(".marcel-shipped.json").exists());

        let zip2 = make_zip(&[
            (
                "plug-main/plugin.json",
                r#"{"id":"plug-a","version":"1.1.0","name":"A"}"#,
            ),
            ("plug-main/index.html", "v2"),
        ]);
        update_from_archive_with_progress(
            &zip2,
            config.path(),
            Some("plug-a"),
            |_, _, _| {},
            || false,
        )
        .unwrap();
        // Legacy extra file preserved
        assert_eq!(
            fs::read_to_string(plug_dir.join("user_data.json")).unwrap(),
            "keep me"
        );
        assert_eq!(
            fs::read_to_string(plug_dir.join("index.html")).unwrap(),
            "v2"
        );
    }

    const NEXT: &str = r#"{"id":"sample","version":"2.0","name":"Example"}"#;

    fn installed_sample() -> TempDir {
        let config = TempDir::new().unwrap();
        let old = make_zip(&[
            (
                "pkg/plugin.json",
                r#"{"id":"sample","version":"1.0","name":"Example","preservePaths":["custom/"]}"#,
            ),
            ("pkg/obsolete.css", "remove on update"),
            ("pkg/custom/color", "blue"),
            ("pkg/config.json", "default"),
        ]);
        install_from_archive_with_progress(
            &old,
            config.path(),
            &config.path().join("install"),
            |_, _| {},
            || false,
        )
        .unwrap();
        let live = config.path().join("plugins/sample");
        fs::create_dir(live.join("empty")).unwrap();
        fs::write(live.join("custom/color"), "green").unwrap();
        fs::write(live.join("config.json"), "my config").unwrap();
        fs::write(live.join("notes"), [0, 1, 255]).unwrap();
        config
    }

    fn assert_original(config: &Path) {
        let plugins = config.join("plugins");
        let live = plugins.join("sample");
        assert_eq!(fs::read_dir(plugins).unwrap().count(), 1);
        let manifest: PluginManifest =
            serde_json::from_slice(&fs::read(live.join("plugin.json")).unwrap()).unwrap();
        assert_eq!(manifest.version, "1.0");
        assert!(live.join("obsolete.css").is_file());
        assert!(live.join("empty").is_dir());
        assert_eq!(fs::read(live.join("notes")).unwrap(), [0, 1, 255]);
        assert_eq!(fs::read(live.join("custom/color")).unwrap(), b"green");
        assert_eq!(fs::read(live.join("config.json")).unwrap(), b"my config");
    }

    #[test]
    fn update_cancels_before_during_and_after_merge_without_changing_live_tree() {
        use std::cell::Cell;
        for stop_at in [0, 1, 4] {
            let config = installed_sample();
            let cancel = Cell::new(false);
            let result = update_from_archive_with_progress(
                &make_zip(&[("plugin.json", NEXT), ("main.js", "v2")]),
                config.path(),
                Some("sample"),
                |phase, done, total| {
                    if phase == "merging" {
                        assert_eq!(total, 4);
                        assert!(update::files("sample").try_read().is_err());
                        assert!(update::files("unrelated").try_read().is_ok());
                        if done == stop_at {
                            cancel.set(true);
                        }
                    }
                },
                || cancel.get(),
            );
            assert!(matches!(result, Err(AppError::Cancelled(_))));
            assert_original(config.path());
        }
    }

    #[test]
    fn update_keeps_data_through_repeated_flat_updates_and_finishes_a_started_commit() {
        let config = installed_sample();
        let live = config.path().join("plugins/sample");
        for next in [NEXT.to_owned(), NEXT.replace("2.0", "3.0")] {
            let cancel = std::cell::Cell::new(false);
            let result = update_from_archive_with_progress(
                &make_zip(&[
                    ("plugin.json", &next),
                    ("notes", "new template"),
                    ("custom/color", "blue"),
                ]),
                config.path(),
                Some("sample"),
                |phase, _, _| {
                    if phase == "committing" {
                        cancel.set(true);
                    }
                },
                || cancel.get(),
            )
            .unwrap();
            assert!(cancel.get());
            assert_eq!(fs::read_to_string(live.join("plugin.json")).unwrap(), next);
            assert!(result.warning.is_none());
            assert_eq!(
                fs::read_dir(config.path().join("plugins")).unwrap().count(),
                1
            );
            assert!(live.join("empty").is_dir());
            assert!(!live.join("obsolete.css").exists());
            assert_eq!(fs::read(live.join("notes")).unwrap(), [0, 1, 255]);
            assert_eq!(fs::read(live.join("custom/color")).unwrap(), b"green");
            assert_eq!(fs::read(live.join("config.json")).unwrap(), b"my config");
        }
    }

    #[test]
    fn update_rejects_data_conflicts_and_invalid_metadata_before_publication() {
        let config = installed_sample();
        for path in ["notes/new", "custom", "empty"] {
            let error = update_from_archive_with_progress(
                &make_zip(&[("plugin.json", NEXT), (path, "new template")]),
                config.path(),
                Some("sample"),
                |_, _, _| {},
                || false,
            )
            .unwrap_err();
            assert!(error.to_string().contains("冲突"));
            assert_original(config.path());
        }
        let zip = make_zip(&[("plugin.json", NEXT)]);
        assert!(update_from_archive_with_progress(
            &zip,
            config.path(),
            Some("other"),
            |_, _, _| {},
            || false
        )
        .is_err());
        assert_original(config.path());
        let list = config.path().join("plugins/sample").join(SHIPPED_LIST_FILE);
        fs::write(&list, "incomplete").unwrap();
        let error = update_from_archive_with_progress(
            &zip,
            config.path(),
            Some("sample"),
            |_, _, _| {},
            || false,
        )
        .unwrap_err();
        assert!(error.to_string().contains("清单损坏"));
        assert_original(config.path());
        assert_eq!(fs::read(list).unwrap(), b"incomplete");
    }
}
