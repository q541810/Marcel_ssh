//! Plugin updates are prepared under plugins/ on the same volume. Only the
//! two renames below change the live tree. The rollback copy is deliberately
//! outside any TempDir: failure, unwind or task cancellation must not erase it.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};
use tokio::sync::RwLock;

use crate::error::AppError;
use crate::plugins::manifest::PluginManifest;

/// A writer holds this from the old inventory through publication. Plugin
/// writes take a shared guard *before* resolving the path so a successful
/// write cannot land in a tree that is about to be discarded.
pub(crate) fn files(id: &str) -> Arc<RwLock<()>> {
    type Locks = HashMap<String, Weak<RwLock<()>>>;
    static FILES: OnceLock<Mutex<Locks>> = OnceLock::new();
    let mut locks = FILES.get_or_init(Default::default).lock();
    // Coalesce case variants on case-insensitive filesystems.
    let id = id.to_ascii_lowercase();
    if let Some(lock) = locks.get(&id).and_then(Weak::upgrade) {
        return lock;
    }
    locks.retain(|_, lock| lock.strong_count() != 0);
    let lock = Arc::new(RwLock::new(()));
    locks.insert(id, Arc::downgrade(&lock));
    lock
}

/// Don't run registry recovery/scan between publication renames.
pub(crate) static SWAP: Mutex<()> = Mutex::new(());

const BACKUP_PREFIX: &str = ".marcel-backup-";

fn backup_dir(target: &Path) -> PathBuf {
    target.with_file_name(format!(
        "{BACKUP_PREFIX}{}",
        target.file_name().unwrap().to_string_lossy()
    ))
}

pub(crate) fn check_no_backup(target: &Path) -> Result<(), AppError> {
    let dir = backup_dir(target);
    match dir.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
        Ok(_) => Err(AppError::Other(format!(
            "发现待处理的插件备份，请先检查并移出 {}，不要覆盖原数据",
            dir.display()
        ))),
    }
}

/// Sync directory entries where supported. Windows std::fs does not expose
/// directory fsync; the files themselves are flushed on every platform.
fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    fs::File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// An interrupted first rename leaves the original at <wrapper>/previous.
/// Never replace an existing installation or infer which copy to delete.
/// The wrapper itself must not be detected as a plugin by the scanner.
pub(crate) fn recover_interrupted(plugins: &Path) {
    let Ok(entries) = fs::read_dir(plugins) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|s| s.strip_prefix(BACKUP_PREFIX)) else {
            continue;
        };
        if id.is_empty()
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            || !entry.file_type().is_ok_and(|t| t.is_dir())
        {
            continue;
        }
        let dir = entry.path();
        let previous = dir.join("previous");
        let target = plugins.join(id);
        if !matches!(target.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
            || !previous.symlink_metadata().is_ok_and(|m| m.is_dir())
        {
            continue;
        }
        let manifest = previous.join("plugin.json");
        if !manifest.symlink_metadata().is_ok_and(|m| m.is_file())
            || !fs::read_to_string(&manifest)
                .ok()
                .and_then(|s| serde_json::from_str::<PluginManifest>(&s).ok())
                .is_some_and(|m| m.id == id)
        {
            log::warn!("无法确认插件备份身份，已保留 {}", previous.display());
            continue;
        }
        match fs::rename(&previous, &target).and_then(|()| sync_dir(plugins)) {
            Ok(()) => {
                let _ = fs::remove_dir(dir);
            }
            Err(e) => log::error!(
                "恢复插件 {} 失败，备份位置 {}: {}",
                id,
                previous.display(),
                e
            ),
        }
    }
}

