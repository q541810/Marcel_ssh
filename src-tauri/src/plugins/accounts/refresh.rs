//! 每个账号一次只允许一个刷新。网络期间不持有 SQLite、密钥链或同步锁。
//! 刷新令牌归属于独立的账号，原业务请求则严格绑定启动时的修订与所选账号。
use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use tokio::sync::OwnedMutexGuard;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    account_spec, login_required, AsyncMutex, PluginError, Refreshes, Registry, Result, Tokens,
};
use crate::plugins::{manager::blocking, oauth, package::OAuthSpec, registry, Installed};

impl Refreshes {
    async fn enter(&self, account_id: &str) -> OwnedMutexGuard<()> {
        let lane = {
            let mut lanes = self.0.lock();
            lanes.retain(|_, weak| weak.strong_count() != 0);
            let weak = lanes.entry(account_id.to_owned()).or_default();
            weak.upgrade().unwrap_or_else(|| {
                let lane = Arc::new(AsyncMutex::new(()));
                *weak = Arc::downgrade(&lane);
                lane
            })
        };
        lane.lock_owned().await
    }
}

#[derive(Clone)]
struct Scope {
    id: String,
    revision: String,
    account_id: String,
}

#[derive(Clone, Default, PartialEq)]
struct Record {
    access: Option<String>,
    refresh: Option<String>,
    expires_at: Option<i64>,
}

struct Rotation {
    owner: String,
    record: Record,
    provider: OAuthSpec,
    digest: String,
    grants: Vec<String>,
}

enum Credential {
    Ready(Zeroizing<String>),
    Expired(Box<Rotation>, Zeroizing<String>),
}

impl Scope {
    fn new(id: &str, revision: &str, account_id: &str) -> Self {
        Self {
            id: id.into(),
            revision: revision.into(),
            account_id: account_id.into(),
        }
    }

    fn selected(&self, item: &Installed) -> bool {
        item.revision == self.revision
            && item
                .services
                .as_ref()
                .and_then(|s| s.active_account.as_deref())
                == Some(self.account_id.as_str())
    }

    fn lookup(&self, db: &Connection, rotation: Option<&Rotation>) -> Result<(Installed, Record)> {
        let item = registry::current(db, &self.id)?
            .filter(|p| p.enabled && p.problem.is_none())
            .ok_or(PluginError::Conflict)?;
        let spec = account_spec(&item)?;
        // 只有已发出的轮换可在切换账号、改设置或调整可选权限后结算。account_spec
        // 已核对必需的账号权限；重登、换包、停用或修复都会移除旧账号行。相同
        // 修订内的授权变化不合法。修订已变时仅保存轮换结果，不交给旧业务请求。
        if let Some(origin) = rotation {
            if item.digest != origin.digest
                || (item.revision == self.revision && item.grants != origin.grants)
                || spec.oauth.as_ref() != Some(&origin.provider)
            {
                return Err(PluginError::Conflict);
            }
        } else if !self.selected(&item) {
            return Err(PluginError::Conflict);
        }
        let record = db
            .query_row(
                "SELECT access_slot,refresh_slot,expires_at FROM plugin_accounts
             WHERE plugin_id=?1 AND revision=?2 AND account_id=?3",
                params![self.id, item.revision, self.account_id],
                |row| {
                    Ok(Record {
                        access: row.get(0)?,
                        refresh: row.get(1)?,
                        expires_at: row.get(2)?,
                    })
                },
            )
            .optional()?
            .ok_or(PluginError::Conflict)?;
        Ok((item, record))
    }

    fn current(&self, db: &Connection) -> Result<Record> {
        self.lookup(db, None).map(|(_, record)| record)
    }

