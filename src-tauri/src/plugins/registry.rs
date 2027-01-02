//! 当前包、上一包、清单与授权同事务切换。设置列表单独读取清单，向宿主发布
//! 界面时核对包和清单，但不解压 WASM。冷加载和切换版本时完整验包。
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::Duration;

use parking_lot::{Mutex, MutexGuard};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use uuid::Uuid;

use crate::data::DataSourceId;

use super::execution::Ticket;
use super::package::{self, Contributions, Package, Permissions};
use super::{
    accounts, artifacts, bindings, storage, HookEvent, Installed, Manifest, PluginError, Result,
};

pub(super) struct Registry {
    path: PathBuf,
    credentials_lock: PathBuf,
    db: Mutex<Option<Connection>>,
    #[cfg(test)]
    pub(super) simulation: Option<super::simulation::Transport>,
    pub(super) automations: super::automation::Signals,
    pub(super) stores: super::stores::Signals,
    pub(super) catalog_previews: super::catalog::Previews,
    pub(super) invocations: super::invocation::Requests,
    pub(super) resources: super::resources::Resources,
    pub(super) task_contexts: super::task_context::Contexts,
    /// 保存新密钥与清理孤立修订互斥，不占用数据库锁等系统密钥链。
    key_changes: Mutex<()>,
    pub(super) refreshes: accounts::Refreshes,
}

pub(super) enum Update<'a> {
    Install {
        package: &'a Package,
        archive: &'a [u8],
        importer: Option<&'a super::ImportTarget>,
        migration: Option<&'a super::migration::Prepared<'a>>,
    },
    Enable {
        repair: bool,
    },
    Disable,
    Rollback,
    Remove,
    Permissions {
        previous: &'a Installed,
        next: Uuid,
        catalog: Option<&'a Contributions>,
        reload: bool,
    },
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
                       EXISTS(SELECT 1 FROM model_key_slots WHERE revision=plugins.revision),
                       (SELECT payload FROM plugin_catalogs WHERE id=plugins.id AND revision=plugins.revision)
                       FROM plugins";

pub(super) use super::installed_package::ui_archive_matches;

impl super::PluginManager {
    /// 删连接时仅判断是否可能另有记忆。停用或换版后仍可能保留插件数据。
    /// 不探测密钥，不查询具体机器，也不向任何插件透露删除目标。
    pub(crate) async fn has_memory_provider(&self) -> Result<bool> {
        let registry = self.registry.clone();
        super::manager::blocking(move || {
            registry.with_db(|db| {
                Ok(db.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM plugins p
                        WHERE EXISTS(
                            SELECT 1 FROM json_each(p.manifest, '$.services.providers') s
                            WHERE json_extract(s.value, '$.kind') = ?1
                        ) OR EXISTS(
                            SELECT 1 FROM json_each(p.previous_manifest, '$.services.providers') s
                            WHERE json_extract(s.value, '$.kind') = ?1
                        )
                    )",
                    [super::ProviderKind::Memory.as_str()],
                    |row| row.get(0),
                )?)
            })
        })
        .await
    }
}

impl Registry {
    pub fn new(base: &Path) -> Self {
        Self {
            path: DataSourceId::PluginRegistry.path(base),
            credentials_lock: DataSourceId::PluginCredentialsLock.path(base),
            db: Mutex::new(None),
            #[cfg(test)]
            simulation: None,
            automations: Default::default(),
            stores: Default::default(),
            catalog_previews: Default::default(),
            invocations: Default::default(),
            resources: Default::default(),
            task_contexts: Default::default(),
            key_changes: Mutex::new(()),
            refreshes: Default::default(),
        }
    }

