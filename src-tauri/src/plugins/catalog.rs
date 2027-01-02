//! 用户刷新和插件运行时提出的目录共用预览与授权。令牌只引用宿主内存里的
//! 候选，界面不能回传清单。批准的结果随安装修订保存，永不改写原包。
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use serde_json::{json, value::RawValue};
use tokio::sync::watch;
use tokio::time::{sleep_until, Instant};
use uuid::Uuid;

use super::execution::Target;
use super::extensions::Authority;
use super::manager::blocking;
use super::package::{self, Contributions};
use super::registry::{self, Update};
use super::workflow::{active, bad_step};
use super::{
    ExtensionCall, ExtensionContext, ExtensionTarget, Installed, Manifest, PluginError,
    PluginManager, Result, CATALOG_PUBLISH,
};

pub(super) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS plugin_catalogs (
             id TEXT PRIMARY KEY, revision TEXT NOT NULL, payload TEXT NOT NULL
         );
         CREATE TRIGGER IF NOT EXISTS plugin_catalog_changed AFTER UPDATE OF revision ON plugins
         WHEN OLD.revision <> NEW.revision BEGIN
             DELETE FROM plugin_catalogs WHERE id=OLD.id AND revision=OLD.revision;
         END;
         CREATE TRIGGER IF NOT EXISTS plugin_catalog_removed AFTER DELETE ON plugins BEGIN
             DELETE FROM plugin_catalogs WHERE id=OLD.id;
         END;",
    )?;
    Ok(())
}

fn read(bytes: &[u8]) -> Result<Contributions> {
    let mut decoder = serde_json::Deserializer::from_slice(bytes);
    let value = package::read_unique_value(&mut decoder).map_err(|_| PluginError::Storage)?;
    decoder.end().map_err(|_| PluginError::Storage)?;
    Contributions::parse(value)
}

pub(super) fn restore(
    base: Manifest,
    payload: Option<&[u8]>,
) -> Result<(Manifest, Vec<String>, bool)> {
    let Some(bytes) = payload else {
        return Ok((base, vec![], false));
    };
    let live = read(bytes)?;
    if live.is_empty() {
        return Err(PluginError::Storage);
    }
    Ok((live.merge(base)?, live.permissions(), true))
}

pub(super) fn advance(db: &Connection, id: &str, old: &str, next: &str) -> Result<()> {
    db.execute(
        "UPDATE plugin_catalogs SET revision=?3 WHERE id=?1 AND revision=?2",
        params![id, old, next],
    )?;
    Ok(())
}

/// 重新授权会重设账号。用户只能为安装包本身选权，重新登录后再获取目录。
pub(super) fn reset_for_repair(db: &Connection, item: &mut Installed) -> Result<()> {
    if item.has_catalog && item.needs_regrant {
        let raw: String = db.query_row(
            "SELECT manifest FROM plugins WHERE id=?1 AND revision=?2",
            params![item.manifest.id, item.revision],
            |r| r.get(0),
        )?;
        item.manifest = serde_json::from_str(&raw).map_err(|_| PluginError::Storage)?;
        item.has_catalog = false;
        item.dynamic_permissions.clear();
        item.problem = Some("本机插件记录无效，请重新授权。恢复后需重新获取动态能力。".into());
    }
    Ok(())
}

