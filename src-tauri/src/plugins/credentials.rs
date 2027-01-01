//! 插件模型密钥绑定本机授权修订。密钥链与 SQLite 无法共用一个事务，
//! 所以先写新槽，确认修订后再切换；提交失败不能破坏旧槽。
use uuid::Uuid;
use zeroize::Zeroizing;

#[cfg(not(test))]
use crate::config::keychain as vault;
use crate::config::keychain::SecretSlot;

use super::execution::Ticket;
use super::manager::blocking;
use super::registry::{check_permission_owner, Registry, Update};
use super::{Installed, ModelAuth, PluginError, PluginManager, Result, MODEL_PROVIDER};

fn slot(revision: &str) -> Result<SecretSlot> {
    Uuid::parse_str(revision)
        .ok()
        .filter(|id| id.to_string() == revision)
        .map(SecretSlot::PluginModelKey)
        .ok_or(PluginError::Conflict)
}

fn validate_key(key: &str) -> Result<()> {
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(PluginError::Invalid(
            "请只填写密钥本身，不要包含空格、换行或 Bearer 前缀".into(),
        ));
    }
    Ok(())
}

/// 系统明确报告不存在时才能视为没有密钥。锁定、读失败和内容无效不能当成空值。
fn read_model_key(revision: &str) -> Result<Option<Zeroizing<String>>> {
    let key = vault::get(&slot(revision)?)
        .map_err(|_| PluginError::Runtime("无法读取本机模型插件密钥，请检查系统密钥链".into()))?
        .map(Zeroizing::new);
    if let Some(value) = &key {
        validate_key(value)?;
    }
    Ok(key)
}

/// 仅供宿主模型传输层使用。调用方持有此修订的授权会话，取消时丢弃请求。
pub(crate) fn model_key(revision: &str) -> Result<Zeroizing<String>> {
    read_model_key(revision)?.ok_or_else(|| {
        PluginError::Denied("请先在「本机插件」中打开此插件的管理页，设置模型密钥".into())
    })
}

impl Installed {
    fn uses_model_key(&self) -> bool {
        self.enabled
            && self.problem.is_none()
            && self.grants.iter().any(|grant| grant == MODEL_PROVIDER)
            && self
                .manifest
                .model_provider
                .as_ref()
                .is_some_and(|model| model.auth == ModelAuth::Bearer)
    }

    pub(super) fn check_key_access(&self) -> Result<()> {
        if !self.uses_model_key() {
            return Err(PluginError::Denied(
                "仅已启用并获授权的 Bearer 模型插件可以设置密钥".into(),
            ));
        }
        Ok(())
    }

    /// 只在给用户展示列表或覆盖预览时探测，不阻塞每次插件调用。
    pub(super) fn probe_model_key(&mut self) {
        // 从未设置或刚清除时没有登记，不应因系统密钥链锁定而误报。
        let status = if self.has_model_key && self.uses_model_key() {
            slot(&self.revision)
                .ok()
                .and_then(|key| vault::has(&key).ok())
        } else {
            Some(false)
        };
        self.has_model_key = status.unwrap_or(false);
        self.model_key_unavailable = status.is_none();
    }
}

impl PluginManager {
    pub(crate) async fn set_model_key(
        &self,
        id: String,
        revision: String,
        key: Option<String>,
    ) -> Result<Installed> {
        let key = key.map(Zeroizing::new);
        let ticket = self.execution.start(Uuid::new_v4().to_string(), None)?;
        let db = self.registry.clone();
        blocking(move || {
            db.with_credential_write(|| {
                // 并发提交同一个管理页时，等前一个写完再检查修订，避免重复读包和写槽。
                ticket.check()?;
                let current = db
                    .current(&id)?
                    .filter(|item| item.revision == revision)
                    .ok_or(PluginError::Conflict)?;
                current.check_key_access()?;
                let next = Uuid::new_v4();
                // 清除无需能读取旧密钥，也无需旧包仍然完好。
                if let Some(value) = &key {
                    validate_key(value)?;
                    db.package(&id, &revision, false)?;
                }
                ticket.check()?;
                if let Some(value) = &key {
                    db.prepare_key(next, value)?;
                }
                db.publish(&id, Some(&revision), Update::ModelKey(next), &[], ticket)?
                    .ok_or(PluginError::Storage)
            })
        })
        .await
    }
}