/// No cancellation points beyond this boundary. Failure before publication
/// rolls back; after publication any cleanup warning must not be misreported
/// as an aborted update. The returned warning names the retained backup.
pub(crate) fn publish(
    staged: &Path,
    target: &Path,
    begin: impl FnOnce() -> Result<(), AppError>,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<Option<String>, AppError> {
    let swap = SWAP.lock();
    begin()?;
    let plugins = target.parent().unwrap();
    let dir = backup_dir(target);
    let previous = dir.join("previous");
    fs::create_dir(&dir)
        .map_err(|e| AppError::Other(format!("创建备份目录失败 {}: {}", dir.display(), e)))?;
    if let Err(e) = sync_dir(plugins).and_then(|()| rename(target, &previous)) {
        let _ = fs::remove_dir(&dir);
        return Err(AppError::Other(format!("备份旧插件失败: {}", e)));
    }

    let switch = sync_dir(&dir)
        .and_then(|()| sync_dir(plugins))
        .and_then(|()| rename(staged, target));
    if let Err(e) = switch {
        if let Err(rb) = rename(&previous, target) {
            return Err(AppError::Other(format!(
                "更新失败（{}），回滚失败（{}）。旧版及数据保留在 {}，可重启恢复或手动移回 {}",
                e,
                rb,
                previous.display(),
                target.display()
            )));
        }
        sync_dir(plugins)?;
        let _ = fs::remove_dir(&dir);
        return Err(AppError::Other(format!("更新失败，已恢复旧版: {}", e)));
    }

    // The new destination must be durable before deleting the old tree.
    let synced = sync_dir(plugins);
    drop(swap);
    if let Err(e) = synced {
        return Ok(Some(format!(
            "已切换版本，但写盘确认失败，请保留旧版备份 {}: {}",
            previous.display(),
            e
        )));
    }
    if let Err(e) = fs::remove_dir_all(&previous).and_then(|()| fs::remove_dir(&dir)) {
        return Ok(Some(format!(
            "已切换版本，但备份未清理完毕，请检查 {}: {}",
            dir.display(),
            e
        )));
    }
    Ok(None)
}

/// File handles have already been synced; flush the directory entries
/// bottom-up, before the candidate can replace anything.
pub(crate) fn sync_tree(root: &Path, is_cancelled: &impl Fn() -> bool) -> Result<(), AppError> {
    #[cfg(unix)]
    {
        let mut dirs = vec![root.to_path_buf()];
        let mut index = 0;
        while index < dirs.len() {
            if is_cancelled() {
                return Err(AppError::Cancelled("更新已取消".into()));
            }
            for entry in fs::read_dir(&dirs[index])? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    dirs.push(entry.path());
                }
            }
            index += 1;
        }
        for dir in dirs.into_iter().rev() {
            sync_dir(&dir)?;
        }
    }
    #[cfg(not(unix))]
    let _ = (root, is_cancelled);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn update_rename_failure_restores_live_or_retains_a_recoverable_backup() {
        for rollback_fails in [false, true] {
            let dir = TempDir::new().unwrap();
            let target = dir.path().join("sample");
            let candidate = dir.path().join("candidate");
            fs::create_dir(&target).unwrap();
            fs::create_dir(&candidate).unwrap();
            fs::write(
                target.join("plugin.json"),
                r#"{"id":"sample","name":"Example","version":"1.0"}"#,
            )
            .unwrap();
            fs::write(target.join("notes"), "original").unwrap();
            let error = publish(
                &candidate,
                &target,
                || Ok(()),
                |from, to| {
                    if from == candidate || (rollback_fails && to == target) {
                        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
                    }
                    fs::rename(from, to)
                },
            )
            .unwrap_err();
            if rollback_fails {
                let previous = backup_dir(&target).join("previous");
                assert!(error.to_string().contains(&previous.display().to_string()));
                assert!(check_no_backup(&target).is_err());
                assert_eq!(fs::read(previous.join("notes")).unwrap(), b"original");
                assert!(!target.exists());
                recover_interrupted(dir.path());
            }
            assert_eq!(fs::read(target.join("notes")).unwrap(), b"original");
            assert!(!backup_dir(&target).exists());
        }
    }

    #[test]
    fn update_recovery_never_overwrites_an_existing_destination_or_deletes_ambiguous_backup() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("sample");
        let previous = backup_dir(&target).join("previous");
        fs::create_dir_all(&previous).unwrap();
        fs::write(
            previous.join("plugin.json"),
            r#"{"id":"sample","name":"Example","version":"1.0"}"#,
        )
        .unwrap();
        fs::write(previous.join("notes"), "old").unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(target.join("notes"), "new").unwrap();
        recover_interrupted(dir.path());
        assert_eq!(fs::read(target.join("notes")).unwrap(), b"new");
        assert_eq!(fs::read(previous.join("notes")).unwrap(), b"old");
        assert!(check_no_backup(&target).is_err());
    }
}
