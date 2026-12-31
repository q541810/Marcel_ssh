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
    plugin_artifacts: u64,
    memory: u64,
    sync: u64,
    previews: u64,
    updates: u64,
    temporary: u64,
    settings: u64,
    #[serde(flatten)]
    linux_usage: LinuxUsage,
    folders: Vec<StorageFolder>,
    partial: bool,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct LinuxUsage {
    linux: u64,
    #[cfg(any(target_os = "android", test))]
    #[serde(skip_serializing_if = "Option::is_none")]
    linux_status: Option<LinuxUsageStatus>,
}

#[cfg(any(target_os = "android", test))]
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum LinuxUsageStatus {
    Cached,
    Partial,
    UpdateRequired,
    Unavailable,
}

#[cfg(any(target_os = "android", test))]
fn linux_usage(response: &serde_json::Value) -> LinuxUsage {
    use LinuxUsageStatus::*;
    if let Some(linux) = response["bytes"].as_u64() {
        return LinuxUsage {
            linux,
            linux_status: (response["partial"] == true).then_some(Partial),
        };
    }

    let (linux, status) = match response["state"].as_str() {
        Some("missing" | "unsupported") => return LinuxUsage::default(),
        Some("ready") => {
            let Some(environments) = response["environments"].as_array() else {
                return LinuxUsage {
                    linux_status: Some(Unavailable),
                    ..LinuxUsage::default()
                };
            };
            if environments.is_empty() {
                return LinuxUsage::default();
            }
            let linux = environments
                .iter()
                .filter_map(|environment| environment["bytes"].as_u64())
                .fold(0, u64::saturating_add);
            (linux, if linux > 0 { Cached } else { UpdateRequired })
        }
        Some("runtimeUpdate" | "hostUpdate") => (0, UpdateRequired),
        _ => (0, Unavailable),
    };
    LinuxUsage {
        linux,
        linux_status: Some(status),
    }
}

// 只读元数据。数据目录可能包含指向应用外的链接或 Windows 目录联接。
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
        if matches!(source, Conversations | Memory | PluginRegistry) {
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
            PluginArtifacts => usage.plugin_artifacts += bytes,
            Memory => usage.memory += bytes,
            SyncState => usage.sync += bytes,
            Previews => usage.previews += bytes,
            UpdateCache | LinuxPackageCache => usage.updates += bytes,
            SysopenTemp | JobsTemp | JobLedger | LocalCommand | PluginShares => {
                usage.temporary += bytes
            }
            Settings
            | ChannelSettingsLock
            | ChannelCredentialJobs
            | TavilySearchMigration
            | Connections
            | QuickCommands
            | Skills
            | PluginRegistry
            | PluginCredentialsLock
            | McpServers
            | KnownHosts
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
    let local = tokio::task::spawn_blocking(move || collect(&config, &data, &cache));
    let join_error = |e| AppError::Config(format!("统计存储空间失败：{e}"));
    #[cfg(target_os = "android")]
    {
        let (local, linux) = tokio::join!(
            local,
            crate::linux_runtime::request(serde_json::json!({"action":"storageUsage"}))
        );
        let mut usage = local.map_err(join_error)?;
        usage.linux_usage = linux_usage(&linux.unwrap_or_default());
        Ok(usage)
    }
    #[cfg(not(target_os = "android"))]
    local.await.map_err(join_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn linux_usage_distinguishes_current_cached_and_unavailable_counts() {
        assert_eq!(
            serde_json::to_value(linux_usage(&json!({"bytes": 4096, "partial": true}))).unwrap(),
            json!({"linux": 4096, "linuxStatus": "partial"})
        );
        assert_eq!(
            serde_json::to_value(linux_usage(&json!({
                "state": "ready", "environments": [{"bytes": 1024}, {}, {"bytes": 2048}]
            })))
            .unwrap(),
            json!({"linux": 3072, "linuxStatus": "cached"})
        );
        for (response, expected) in [
            (json!({"state": "missing"}), None),
            (json!({"state": "ready", "environments": []}), None),
            (
                json!({"state": "ready", "environments": [{}]}),
                Some(LinuxUsageStatus::UpdateRequired),
            ),
            (json!(null), Some(LinuxUsageStatus::Unavailable)),
        ] {
            let usage = linux_usage(&response);
            assert_eq!(usage.linux, 0);
            assert_eq!(usage.linux_status, expected);
        }
    }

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
        let registry = DataSourceId::PluginRegistry.path(config.path());
        fs::write(&registry, b"12345").unwrap();
        let mut journal = registry.into_os_string();
        journal.push("-journal");
        fs::write(journal, b"67").unwrap();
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
        assert_eq!(usage.settings, 7);
        assert_eq!(usage.folders.len(), 3);
        assert_eq!(usage.folders[0].path, config.path());
        assert_eq!(usage.folders[0].bytes, 16);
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
