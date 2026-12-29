//! 每个宿主实例独占一个工作目录。正常结束由 NamedTempFile 清理，进程被杀后由下一实例回收。
//! 锁和工作目录同级，验证归属前绝不进入目录；不遍历预览、已交付原件或未知文件夹。
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use tempfile::{Builder, NamedTempFile, TempPath};
use uuid::Uuid;

use crate::config::keychain::try_write_lock;

use super::{
    check_entry, check_size, digest, valid_id, PluginError, PluginManager, Result, PREVIEWS,
};

const PREFIX: &str = "part-";
const RANDOM_CHARS: usize = 24;
const SUFFIX: &str = ".tmp";
const DELIVERY: &str = "delivering-";

#[derive(Default)]
pub(crate) struct ArtifactWork {
    current: Mutex<Option<Session>>,
}

struct Session {
    directory: PathBuf,
    _lease: File,
}

impl Session {
    fn start(root: &Path) -> Result<Self> {
        let directory = root.join(Uuid::new_v4().to_string());
        let lock = NamedTempFile::new_in(root).map_err(|_| PluginError::Storage)?;
        // Android 通过项目已有的 fs4 分支加锁。先锁住再公开标记，另一实例永远不会看到
        // “刚创建、还没来得及加锁”的目录。锁随句柄或进程关闭自动释放。
        try_write_lock(lock.as_file()).map_err(|_| PluginError::Storage)?;
        let lease = lock
            .persist_noclobber(directory.with_extension("lock"))
            .map_err(|_| PluginError::Storage)?;
        fs::create_dir(&directory).map_err(|_| PluginError::Storage)?;
        Ok(Self {
            directory,
            _lease: lease,
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // 不递归删除。退出时仍有任务持有工作文件，则由下次清理回收。
        if fs::remove_dir(&self.directory).is_ok() {
            let _ = fs::remove_file(self.directory.with_extension("lock"));
        }
    }
}

fn owned_part(name: &str) -> bool {
    name.strip_prefix(PREFIX)
        .and_then(|s| s.strip_suffix(SUFFIX))
        .is_some_and(|s| s.len() == RANDOM_CHARS && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn part(directory: &Path) -> Result<NamedTempFile> {
    Builder::new()
        .prefix(PREFIX)
        .rand_bytes(RANDOM_CHARS)
        .suffix(SUFFIX)
        .tempfile_in(directory)
        .map_err(|_| PluginError::Storage)
}

/// 同卷移动和 SQLite 提交之间若进程被杀，工作区中的 32 字节摘要指向唯一候选原件。
/// 普通成功和出错路径由 TempPath 删除标记，只有异常退出才需要恢复。
pub(super) fn delivery_marker(
    directory: &Path,
    target: &Path,
    hash: &[u8; 32],
) -> Result<TempPath> {
    let name = target
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(PluginError::Storage)?;
    let path = directory.join(format!("{DELIVERY}{name}"));
    let mut proof = part(directory)?;
    proof.write_all(hash).map_err(|_| PluginError::Storage)?;
    proof
        .persist_noclobber(&path)
        .map_err(|_| PluginError::Storage)?;
    TempPath::try_from_path(path).map_err(|_| PluginError::Storage)
}

fn recover_delivery(host: &PluginManager, marker: &Path, name: &str) -> Result<()> {
    let (id, ext) = name.split_once('.').ok_or(PluginError::Conflict)?;
    if !valid_id(id) || check_entry(marker, false)?.len() != 32 {
        return Err(PluginError::Conflict);
    }
    let folder = if ext == "bin" {
        "files"
    } else if PREVIEWS.iter().any(|(_, extensions)| extensions[0] == ext) {
        "preview"
    } else {
        return Err(PluginError::Conflict);
    };
    // 提交已经成功，仅标记没来得及删时，原件不可动。数据库忙或不可读也保留。
    let committed: bool = host.registry.with_db(|db| {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM plugin_artifacts WHERE id=?1)",
            [id],
            |r| r.get(0),
        )?)
    })?;
    if !committed {
        let candidate = host.artifact_dir(folder, false).and_then(|dir| {
            let path = dir.join(format!("{id}.{ext}"));
            Ok((check_entry(&path, false)?.len(), path))
        });
        match candidate {
            Ok((size, path)) => {
                check_size(size)?;
                let mut expected = [0u8; 32];
                File::open(marker)
                    .and_then(|mut f| f.read_exact(&mut expected))
                    .map_err(|_| PluginError::Storage)?;
                let mut file = File::open(&path).map_err(|_| PluginError::Storage)?;
                if digest(&mut file, size)? != expected {
                    return Err(PluginError::Conflict);
                }
                fs::remove_file(path).map_err(|_| PluginError::Storage)?;
            }
            Err(PluginError::Invalid(_)) => {} // 标记已写，原件尚未移动。
            Err(error) => return Err(error),
        }
    }
    fs::remove_file(marker).map_err(|_| PluginError::Storage)
}

fn clean_session(host: &PluginManager, marker: &Path) {
    let Some(id) = marker
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_suffix(".lock"))
    else {
        return;
    };
    if !valid_id(id) || !check_entry(marker, false).is_ok_and(|entry| entry.len() == 0) {
        return;
    }
    let Ok(lease) = File::options().read(true).write(true).open(marker) else {
        return;
    };
    if try_write_lock(&lease).is_err() {
        return;
    }
    let directory = marker.with_file_name(id);
    match check_entry(&directory, true) {
        Ok(_) => {
            let Ok(parts) = fs::read_dir(&directory) else {
                return;
            };
            for entry in parts.flatten() {
                let path = entry.path();
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                if owned_part(name) && check_entry(&path, false).is_ok() {
                    let _ = fs::remove_file(path);
                } else if let Some(name) = name.strip_prefix(DELIVERY) {
                    let _ = recover_delivery(host, &path, name);
                }
            }
            if fs::remove_dir(&directory).is_err() {
                return;
            }
        }
        // 可能在目录创建前或目录移除后被系统终止。
        Err(PluginError::Invalid(_)) => {}
        Err(_) => return,
    }
    let _ = fs::remove_file(marker);
}

fn clean(host: &PluginManager, root: &Path) -> Result<()> {
    for marker in fs::read_dir(root)
        .map_err(|_| PluginError::Storage)?
        .flatten()
    {
        clean_session(host, &marker.path());
    }
    Ok(())
}

impl PluginManager {
    /// 启动时调用。没有使用过附件的设备无需为了清理而创建新目录。
    pub(crate) fn cleanup_artifact_work(&self) -> Result<()> {
        match self.artifact_dir("work", false) {
            Ok(root) => clean(self, &root),
            Err(PluginError::Invalid(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub(super) fn active_work_dir(&self) -> Result<PathBuf> {
        let root = self.artifact_dir("work", true)?;
        let mut current = self.artifact_work.current.lock();
        if current.is_none() {
            let _ = clean(self, &root);
            *current = Some(Session::start(&root)?);
        }
        let path = &current.as_ref().ok_or(PluginError::Storage)?.directory;
        check_entry(path, true)?;
        Ok(path.clone())
    }

    pub fn new_temp_file(&self) -> Result<NamedTempFile> {
        part(&self.active_work_dir()?)
    }
}