impl Registry {
    /// 账号凭据有独立的随机槽，改权只需在事务内迁移账号行。旧式 Bearer 密钥
    /// 按安装修订寻址，旧客户端也按修订清理。沿用设置密钥时的写锁和失败回收，
    /// 不把旧槽转给新修订，不在持有数据库锁时访问系统密钥链。
    pub(super) fn save_permissions(
        &self,
        item: &Installed,
        grants: &[String],
        reload: bool,
        ticket: Ticket,
    ) -> Result<Option<Installed>> {
        ticket.check()?;
        item.manifest.check_grants(grants)?;
        let id = &item.manifest.id;
        let next = Uuid::new_v4();
        let publish = |ticket| {
            self.publish(
                id,
                Some(&item.revision),
                Update::Permissions {
                    previous: item,
                    next,
                    catalog: None,
                    reload,
                },
                grants,
                ticket,
            )
        };
        if !item.has_model_key {
            return publish(ticket);
        }
        item.check_key_access()?;
        self.with_credential_write(|| {
            ticket.check()?;
            // 等锁时可能有人更新过密钥。只读取仍有归属的原槽，提交时还要复核。
            self.with_db(|db| {
                let tx = db.transaction()?;
                check_permission_owner(&tx, id, item)?;
                tx.commit()?;
                Ok(())
            })?;
            ticket.check()?;
            // 登记仍在、系统已明确缺槽时，允许撤权但不创建空密钥。旧登记仅在
            // 成功切换修订后才由现有回收流程处理，失败仍保有原修订的归属。
            if let Some(key) = read_model_key(&item.revision)? {
                ticket.check()?;
                self.prepare_key(next, &key)?;
            }
            publish(ticket)
        })
    }

    /// 在写入系统凭据前先记下随机槽位。即使保存中途进程退出，下次打开列表
    /// 也能清理没发布的槽位；已发布的修订不在清理范围内。
    fn prepare_key(&self, next: Uuid, key: &str) -> Result<()> {
        self.with_db(|db| {
            db.execute(
                "INSERT INTO model_key_slots VALUES (?1)",
                [next.to_string()],
            )?;
            Ok(())
        })?;
        if vault::set(&SecretSlot::PluginModelKey(next), key).is_err() {
            return Err(PluginError::Runtime(
                "无法保存模型插件密钥，请检查系统密钥链后重试".into(),
            ));
        }
        Ok(())
    }

    /// 在数据库提交并撤销旧会话之后清理。系统暂时不可用时保留待清理的
    /// 修订号，绝不把已提交的停用、卸载或换包误报成失败。
    fn retire_key(&self, revision: &str) {
        let unused = self.with_db(|db| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM model_key_slots WHERE revision=?1
                 AND NOT EXISTS(SELECT 1 FROM plugins WHERE revision=?1))",
                [revision],
                |row| row.get::<_, bool>(0),
            )?)
        });
        if !matches!(unused, Ok(true)) {
            return;
        }
        if slot(revision).is_ok_and(|key| vault::delete(&key).is_ok()) {
            let _ = self.with_db(|db| {
                db.execute("DELETE FROM model_key_slots WHERE revision=?1", [revision])?;
                Ok(())
            });
        }
    }

    pub(super) fn cleanup_model_keys_locked(&self) {
        let stale = self.with_db(|db| {
            let mut stmt = db.prepare(
                "SELECT revision FROM model_key_slots EXCEPT SELECT revision FROM plugins",
            )?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        });
        if let Ok(revisions) = stale {
            for revision in revisions {
                self.retire_key(&revision);
            }
        }
    }
}

// 所有插件测试（含阻塞线程、模拟 IPC、模型请求）均使用内存假密钥链。
// 键是随机修订，测试并行执行时不会互相覆盖。
#[cfg(test)]
pub(super) mod vault {
    use super::{SecretSlot, Zeroizing};
    use parking_lot::Mutex;
    use std::collections::{HashMap, HashSet};
    use std::sync::LazyLock;