    // 另一个进程不共享本机异步锁。发现令牌地址后、真正交换前，只有仍选中
    // 原账号且持有当前槽位的请求能取得这一行。网络请求本身不占数据库锁。
    fn claim(&self, registry: &Registry, expected: &Record, owner: &str) -> Result<()> {
        registry.with_db(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            self.confirm(&tx, expected, None)?;
            // 交换请求最长 30 秒，额外预留 30 秒保存凭据。进程中途退出后可接管。
            let changed = tx.execute(
                "INSERT INTO plugin_account_refresh(account_id, owner, expires_at)
                 VALUES (?1, ?2, unixepoch()+60)
                 ON CONFLICT(account_id) DO UPDATE SET
                   owner=excluded.owner, expires_at=excluded.expires_at
                 WHERE plugin_account_refresh.expires_at<=unixepoch()",
                params![self.account_id, owner],
            )?;
            if changed == 0 {
                return Err(PluginError::Runtime(
                    "另一份 Marcel 正在刷新此账号，请稍后重试".into(),
                ));
            }
            tx.commit()?;
            Ok(())
        })
    }

    fn release(&self, registry: &Registry, owner: &str) {
        // 收尾失败也有过期兜底。迟到的旧任务不能清除接管者的登记。
        let _ = registry.with_db(|db| {
            db.execute(
                "DELETE FROM plugin_account_refresh WHERE account_id=?1 AND owner=?2",
                params![self.account_id, owner],
            )?;
            Ok(())
        });
    }

    fn confirm(
        &self,
        db: &Connection,
        expected: &Record,
        rotation: Option<&Rotation>,
    ) -> Result<Installed> {
        let (item, found) = self.lookup(db, rotation)?;
        // 刷新期间同一份访问令牌可能又收到一个 401。它只会改过期时间，
        // 不能阻止保存服务刚轮换的新刷新令牌。槽号改变则必须丢弃结果。
        if found.access != expected.access || found.refresh != expected.refresh {
            return Err(PluginError::Conflict);
        }
        if let Some(rotation) = rotation {
            let owns_refresh = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM plugin_account_refresh WHERE account_id=?1 AND owner=?2)",
                params![self.account_id, rotation.owner],
                |row| row.get::<_, bool>(0),
            )?;
            if !owns_refresh {
                return Err(PluginError::Conflict);
            }
        }
        Ok(item)
    }

    fn replace(
        &self,
        registry: &Registry,
        expected: &Record,
        next: Record,
        rotation: Option<&Rotation>,
    ) -> Result<bool> {
        registry.with_db(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let item = self.confirm(&tx, expected, rotation)?;
            let count = tx.execute(
                "UPDATE plugin_accounts SET access_slot=?4,refresh_slot=?5,expires_at=?6
                 WHERE plugin_id=?1 AND revision=?2 AND account_id=?3",
                params![
                    self.id,
                    item.revision,
                    self.account_id,
                    next.access,
                    next.refresh,
                    next.expires_at
                ],
            )?;
            if count != 1 {
                return Err(PluginError::Conflict);
            }
            tx.commit()?;
            Ok(self.selected(&item))
        })
    }

    fn read(&self, registry: &Registry) -> Result<Credential> {
        let record = registry.with_db(|db| self.current(db))?;
        let access = record.access.as_deref().ok_or_else(login_required)?;
        let expired = record
            .expires_at
            .is_some_and(|t| t <= chrono::Utc::now().timestamp());
        if !expired {
            if let Some(key) = registry.read_slot(&self.id, &self.account_id, access, false)? {
                let after = registry.with_db(|db| self.current(db))?;
                if after == record {
                    return Ok(Credential::Ready(key));
                }
                // 读取期间同令牌已收到 401 时，沿用下方的刷新路径。
                if after.access != record.access || after.refresh != record.refresh {
                    return Err(PluginError::Conflict);
                }
            }
        }
        let refresh = match &record.refresh {
            Some(slot) => registry.read_slot(&self.id, &self.account_id, slot, true)?,
            None => None,
        };
        let Some(refresh) = refresh else {
            // 系统密钥链明确缺少凭据或令牌已过期且不能刷新。临时读失败不会走这里。
            registry.with_credential_write(|| {
                self.replace(registry, &record, Record::default(), None)
            })?;
            return Err(login_required());
        };
        // 刷新令牌只能发给通过包体复验的令牌地址，不能从 SQLite 摘要或调用参数取得。
        let package = registry.package(&self.id, &self.revision, false)?;
        let item = registry.with_db(|db| self.confirm(db, &record, None))?;
        if item.digest != package.digest || item.manifest != package.manifest {
            return Err(PluginError::Conflict);
        }
        let provider = package
            .manifest
            .services
            .and_then(|s| s.accounts)
            .and_then(|a| a.oauth)
            .ok_or(PluginError::Conflict)?;
        let origin = Rotation {
            owner: Uuid::new_v4().to_string(),
            record,
            provider,
            digest: item.digest,
            grants: item.grants,
        };
        Ok(Credential::Expired(Box::new(origin), refresh))
    }

    fn finish(
        &self,
        registry: &Registry,
        rotation: &Rotation,
        response: Result<Tokens>,
    ) -> Result<Zeroizing<String>> {
        registry.with_credential_write(|| {
            let old = &rotation.record;
            registry.with_db(|db| self.confirm(db, old, Some(rotation)))?;
            let tokens = match response {
                Ok(tokens) => tokens,
                Err(PluginError::Denied(_)) => {
                    // 令牌端点明确告知 invalid_grant。网络中断、服务故障都保留原账号重试。
                    self.replace(registry, old, Record::default(), Some(rotation))?;
                    return Err(login_required());
                }
                Err(other) => return Err(other),
            };
            let (access, refresh) = registry.stage_tokens(&self.id, &self.account_id, &tokens)?;
            let next = Record {
                access: Some(access),
                refresh: refresh.or_else(|| old.refresh.clone()),
                expires_at: tokens.expires_at,
            };
            if !self.replace(registry, old, next, Some(rotation))? {
                // 凭据已为同一账号保存，但旧业务不能越过修订使用新令牌。
                return Err(PluginError::Conflict);
            }
            Ok(tokens.access)
        })
    }
}

