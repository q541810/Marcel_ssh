//! 工作文件只在一次调用中存活。交付后只通过宿主生成的另一份编号取回；
//! 插件、历史记录、导出文件名都不参与本机路径拼接。
use std::collections::HashSet;
use std::fs::{self, File, Metadata};
use std::io::{self, BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{params, Connection, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempPath};
use uuid::Uuid;

use super::{package, PluginError, PluginManager, Result};

mod preview;
mod work;
pub(super) use work::ArtifactWork;

#[cfg(test)]
mod tests;

pub const MAX_PLUGIN_FILE_BYTES: u64 = 128 * 1024 * 1024;
const BINARY: &str = "application/octet-stream";

#[derive(Clone)]
pub struct PluginFile {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    work: Arc<NamedTempFile>,
    selected: bool,
}

impl std::fmt::Debug for PluginFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginFile")
            .field("id", &self.id)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PluginArtifact {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub kind: String,
}

pub(super) fn init(db: &Connection) -> Result<()> {
    // 不与安装修订、插件或会话级联删除。只在用户明确删除本机副本时移除。
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS plugin_artifacts(
             id TEXT PRIMARY KEY NOT NULL,
             name TEXT NOT NULL,
             mime TEXT NOT NULL,
             size INTEGER NOT NULL,
             preview INTEGER NOT NULL CHECK(preview IN (0,1)),
             digest BLOB NOT NULL
         );",
    )?;
    Ok(())
}

fn missing() -> PluginError {
    PluginError::Invalid("本机找不到此附件，可能已删除或由其他设备生成".into())
}

fn invalid_media() -> PluginError {
    PluginError::Invalid("文件内容不完整，或与声明的媒体格式不符".into())
}

fn check_size(size: u64) -> Result<()> {
    if size > MAX_PLUGIN_FILE_BYTES {
        return Err(PluginError::Limit(format!(
            "一次插件调用的文件总量不能超过 {} MiB",
            MAX_PLUGIN_FILE_BYTES / 1024 / 1024
        )));
    }
    Ok(())
}

pub(super) fn valid_name(name: &str) -> bool {
    // 插件生成的附件、传输建议名均可能在 Windows 上另存。设备名在带扩展名时仍保留。
    if !package::label(name)
        || name.contains(['/', '\\', ':', '"', '<', '>', '|', '?', '*'])
        || name.ends_with(['.', ' '])
        || name.encode_utf16().count() > 255
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    !matches!(
        stem.strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT")),
        Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
    )
}

// 第一个扩展名是宿主实际使用的预览后缀。只有下方内容校验通过的格式才在此登记。
const PREVIEWS: &[(&str, &[&str])] = &[
    ("image/png", &["png"]),
    ("image/jpeg", &["jpg", "jpeg", "jpe", "jfif"]),
    ("image/webp", &["webp"]),
    ("image/gif", &["gif"]),
    ("audio/wav", &["wav", "wave"]),
    ("audio/mpeg", &["mp3"]),
    ("audio/ogg", &["ogg", "oga", "opus"]),
    ("audio/mp4", &["m4a"]),
    ("video/mp4", &["mp4", "m4v"]),
    ("video/webm", &["webm"]),
];

fn preview_ext(mime: &str) -> Option<&'static str> {
    PREVIEWS
        .iter()
        .find(|&&(ty, _)| ty == mime)
        .map(|&(_, exts)| exts[0])
}

fn preview_mime(ext: &str) -> Option<&'static str> {
    PREVIEWS
        .iter()
        .find(|&&(_, exts)| exts.contains(&ext))
        .map(|&(ty, _)| ty)
}

fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default()
}

fn generic_mime(ext: &str) -> &'static str {
    match ext {
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "svg" => "image/svg+xml",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        _ => BINARY,
    }
}

