use crate::data::{BaseDir, DataSourceId, SourceKind};
use crate::error::AppError;
use serde::Serialize;
use std::path::Path;
use tauri::Manager;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum FolderKind {
    Application,
    Transfers,
    Cache,
}

#[derive(Serialize)]
struct StorageFolder {
    kind: FolderKind,
    path: std::path::PathBuf,
    bytes: u64,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageUsage {
    conversations: u64,
    images: u64,
    memory: u64,
    plugins: u64,
    sync: u64,
    previews: u64,
    updates: u64,
    temporary: u64,
    settings: u64,
    folders: Vec<StorageFolder>,
    partial: bool,
}

// 只读元数据。插件目录可能包含指向应用外的链接或 Windows 目录联接。
fn measure(root: &Path, partial: &mut bool) -> u64 {
    let mut pending = vec![root.to_owned()];
    let mut total = 0;
    while let Some(path) = pending.pop() {
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                *partial = true;
                continue;
            }
        };
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                continue;
            }
        }
        if meta.is_file() {
            total += meta.len();
        } else if meta.is_dir() {
            match path.read_dir() {
                Ok(entries) => {
                    for entry in entries {
                        match entry {
                            Ok(child) => pending.push(child.path()),
                            Err(_) => *partial = true,
                        }
                    }
                }
                Err(_) => *partial = true,
            }
        }
    }
    total
}

fn collect(config: &Path, data: &Path, cache: &Path) -> StorageUsage {
    use DataSourceId::*;
    let mut usage = StorageUsage::default();
    for &source in DataSourceId::ALL {
        if source.kind() == SourceKind::Virtual {
            continue;
        }
        let (root, kind) = match source.base() {
            BaseDir::Config => (config, FolderKind::Application),
            BaseDir::AppData => (data, FolderKind::Transfers),
            BaseDir::AppCache => (cache, FolderKind::Cache),
        };
        let path = source.path(root);
        let mut bytes = measure(&path, &mut usage.partial);
        if matches!(source, Conversations | Memory) {
            for suffix in ["-wal", "-shm", "-journal"] {
                let mut sidecar = path.as_os_str().to_owned();
                sidecar.push(suffix);
                bytes += measure(Path::new(&sidecar), &mut usage.partial);
            }
        }
        // 同一路径可能承担多种用途。复用分类统计的结果，避免再扫一遍或计入未登记的文件。
        if let Some(folder) = usage.folders.iter_mut().find(|f| f.path == root) {
            folder.bytes += bytes;
        } else {
            usage.folders.push(StorageFolder {
                kind,
                path: root.to_owned(),
                bytes,
            });
        }
        match source {
            Conversations => usage.conversations += bytes,
            Images => usage.images += bytes,
            Memory => usage.memory += bytes,
            Plugins => usage.plugins += bytes,
            SyncState => usage.sync += bytes,
            Previews => usage.previews += bytes,
            UpdateCache | LinuxPackageCache => usage.updates += bytes,
            SysopenTemp | JobsTemp | JobLedger | LocalCommand => usage.temporary += bytes,
            Settings | Connections | QuickCommands | Skills | McpServers | KnownHosts
            | KeyStore => usage.settings += bytes,
            Secrets => unreachable!(),
        }
    }
    usage.folders.retain(|f| f.bytes > 0);
    usage
}

#[tauri::command]
pub async fn device_storage_usage(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
) -> Result<StorageUsage, AppError> {
    let config = state.config_dir.clone();
    let data = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Config(e.to_string()))?;
    let cache = app
        .path()
        .app_cache_dir()
        .map_err(|e| AppError::Config(e.to_string()))?;
    tokio::task::spawn_blocking(move || collect(&config, &data, &cache))
        .await
        .map_err(|e| AppError::Config(format!("统计存储空间失败：{e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn counts_registered_files_and_database_sidecars_only() {
        let config = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let images = DataSourceId::Images.path(config.path()).join("chat");
        fs::create_dir_all(&images).unwrap();
        fs::write(images.join("a"), b"123").unwrap();
        fs::write(config.path().join("unrelated"), b"other").unwrap();
        fs::write(DataSourceId::Conversations.path(config.path()), b"12").unwrap();
        fs::write(config.path().join("conversations.db-wal"), b"1234").unwrap();
        for (id, base) in [
            (DataSourceId::Previews, data.path()),
            (DataSourceId::UpdateCache, cache.path()),
        ] {
            fs::create_dir(id.path(base)).unwrap();
            fs::write(id.path(base).join("file"), b"1").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(config.path(), images.join("loop")).unwrap();
        let usage = collect(config.path(), data.path(), cache.path());
        assert_eq!(usage.images, 3);
        assert_eq!(usage.conversations, 6);
        assert_eq!(usage.previews, 1);
        assert_eq!(usage.updates, 1);
        assert_eq!(usage.settings, 0);
        assert_eq!(usage.folders.len(), 3);
        assert_eq!(usage.folders[0].path, config.path());
        assert_eq!(usage.folders[0].bytes, 9);
        assert_eq!(usage.folders[1].bytes, 1);
        assert_eq!(usage.folders[2].bytes, 1);
        assert!(!usage.partial);
    }

    #[test]
    fn shared_roots_are_listed_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(DataSourceId::Settings.path(root), b"12").unwrap();
        for id in [DataSourceId::Previews, DataSourceId::UpdateCache] {
            fs::create_dir(id.path(root)).unwrap();
            fs::write(id.path(root).join("file"), b"123").unwrap();
        }
        let usage = collect(root, root, root);
        assert_eq!(usage.folders.len(), 1);
        assert_eq!(usage.folders[0].bytes, 8);
        assert!(matches!(usage.folders[0].kind, FolderKind::Application));
    }
}