impl Registry {
    pub(in crate::plugins) async fn account_secret(
        self: &Arc<Self>,
        id: &str,
        revision: &str,
        account_id: &str,
    ) -> Result<Zeroizing<String>> {
        let gate = self.refreshes.enter(account_id).await;
        let scope = Scope::new(id, revision, account_id);
        let registry = self.clone();
        let read = scope.clone();
        match blocking(move || read.read(&registry)).await? {
            Credential::Ready(key) => Ok(key),
            Credential::Expired(rotation, refresh) => {
                let registry = self.clone();
                let (deliver, result) = tokio::sync::oneshot::channel();
                // 服务收到请求后可能立即轮换刷新令牌。调用方停止生成时只丢弃业务结果，
                // 已发起的轮换独立收尾，仍需核对授权，绝不能回复到已撤销的账号。
                tokio::spawn(async move {
                    let check = scope.clone();
                    let db = registry.clone();
                    let expected = rotation.record.clone();
                    let owner = rotation.owner.clone();
                    let mut claimed = false;
                    let before_exchange = async {
                        blocking(move || check.claim(&db, &expected, &owner)).await?;
                        claimed = true;
                        // 跨域发现期间若请求已取消，还没有发出凭据，无需继续轮换。
                        if deliver.is_closed() {
                            return Err(PluginError::Cancelled);
                        }
                        Ok(())
                    };
                    let response =
                        oauth::refresh(&rotation.provider, &refresh, before_exchange).await;
                    drop(refresh);
                    if !claimed {
                        let _ = deliver.send(response.and_then(|_| Err(PluginError::Conflict)));
                        return;
                    }
                    let saved = blocking(move || {
                        let _gate = gate;
                        let saved = scope.finish(&registry, &rotation, response);
                        scope.release(&registry, &rotation.owner);
                        saved
                    })
                    .await;
                    let _ = deliver.send(saved);
                });
                result
                    .await
                    .map_err(|_| PluginError::Runtime("账号刷新任务意外结束，请重试".into()))?
            }
        }
    }

    // 401 只影响实际使用的那份凭据，迟到的旧请求不能撤销更新后的令牌。
    pub(in crate::plugins) fn reject_account(
        &self,
        id: &str,
        revision: &str,
        account_id: &str,
        access: &str,
    ) -> Result<()> {
        self.with_credential_write(|| {
            let scope = Scope::new(id, revision, account_id);
            let old = self.with_db(|db| scope.current(db))?;
            let Some(slot) = &old.access else {
                return Ok(());
            };
            let current = self.read_slot(id, account_id, slot, false)?;
            if current.is_some_and(|v| v.as_str() != access) {
                return Ok(());
            }
            let next = if old.refresh.is_some() {
                Record {
                    expires_at: Some(0),
                    ..old.clone()
                }
            } else {
                Record::default()
            };
            scope.replace(self, &old, next, None).map(|_| ())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::accounts::tests::{install, login};
    use crate::plugins::{Change, PluginManager};

    #[tokio::test]
    async fn permission_edits_finish_an_existing_rotation_without_returning_to_the_old_call() {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let other = PluginManager::new(dir.path());
        let item = install(&host, Some("https://example.invalid"), "1.0.0").await;
        let first = login(&host, &item, Some("before"));
        let account = first
            .services
            .as_ref()
            .unwrap()
            .active_account
            .as_deref()
            .unwrap();
        let id = first.manifest.id.as_str();
        let scope = Scope::new(id, &first.revision, account);
        let db = &host.registry;
        // 直接模拟已发出的刷新响应，既不联网，也不要求持有真实 OAuth 凭据。
        let Credential::Expired(origin, _) = scope.read(db).unwrap() else {
            panic!("应发起刷新")
        };
        scope.claim(db, &origin.record, &origin.owner).unwrap();
        let mut grants = first.grants.clone();
        grants.push("host.info".into());
        let updated = other
            .change(
                id.into(),
                first.revision.clone(),
                Change::Permissions,
                grants,
                Uuid::new_v4().to_string(),
            )
            .await
            .unwrap()
            .unwrap();
        let response = Tokens {
            access: Zeroizing::new("after".into()),
            refresh: Some(Zeroizing::new("after-refresh".into())),
            expires_at: None,
        };
        assert!(matches!(
            scope.finish(db, &origin, Ok(response)),
            Err(PluginError::Conflict)
        ));
        scope.release(db, &origin.owner);
        assert!(matches!(scope.read(db), Err(PluginError::Conflict)));
        let current = Scope::new(id, &updated.revision, account);
        let Credential::Ready(key) = current.read(db).unwrap() else {
            panic!("已轮换的令牌无需二次刷新")
        };
        assert_eq!(key.as_str(), "after");
        let slot = db
            .with_db(|conn| current.current(conn))
            .unwrap()
            .refresh
            .unwrap();
        assert_eq!(
            db.read_slot(id, account, &slot, true)
                .unwrap()
                .unwrap()
                .as_str(),
            "after-refresh"
        );
        host.change(
            id.into(),
            updated.revision,
            Change::Remove,
            vec![],
            Uuid::new_v4().to_string(),
        )
        .await
        .unwrap();
    }
}