fn declared_mime(name: &str, raw: &str) -> Result<String> {
    if !valid_name(name) {
        return Err(PluginError::Invalid(
            "附件名称无效，请使用不含路径的文件名".into(),
        ));
    }
    let ext = extension(name);
    let raw_type = raw
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if !raw.is_empty() {
        let valid = |s: &str| {
            (1..=127).contains(&s.len())
                && s.as_bytes()[0].is_ascii_alphanumeric()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(&b))
        };
        if raw.chars().any(char::is_control)
            || !raw_type
                .split_once('/')
                .is_some_and(|(ty, subtype)| valid(ty) && valid(subtype))
        {
            return Err(PluginError::Invalid("附件的 MIME 类型无效".into()));
        }
    }
    let mime = match raw_type.as_str() {
        "" | BINARY => preview_mime(&ext).unwrap_or_else(|| generic_mime(&ext)),
        "image/jpg" | "image/pjpeg" => "image/jpeg",
        "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => "audio/wav",
        "audio/mp3" => "audio/mpeg",
        "audio/x-m4a" => "audio/mp4",
        other => other,
    };
    if preview_mime(&ext).is_some_and(|ty| ty != mime)
        || (preview_ext(mime).is_some()
            && !matches!(ext.as_str(), "" | "bin")
            && preview_mime(&ext).is_none())
    {
        return Err(PluginError::Invalid(
            "附件扩展名与声明的媒体格式不符".into(),
        ));
    }
    Ok(mime.to_owned())
}

/// 发起可能计费的请求前先检查能否接收，完成后仍要按实际内容核验。
pub(super) fn check_output(name: &str, mime: &str) -> Result<()> {
    declared_mime(name, mime).map(drop)
}

fn checked_mime(
    file: &mut File,
    size: u64,
    name: &str,
    mime: &str,
    selected: bool,
) -> Result<(String, bool)> {
    let declared = declared_mime(name, mime)?;
    let infer = declared == BINARY && matches!(extension(name).as_str(), "" | "bin");
    if preview_ext(&declared).is_none() && !infer {
        return Ok((declared, false));
    }
    match preview::detect(file, size) {
        Ok(Some((ty, preview))) if declared == ty || infer => Ok((ty.to_owned(), preview)),
        // 未声明格式的二进制数据可能碰巧有相同的前几个字节，仍可当作普通文件。
        // 手选的动态照片等允许原样交还用户，但不能仅凭原扩展名进入预览目录。
        Ok(_) | Err(PluginError::Invalid(_)) if infer || selected => Ok((declared, false)),
        Err(error) => Err(error),
        _ => Err(invalid_media()),
    }
}

impl PluginFile {
    pub fn finish(file: NamedTempFile, name: &str, mime: &str) -> Result<Self> {
        Self::complete(file, name, mime, false)
    }

    pub(super) fn from_selection(file: NamedTempFile, name: &str) -> Result<Self> {
        Self::complete(file, name, "", true)
    }

    fn complete(mut file: NamedTempFile, name: &str, mime: &str, selected: bool) -> Result<Self> {
        let size = file
            .as_file()
            .metadata()
            .map_err(|_| PluginError::Storage)?
            .len();
        check_size(size)?;
        let mime = if selected {
            declared_mime(name, mime)?
        } else {
            checked_mime(file.as_file_mut(), size, name, mime, false)?.0
        };
        Ok(Self {
            id: Uuid::new_v4().to_string(),
            name: name.into(),
            mime,
            size,
            work: Arc::new(file),
            selected,
        })
    }

    pub fn path(&self) -> &Path {
        self.work.path()
    }

    /// 上传、分块读、交付都重新打开原句柄；不能跟随同名替换或把文件偏移共享给另一个读者。
    pub(super) fn reopen(&self) -> Result<File> {
        let entry = check_entry(self.path(), false)?;
        let mut file = self.work.reopen().map_err(|_| PluginError::Conflict)?;
        let opened = file.metadata().map_err(|_| PluginError::Storage)?;
        if entry.len() != self.size || opened.len() != self.size {
            return Err(PluginError::Conflict);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if entry.creation_time() != opened.creation_time() {
                return Err(PluginError::Conflict);
            }
        }
        file.rewind().map_err(|_| PluginError::Storage)?;
        Ok(file)
    }

    pub fn descriptor(&self) -> Value {
        json!({"id": self.id, "name": self.name, "mime": self.mime, "size": self.size})
    }
}