    static KEYS: LazyLock<Mutex<HashMap<SecretSlot, Zeroizing<String>>>> =
        LazyLock::new(Mutex::default);
    static FAIL_READ: LazyLock<Mutex<HashSet<SecretSlot>>> = LazyLock::new(Mutex::default);
    static FAIL_DELETE: LazyLock<Mutex<HashSet<SecretSlot>>> = LazyLock::new(Mutex::default);
    pub const FAIL_WRITE: &str = "test-write-failure";

    pub fn get(slot: &SecretSlot) -> Result<Option<String>, ()> {
        if FAIL_READ.lock().remove(slot) {
            return Err(());
        }
        Ok(KEYS.lock().get(slot).map(|key| key.as_str().to_owned()))
    }

    pub fn has(slot: &SecretSlot) -> Result<bool, ()> {
        get(slot).map(|value| value.map(Zeroizing::new).is_some())
    }

    pub fn fail_next_read(slot: SecretSlot) {
        FAIL_READ.lock().insert(slot);
    }

    pub fn set(slot: &SecretSlot, key: &str) -> Result<(), ()> {
        if key == FAIL_WRITE {
            return Err(());
        }
        KEYS.lock()
            .insert(slot.clone(), Zeroizing::new(key.to_owned()));
        Ok(())
    }

    pub fn fail_next_delete(slot: SecretSlot) {
        FAIL_DELETE.lock().insert(slot);
    }

    pub fn delete(slot: &SecretSlot) -> Result<(), ()> {
        if FAIL_DELETE.lock().remove(slot) {
            return Err(());
        }
        KEYS.lock().remove(slot);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::tests::{bundle_with, ECHO};
    use crate::plugins::Change;
    use serde_json::json;

    const ID: &str = "test.model-key";
    const SECRET: &str = "synthetic-test-secret-never-serialize";

    async fn install(manager: &PluginManager, version: &str, auth: &str) -> Installed {
        let bytes = bundle_with(ID, version, ECHO, |manifest| {
            manifest["api"] = json!("^2.1");
            manifest["modelProvider"] = json!({
                "endpoint":"https://example.invalid/test", "auth":auth,
                "modelsOp":2, "requestOp":3, "eventOp":4
            });
            manifest["permissions"]["required"] = json!([MODEL_PROVIDER]);
        });
        let preview = manager
            .inspect(async { Ok(bytes.clone()) }, "inspect".into())
            .await
            .unwrap();
        if let Some(old) = &preview.current {
            assert_eq!(old.has_model_key, model_key(&old.revision).is_ok());
        }
        manager
            .install(
                async { Ok(bytes) },
                preview.digest,
                preview.current.map(|current| current.revision),
                vec![MODEL_PROVIDER.into()],
                "install".into(),
            )
            .await
            .unwrap()
    }

    async fn set(
        manager: &PluginManager,
        item: &Installed,
        key: Option<&str>,
    ) -> Result<Installed> {
        manager
            .set_model_key(ID.into(), item.revision.clone(), key.map(str::to_owned))
            .await
    }

    async fn change(manager: &PluginManager, item: &Installed, op: Change) -> Option<Installed> {
        let grants = match op {
            Change::Enable | Change::Rollback | Change::Permissions => vec![MODEL_PROVIDER.into()],
            Change::Remove | Change::Disable => vec![],
        };
        manager
            .change(
                ID.into(),
                item.revision.clone(),
                op,
                grants,
                "change".into(),
            )
            .await
            .unwrap()
    }

    fn slots(manager: &PluginManager) -> usize {
        manager
            .registry
            .with_db(|db| {
                Ok(db.query_row("SELECT COUNT(*) FROM model_key_slots", [], |r| r.get(0))?)
            })
            .unwrap()
    }

    #[tokio::test]
    async fn changing_credentials_revokes_an_in_flight_session_and_never_echoes_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let m = PluginManager::new(dir.path());
        let item = install(&m, "1.0.0", "bearer").await;
        assert!(!item.has_model_key);
        let first = set(&m, &item, Some(SECRET)).await.unwrap();
        assert_ne!(first.revision, item.revision);
        assert!(first.has_model_key);
        assert_eq!(model_key(&first.revision).unwrap().as_str(), SECRET);
        assert!(m.list().await.unwrap()[0].has_model_key);
        let encoded = serde_json::to_string(&first).unwrap();
        assert!(!encoded.contains(SECRET));
        let file = crate::data::DataSourceId::PluginRegistry.path(dir.path());
        assert!(!std::fs::read(file)
            .unwrap()
            .windows(SECRET.len())
            .any(|w| w == SECRET.as_bytes()));
        let mut session = m.start_model(ID, Some(&first.revision)).await.unwrap();
        let cancelled = session.cancel_receiver();
        let replaced = set(&m, &first, Some("second")).await.unwrap();
        assert!(*cancelled.borrow());
        assert!(session.models().await.is_err());
        assert!(model_key(&first.revision).is_err());
        assert_eq!(model_key(&replaced.revision).unwrap().as_str(), "second");
        assert!(matches!(
            set(&m, &first, None).await,
            Err(PluginError::Conflict)
        ));
        let cleared = set(&m, &replaced, None).await.unwrap();
        assert!(!cleared.has_model_key);
        assert!(model_key(&replaced.revision).is_err());
        assert!(model_key(&cleared.revision).is_err());
        assert_eq!(slots(&m), 0);
    }