    // 开发版和正式版可共用一个配置目录。进程内先取 key_changes，再锁本机空文件，
    // 随后才允许登记新槽和提交。系统密钥链操作和网络请求都不能持有 SQLite 锁。
    fn credential_file(&self, timeout: Duration) -> Result<File> {
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.credentials_lock)
            .map_err(|_| PluginError::Storage)?;
        crate::config::keychain::lock_file_with_timeout(
            file,
            crate::config::keychain::try_write_lock,
            timeout,
        )
        .map_err(|error| match error {
            TryLockError::WouldBlock => {
                PluginError::Runtime("另一进程正在更新插件凭据，请稍后重试".into())
            }
            TryLockError::Error(_) => PluginError::Storage,
        })
    }

    pub(super) fn lock_credentials(&self) -> Result<(File, MutexGuard<'_, ()>)> {
        let guard = self.key_changes.lock();
        Ok((self.credential_file(Duration::from_secs(1))?, guard))
    }

    pub(super) fn with_credential_write<T>(&self, change: impl FnOnce() -> Result<T>) -> Result<T> {
        let _guard = self.lock_credentials()?;
        let result = change();
        self.cleanup_credentials_locked();
        result
    }

    // 当前操作可能已持锁，其他进程也可能正准备写凭据。列表、停用、卸载不用等，
    // 下次再回收。未用过插件凭据时不创建锁文件。
    pub(super) fn retry_key_cleanup(&self) {
        let Some(_local) = self.key_changes.try_lock() else {
            return;
        };
        let registered = self.with_db(|db| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM model_key_slots)
                     OR EXISTS(SELECT 1 FROM plugin_account_slots)
                     OR EXISTS(SELECT 1 FROM plugin_local_credential_slots WHERE live=0)",
                [],
                |row| row.get::<_, bool>(0),
            )?)
        });
        if !matches!(registered, Ok(true)) {
            return;
        }
        let Ok(_file) = self.credential_file(Duration::ZERO) else {
            return;
        };
        // 上面的查询只决定是否要取锁。必须在拿锁后重新找出已经失去归属的槽。
        self.cleanup_credentials_locked();
    }

    fn cleanup_credentials_locked(&self) {
        self.cleanup_model_keys_locked();
        self.cleanup_accounts_locked();
        self.cleanup_local_credentials_locked();
    }

    fn open(&self) -> rusqlite::Result<Connection> {
        #[cfg(test)]
        if self.simulation.is_some() {
            return Connection::open_in_memory();
        }
        Connection::open(&self.path)
    }

    // 快照只读已存在的库。离线宿主的 open 使用内存连接，永远没有磁盘文件。
    fn has_database(&self) -> Result<bool> {
        #[cfg(test)]
        if self.simulation.is_some() {
            return Ok(self.db.lock().is_some());
        }
        self.path.try_exists().map_err(|_| PluginError::Storage)
    }

    // 调用方已在阻塞线程。仅使用 SSH 或未启用记忆的无头 MCP 时无需打开插件库。
    pub(super) fn with_db<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut guard = self.db.lock();
        if guard.is_none() {
            let mut db = self.open()?;
            db.busy_timeout(Duration::from_secs(2))?;
            // 非持久状态仅在本连接的临时表内，禁止 SQLite 把临时表换出到磁盘。
            db.pragma_update(None, "temp_store", "MEMORY")?;
            // 空库的 auto_vacuum 必须在事务前设定。开发版和正式版可能同时首读
            // 插件快照，在拿到写锁后重新检查版本，避免重复建表或改写新版库。
            let empty = db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? == 0;
            if empty {
                db.execute_batch("PRAGMA auto_vacuum = FULL;")?;
            }
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
            match version {
                0 => tx.execute_batch(
                    "CREATE TABLE plugins(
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
                     PRAGMA user_version = 1;",
                )?,
                1 => {}
                _ => {
                    return Err(PluginError::Incompatible(
                        "本机插件库由更新的应用创建，请先升级 Marcel".into(),
                    ))
                }
            }
            // 新增表与清理触发器一起安装。旧客户端仍可管理自己的包，
            // 在旧版本里卸载或换包也要撤销新版本保存的账号。
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS model_key_slots(revision TEXT PRIMARY KEY NOT NULL);",
            )?;
            accounts::init(&tx)?;
            super::credentials_local::init(&tx)?;
            storage::init(&tx)?;
            super::stores::init(&tx)?;
            bindings::init(&tx)?;
            super::exchange::init(&tx)?;
            super::profiles::init(&tx)?;
            super::catalog::init(&tx)?;
            super::jobs::init(&tx)?;
            artifacts::init(&tx)?;
            tx.commit()?;
            *guard = Some(db);
        }
        f(guard.as_mut().ok_or(PluginError::Storage)?)
    }

    /// 构建一轮 Agent 可用工具时只读声明与授权。一次读事务固定工具、
    /// Hooks 和服务选择，不为无关的模型探测密钥链或读取所有插件的本地数据。
    pub(super) fn extension_snapshot(
        &self,
        conversation_id: Option<&str>,
    ) -> Result<(
        Vec<Installed>,
        Vec<super::ProviderBinding>,
        super::exchange::ExchangeSnapshot,
        bool,
    )> {
        self.with_db(|db| {
            let tx = db.transaction()?;
            let mut unavailable_hook = None;
            let mut items = {
                let mut stmt = tx.prepare(&format!("{SUMMARY} ORDER BY id"))?;
                let mut rows = stmt.query([])?;
                let mut items = Vec::new();
                while let Some(row) = rows.next()? {
                    let mut item = summary(row)?;
                    if !item.enabled {
                        continue;
                    }
                    if item
                        .manifest
                        .services
                        .as_ref()
                        .is_some_and(|s| s.has_extensions())
                    {
                        storage::populate(&tx, &mut item, false)?;
                    }
                    if item.services_available() {
                        items.push(item);
                    } else if item.problem.is_some() && unavailable_hook.is_none() {
                        unavailable_hook = check_unavailable_hooks(row, &item).err();
                    }
                }
                items
            };
            let profile = match conversation_id {
                Some(id) => super::profiles::resolve(&tx, id, &items)?,
                None => None,
            };
            if let Some(profile) = &profile {
                // 失效的成员已由组合校验拒绝；组合外的拦截器不参与这次任务。
                profile.apply(&mut items);
            } else if let Some(problem) = unavailable_hook {
                return Err(problem);
            }
            let exchange = super::exchange::snapshot(&tx, Some(&items))?;
            let mut available = Vec::with_capacity(items.len());
            for item in items {
                if item
                    .manifest
                    .services
                    .as_ref()
                    .is_some_and(|s| s.has_contracts())
                {
                    if let Err(error) = exchange.check_required(&item.manifest.id, &item.revision) {
                        // 组合中指定的成员或主动拦截器不能被悄悄摘掉。全局的普通扩展
                        // 可暂时不参与发现，服务绑定仍保留原选择并标为不可用。
                        if profile.is_some() || blocking_hook(&item.grants).is_some() {
                            return Err(error);
                        }
                        continue;
                    }
                }
                available.push(item);
            }
            let selected = profile.is_some();
            let bindings = match profile {
                Some(profile) => profile.bindings,
                None => super::profiles::global_bindings(&tx, conversation_id, &available)?,
            };
            tx.commit()?;
            Ok((available, bindings, exchange, selected))
        })
    }

    /// 主界面启动与插件授权变化时读取。未装过插件的设备不建库，不为界面
    /// 触发凭据探测或清理，也不解压或初始化任何 WASM 模块。
    pub(super) fn ui_snapshot(&self) -> Result<Vec<super::UiRegistration>> {
        if !self.has_database()? {
            return Ok(Vec::new());
        }
        self.with_db(|db| {
            let tx = db.transaction()?;
            let mut verified = Vec::new();
            {
                let mut stmt = tx.prepare(&format!("{SUMMARY} WHERE enabled=1 ORDER BY id"))?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    // 某一行的损坏字段不影响其余插件；数据库本身的读取错误照常上报。
                    let Ok(mut item) = summary(row) else {
                        continue;
                    };
                    if item.granted_ui().next().is_none() {
                        continue;
                    }
                    // 服务记录损坏时与管理页一致，停止显示相关入口，等待重新授权。
                    storage::populate(&tx, &mut item, false)?;
                    if item.problem.is_none() && ui_archive_matches(&tx, &item)? {
                        verified.push(item);
                    }
                }
            }
            let entries = super::ui::registrations(&tx, &verified)?;
            tx.commit()?;
            Ok(entries)
        })
    }

    /// 只为已授权自动化读声明。没有装过插件的设备不建库，也不触发密钥清理。
    /// 运行时按修订重新查权限、设置、账号和包内容。
    pub(super) fn automation_snapshot(&self) -> Result<Vec<super::automation::Registration>> {
        if !self.has_database()? {
            return Ok(Vec::new());
        }
        self.with_db(|db| {
            let tx = db.transaction()?;
            let mut items = Vec::new();
            let mut dependencies = None;
            {
                let mut stmt = tx.prepare(&format!(
                    r#"{SUMMARY} WHERE enabled=1 AND instr(grants, '"automation:')>0 ORDER BY id"#
                ))?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let Ok(mut item) = summary(row) else {
                        continue;
                    };
                    storage::populate(&tx, &mut item, false)?;
                    if !item.services_available() {
                        continue;
                    }
                    if item
                        .manifest
                        .services
                        .as_ref()
                        .is_some_and(|s| s.has_contracts())
                        && dependencies.is_none()
                    {
                        dependencies = Some(super::exchange::snapshot(&tx, None)?);
                    }
                    items.push(super::automation::Registration::new(
                        item,
                        dependencies.as_ref(),
                    )?);
                }
            }
            tx.commit()?;
            Ok(items)
        })
    }

    pub fn list(&self) -> Result<Vec<Installed>> {
        self.retry_key_cleanup();
        let mut entries: Vec<Installed> = self.with_db(|db| {
            // 与本机列表新增时的顺序一致。更新和授权保留原行，重启后位置不跳。
            let tx = db.transaction()?;
            let mut entries = {
                let mut stmt = tx.prepare(&format!("{SUMMARY} ORDER BY rowid DESC"))?;
                let rows = stmt.query_map([], summary)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for entry in &mut entries {
                storage::populate(&tx, entry, false)?;
                super::catalog::reset_for_repair(&tx, entry)?;
            }
            tx.commit()?;
            Ok(entries)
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
        self.with_db(|db| {
            let tx = db.transaction()?;
            let item = current(&tx, id)?;
            tx.commit()?;
            Ok(item)
        })
    }

    /// 安装或启用前先试启动。事务内比较用户看到的 revision。失败时旧版、权限和运行中的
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
            let routes = super::profiles::MemoryRoutes::involving(&tx, id)?;
            let preserve_accounts = matches!(update, Update::Permissions { .. });
            let revision = match &update {
                Update::ModelKey(next) | Update::Permissions { next, .. } => next.to_string(),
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
                Update::Install { package, archive, importer, migration } => {
                    if let Some(target) = importer {
                        target.check_current(&tx)?;
                    }
                    if let Some(migration) = migration {
                        migration.apply(&tx, package, &revision, &ticket)?;
                    }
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
                Update::Permissions { previous, catalog, reload, .. } => {
                    // 只迁移同一份已启用的授权。服务选择、协作关系和组合仍由触发器
                    // 解除，不能把新增权限自动带进原先由用户确认的数据流。
                    check_permission_owner(&tx, id, previous)?;
                    super::catalog::save(&tx, previous, &revision, catalog, grants)?;
                    if reload {
                        if catalog.is_some() || previous.grants != grants {
                            return Err(PluginError::Conflict);
                        }
                        bindings::advance(&tx, previous, &revision, None)?;
                        super::exchange::advance(&tx, previous, &revision)?;
                        super::profiles::advance(&tx, previous, &revision, None)?;
                    }
                    if previous.grants.iter().any(|key| key == super::ACCOUNT_USE)
                        && grants.iter().any(|key| key == super::ACCOUNT_USE)
                    {
                        accounts::advance(&tx, id, &previous.revision, &revision)?;
                    }
                    // UPDATE OF grants 即使值相同也会清除组合、服务和协作选择。
                    if reload {
                        tx.execute("UPDATE plugins SET revision=?2 WHERE id=?1",params![id,revision])?
                    } else {
                        tx.execute(
                            "UPDATE plugins SET revision=?2,grants=?3 WHERE id=?1",
                            params![id, revision, permissions],
                        )?
                    }
                }
                Update::Enable { repair } => {
                    // 只修复已确认的损坏记录，不能因并发变化把健康账号重置。
                    let item = current(&tx, id)?.ok_or(PluginError::Conflict)?;
                    if item.enabled != repair || item.needs_regrant != repair {
                        return Err(PluginError::Conflict);
                    }
                    tx.execute(
                        "UPDATE plugins SET revision=?2,enabled=1,grants=?3 WHERE id=?1",
                        params![id, revision, permissions],
                    )?
                }
                Update::Disable => tx.execute(
                    "UPDATE plugins SET revision=?2,enabled=0,grants='[]' WHERE id=?1",
                    params![id, revision],
                )?,
                Update::Rollback => tx.execute(
                    "UPDATE plugins SET revision=?2,enabled=1,grants=?3,
                        digest=previous_digest, manifest=previous_manifest, archive=previous_archive,
                        previous_digest=digest, previous_manifest=manifest, previous_archive=archive
                     WHERE id=?1 AND previous_archive IS NOT NULL",
                    params![id, revision, permissions],
                )?,
                Update::Remove => tx.execute("DELETE FROM plugins WHERE id=?1", [id])?,
            };
            if count != 1 {
                return Err(PluginError::Conflict);
            }
            if !preserve_accounts {
                accounts::revoke(&tx, id)?;
            }
            let installed = read_current(&tx, id, true)?;
            if installed.as_ref().is_some_and(|p| p.enabled && p.problem.is_some()) {
                return Err(PluginError::Conflict);
            }
            let changed = routes.map(|before| before.finish(&tx)).transpose()?;
            ticket.before_commit()?;
            tx.commit()?;
            if let Some(changed) = changed {
                changed.cancel(&ticket);
            }
            if let Some(rev) = expected {
                ticket.invalidate(id, rev);
            }
            self.automations.changed();
            self.stores.changed();
            Ok(installed)
        })?;
        // 资源变更可能同步通知界面，不能在持有本机库锁时调用。
        if let Some(rev) = expected {
            self.resources.invalidate(id, rev);
        }
        self.retry_key_cleanup();
        Ok(installed)
    }

    /// 用户修改设置、清除数据或管理账号时换修订，保留其余账号。
    /// 与换包共用提交及撤销边界，不能让旧会话越过这个边界继续写入。
    pub(super) fn mutate_services(
        &self,
        id: &str,
        revision: &str,
        mut ticket: Ticket,
        apply: impl FnOnce(&Connection, &Installed) -> Result<()>,
    ) -> Result<Installed> {
        let installed = self.with_db(|db| {
            ticket.check()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let item = active_services(&tx, id, revision)?;
            let routes = super::profiles::MemoryRoutes::involving(&tx, id)?;
            apply(&tx, &item)?;
            // 改显示设置等不换库的操作会取消在途调用，但不应丢掉等待复盘的消息。
            // 在迁移账号修订前比较当前账号，避免新账号读到上一份库的会话。
            let old_account = item
                .services
                .as_ref()
                .and_then(|s| s.active_account.as_deref());
            let account_changed_at = if item
                .manifest
                .services
                .as_ref()
                .is_some_and(|s| s.accounts.is_some())
                && accounts::summary(&tx, id)?.1.as_deref() != old_account
            {
                Some(chrono::Utc::now().timestamp_millis())
            } else {
                None
            };
            let next = Uuid::new_v4().to_string();
            accounts::advance(&tx, id, revision, &next)?;
            let updated = if item.has_catalog && account_changed_at.is_some() {
                let mut grants = item.grants.clone();
                grants.retain(|g| !item.dynamic_permissions.contains(g));
                tx.execute(
                    "UPDATE plugins SET revision=?3,grants=?4 WHERE id=?1 AND revision=?2",
                    params![id, revision, next, encode(&grants)?],
                )?
            } else {
                super::catalog::advance(&tx, id, revision, &next)?;
                bindings::advance(&tx, &item, &next, account_changed_at)?;
                super::exchange::advance(&tx, &item, &next)?;
                super::profiles::advance(&tx, &item, &next, account_changed_at)?;
                tx.execute(
                    "UPDATE plugins SET revision=?3 WHERE id=?1 AND revision=?2",
                    params![id, revision, next],
                )?
            };
            if updated != 1 {
                return Err(PluginError::Conflict);
            }
            let installed = active_services(&tx, id, &next)?;
            let changed = routes.map(|before| before.finish(&tx)).transpose()?;
            ticket.before_commit()?;
            tx.commit()?;
            if let Some(changed) = changed {
                changed.cancel(&ticket);
            }
            ticket.invalidate(id, revision);
            self.automations.changed();
            self.stores.changed();
            Ok(installed)
        })?;
        self.resources.invalidate(id, revision);
        Ok(installed)
    }
}

