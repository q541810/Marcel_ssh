//! 当前包、上一包、清单与授权同事务切换。清单在列表里单独读取，不为打开
//! 设置页解压所有包。只有冷加载和切换版本才读取包体并重新核验。
use std::path::{Path, PathBuf};
use std::time::Duration;

use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use uuid::Uuid;

use crate::data::DataSourceId;

use super::execution::Ticket;
use super::package::{self, Package, Permissions};
use super::{Change, Installed, Manifest, PluginError, Result, MAX_PACKAGE_BYTES};

pub(super) struct Registry {
    path: PathBuf,
    db: Mutex<Option<Connection>>,
    /// 保存新密钥与清理孤立修订互斥，不占用数据库锁等系统密钥链。
    pub(super) key_changes: Mutex<()>,
}

pub(super) enum Update<'a> {
    Install {
        package: &'a Package,
        archive: &'a [u8],
    },
    Change(Change),
    /// 只有新修订号进入插件库，明文由凭据层在提交前写入专属槽位。
    ModelKey(Uuid),
}

impl From<rusqlite::Error> for PluginError {
    fn from(_: rusqlite::Error) -> Self {
        // SQLite 错误可能含路径或数据片段，不能透传到 WebView。
        Self::Storage
    }
}

const SUMMARY: &str = "SELECT id,revision,enabled,grants,manifest,digest,previous_manifest,
                       EXISTS(SELECT 1 FROM model_key_slots WHERE revision=plugins.revision)
                       FROM plugins";

impl Registry {
    pub fn new(base: &Path) -> Self {
        Self {
            path: DataSourceId::PluginRegistry.path(base),
            db: Mutex::new(None),
            key_changes: Mutex::new(()),
        }
    }

