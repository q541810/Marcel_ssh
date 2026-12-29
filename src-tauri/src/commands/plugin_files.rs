//! 前端只能给出已交付附件的 ID。文件名、预览类型和源文件都取自本机插件库。
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, Runtime, State};

use crate::data::DataSourceId;
use crate::error::AppError;
use crate::plugins::{pick_artifact_destination, PluginArtifact, PluginError, PluginManager};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactInfo {
    file: PluginArtifact,
    preview_path: Option<PathBuf>,
}

async fn worker<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    tokio::task::spawn_blocking(task)
        .await
        .map_err(|_| AppError::Other("附件处理失败，请重试".into()))?
}

fn resolve_info(manager: &PluginManager, id: &str) -> Result<ArtifactInfo, AppError> {
    let (file, path) = manager.artifact(id)?;
    let preview_path = matches!(file.kind.as_str(), "image" | "audio" | "video").then_some(path);
    Ok(ArtifactInfo { file, preview_path })
}

#[tauri::command]
pub async fn plugin_artifact_list(
    manager: State<'_, PluginManager>,
) -> Result<Vec<PluginArtifact>, AppError> {
    let host = manager.inner().clone();
    worker(move || Ok(host.list_artifacts()?)).await
}

#[tauri::command]
pub async fn plugin_artifact_info(
    manager: State<'_, PluginManager>,
    id: String,
) -> Result<ArtifactInfo, AppError> {
    let host = manager.inner().clone();
    worker(move || resolve_info(&host, &id)).await
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // 也排除 Windows 目录联接。
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

fn directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !is_link(&m))
}

fn copy_exact(mut source: File, target: &mut File, size: u64) -> io::Result<()> {
    let bytes = io::copy(&mut Read::by_ref(&mut source).take(size), target)?;
    if bytes != size || source.metadata()?.len() != size {
        return Err(io::Error::other("附件内容已更改"));
    }
    target.flush()?;
    // 云端文档可能是管道，只有普通文件支持 fsync。
    if target.metadata()?.is_file() {
        target.sync_all()?;
    }
    Ok(())
}

#[cfg(not(target_os = "android"))]
fn export(source: File, size: u64, destination: &str) -> io::Result<()> {
    let path = Path::new(destination);
    let parent = path
        .parent()
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::other("无效保存位置"))?;
    if fs::symlink_metadata(path).is_ok_and(|m| !m.is_file() || is_link(&m)) {
        return Err(io::Error::other("请选择普通文件"));
    }
    // 用户确认覆盖后也先写同目录临时文件，复制失败时保留原件。
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    copy_exact(source, temp.as_file_mut(), size)?;
    temp.persist(path)?;
    Ok(())
}

#[cfg(target_os = "android")]
fn export(source: File, size: u64, destination: &str) -> io::Result<()> {
    use crate::android_native::document_output;

    let (mut target, owner) =
        document_output(destination).ok_or_else(|| io::Error::other("无法创建手机文档"))?;
    let result = copy_exact(source, &mut target, size);
    drop(target);
    // Downloads 等提供者在原始 ParcelFileDescriptor 关闭后才刷新文件大小。
    drop(owner);
    if result.is_err() {
        // 与接收 SFTP 文件一致，尽量截断未完成的系统文档。
        drop(document_output(destination));
    }
    result
}

#[tauri::command]
pub async fn plugin_artifact_save<R: Runtime>(
    app: AppHandle<R>,
    manager: State<'_, PluginManager>,
    id: String,
) -> Result<(), AppError> {
    let host = manager.inner().clone();
    // 在弹窗前保留已校验的文件句柄，避免选择期间路径被替换后重新打开其他内容。
    let (file, path, source) = worker(move || Ok(host.open_artifact(&id)?)).await?;
    let destination = pick_artifact_destination(app, file.name).await?;
    if Path::new(&destination) == path.as_path() {
        return Ok(());
    }
    worker(move || {
        export(source, file.size, &destination)
            .map_err(|_| AppError::Other("无法另存附件，请检查可用空间或重新选择保存位置".into()))
    })
    .await
}