/// 改权时只接受仍在正常使用的原包。凭据迁移前和发布时都在事务中复核，
/// 即使授权记录恰好损坏，也不能误入会撤销原账号的修复流程。
pub(super) fn check_permission_owner(
    db: &Connection,
    id: &str,
    previous: &Installed,
) -> Result<()> {
    let item = current(db, id)?.ok_or(PluginError::Conflict)?;
    if !item.enabled
        || item.problem.is_some()
        || item.needs_regrant
        || item.revision != previous.revision
        || item.digest != previous.digest
        || item.manifest != previous.manifest
        || item.grants != previous.grants
        || item.has_model_key != previous.has_model_key
    {
        return Err(PluginError::Conflict);
    }
    if !ui_archive_matches(db, &item)? {
        return Err(PluginError::Invalid(
            "本机插件包与安装记录不符，请重新导入".into(),
        ));
    }
    Ok(())
}

fn encode(value: &impl serde::Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(|_| PluginError::Storage)
}

pub(super) fn current(db: &Connection, id: &str) -> Result<Option<Installed>> {
    read_current(db, id, false)
}

/// 选择依赖时还要说明候选包停用或未授权的原因。只读声明和本地状态，
/// 不探测模型密钥或触发任何服务；调用前仍须由执行入口校验实际安装包。
pub(super) fn exchange_items(db: &Connection) -> Result<Vec<Installed>> {
    let mut stmt = db.prepare(&format!("{SUMMARY} ORDER BY id"))?;
    let mut items = Vec::new();
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        // 损坏的单条记录不能作为协作方，但不应阻止其他插件读取有效绑定。
        let Ok(mut item) = summary(row) else {
            continue;
        };
        if item
            .manifest
            .services
            .as_ref()
            .is_some_and(|s| s.has_contracts())
            || item.manifest.needs_ui_212()
        {
            storage::populate(db, &mut item, false)?;
            items.push(item);
        }
    }
    Ok(items)
}