pub(super) fn save(
    db: &Connection,
    item: &Installed,
    next: &str,
    approved: Option<&Contributions>,
    grants: &[String],
) -> Result<()> {
    let id = &item.manifest.id;
    if !grants.iter().any(|p| p == CATALOG_PUBLISH) {
        if approved.is_some() || grants.iter().any(|p| item.dynamic_permissions.contains(p)) {
            return Err(PluginError::Denied(
                "取消动态注册时须同时撤销动态入口权限".into(),
            ));
        }
        return Ok(());
    }
    match approved {
        None => advance(db, id, &item.revision, next),
        Some(live) => {
            // 凭据在预览后也可能因认证失败而失效，且不会切换插件修订。
            if let Some(state) = item
                .services
                .as_ref()
                .filter(|s| s.active_account.is_some())
            {
                let (accounts, selected) = super::accounts::summary(db, id)?;
                let login = |list: &[super::AccountInfo]| {
                    list.iter()
                        .find(|a| Some(&a.id) == selected.as_ref())
                        .map(|a| a.needs_login)
                };
                if selected != state.active_account || login(&accounts) != login(&state.accounts) {
                    return Err(PluginError::Conflict);
                }
            }
            if !live.is_empty() {
                let payload = serde_json::to_string(live).map_err(|_| PluginError::Storage)?;
                db.execute(
                    "INSERT OR REPLACE INTO plugin_catalogs(id,revision,payload) VALUES(?1,?2,?3)",
                    params![id, next, payload],
                )?;
            }
            Ok(())
        }
    }
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct Changes {
    added: Vec<String>,
    changed: Vec<String>,
    removed: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogPreview {
    pub token: String,
    pub manifest: Manifest,
    pub grants: Vec<String>,
    pub dynamic_permissions: Vec<String>,
    changes: Changes,
}

enum Source {
    Manual,
    Workflow { account: Option<String> },
}

impl Source {
    fn check(&self, item: &Installed) -> Result<()> {
        let Self::Workflow { account } = self else {
            return Ok(());
        };
        let spec = item
            .manifest
            .services
            .as_ref()
            .and_then(|s| s.catalog.as_ref());
        if !spec.is_some_and(|c| c.live) || !item.grants.iter().any(|g| g == CATALOG_PUBLISH) {
            return Err(PluginError::Denied(
                "此插件未获准在运行时申请动态注册".into(),
            ));
        }
        let state = item.services.as_ref().ok_or(PluginError::Conflict)?;
        if state.active_account.as_ref() != account.as_ref()
            || account
                .as_ref()
                .is_some_and(|id| !state.accounts.iter().any(|a| &a.id == id && !a.needs_login))
        {
            return Err(PluginError::Conflict);
        }
        Ok(())
    }
}

const PREVIEW_TTL: Duration = Duration::from_secs(15 * 60);

struct Pending {
    target: Target,
    expires_at: Instant,
    live: Contributions,
    source: Source,
}

pub(super) struct Previews {
    pending: Mutex<HashMap<String, Pending>>,
    // true 是不可逆的关闭信号；通知只要求界面重读，不携带目录或令牌。
    closed: watch::Sender<bool>,
    #[cfg(test)]
    pub(super) before_proposal_commit: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Default for Previews {
    fn default() -> Self {
        Self {
            pending: Mutex::default(),
            closed: watch::channel(false).0,
            #[cfg(test)]
            before_proposal_commit: Mutex::default(),
        }
    }
}

impl Previews {
    pub(super) fn clear(&self) {
        let mut pending = self.pending.lock();
        pending.clear();
        self.closed.send_replace(true);
    }

    fn put(
        &self,
        token: String,
        pending: Pending,
        commit: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let mut previews = self.pending.lock();
        if *self.closed.borrow() {
            return Err(PluginError::Cancelled);
        }
        // 只在事务确认后替换上一份候选。登记、丢弃、关闭在同一把锁下排序。
        commit()?;
        let mut notify = matches!(pending.source, Source::Workflow { .. });
        previews.retain(|_, p| {
            let keep = p.target.id != pending.target.id && p.valid();
            notify |= !keep && matches!(p.source, Source::Workflow { .. });
            keep
        });
        previews.insert(token, pending);
        if notify {
            self.closed.send_replace(false);
        }
        Ok(())
    }

    fn take(&self, token: &str) -> Option<Pending> {
        let mut previews = self.pending.lock();
        let pending = previews.remove(token)?;
        if matches!(pending.source, Source::Workflow { .. }) {
            self.closed.send_replace(false);
        }
        Some(pending)
    }
}

impl Pending {
    fn valid(&self) -> bool {
        Instant::now() < self.expires_at
    }
}

/// 当前安装包与上次批准的内容分开读取，刷新是整组替换，清空不运行任何插件。
fn current(db: &Connection, target: &Target) -> Result<(Installed, Manifest, Contributions)> {
    let item = registry::active_services(db, &target.id, &target.revision)?;
    if !item.grants.iter().any(|g| g == CATALOG_PUBLISH) {
        return Err(PluginError::Denied("尚未允许此插件动态注册能力".into()));
    }
    registry::check_permission_owner(db, &target.id, &item)?;
    let base: Vec<u8> = db.query_row(
        "SELECT CAST(manifest AS BLOB) FROM plugins WHERE id=?1 AND revision=?2",
        params![target.id, target.revision],
        |r| r.get(0),
    )?;
    let previous: Option<Vec<u8>> = db
        .query_row(
            "SELECT CAST(payload AS BLOB) FROM plugin_catalogs WHERE id=?1 AND revision=?2",
            params![target.id, target.revision],
            |r| r.get(0),
        )
        .optional()?;
    Ok((
        item,
        serde_json::from_slice(&base).map_err(|_| PluginError::Storage)?,
        previous
            .as_deref()
            .map(read)
            .transpose()?
            .unwrap_or_default(),
    ))
}

fn preview(
    token: String,
    item: &Installed,
    base: Manifest,
    old: &Contributions,
    live: &Contributions,
) -> Result<CatalogPreview> {
    let manifest = live.merge(base)?;
    live.check_routes(&item.grants)?;
    let before = old.entries();
    let after = live.entries();
    let mut changes = Changes::default();
    for (id, entry) in &after {
        match before.get(id) {
            None => changes.added.push(entry.0.clone()),
            Some(old) if old != entry => changes.changed.push(entry.0.clone()),
            _ => {}
        }
    }
    for (id, (label, _)) in &before {
        if !after.contains_key(id) {
            changes.removed.push(label.clone());
        }
    }
    let grants = item
        .grants
        .iter()
        .filter(|g| before.get(*g) == after.get(*g))
        .cloned()
        .collect::<Vec<_>>();
    manifest.check_grants(&grants)?;
    Ok(CatalogPreview {
        token,
        manifest,
        grants,
        dynamic_permissions: live.permissions(),
        changes,
    })
}

/// 协作回调沿用整条调用链的撤销条件，但只有实际运行的插件能申请自己的目录。
pub(super) async fn propose(
    authority: &Authority,
    target: &Target,
    account: Option<&str>,
    raw: &RawValue,
    cancel: watch::Receiver<bool>,
) -> Result<()> {
    let mut decoder = serde_json::Deserializer::from_str(raw.get());
    let value = package::read_unique_value(&mut decoder).map_err(|_| bad_step())?;
    decoder.end().map_err(|_| bad_step())?;
    let live = Contributions::parse(value)?;
    let source = Source::Workflow {
        account: account.map(str::to_owned),
    };
    let authority = authority.clone();
    let target = target.clone();
    blocking(move || {
        let registry = &authority.registry;
        registry.with_db(|db| {
            active(&cancel)?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            authority.check(&tx)?;
            let (item, base, previous) = current(&tx, &target)?;
            source.check(&item)?;
            let review = preview(Uuid::new_v4().to_string(), &item, base, &previous, &live)?;
            registry.catalog_previews.put(
                review.token,
                Pending {
                    target,
                    live,
                    source,
                    expires_at: Instant::now() + PREVIEW_TTL,
                },
                || {
                    #[cfg(test)]
                    if let Some(hook) = registry
                        .catalog_previews
                        .before_proposal_commit
                        .lock()
                        .take()
                    {
                        hook();
                    }
                    // 验包期间根调用可能已取消，而子票据仍有效。先复核整链，避免根与
                    // 当前票据相同时递归借用同一信号；仅在提交时短暂持有当前票据的读锁。
                    authority.check(&tx)?;
                    let cancelled = cancel.borrow();
                    if *cancelled || cancel.has_changed().is_err() {
                        return Err(PluginError::Cancelled);
                    }
                    tx.commit()?;
                    Ok(())
                },
            )
        })
    })
    .await
}

impl PluginManager {
    pub async fn catalog_preview(
        &self,
        id: String,
        revision: String,
        reset: bool,
        request_id: String,
    ) -> Result<CatalogPreview> {
        let target = Target { id, revision };
        let mut ticket = self.execution.start(request_id, Some(target.clone()))?;
        let live = if reset {
            Contributions::default()
        } else {
            let request = ExtensionTarget {
                id: target.id.clone(),
                revision: target.revision.clone(),
                selection: None,
            };
            let output = ticket
                .wait(self.invoke_extension(
                    &request,
                    ExtensionCall::Catalog,
                    json!({}),
                    ExtensionContext::default(),
                ))
                .await?;
            Contributions::parse(output.result)?
        };
        let registry = self.registry.clone();
        blocking(move || {
            ticket.check()?;
            registry.with_db(|db| {
                let tx = db.transaction()?;
                let (item, base, previous) = current(&tx, &target)?;
                let review = preview(Uuid::new_v4().to_string(), &item, base, &previous, &live)?;
                registry.catalog_previews.put(
                    review.token.clone(),
                    Pending {
                        target,
                        live,
                        source: Source::Manual,
                        expires_at: Instant::now() + PREVIEW_TTL,
                    },
                    || {
                        tx.commit()?;
                        ticket.before_commit()
                    },
                )?;
                Ok(review)
            })
        })
        .await
    }

    pub(crate) fn subscribe_catalog(&self) -> watch::Receiver<bool> {
        self.registry.catalog_previews.closed.subscribe()
    }

    /// 监听器只等待最近的主动申请到期，替换、丢弃或关闭都会打断本次等待。
    pub(crate) async fn next_catalog_change(&self, changes: &mut watch::Receiver<bool>) -> bool {
        if *changes.borrow() {
            return false;
        }
        let previews = &self.registry.catalog_previews.pending;
        let deadline = previews
            .lock()
            .values()
            .filter(|p| matches!(p.source, Source::Workflow { .. }))
            .map(|p| p.expires_at)
            .min();
        let changed = match deadline {
            None => changes.changed().await,
            Some(at) => tokio::select! {
                changed = changes.changed() => changed,
                _ = sleep_until(at) => {
                    previews.lock().retain(|_, p| matches!(p.source, Source::Manual) || p.valid());
                    Ok(())
                }
            },
        };
        changed.is_ok() && !*changes.borrow_and_update()
    }

    /// 只列本进程里仍然有效的主动申请，不暴露预览令牌、账号或插件提供的内容。
    pub(crate) async fn catalog_requests(&self) -> Result<Vec<(String, String)>> {
        let registry = self.registry.clone();
        if registry.catalog_previews.pending.lock().is_empty() {
            return Ok(Vec::new());
        }
        blocking(move || {
            registry.with_db(|db| {
                let tx = db.transaction()?;
                let mut previews = registry.catalog_previews.pending.lock();
                let mut requests = Vec::new();
                let mut stale = Vec::new();
                for (token, pending) in previews.iter() {
                    if !pending.valid() {
                        stale.push(token.clone());
                        continue;
                    }
                    if matches!(pending.source, Source::Manual) {
                        continue;
                    }
                    let target = &pending.target;
                    let item = registry::current(&tx, &target.id)?;
                    if item.as_ref().is_some_and(|item| {
                        item.revision == target.revision && pending.source.check(item).is_ok()
                    }) {
                        requests.push((target.id.clone(), target.revision.clone()));
                    } else {
                        stale.push(token.clone());
                    }
                }
                tx.commit()?;
                for token in stale {
                    previews.remove(&token);
                }
                requests.sort_unstable();
                Ok(requests)
            })
        })
        .await
    }

    /// 查看已有申请不执行清单里的 catalog.op，也不延长或更换原申请的令牌。
    pub(crate) async fn catalog_pending_preview(
        &self,
        id: String,
        revision: String,
        request_id: String,
    ) -> Result<CatalogPreview> {
        let target = Target { id, revision };
        let mut ticket = self.execution.start(request_id, Some(target.clone()))?;
        let registry = self.registry.clone();
        blocking(move || {
            ticket.check()?;
            registry.with_db(|db| {
                let tx = db.transaction()?;
                let (item, base, previous) = current(&tx, &target)?;
                let previews = registry.catalog_previews.pending.lock();
                let (token, pending) = previews
                    .iter()
                    .find(|(_, p)| {
                        p.target == target
                            && p.valid()
                            && matches!(p.source, Source::Workflow { .. })
                    })
                    .ok_or(PluginError::Conflict)?;
                pending.source.check(&item)?;
                let review = preview(token.clone(), &item, base, &previous, &pending.live)?;
                tx.commit()?;
                ticket.before_commit()?;
                Ok(review)
            })
        })
        .await
    }

    pub fn catalog_discard(&self, token: &str) {
        self.registry.catalog_previews.take(token);
    }

    pub async fn catalog_apply(
        &self,
        id: String,
        revision: String,
        token: String,
        grants: Vec<String>,
        request_id: String,
    ) -> Result<Installed> {
        let ticket = self.execution.start(request_id, None)?;
        let pending = self
            .registry
            .catalog_previews
            .take(&token)
            .filter(|p| p.valid() && p.target.id == id && p.target.revision == revision)
            .ok_or(PluginError::Conflict)?;
        let registry = self.registry.clone();
        blocking(move || {
            ticket.check()?;
            let (item, base, _) = registry.with_db(|db| {
                let tx = db.transaction()?;
                let current = current(&tx, &pending.target)?;
                pending.source.check(&current.0)?;
                tx.commit()?;
                Ok(current)
            })?;
            let manifest = pending.live.merge(base)?;
            pending.live.check_routes(&grants)?;
            manifest.check_grants(&grants)?;
            let dynamic = pending.live.permissions();
            let expected: HashSet<_> = item
                .grants
                .iter()
                .filter(|g| !item.dynamic_permissions.contains(g))
                .collect();
            if expected != grants.iter().filter(|g| !dynamic.contains(g)).collect() {
                return Err(PluginError::Denied("刷新动态入口不能更改原包授权".into()));
            }
            registry
                .publish(
                    &id,
                    Some(&revision),
                    Update::Permissions {
                        previous: &item,
                        next: Uuid::new_v4(),
                        catalog: Some(&pending.live),
                        reload: false,
                    },
                    &grants,
                    ticket,
                )?
                .ok_or(PluginError::Storage)
        })
        .await
    }
}
