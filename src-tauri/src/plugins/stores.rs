//! 结构化状态。调用方只能点名自己的声明，读别人的状态必须沿已选择的能力。
//! 数据值不随事件广播，界面收到失效信号后凭已授权的原入口重新读取。
#[cfg(desktop)]
mod external;
mod local;
#[cfg(test)]
mod tests;

use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{value::RawValue, Value};
use tokio::sync::watch;

use super::dispatch::{Chain, Dispatch};
use super::exchange::{self, ExchangeSnapshot};
use super::execution::Target;
use super::extensions::Authority;
use super::manager::blocking;
use super::package::{self, StoreSpec, STORAGE_LOCAL};
use super::registry;
use super::workflow::{active, bad_step, object, present};
use super::{Installed, PluginError, PluginManager, Result};

pub(super) use local::init;

pub(super) struct Signals {
    events: watch::Sender<u64>,
    #[cfg(desktop)]
    monitor: std::sync::OnceLock<tokio::sync::oneshot::Sender<()>>,
}

impl Default for Signals {
    fn default() -> Self {
        Self {
            events: watch::channel(0).0,
            #[cfg(desktop)]
            monitor: Default::default(),
        }
    }
}

impl Signals {
    pub(super) fn changed(&self) {
        self.events.send_modify(|n| *n = n.wrapping_add(1));
    }
}

#[derive(Serialize)]
pub struct StoreValue {
    pub key: String,
    pub version: String,
    pub value: Value,
    pub exists: bool,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Op {
    Get,
    Set,
    Delete,
}

// set 的 JSON null 也是已保存的值，不得与缺少 value 或 delete 混淆。
fn value<'de, D: Deserializer<'de>>(de: D) -> std::result::Result<Option<Value>, D::Error> {
    package::read_unique_value(de).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    op: Op,
    key: String,
    #[serde(default, deserialize_with = "value")]
    value: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    expected: Option<String>,
}

impl Request {
    fn parse(raw: &RawValue) -> Result<Self> {
        let step: Self = object(raw.get())?;
        if (step.op == Op::Set) != step.value.is_some()
            || (step.op == Op::Get && step.expected.is_some())
            || !package::identifier(&step.key)
        {
            return Err(bad_step());
        }
        Ok(step)
    }
}

fn denied() -> PluginError {
    PluginError::Denied("此插件未获准访问这项状态，请检查本机授权和插件协作选择".into())
}

fn account(item: &Installed) -> Result<Option<&str>> {
    Ok(item
        .services
        .as_ref()
        .ok_or(PluginError::Conflict)?
        .active_account
        .as_deref())
}

fn own<'a>(item: &'a Installed, key: &str) -> Result<&'a StoreSpec> {
    item.manifest
        .services
        .as_ref()
        .and_then(|s| s.stores.iter().find(|s| s.id == key))
        .filter(|spec| item.grants.contains(&spec.permission()))
        .filter(|spec| !spec.persist || item.grants.iter().any(|g| g == STORAGE_LOCAL))
        .ok_or_else(denied)
}

/// 与服务调用复用本轮快照、版本匹配和撤销监听。这里只读值，不运行提供方操作，
/// 不占用第二个插件实例，也不会因为旧选择失效而改读其他提供方。
fn imported(
    db: &Connection,
    caller: &Installed,
    key: &str,
    snapshot: &ExchangeSnapshot,
    chain: Option<&Chain>,
) -> Result<Installed> {
    let services = caller.manifest.services.as_ref().ok_or_else(denied)?;
    let binding = services
        .requires
        .iter()
        .find(|r| r.id == key)
        .ok_or_else(denied)?;
    if !services.store_imports.iter().any(|id| id == key)
        || !caller.grants.contains(&format!("store.read:{key}"))
        || !caller.grants.contains(&binding.permission())
    {
        return Err(denied());
    }
    let route = snapshot
        .call(&caller.manifest.id, &caller.revision, key)?
        .ok_or_else(|| PluginError::Denied("此状态的共享方尚未就绪，请检查插件协作选择".into()))?;
    if let Some(chain) = chain {
        chain.observe_store(snapshot, &route)?;
        chain.check(db)?;
    } else {
        route.check(db)?;
        snapshot.visit_required(&route.target.id, &route.target.revision, |r| r.check(db))?;
    }
    let owner = registry::active_services(db, &route.target.id, &route.target.revision)?;
    let spec = own(&owner, key)?;
    let export = owner
        .manifest
        .services
        .as_ref()
        .and_then(|s| {
            s.provides
                .iter()
                .find(|p| p.id == key && p.version == route.version)
        })
        .ok_or_else(denied)?;
    if !spec.share
        || !owner.grants.contains(&spec.share_permission())
        || !owner.grants.contains(&export.permission())
    {
        return Err(denied());
    }
    if !registry::ui_archive_matches(db, &owner)? {
        return Err(PluginError::Conflict);
    }
    Ok(owner)
}