fn read_current(db: &Connection, id: &str, reauthorizing: bool) -> Result<Option<Installed>> {
    let mut item = db
        .query_row(&format!("{SUMMARY} WHERE id=?1"), [id], summary)
        .optional()?;
    if let Some(entry) = &mut item {
        storage::populate(db, entry, reauthorizing)?;
        super::catalog::reset_for_repair(db, entry)?;
    }
    Ok(item)
}

pub(super) fn active_services(db: &Connection, id: &str, revision: &str) -> Result<Installed> {
    let item = current(db, id)?
        .filter(|item| item.revision == revision)
        .ok_or(PluginError::Conflict)?;
    if let Some(problem) = &item.problem {
        return Err(PluginError::Incompatible(problem.clone()));
    }
    if item.services.is_none() {
        return Err(PluginError::Denied("此插件未启用或未声明本机服务".into()));
    }
    Ok(item)
}

fn stored_grants(row: &Row<'_>) -> Option<Vec<String>> {
    serde_json::from_slice(row.get_ref(3).ok()?.as_bytes().ok()?).ok()
}

/// 仅在构建任务快照时检查。清单不兼容或设置损坏时，summary 和 populate
/// 都会清空可用授权；此时仍须查看同一行保存的原授权，避免跳过用户的保护。
/// 授权行本身不可读时，只能从已启用的必需权限确认，不能把可选声明当成授权。
fn check_unavailable_hooks(row: &Row<'_>, item: &Installed) -> Result<()> {
    let original = stored_grants(row);
    let grants = original
        .as_deref()
        .unwrap_or(&item.manifest.permissions.required);
    if let Some(check) = blocking_hook(grants) {
        let id = if package::identifier(&item.manifest.id) {
            item.manifest.id.as_str()
        } else {
            "标识损坏"
        };
        let repair = if item.needs_regrant {
            "重新授权"
        } else {
            "导入兼容版本"
        };
        return Err(PluginError::Denied(format!(
            "插件「{id}」的{check}不可用，已停止本次任务。请在「本机插件」中{repair}或停用该插件后重试。"
        )));
    }
    Ok(())
}