fn check_entry(path: &Path, directory: bool) -> Result<Metadata> {
    let meta = fs::symlink_metadata(path).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            missing()
        } else {
            PluginError::Storage
        }
    })?;
    if (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        return Err(PluginError::Conflict);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // 包括 junction 等非 symlink 的重解析点。
        if meta.file_attributes() & 0x400 != 0 {
            return Err(PluginError::Conflict);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !directory && meta.nlink() != 1 {
            return Err(PluginError::Conflict);
        }
    }
    Ok(meta)
}

fn digest(file: &mut File, size: u64) -> Result<[u8; 32]> {
    file.rewind().map_err(|_| PluginError::Storage)?;
    let mut hash = Sha256::new();
    let mut reader = BufReader::with_capacity(64 * 1024, file.take(size + 1));
    let read = io::copy(&mut reader, &mut hash).map_err(|_| PluginError::Storage)?;
    if read != size {
        return Err(PluginError::Conflict);
    }
    Ok(hash.finalize().into())
}

fn kind(mime: &str, preview: bool) -> &str {
    if preview && preview_ext(mime).is_some() {
        mime.split_once('/').unwrap().0
    } else {
        "file"
    }
}

fn valid_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|v| v.get_version_num() == 4 && v.to_string() == id)
}

const SELECT_ARTIFACTS: &str = "SELECT id,name,mime,size,preview,digest FROM plugin_artifacts";

fn record(row: &Row<'_>) -> Result<(PluginArtifact, Vec<u8>)> {
    let id: String = row.get(0)?;
    let name: String = row.get(1)?;
    let mime: String = row.get(2)?;
    let size = row.get(3)?;
    let preview = row.get(4)?;
    let hash: Vec<u8> = row.get(5)?;
    check_size(size)?;
    if !valid_id(&id) || declared_mime(&name, &mime)? != mime || hash.len() != 32 {
        return Err(PluginError::Conflict);
    }
    let item = PluginArtifact {
        id,
        name,
        kind: kind(&mime, preview).into(),
        mime,
        size,
    };
    Ok((item, hash))
}

fn lookup(db: &Connection, id: &str) -> Result<(PluginArtifact, Vec<u8>)> {
    if !valid_id(id) {
        return Err(missing());
    }
    let mut query = db.prepare(&format!("{SELECT_ARTIFACTS} WHERE id=?1"))?;
    let mut rows = query.query([id])?;
    record(rows.next()?.ok_or_else(missing)?)
}