/// 应用被系统终止时不会有 Drop 或定时器回调。下次启动在后台补清，不碰已交付原件。
pub(crate) fn cleanup_after_restart<R: Runtime>(app: &AppHandle<R>, host: PluginManager) {
    let shares = share_root(app).ok();
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(path) = shares {
            cleanup_shares(&path, None);
        }
        if host.cleanup_artifact_work().is_err() {
            log::warn!("插件工作目录暂时无法清理，将在下次创建工作文件时重试");
        }
    });
}

fn share_root<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, AppError> {
    let cache = app
        .path()
        .app_cache_dir()
        .map_err(|_| PluginError::Storage)?;
    Ok(DataSourceId::PluginShares.path(&cache))
}

const SHARE_LIFETIME: Duration = Duration::from_secs(60 * 60);

// 独立副本避免让文件管理器直接接触插件库。目录名附上原文件名摘要，清理时
// 只动本应用写入的那个文件，用户拖进同一目录的其他文件留在原处。
fn share_prefix(id: &str, name: &str) -> Option<String> {
    let id = uuid::Uuid::parse_str(id).ok()?.simple();
    let hash = Sha256::digest(name.as_bytes());
    let tag = u64::from_le_bytes(hash[..8].try_into().ok()?);
    Some(format!("share-{id}-{tag:016x}-"))
}

fn share_name(name: &str) -> String {
    // 避免资源管理器自动解析快捷方式图标或文件夹设置，用户主动另存时保留原名。
    #[cfg(desktop)]
    {
        let lower = name.to_ascii_lowercase();
        if lower == "desktop.ini"
            || matches!(
                lower.rsplit('.').next(),
                Some(
                    "lnk"
                        | "url"
                        | "scf"
                        | "website"
                        | "library-ms"
                        | "searchconnector-ms"
                        | "desktop"
                        | "webloc"
                )
            )
        {
            return format!("{name}.bin");
        }
    }
    name.to_owned()
}

fn cleanup_shares(root: &Path, removed: Option<&str>) {
    if !directory(root) {
        return;
    }
    let removed = removed
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
        .map(|id| id.simple().to_string());
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let folder = entry.path();
        let Some(label) = folder.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(id) = label
            .strip_prefix("share-")
            .and_then(|s| s.split_once('-'))
            .map(|(id, _)| id)
        else {
            continue;
        };
        if !directory(&folder) || uuid::Uuid::parse_str(id).is_err() {
            continue;
        }
        let expired = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age >= SHARE_LIFETIME);
        if removed.as_deref() != Some(id) && !expired {
            continue;
        }
        let Ok(files) = fs::read_dir(&folder) else {
            continue;
        };
        for file in files.flatten() {
            let name = file.file_name();
            let Some(prefix) = name.to_str().and_then(|n| share_prefix(id, n)) else {
                continue;
            };
            if label.starts_with(&prefix) && file.file_type().is_ok_and(|t| t.is_file()) {
                let _ = fs::remove_file(file.path());
            }
        }
        let _ = fs::remove_dir(&folder);
    }
}

struct ShareCopy(PathBuf);

impl Drop for ShareCopy {
    fn drop(&mut self) {
        if let Some(folder) = self.0.parent() {
            if directory(folder) && folder.parent().is_some_and(directory) {
                let _ = fs::remove_file(&self.0);
                let _ = fs::remove_dir(folder);
            }
        }
    }
}