fn blocking_hook(grants: &[String]) -> Option<&'static str> {
    for event in HookEvent::ALL {
        let check = match event {
            HookEvent::UserMessage => "用户消息检查",
            HookEvent::BeforeModel => "模型请求前的检查",
            HookEvent::BeforeTool => "工具执行前的检查",
            // 只在选定组合运行的检查由 profiles::resolve 核对，不影响其他对话。
            _ => continue,
        };
        if grants
            .iter()
            .any(|key| key.strip_prefix("hook:") == Some(event.as_str()))
        {
            return Some(check);
        }
    }
    None
}

fn summary(row: &Row<'_>) -> rusqlite::Result<Installed> {
    let id: String = row.get(0)?;
    let enabled: bool = row.get(2)?;
    // 先取原始字节再解码，损坏的 UTF-8 与损坏的 JSON 同样只影响本条记录。
    let field = |index: usize| row.get_ref(index).ok().and_then(|v| v.as_bytes().ok());
    let grants = stored_grants(row);
    let manifest = serde_json::from_slice::<Manifest>(field(4).unwrap_or_default());
    let previous = field(6)
        .and_then(|text| serde_json::from_slice::<Manifest>(text).ok())
        .filter(|m| m.id == id);
    let (manifest, dynamic_permissions, has_catalog) = manifest
        .ok()
        .filter(|m| m.id == id)
        .and_then(|base| super::catalog::restore(base, field(8)).ok())
        .unwrap_or_else(|| (unavailable(id), vec![], false));
    let status = if manifest.format_version == 0 {
        Err(PluginError::Invalid(
            "本机插件清单无法读取，请重新导入或回退".into(),
        ))
    } else {
        manifest.check()
    };
    let needs_regrant = status.is_ok()
        && enabled
        && grants.as_ref().is_none_or(|keys| {
            manifest.check_grants(keys).is_err()
                || (has_catalog && !keys.iter().any(|k| k == super::CATALOG_PUBLISH))
        });
    let problem = if needs_regrant {
        Some("本机授权记录无效，请重新授权".into())
    } else {
        status.err().map(|e| e.to_string())
    };
    Ok(Installed {
        manifest,
        has_catalog,
        dynamic_permissions,
        services: None,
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
        runtime_features: Vec::new(),
        imported: None,
        platforms: vec![],
        permissions: Permissions {
            required: vec![],
            optional: vec![],
        },
        actions: vec![],
        model_provider: None,
        services: None,
        ui: vec![],
        buffer_bytes: 0,
        module_sha256: String::new(),
    }
}