    // 调用方已在阻塞线程。启动、SSH、无头 MCP 都不需要打开插件库。
    pub(super) fn with_db<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut guard = self.db.lock();
        if guard.is_none() {
            let db = Connection::open(&self.path)?;
            db.busy_timeout(Duration::from_secs(2))?;
            let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
            match version {
                0 => db.execute_batch(
                    "PRAGMA auto_vacuum = FULL;
                     BEGIN IMMEDIATE;
                     CREATE TABLE plugins(
                        id TEXT PRIMARY KEY NOT NULL,
                        revision TEXT NOT NULL,
                        enabled INTEGER NOT NULL,
                        grants TEXT NOT NULL,
                        digest TEXT NOT NULL,
                        manifest TEXT NOT NULL,
                        archive BLOB NOT NULL,
                        previous_digest TEXT,
                        previous_manifest TEXT,
                        previous_archive BLOB
                     );
                     PRAGMA user_version = 1;
                     COMMIT;",
                )?,
                1 => {}
                _ => {
                    return Err(PluginError::Incompatible(
                        "本机插件库由更新的应用创建，请先升级 Marcel".into(),
                    ))
                }
            }
            // 只记需要清理的本机修订。兼容现有库，不依赖各平台能枚举密钥链。
            db.execute_batch(
                "CREATE TABLE IF NOT EXISTS model_key_slots(revision TEXT PRIMARY KEY NOT NULL);",
            )?;
            *guard = Some(db);
        }
        f(guard.as_mut().ok_or(PluginError::Storage)?)
    }

    pub fn list(&self) -> Result<Vec<Installed>> {
        self.retry_key_cleanup();
        let mut entries: Vec<Installed> = self.with_db(|db| {
            // 与本机列表新增时的顺序一致。更新和授权保留原行，重启后位置不跳。
            let mut stmt = db.prepare(&format!("{SUMMARY} ORDER BY rowid DESC"))?;
            let rows = stmt.query_map([], summary)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        for entry in &mut entries {
            entry.probe_model_key();
        }
        Ok(entries)
    }

    pub fn inspect_current(&self, id: &str) -> Result<Option<Installed>> {
        let mut current = self.current(id)?;
        if let Some(entry) = &mut current {
            entry.probe_model_key();
        }
        Ok(current)
    }

    pub fn current(&self, id: &str) -> Result<Option<Installed>> {
        self.with_db(|db| current(db, id))
    }

    /// 数据库锁只用于取出指定修订，校验和运行 WASM 期间其他插件不会被阻塞。
    pub fn package(&self, id: &str, revision: &str, previous: bool) -> Result<Package> {
        let select = if previous {
            "SELECT previous_digest, previous_manifest, previous_archive FROM plugins
             WHERE id=?1 AND revision=?2 AND length(previous_archive)<=?3"
        } else {
            "SELECT digest, manifest, archive FROM plugins
             WHERE id=?1 AND revision=?2 AND length(archive)<=?3"
        };
        let (digest, metadata, archive): (String, String, Vec<u8>) = self.with_db(|db| {
            db.query_row(select, params![id, revision, MAX_PACKAGE_BYTES], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .optional()?
            .ok_or(PluginError::Conflict)
        })?;
        let pkg = package::parse(&archive)?;
        if digest != pkg.digest
            || pkg.manifest.id != id
            || serde_json::from_str::<Manifest>(&metadata).as_ref().ok() != Some(&pkg.manifest)
        {
            return Err(PluginError::Invalid(
                "本机插件包与安装记录不符，请重新导入".into(),
            ));
        }
        Ok(pkg)
    }

    /// 先试启动、再在短事务内比较用户看到的 revision。失败时旧版、权限和运行中的
    /// 会话保持不变。切换成功后先撤回旧版本的调用权，再允许其他线程读新版本。
    pub fn publish(
        &self,
        id: &str,
        expected: Option<&str>,
        update: Update<'_>,
        grants: &[String],
        mut ticket: Ticket,
    ) -> Result<Option<Installed>> {
        let installed = self.with_db(|db| {
            ticket.check()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let actual: Option<String> = tx
                .query_row("SELECT revision FROM plugins WHERE id=?1", [id], |row| row.get(0))
                .optional()?;
            if actual.as_deref() != expected {
                return Err(PluginError::Conflict);
            }
            let revision = match &update {
                Update::ModelKey(next) => next.to_string(),
                _ => Uuid::new_v4().to_string(),
            };
            let permissions = encode(&grants)?;
            let count = match update {
                Update::ModelKey(_) => {
                    let entry = current(&tx, id)?.ok_or(PluginError::Conflict)?;
                    entry.check_key_access()?;
                    tx.execute(
                        "UPDATE plugins SET revision=?2 WHERE id=?1",
                        params![id, revision],
                    )?
                }
                Update::Install { package, archive } => {
                    // 原样重装时保留上一个不同版本。授权永远来自本次确认。
                    tx.execute(
                        "INSERT INTO plugins (id,revision,enabled,grants,digest,manifest,archive)
                         VALUES (?1,?2,1,?3,?4,?5,?6)
                         ON CONFLICT(id) DO UPDATE SET
                           revision=excluded.revision, enabled=1, grants=excluded.grants,
                           previous_digest=CASE WHEN digest=excluded.digest THEN previous_digest ELSE digest END,
                           previous_manifest=CASE WHEN digest=excluded.digest THEN previous_manifest ELSE manifest END,
                           previous_archive=CASE WHEN digest=excluded.digest THEN previous_archive ELSE archive END,
                           digest=excluded.digest, manifest=excluded.manifest, archive=excluded.archive",
                        params![
                            id,
                            revision,
                            permissions,
                            package.digest,
                            encode(&package.manifest)?,
                            archive
                        ],
                    )?
                }
                Update::Change(Change::Enable) => tx.execute(
                    "UPDATE plugins SET revision=?2,enabled=1,grants=?3 WHERE id=?1",
                    params![id, revision, permissions],
                )?,
                Update::Change(Change::Disable) => tx.execute(
                    "UPDATE plugins SET revision=?2,enabled=0,grants='[]' WHERE id=?1",
                    params![id, revision],
                )?,
                Update::Change(Change::Rollback) => tx.execute(
                    "UPDATE plugins SET revision=?2,enabled=1,grants=?3,
                        digest=previous_digest, manifest=previous_manifest, archive=previous_archive,
                        previous_digest=digest, previous_manifest=manifest, previous_archive=archive
                     WHERE id=?1 AND previous_archive IS NOT NULL",
                    params![id, revision, permissions],
                )?,
                Update::Change(Change::Remove) => tx.execute("DELETE FROM plugins WHERE id=?1", [id])?,
            };
            if count != 1 {
                return Err(PluginError::Conflict);
            }
            let installed = current(&tx, id)?;
            ticket.before_commit()?;
            tx.commit()?;
            if let Some(rev) = expected {
                ticket.invalidate(id, rev);
            }
            Ok(installed)
        })?;
        if let Some(rev) = expected {
            self.retire_key(rev);
        }
        Ok(installed)
    }
}

fn encode(value: &impl serde::Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(|_| PluginError::Storage)
}

fn current(db: &Connection, id: &str) -> Result<Option<Installed>> {
    Ok(db
        .query_row(&format!("{SUMMARY} WHERE id=?1"), [id], summary)
        .optional()?)
}

fn summary(row: &Row<'_>) -> rusqlite::Result<Installed> {
    let id: String = row.get(0)?;
    let enabled: bool = row.get(2)?;
    // 先取原始字节再解码，损坏的 UTF-8 与损坏的 JSON 同样只影响本条记录。
    let field = |index: usize| row.get_ref(index).ok().and_then(|v| v.as_bytes().ok());
    let grants = serde_json::from_slice::<Vec<String>>(field(3).unwrap_or_default());
    let manifest = serde_json::from_slice::<Manifest>(field(4).unwrap_or_default());
    let previous = field(6)
        .and_then(|text| serde_json::from_slice::<Manifest>(text).ok())
        .filter(|m| m.id == id);
    let manifest = manifest
        .ok()
        .filter(|m| m.id == id)
        .unwrap_or_else(|| unavailable(id));
    let status = if manifest.format_version == 0 {
        Err(PluginError::Invalid(
            "本机插件清单无法读取，请重新导入或回退".into(),
        ))
    } else {
        manifest.check()
    };
    let needs_regrant = status.is_ok()
        && enabled
        && !grants
            .as_ref()
            .is_ok_and(|keys| manifest.check_grants(keys).is_ok());
    let problem = if needs_regrant {
        Some("本机授权记录无效，请重新授权".into())
    } else {
        status.err().map(|e| e.to_string())
    };
    Ok(Installed {
        manifest,
        revision: row.get(1)?,
        enabled,
        grants: if enabled && problem.is_none() {
            grants.unwrap_or_default()
        } else {
            vec![]
        },
        needs_regrant,
        // 从同一份快照取得凭据登记。列表与替换预览在释放数据库锁后另行确认可读性。
        has_model_key: row.get(7)?,
        model_key_unavailable: false,
        digest: row.get(5)?,
        previous,
        problem,
    })
}

// 即便单个清单不可读，也允许卸载、重新导入或回退，其他插件照常列出。
// formatVersion=0 永远不能通过兼容性检查。
fn unavailable(id: String) -> Manifest {
    Manifest {
        name: id.clone(),
        id,
        format_version: 0,
        version: "未知".into(),
        description: String::new(),
        api: String::new(),
        app: None,
        runtime: String::new(),
        platforms: vec![],
        permissions: Permissions {
            required: vec![],
            optional: vec![],
        },
        actions: vec![],
        model_provider: None,
        buffer_bytes: 0,
        module_sha256: String::new(),
    }
}