    #[tokio::test]
    async fn unreadable_key_is_distinct_from_missing_and_can_be_retried_or_revoked() {
        let dir = tempfile::tempdir().unwrap();
        let m = PluginManager::new(dir.path());
        let item = install(&m, "1.0.0", "bearer").await;
        let empty = slot(&item.revision).unwrap();
        vault::fail_next_read(empty.clone());
        let fresh = m.list().await.unwrap().remove(0);
        assert!(!fresh.has_model_key && !fresh.model_key_unavailable);
        assert!(vault::has(&empty).is_err(), "未登记的槽位不访问密钥链");

        let saved = set(&m, &item, Some(SECRET)).await.unwrap();
        let old = slot(&saved.revision).unwrap();
        vault::fail_next_read(old.clone());
        let locked = m.list().await.unwrap().remove(0);
        assert!(locked.enabled && locked.problem.is_none());
        assert!(!locked.has_model_key && locked.model_key_unavailable);
        let json = serde_json::to_value(&locked).unwrap();
        assert_eq!(json["modelKeyUnavailable"], true);
        assert!(!json.to_string().contains(SECRET));
        vault::fail_next_read(old.clone());
        let preview = m.registry.inspect_current(ID).unwrap().unwrap();
        assert!(preview.model_key_unavailable);
        vault::fail_next_read(old.clone());
        assert!(matches!(
            model_key(&saved.revision),
            Err(PluginError::Runtime(_))
        ));
        let recovered = m.list().await.unwrap().remove(0);
        assert_eq!(recovered.revision, saved.revision);
        assert!(recovered.has_model_key && !recovered.model_key_unavailable);

        // 读取和物理删除均失败时，清除操作仍先撤销旧修订，恢复后再清理槽位。
        vault::fail_next_read(old.clone());
        let locked = m.list().await.unwrap().remove(0);
        vault::fail_next_delete(old.clone());
        let cleared = set(&m, &locked, None).await.unwrap();
        assert!(!cleared.has_model_key && !cleared.model_key_unavailable);
        assert_ne!(cleared.revision, saved.revision);
        assert!(matches!(
            m.start_model(ID, Some(&saved.revision)).await,
            Err(PluginError::Conflict)
        ));
        let refreshed = m.list().await.unwrap().remove(0);
        assert!(!refreshed.has_model_key && !refreshed.model_key_unavailable);
        assert!(!vault::has(&old).unwrap());
    }

    #[tokio::test]
    async fn permission_edits_allow_revocation_when_the_registered_bearer_slot_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let m = PluginManager::new(dir.path());
        let base = install(&m, "1.0.0", "bearer").await;
        let granted = m
            .change(
                ID.into(),
                base.revision,
                Change::Permissions,
                vec![MODEL_PROVIDER.into(), "host.info".into()],
                "grant".into(),
            )
            .await
            .unwrap()
            .unwrap();
        let saved = set(&m, &granted, Some(SECRET)).await.unwrap();
        let old = slot(&saved.revision).unwrap();
        vault::delete(&old).unwrap();
        let visible = m.list().await.unwrap().remove(0);
        assert!(!visible.has_model_key && !visible.model_key_unavailable);
        assert_eq!(slots(&m), 1);