impl PluginManager {
    fn artifact_dir(&self, leaf: &str, create: bool) -> Result<PathBuf> {
        let child = self.artifacts_dir.join(leaf);
        for dir in [self.artifacts_dir.as_path(), child.as_path()] {
            if create {
                match fs::create_dir(dir) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(_) => return Err(PluginError::Storage),
                }
            }
            check_entry(dir, true)?;
        }
        Ok(child)
    }

    fn artifact_path(&self, item: &PluginArtifact, create: bool) -> Result<PathBuf> {
        let (dir, ext) = match preview_ext(&item.mime).filter(|_| item.kind != "file") {
            Some(ext) => ("preview", ext),
            None => ("files", "bin"),
        };
        Ok(self
            .artifact_dir(dir, create)?
            .join(format!("{}.{ext}", item.id)))
    }

    pub fn publish_artifacts(&self, files: Vec<PluginFile>) -> Result<Vec<PluginArtifact>> {
        if files.is_empty() {
            return Ok(Vec::new());
        }
        let mut total = 0u64;
        let mut seen = HashSet::new();
        let work = self.active_work_dir()?;
        for file in &files {
            total = total.saturating_add(file.size);
            check_size(total)?;
            if !seen.insert(&file.id) || file.path().parent() != Some(&work) {
                return Err(PluginError::Conflict);
            }
        }

        // 文件移动与摘要计算不占用插件库锁。任何一步失败都由 TempPath 回收这批未交付的文件。
        let mut pending = Vec::new();
        let mut items = Vec::new();
        for file in files {
            let mut source = file.reopen()?;
            let (mime, preview) = checked_mime(
                &mut source,
                file.size,
                &file.name,
                &file.mime,
                file.selected,
            )?;
            let item = PluginArtifact {
                id: Uuid::new_v4().to_string(),
                name: file.name,
                kind: kind(&mime, preview).into(),
                mime,
                size: file.size,
            };
            let hash = digest(&mut source, item.size)?;
            let target = self.artifact_path(&item, true)?;
            let temp = match Arc::try_unwrap(file.work) {
                Ok(temp) => temp,
                // 还有宿主读者时保留其临时句柄。通常是唯一所有者，直接移动，不复制大文件。
                Err(_owner) => {
                    let mut copy = self.new_temp_file()?;
                    source.rewind().map_err(|_| PluginError::Storage)?;
                    let n = io::copy(&mut source.take(item.size + 1), &mut copy)
                        .map_err(|_| PluginError::Storage)?;
                    if n != item.size {
                        return Err(PluginError::Conflict);
                    }
                    copy
                }
            };
            temp.as_file()
                .sync_all()
                .map_err(|_| PluginError::Storage)?;
            let marker = work::delivery_marker(&work, &target, &hash)?;
            temp.persist_noclobber(&target)
                .map_err(|_| PluginError::Storage)?;
            pending.push((
                TempPath::try_from_path(target).map_err(|_| PluginError::Storage)?,
                hash,
                marker,
            ));
            items.push(item);
        }
        self.registry.with_db(|db| {
            let tx = db.transaction()?;
            for (item, (_, hash, _)) in items.iter().zip(&pending) {
                tx.execute(
                    "INSERT INTO plugin_artifacts(id,name,mime,size,preview,digest) VALUES(?1,?2,?3,?4,?5,?6)",
                    params![item.id, item.name, item.mime, item.size, item.kind != "file", hash.as_slice()],
                )?;
            }
            tx.commit()?;
            Ok(())
        })?;
        for (mut path, _, _marker) in pending {
            path.disable_cleanup(true);
        }
        Ok(items)
    }

    pub fn artifact(&self, id: &str) -> Result<(PluginArtifact, PathBuf)> {
        self.open_artifact(id).map(|(item, path, _)| (item, path))
    }

    /// 列表不逐个打开大文件。原件在系统侧被移除时保留记录，用户仍可主动清理。
    pub fn list_artifacts(&self) -> Result<Vec<PluginArtifact>> {
        self.registry.with_db(|db| {
            let mut query = db.prepare(&format!("{SELECT_ARTIFACTS} ORDER BY rowid DESC"))?;
            let mut rows = query.query([])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(record(row)?.0);
            }
            Ok(items)
        })
    }

    /// 分享和另存持有同一个已验证的句柄，用户操作系统对话框期间不必再次按路径打开。
    pub(crate) fn open_artifact(&self, id: &str) -> Result<(PluginArtifact, PathBuf, File)> {
        let (item, hash) = self.registry.with_db(|db| lookup(db, id))?;
        let path = self.artifact_path(&item, false)?;
        if check_entry(&path, false)?.len() != item.size {
            return Err(PluginError::Conflict);
        }
        let mut file = File::open(&path).map_err(|_| PluginError::Storage)?;
        if digest(&mut file, item.size)?.as_slice() != hash {
            return Err(PluginError::Conflict);
        }
        file.rewind().map_err(|_| PluginError::Storage)?;
        Ok((item, path, file))
    }

    pub fn remove_artifact(&self, id: &str) -> Result<()> {
        self.registry.with_db(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (item, _) = lookup(&tx, id)?;
            let path = self.artifact_path(&item, false).and_then(|path| {
                check_entry(&path, false)?;
                Ok(path)
            });
            tx.execute("DELETE FROM plugin_artifacts WHERE id=?1", [id])?;
            match path {
                Ok(path) => match fs::remove_file(path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(_) => return Err(PluginError::Storage),
                },
                Err(PluginError::Invalid(_)) => {}
                Err(error) => return Err(error),
            }
            tx.commit()?;
            Ok(())
        })
    }
}