fn prepare_share(root: &Path, file: &PluginArtifact, source: File) -> Result<ShareCopy, AppError> {
    let name = share_name(&file.name);
    if Path::new(&name).file_name().and_then(|n| n.to_str()) != Some(name.as_str())
        || name.contains(['/', '\\', ':'])
    {
        return Err(PluginError::Conflict.into());
    }
    let prefix = share_prefix(&file.id, &name).ok_or(PluginError::Conflict)?;
    fs::create_dir_all(root).map_err(|_| PluginError::Storage)?;
    if !directory(root) {
        return Err(PluginError::Storage.into());
    }
    cleanup_shares(root, None);
    let mut builder = tempfile::Builder::new();
    builder.prefix(&prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let temp = builder.tempdir_in(root).map_err(|_| PluginError::Storage)?;
    let copy = temp.path().join(name);
    let mut target = File::create_new(&copy).map_err(|_| PluginError::Storage)?;
    copy_exact(source, &mut target, file.size).map_err(|_| PluginError::Storage)?;
    drop(target);
    // 系统文件管理器可在这个目录中新建文件。移交后禁止 TempDir 递归清理整个目录。
    let _ = temp.keep();
    Ok(ShareCopy(copy))
}

#[tauri::command]
pub async fn plugin_artifact_share<R: Runtime>(
    app: AppHandle<R>,
    manager: State<'_, PluginManager>,
    id: String,
) -> Result<(), AppError> {
    let root = share_root(&app)?;
    let host = manager.inner().clone();
    let copy: ShareCopy = worker(move || {
        let (file, _, source) = host.open_artifact(&id)?;
        let copy = prepare_share(&root, &file, source)?;
        #[cfg(desktop)]
        {
            use tauri_plugin_opener::OpenerExt;
            app.opener()
                .reveal_item_in_dir(&copy.0)
                .map_err(|_| AppError::Other("无法在文件管理器中显示附件，请尝试另存".into()))?;
        }
        #[cfg(target_os = "android")]
        {
            // 即便附件原名没有扩展名，也按已验证的媒体类型列出合适的接收方。
            let media_type = if file.kind == "file" { "" } else { &file.mime };
            if !crate::android_native::share_plugin_artifact(&copy.0, media_type) {
                return Err(AppError::Other(
                    "无法打开系统分享面板，请返回应用重试".into(),
                ));
            }
        }
        #[cfg(not(any(desktop, target_os = "android")))]
        return Err(AppError::Other("当前系统暂不支持分享，请先另存附件".into()));
        #[cfg(any(desktop, target_os = "android"))]
        Ok(copy)
    })
    .await?;
    // 接收方可能稍后才打开 URI，不能在系统面板刚出现时便删掉副本。
    tokio::spawn(async move {
        tokio::time::sleep(SHARE_LIFETIME).await;
        let _ = tokio::task::spawn_blocking(move || drop(copy)).await;
    });
    Ok(())
}

#[tauri::command]
pub async fn plugin_artifact_remove<R: Runtime>(
    app: AppHandle<R>,
    manager: State<'_, PluginManager>,
    id: String,
) -> Result<(), AppError> {
    let host = manager.inner().clone();
    let root = share_root(&app).ok();
    worker(move || {
        host.remove_artifact(&id)?;
        if let Some(root) = root {
            cleanup_shares(&root, Some(&id));
        }
        Ok(())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::PluginFile;
    use serde_json::{json, Value};
    use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};

    fn create_source(body: &[u8]) -> File {
        use std::io::Seek;
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(body).unwrap();
        file.rewind().unwrap();
        file
    }

    fn attachment(name: &str) -> PluginArtifact {
        PluginArtifact {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.to_owned(),
            kind: "file".to_owned(),
            mime: "text/plain".to_owned(),
            size: 5,
        }
    }

    #[test]
    fn info_ipc_uses_the_local_record_and_only_returns_paths_for_previewable_media() {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let mut html = host.new_temp_file().unwrap();
        html.write_all(b"<script>doNotRun()</script>").unwrap();
        let mut png = host.new_temp_file().unwrap();
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let files = host
            .publish_artifacts(vec![
                PluginFile::finish(html, "页面.html", "text/html").unwrap(),
                PluginFile::finish(png, "图片.png", "image/png").unwrap(),
            ])
            .unwrap();
        let app = mock_builder()
            .manage(host.clone())
            .invoke_handler(tauri::generate_handler![plugin_artifact_info])
            .build(mock_context(noop_assets()))
            .unwrap();
        let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let info = |id: &str| {
            get_ipc_response(
                &window,
                tauri::webview::InvokeRequest {
                    cmd: "plugin_artifact_info".into(),
                    callback: tauri::ipc::CallbackFn(0),
                    error: tauri::ipc::CallbackFn(1),
                    url: "http://tauri.localhost".parse().unwrap(),
                    body: tauri::ipc::InvokeBody::Json(json!({
                        "id":id, "kind":"image", "name":"伪造.png", "previewPath":"private"
                    })),
                    headers: Default::default(),
                    invoke_key: INVOKE_KEY.to_string(),
                },
            )
            .map(|b| b.deserialize::<Value>().unwrap())
        };
        let plain = info(&files[0].id).unwrap();
        assert_eq!(plain, json!({"file":files[0], "previewPath":null}));
        let image = info(&files[1].id).unwrap();
        let (_, path) = host.artifact(&files[1].id).unwrap();
        assert_eq!(image, json!({"file":files[1], "previewPath":path}));
        assert!(info("../private").is_err());
        host.remove_artifact(&files[0].id).unwrap();
        assert_eq!(info(&files[0].id).unwrap_err()["kind"], "Other");
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn failed_export_preserves_existing_file_and_success_replaces_it_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("附件.txt");
        let target = path.to_str().unwrap();
        fs::write(&path, "原件").unwrap();
        assert!(export(create_source(b"short"), 6, target).is_err());
        assert!(export(create_source(b"longer"), 5, target).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "原件");
        export(create_source(b"ready"), 5, target).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "ready");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn sharing_copies_only_the_selected_file_and_leaves_user_files_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = DataSourceId::PluginShares.path(dir.path());
        let first = attachment("同名.txt");
        let second = attachment("同名.txt");
        let a = prepare_share(&root, &first, create_source(b"first")).unwrap();
        let b = prepare_share(&root, &second, create_source(b"other")).unwrap();
        assert_ne!(a.0, b.0);
        assert_eq!(fs::read(&a.0).unwrap(), b"first");
        let user_file = a.0.with_file_name("用户自己的文件.txt");
        fs::write(&user_file, "保留").unwrap();
        cleanup_shares(&root, Some(&first.id));
        assert!(!a.0.exists());
        assert_eq!(fs::read(&b.0).unwrap(), b"other");
        let second_path = b.0.clone();
        drop((a, b));
        assert!(!second_path.exists());
        assert_eq!(fs::read_to_string(&user_file).unwrap(), "保留");
    }

    #[test]
    fn share_rejects_paths_and_does_not_publish_partial_copies() {
        let dir = tempfile::tempdir().unwrap();
        let root = DataSourceId::PluginShares.path(dir.path());
        for name in ["../secret", "..\\secret", ".", "a/b", "x:stream"] {
            assert!(prepare_share(&root, &attachment(name), create_source(b"hello")).is_err());
        }
        assert!(prepare_share(&root, &attachment("短.txt"), create_source(b"bad")).is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn share_cannot_follow_a_replaced_cache_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = DataSourceId::PluginShares.path(dir.path());
        let unrelated = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(unrelated.path(), &root).unwrap();
        assert!(prepare_share(&root, &attachment("test.txt"), create_source(b"hello")).is_err());
        assert_eq!(fs::read_dir(unrelated.path()).unwrap().count(), 0);
    }

    #[cfg(desktop)]
    #[test]
    fn revealing_a_copy_does_not_offer_shell_automatic_shortcuts_or_folder_settings() {
        for name in [
            "desktop.ini",
            "文件.LnK",
            "图标.url",
            "链接.desktop",
            "复制.scf",
        ] {
            assert_eq!(share_name(name), format!("{name}.bin"));
        }
        assert_eq!(share_name("中文文件.zip"), "中文文件.zip");
    }
}