        // 列表探测不能替代持锁后的确认。此次读取若失败，必须保留旧登记与授权。
        vault::fail_next_read(old);
        let revoke = || {
            m.change(
                ID.into(),
                visible.revision.clone(),
                Change::Permissions,
                vec![MODEL_PROVIDER.into()],
                "revoke".into(),
            )
        };
        assert!(matches!(revoke().await, Err(PluginError::Runtime(_))));
        let unchanged = m.list().await.unwrap().remove(0);
        assert_eq!(unchanged.revision, saved.revision);
        assert_eq!(unchanged.grants, saved.grants);
        assert_eq!(slots(&m), 1);

        let edited = revoke().await.unwrap().unwrap();
        assert_ne!(edited.revision, saved.revision);
        assert_eq!(edited.grants, [MODEL_PROVIDER]);
        assert!(!edited.has_model_key && !edited.model_key_unavailable);
        assert_eq!(slots(&m), 0);
        assert!(matches!(
            model_key(&edited.revision),
            Err(PluginError::Denied(_))
        ));
        let current = set(&m, &edited, Some(SECRET)).await.unwrap();
        assert!(current.has_model_key);
        change(&m, &current, Change::Remove).await;
    }

    #[tokio::test]
    async fn permission_edits_keep_the_bearer_key_in_the_new_revision_only() {
        let dir = tempfile::tempdir().unwrap();
        let m = PluginManager::new(dir.path());
        let base = install(&m, "1.0.0", "bearer").await;
        let saved = set(&m, &base, Some(SECRET)).await.unwrap();
        let mut running = m.start_model(ID, Some(&saved.revision)).await.unwrap();
        let cancelled = running.cancel_receiver();
        let update = || {
            m.change(
                ID.into(),
                saved.revision.clone(),
                Change::Permissions,
                vec![MODEL_PROVIDER.into(), "host.info".into()],
                Uuid::new_v4().to_string(),
            )
        };
        // 系统密钥链临时不可用或新槽已写入、数据库提交失败，均不得清掉原密钥。
        vault::fail_next_read(slot(&saved.revision).unwrap());
        assert!(matches!(update().await, Err(PluginError::Runtime(_))));
        m.registry
            .with_db(|db| {
                db.execute_batch(
                    "CREATE TRIGGER fail_permissions BEFORE UPDATE ON plugins
                BEGIN SELECT RAISE(ABORT,'test'); END;",
                )?;
                Ok(())
            })
            .unwrap();
        assert!(matches!(update().await, Err(PluginError::Storage)));
        assert!(!*cancelled.borrow());
        assert_eq!(m.list().await.unwrap()[0].revision, saved.revision);
        assert_eq!(model_key(&saved.revision).unwrap().as_str(), SECRET);
        assert_eq!(slots(&m), 1);
        m.registry
            .with_db(|db| {
                db.execute_batch("DROP TRIGGER fail_permissions;")?;
                Ok(())
            })
            .unwrap();

        let edited = update().await.unwrap().unwrap();
        assert!(*cancelled.borrow());
        assert!(running.models().await.is_err());
        assert!(edited.has_model_key);
        assert_eq!(edited.grants, [MODEL_PROVIDER, "host.info"]);
        assert_ne!(edited.revision, saved.revision);
        assert!(model_key(&saved.revision).is_err());
        assert_eq!(model_key(&edited.revision).unwrap().as_str(), SECRET);
        assert_eq!(slots(&m), 1);
        assert!(matches!(update().await, Err(PluginError::Conflict)));
        assert!(!serde_json::to_string(&edited).unwrap().contains(SECRET));
        drop((running, m));
        let m = PluginManager::new(dir.path());
        let reopened = m.list().await.unwrap().remove(0);
        assert!(reopened.has_model_key);
        let legacy = change(&m, &reopened, Change::Enable).await.unwrap();
        assert_eq!(model_key(&legacy.revision).unwrap().as_str(), SECRET);
        assert!(model_key(&edited.revision).is_err());
        change(&m, &legacy, Change::Disable).await;
        assert!(model_key(&legacy.revision).is_err());
        assert_eq!(slots(&m), 0);
    }

    #[tokio::test]
    async fn permission_edits_verify_the_archive_before_reading_any_registered_bearer_key() {
        let dir = tempfile::tempdir().unwrap();
        let m = PluginManager::new(dir.path());
        let base = install(&m, "1.0.0", "bearer").await;
        let saved = set(&m, &base, Some(SECRET)).await.unwrap();
        m.registry
            .with_db(|db| {
                db.execute("UPDATE plugins SET archive=X'00' WHERE id=?1", [ID])?;
                Ok(())
            })
            .unwrap();
        vault::fail_next_read(slot(&saved.revision).unwrap());
        let result = m
            .change(
                ID.into(),
                saved.revision.clone(),
                Change::Permissions,
                vec![MODEL_PROVIDER.into(), "host.info".into()],
                "grant".into(),
            )
            .await;
        assert!(matches!(result, Err(PluginError::Invalid(_))));
        assert!(matches!(
            model_key(&saved.revision),
            Err(PluginError::Runtime(_))
        ));
        assert_eq!(model_key(&saved.revision).unwrap().as_str(), SECRET);
        assert_eq!(slots(&m), 1);
        change(&m, &saved, Change::Remove).await;
    }

    fn credential_lock_busy<T>(result: &Result<T>) -> bool {
        matches!(result, Err(PluginError::Runtime(reason))
            if reason == "另一进程正在更新插件凭据，请稍后重试")
    }

    #[tokio::test]
    async fn busy_credential_lock_preserves_revision_permissions_and_key_until_retry() {
        let dir = tempfile::tempdir().unwrap();
        let owner = PluginManager::new(dir.path());
        let other = PluginManager::new(dir.path());
        let base = install(&owner, "1.0.0", "bearer").await;
        let saved = set(&owner, &base, Some(SECRET)).await.unwrap();
        let current = other.registry.current(ID).unwrap().unwrap();
        let grants = vec![MODEL_PROVIDER.to_owned(), "host.info".to_owned()];
        {
            // 两个独立连接共用临时锁文件。持锁到另一个连接明确拒绝写入，不猜时序。
            let _lock = owner.registry.lock_credentials().unwrap();
            let ticket = other.execution.start("busy".into(), None).unwrap();
            let result = other
                .registry
                .save_permissions(&current, &grants, false, ticket);
            assert!(credential_lock_busy(&result), "{:?}", result.err());
            let unchanged = owner.registry.current(ID).unwrap().unwrap();
            assert_eq!(unchanged.revision, saved.revision);
            assert_eq!(unchanged.grants, saved.grants);
            assert_eq!(slots(&owner), 1);
            assert_eq!(model_key(&saved.revision).unwrap().as_str(), SECRET);
        }
        let changed = set(&owner, &saved, Some("new-key")).await.unwrap();
        let stale = other
            .change(
                ID.into(),
                current.revision,
                Change::Permissions,
                grants,
                "retry".into(),
            )
            .await;
        assert!(matches!(stale, Err(PluginError::Conflict)));
        assert_eq!(slots(&owner), 1);
        assert_eq!(model_key(&changed.revision).unwrap().as_str(), "new-key");
        assert!(model_key(&saved.revision).is_err());
        change(&owner, &changed, Change::Remove).await;
    }

    #[tokio::test]
    async fn permission_edits_cannot_overwrite_a_competing_bearer_key_change() {
        let dir = tempfile::tempdir().unwrap();
        let m = PluginManager::new(dir.path());
        let other = PluginManager::new(dir.path());
        let base = install(&m, "1.0.0", "bearer").await;
        let saved = set(&m, &base, Some(SECRET)).await.unwrap();
        // 两个窗口均已打开管理页，并且看到同一修订。
        let snapshot = other.registry.current(ID).unwrap().unwrap();
        assert_eq!(snapshot.revision, saved.revision);
        let edit_permissions = || {
            m.change(
                ID.into(),
                saved.revision.clone(),
                Change::Permissions,
                vec![MODEL_PROVIDER.into(), "host.info".into()],
                "grant".into(),
            )
        };
        let replace_key = || set(&other, &snapshot, Some("new-key"));
        let (mut edit, mut set_key) = tokio::join!(edit_permissions(), replace_key());
        assert_ne!(
            edit.is_ok(),
            set_key.is_ok(),
            "首次竞争必须只有一方成功，改权 {:?}，改密钥 {:?}",
            edit.as_ref().err(),
            set_key.as_ref().err()
        );
        // 重试也可能触发待清理槽的回收，必须在此之前核对首次提交的实际结果。
        assert_eq!(slots(&m), 1);
        assert_eq!(vault::has(&slot(&saved.revision).unwrap()), Ok(false));
        // 慢盘上竞争者可能在拿到文件锁前已收到“稍后重试”。必须恰好一个提交成功。
        // 仅这种明确的锁超时允许模拟重试，仍提交原修订，且必须得到 Conflict。
        if set_key.is_ok() && credential_lock_busy(&edit) {
            eprintln!("改权等待凭据写锁超时，复核原修订");
            edit = edit_permissions().await;
        } else if matches!(edit, Ok(Some(_))) && credential_lock_busy(&set_key) {
            eprintln!("改密钥等待凭据写锁超时，复核原修订");
            set_key = replace_key().await;
        }
        let (winner, expected) = match (edit, set_key) {
            (Ok(Some(item)), Err(PluginError::Conflict)) => {
                assert_eq!(item.grants, [MODEL_PROVIDER, "host.info"]);
                (item, SECRET)
            }
            (Err(PluginError::Conflict), Ok(item)) => {
                assert_eq!(item.grants, saved.grants);
                (item, "new-key")
            }
            (edit, key) => panic!(
                "只能有一项操作更新原修订，改权 {:?}，改密钥 {:?}",
                edit.map(|item| item.is_some()),
                key.map(|_| ())
            ),
        };
        for registry in [&m.registry, &other.registry] {
            let actual = registry.current(ID).unwrap().unwrap();
            assert_eq!(actual.revision, winner.revision);
            assert_eq!(actual.grants, winner.grants);
            assert!(actual.has_model_key);
        }
        assert_eq!(slots(&m), 1);
        assert_eq!(model_key(&winner.revision).unwrap().as_str(), expected);
        assert!(model_key(&saved.revision).is_err());
        change(&other, &winner, Change::Remove).await;
    }

    #[tokio::test]
    async fn replacing_or_disabling_a_package_never_reuses_a_previous_key() {
        let dir = tempfile::tempdir().unwrap();
        let m = PluginManager::new(dir.path());
        let item = install(&m, "1.0.0", "bearer").await;
        let first = set(&m, &item, Some(SECRET)).await.unwrap();
        let mut current = install(&m, "2.0.0", "bearer").await;
        assert!(model_key(&first.revision).is_err());
        for action in [Change::Rollback, Change::Disable, Change::Remove] {
            assert!(!current.has_model_key);
            let keyed = set(&m, &current, Some(SECRET)).await.unwrap();
            let next = change(&m, &keyed, action).await;
            assert!(model_key(&keyed.revision).is_err());
            assert_eq!(slots(&m), 0);
            let Some(new) = next else {
                assert_eq!(action, Change::Remove);
                break;
            };
            assert!(!new.has_model_key);
            current = if action == Change::Disable {
                assert!(matches!(
                    set(&m, &new, Some(SECRET)).await,
                    Err(PluginError::Denied(_))
                ));
                change(&m, &new, Change::Enable).await.unwrap()
            } else {
                new
            };
        }
        let no_auth = install(&m, "3.0.0", "none").await;
        assert!(matches!(
            set(&m, &no_auth, Some(SECRET)).await,
            Err(PluginError::Denied(_))
        ));
        assert_eq!(slots(&m), 0);
    }

    #[tokio::test]
    async fn failed_keychain_and_database_writes_leave_previous_revision_usable() {
        let dir = tempfile::tempdir().unwrap();
        let m = PluginManager::new(dir.path());
        let item = install(&m, "1.0.0", "bearer").await;
        let saved = set(&m, &item, Some(SECRET)).await.unwrap();
        for bad in [
            "",
            "token\r\nX-Other: injected",
            "Bearer key",
            vault::FAIL_WRITE,
        ] {
            let err = set(&m, &saved, Some(bad)).await.unwrap_err();
            assert!(!err.to_string().contains(vault::FAIL_WRITE));
            assert_eq!(slots(&m), 1);
        }
        m.registry
            .with_db(|db| {
                db.execute_batch(
                    "CREATE TRIGGER fail_key BEFORE UPDATE ON plugins
                              BEGIN SELECT RAISE(ABORT,'test'); END;",
                )?;
                Ok(())
            })
            .unwrap();
        for key in [None, Some("new")] {
            assert!(matches!(
                set(&m, &saved, key).await,
                Err(PluginError::Storage)
            ));
            assert_eq!(slots(&m), 1);
        }
        drop(m);
        let m = PluginManager::new(dir.path());
        let restored = m.list().await.unwrap().remove(0);
        assert_eq!(restored.revision, saved.revision);
        assert!(restored.has_model_key);
        assert_eq!(model_key(&restored.revision).unwrap().as_str(), SECRET);
        change(&m, &restored, Change::Remove).await;
        assert_eq!(slots(&m), 0);
    }

    #[tokio::test]
    async fn failed_physical_delete_cannot_authorize_the_old_revision_and_is_retried() {
        let dir = tempfile::tempdir().unwrap();
        let m = PluginManager::new(dir.path());
        let item = install(&m, "1.0.0", "bearer").await;
        let saved = set(&m, &item, Some(SECRET)).await.unwrap();
        let old = slot(&saved.revision).unwrap();
        vault::fail_next_delete(old.clone());
        let cleared = set(&m, &saved, None).await.unwrap();
        assert!(!cleared.has_model_key);
        assert!(vault::has(&old).unwrap());
        assert!(matches!(
            m.start_model(ID, Some(&saved.revision)).await,
            Err(PluginError::Conflict)
        ));
        assert!(model_key(&cleared.revision).is_err());
        assert_eq!(slots(&m), 1);
        assert!(!m.list().await.unwrap()[0].has_model_key);
        assert!(!vault::has(&old).unwrap());
        assert_eq!(slots(&m), 0);
    }

    #[tokio::test]
    async fn competing_saves_publish_only_one_slot_and_cleanup_skips_an_unfinished_save() {
        let dir = tempfile::tempdir().unwrap();
        let m = PluginManager::new(dir.path());
        let item = install(&m, "1.0.0", "bearer").await;
        let (a, b) = tokio::join!(
            set(&m, &item, Some("first")),
            set(&m, &item, Some("second"))
        );
        let (current, expected) = match (a, b) {
            (Ok(winner), Err(PluginError::Conflict)) => (winner, "first"),
            (Err(PluginError::Conflict), Ok(winner)) => (winner, "second"),
            other => panic!("unexpected save result {other:?}"),
        };
        assert_eq!(slots(&m), 1);
        let abandoned = Uuid::new_v4();
        {
            let _guard = m.registry.lock_credentials().unwrap();
            m.registry.prepare_key(abandoned, "unpublished").unwrap();
            m.registry.retry_key_cleanup();
            assert_eq!(slots(&m), 2);
            let other = PluginManager::new(dir.path());
            assert_eq!(other.registry.list().unwrap().len(), 1);
            assert_eq!(slots(&other), 2);
            assert_eq!(
                model_key(&abandoned.to_string()).unwrap().as_str(),
                "unpublished"
            );
        }
        // 模拟进程在新槽写好、修订尚未切换时退出。
        drop(m);
        let m = PluginManager::new(dir.path());
        let item = m.list().await.unwrap().remove(0);
        assert_eq!(slots(&m), 1);
        assert!(model_key(&abandoned.to_string()).is_err());
        assert_eq!(model_key(&current.revision).unwrap().as_str(), expected);
        change(&m, &item, Change::Remove).await;
    }
}