fn is_import(item: &Installed, key: &str) -> bool {
    item.manifest
        .services
        .as_ref()
        .is_some_and(|s| s.store_imports.iter().any(|x| x == key))
}

pub(super) async fn step(
    authority: &Authority,
    target: &Target,
    dispatch: Option<&Dispatch>,
    account_id: Option<&str>,
    raw: &RawValue,
    cancel: watch::Receiver<bool>,
) -> Result<String> {
    let request = Request::parse(raw)?;
    let authority = authority.clone();
    // 协作回调沿用发起方的撤销链，读写身份始终是当前实际执行的插件。
    let target = target.clone();
    let snapshot = dispatch.map(Dispatch::store_snapshot);
    let account_id = account_id.map(str::to_owned);
    blocking(move || {
        let registry = &authority.registry;
        registry.with_db(|db| {
            let write = request.op != Op::Get;
            let behavior = if write {
                TransactionBehavior::Immediate
            } else {
                TransactionBehavior::Deferred
            };
            let tx = db.transaction_with_behavior(behavior)?;
            active(&cancel)?;
            authority.check(&tx)?;
            let caller = registry::active_services(&tx, &target.id, &target.revision)?;
            if account_id.as_deref() == Some("") || account(&caller)? != account_id.as_deref() {
                return Err(PluginError::Conflict);
            }
            let capacity = caller.manifest.buffer_bytes as usize;
            let remote;
            let owner = if is_import(&caller, &request.key) {
                if write {
                    return Err(PluginError::Denied("只能读取其他插件共享的状态".into()));
                }
                remote = imported(
                    &tx,
                    &caller,
                    &request.key,
                    snapshot.as_ref().ok_or_else(denied)?,
                    Some(authority.chain.as_deref().ok_or_else(denied)?),
                )?;
                &remote
            } else {
                &caller
            };
            let spec = own(owner, &request.key)?;
            let mut memory = super::storage::memory_guard(&tx, &caller, Some(&authority))?;
            let reply = local::apply(&tx, owner, spec, request, capacity)?;
            let revision = memory
                .as_ref()
                .map(|_| super::storage::kv_revision(&tx, &caller))
                .transpose()?;
            active(&cancel)?;
            tx.commit()?;
            if let Some(snapshot) = memory.as_deref_mut() {
                *snapshot = revision;
            }
            if write {
                registry.stores.changed();
            }
            Ok(reply)
        })
    })
    .await
}

impl PluginManager {
    pub(crate) fn subscribe_stores(&self) -> watch::Receiver<u64> {
        self.registry.stores.events.subscribe()
    }

    /// 不调用插件、不访问账号凭据。按用户实际打开的界面声明验证请求，
    /// 不能从一个已获准的按钮去读取同包其他入口的状态。
    pub(crate) async fn ui_store(
        &self,
        id: String,
        revision: String,
        contribution_id: String,
        key: String,
    ) -> Result<StoreValue> {
        let registry = self.registry.clone();
        let pinned = if self.exchange.is_some() {
            Some(self.exchange_for_call().await?)
        } else {
            None
        };
        let scope = self.profile_targets.clone();
        blocking(move || {
            registry.with_db(|db| {
                let tx = db.transaction()?;
                if scope.as_ref().is_some_and(|s| {
                    !s.contains(&Target {
                        id: id.clone(),
                        revision: revision.clone(),
                    })
                }) {
                    return Err(denied());
                }
                let caller = registry::active_services(&tx, &id, &revision)?;
                if !caller.granted_ui().any(|entry| {
                    entry.id == contribution_id && entry.store_keys().any(|k| k == key)
                }) || !registry::ui_archive_matches(&tx, &caller)?
                {
                    return Err(denied());
                }
                #[cfg(desktop)]
                external::observe(&registry, &tx);
                let has_contracts = caller
                    .manifest
                    .services
                    .as_ref()
                    .is_some_and(|s| s.has_contracts());
                let mut selected = None;
                if has_contracts {
                    let live = exchange::snapshot(&tx, None)?;
                    live.check_required(&id, &revision)?;
                    let snapshot = pinned.as_ref().unwrap_or(&live);
                    snapshot.visit_required(&id, &revision, |r| r.check(&tx))?;
                    if is_import(&caller, &key) {
                        let item = imported(&tx, &caller, &key, snapshot, None)?;
                        live.check_required(&item.manifest.id, &item.revision)?;
                        if scope.as_ref().is_some_and(|s| {
                            !s.contains(&Target {
                                id: item.manifest.id.clone(),
                                revision: item.revision.clone(),
                            })
                        }) {
                            return Err(denied());
                        }
                        selected = Some(item);
                    }
                }
                let owner = selected.as_ref().unwrap_or(&caller);
                let result = local::read_ui(
                    &tx,
                    owner,
                    own(owner, &key)?,
                    caller.manifest.buffer_bytes as usize,
                )?;
                tx.commit()?;
                Ok(result)
            })
        })
        .await
    }
}
