//! 插件之间的能力调用、事件订阅只在本机显式连接。依赖指向一项有版本的
//! 能力，安装顺序不参与选择。设置页和运行快照共用同一套匹配与授权检查。
mod components;
mod impact;
mod plan;
mod routes;
mod storage;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use rusqlite::{Connection, TransactionBehavior};
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    manager::blocking, native, package::EventDispatch, registry, Installed, PluginError,
    PluginManager, Result,
};

pub(super) use impact::{impact, Impact, Reach};
pub use plan::DependencyPlan;
#[cfg(test)]
pub(super) use routes::module_route;
pub(crate) use routes::ExchangeSnapshot;
pub(super) use routes::{module_plan, snapshot, ExchangeRoute};
pub(super) use storage::{advance, init};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ExchangeKind {
    Capability,
    Event,
    Component,
}

impl ExchangeKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Capability => "capability",
            Self::Event => "event",
            Self::Component => "component",
        }
    }

    fn scope(self, consumer: &str, id: &str) -> String {
        format!("exchange:{consumer}:{}:{id}", self.as_str())
    }

    /// 订阅由接收者配置，真正得到数据的是订阅者。运行与记忆隔离共用这个方向。
    fn direction<T>(self, consumer: T, provider: T) -> (T, T) {
        match self {
            Self::Capability | Self::Component => (consumer, provider),
            Self::Event => (provider, consumer),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExchangeChange {
    pub consumer_id: String,
    pub consumer_revision: String,
    pub kind: ExchangeKind,
    pub id: String,
    pub selection: String,
    pub plugin_id: Option<String>,
    pub revision: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExchangeCandidate {
    pub plugin_id: String,
    pub name: String,
    pub revision: String,
    /// 服务或事件的版本，与提供该能力的插件版本独立。
    pub version: String,
    pub problem: Option<String>,
    #[serde(skip)]
    issue: Option<OfferIssue>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExchangeBinding {
    pub consumer_id: String,
    pub consumer_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<&'static str>,
    pub consumer_revision: String,
    pub kind: ExchangeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<EventDispatch>,
    pub id: String,
    pub name: String,
    pub version: String,
    pub required: bool,
    pub granted: bool,
    pub selection: String,
    pub plugin_id: Option<String>,
    pub provider_name: Option<String>,
    /// 失效时仍保留选择及当时的名称，只有实际可用的连接才有修订。
    pub revision: Option<String>,
    /// 直接绑定仍有效，只需补齐下游依赖，无需在本行重新选择。
    pub waiting_for_dependencies: bool,
    pub problem: Option<String>,
    pub candidates: Vec<ExchangeCandidate>,
    #[serde(skip)]
    selected_version: Option<String>,
}

struct Declaration<'a> {
    kind: ExchangeKind,
    dispatch: Option<EventDispatch>,
    id: &'a str,
    name: &'a str,
    version: &'a str,
    required: bool,
    granted: bool,
}

// 管理页可同时查看两类选择。运行时分开匹配，界面缺失不能封锁服务或进入任务快照。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Settings,
    Backend,
    Ui,
}

fn exchange_available(item: &Installed) -> bool {
    item.services_available() || components::available(item)
}

fn imports(item: &Installed, scope: Scope) -> impl Iterator<Item = Declaration<'_>> {
    let backend = item
        .manifest
        .services
        .iter()
        .filter(move |_| scope != Scope::Ui && item.services_available())
        .flat_map(|s| {
            s.requires
                .iter()
                .map(|d| {
                    (
                        ExchangeKind::Capability,
                        None,
                        &d.id,
                        &d.name,
                        &d.version,
                        d.permission(),
                    )
                })
                .chain(s.subscribes.iter().map(|d| {
                    (
                        ExchangeKind::Event,
                        d.dispatch,
                        &d.id,
                        &d.name,
                        &d.version,
                        d.permission(),
                    )
                }))
        })
        .map(
            move |(kind, dispatch, id, name, version, permission)| Declaration {
                kind,
                dispatch,
                id,
                name,
                version,
                required: item.manifest.permissions.required.contains(&permission),
                granted: item.grants.contains(&permission),
            },
        );
    backend.chain(components::imports(item, scope))
}

/// 连接只需要双方的身份，不把宿主伪装成装有包体、账号或权限清单的插件。
#[derive(Clone, Copy)]
struct Peer<'a> {
    id: &'a str,
    name: &'a str,
    revision: &'a str,
    digest: &'a str,
    enabled: bool,
}

impl<'a> From<&'a Installed> for Peer<'a> {
    fn from(item: &'a Installed) -> Self {
        Self {
            id: &item.manifest.id,
            name: &item.manifest.name,
            revision: &item.revision,
            digest: &item.digest,
            enabled: item.enabled,
        }
    }
}

impl<'a> Peer<'a> {
    fn native() -> Self {
        // 内置实现没有安装包。只按接口身份和版本固定摘要，增删其他模块不撤销本项。
        static DIGEST: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
            super::package::digest(
                format!(
                    "{}:{}:{}:{}",
                    native::ID,
                    native::REVISION,
                    native::VERSION,
                    native::RANGE
                )
                .as_bytes(),
            )
        });
        Self {
            id: native::ID,
            name: native::NAME,
            revision: native::REVISION,
            digest: &DIGEST,
            enabled: true,
        }
    }
}

struct Offer<'a> {
    peer: Peer<'a>,
    available: bool,
    version: &'a str,
    dispatch: Option<EventDispatch>,
    granted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OfferIssue {
    Disabled,
    Unavailable,
    Unauthorized,
    Version,
    Dispatch,
}

impl OfferIssue {
    fn message(self) -> String {
        match self {
            Self::Disabled => "插件已停用",
            Self::Unavailable => "插件与当前设备不兼容或需要重新授权",
            Self::Unauthorized => "插件未获准提供此项能力",
            Self::Version => "版本不符合要求",
            Self::Dispatch => "事件类型或扩展点的结果处理方式不一致",
        }
        .into()
    }
}

impl Offer<'_> {
    fn issue(&self, required: &VersionReq, dispatch: Option<EventDispatch>) -> Option<OfferIssue> {
        if !self.peer.enabled {
            Some(OfferIssue::Disabled)
        } else if !self.available {
            Some(OfferIssue::Unavailable)
        } else if self.dispatch != dispatch {
            Some(OfferIssue::Dispatch)
        } else if !Version::parse(self.version).is_ok_and(|v| required.matches(&v)) {
            Some(OfferIssue::Version)
        } else if !self.granted {
            // 版本不合适时不应引导用户为无法使用的提供方额外授权。
            Some(OfferIssue::Unauthorized)
        } else {
            None
        }
    }

    fn candidate(
        &self,
        required: &VersionReq,
        dispatch: Option<EventDispatch>,
    ) -> ExchangeCandidate {
        let issue = self.issue(required, dispatch);
        ExchangeCandidate {
            plugin_id: self.peer.id.to_owned(),
            name: self.peer.name.to_owned(),
            revision: self.peer.revision.to_owned(),
            version: self.version.to_owned(),
            issue,
            problem: issue.map(OfferIssue::message),
        }
    }
}

type Offers<'a> = HashMap<(ExchangeKind, &'a str), BTreeMap<&'a str, Offer<'a>>>;

fn offers(items: &[Installed], scope: Scope) -> Offers<'_> {
    let mut all = Offers::new();
    for item in items {
        // 无法信任损坏记录中的名称；不可运行的合法候选仍可提示用户处理。
        if !super::valid_label(&item.manifest.name) || !super::valid_plugin_id(&item.manifest.id) {
            continue;
        }
        if scope != Scope::Backend {
            components::offers(item, &mut all);
        }
        let Some(services) = item
            .manifest
            .services
            .as_ref()
            .filter(|_| scope != Scope::Ui)
        else {
            continue;
        };
        for (kind, id, version, permission, dispatch) in services
            .provides
            .iter()
            .map(|p| {
                (
                    ExchangeKind::Capability,
                    &p.id,
                    &p.version,
                    p.permission(),
                    None,
                )
            })
            .chain(services.publishes.iter().map(|p| {
                (
                    ExchangeKind::Event,
                    &p.id,
                    &p.version,
                    p.permission(),
                    p.dispatch,
                )
            }))
        {
            if !super::valid_label(version) {
                continue;
            }
            all.entry((kind, id)).or_default().insert(
                &item.manifest.id,
                Offer {
                    peer: item.into(),
                    available: item.services_available(),
                    version,
                    dispatch,
                    granted: item.grants.contains(&permission),
                },
            );
        }
    }
    if scope != Scope::Ui {
        for contract in native::CONTRACTS {
            all.entry((ExchangeKind::Capability, contract.id))
                .or_default()
                .insert(
                    native::ID,
                    Offer {
                        peer: Peer::native(),
                        available: true,
                        version: native::VERSION,
                        dispatch: None,
                        granted: true,
                    },
                );
        }
    }
    all
}

/// 只有管理页和宿主实际发起的调用可以查看宿主的选择。普通快照里的内置实现
/// 始终是叶子，不能借它进入组合之外的提供方，也不能转回调用方自己。
fn bindings(db: &Connection, items: &[Installed], scope: Scope) -> Result<Vec<ExchangeBinding>> {
    let modules = if scope == Scope::Settings {
        native::CONTRACTS
    } else {
        &[]
    };
    collect_bindings(db, items, scope, modules)
}

/// 运行快照只匹配已选中的实现，不为每个依赖复制所有可选项。
fn collect_bindings(
    db: &Connection,
    items: &[Installed],
    scope: Scope,
    modules: &[native::Contract],
) -> Result<Vec<ExchangeBinding>> {
    let offers = offers(items, scope);
    let mut choices = storage::choices(db)?;
    let mut rows = Vec::new();
    let plugins = items
        .iter()
        .filter(|item| super::valid_plugin_id(&item.manifest.id))
        .flat_map(|item| imports(item, scope).map(move |d| (Peer::from(item), d)));
    let host = modules.iter().map(|contract| {
        (
            Peer::native(),
            Declaration {
                kind: ExchangeKind::Capability,
                dispatch: None,
                id: contract.id,
                name: contract.name,
                version: native::RANGE,
                required: false,
                granted: true,
            },
        )
    });
    for (consumer, d) in plugins.chain(host) {
        let choices_key = (consumer.id.to_owned(), d.kind, d.id.to_owned());
        let offer = offers.get(&(d.kind, d.id));
        let saved = choices.remove(&choices_key).unwrap_or_default();
        // 内置实现不能选自己；没有插件参与时不为每份契约新增一行空设置。
        if consumer.id == native::ID
            && saved.plugin_id.is_none()
            && !offer.is_some_and(|entries| entries.keys().any(|&id| id != native::ID))
        {
            continue;
        }
        let range = VersionReq::parse(d.version).map_err(|_| PluginError::Conflict)?;
        let selected = saved.plugin_id.as_deref().and_then(|id| offer?.get(id));
        let problem = if !d.granted {
            Some("尚未授权这项依赖".into())
        } else if saved.plugin_id.is_none() {
            d.required.then(|| "请先选择兼容的插件".into())
        } else if let Some(selected) = selected {
            selected
                .issue(&range, d.dispatch)
                .map(OfferIssue::message)
                .or_else(|| {
                    (!saved.matches(consumer, selected.peer))
                        .then(|| "原选择已失效，请重新选择".into())
                })
        } else {
            Some("所选插件不可用，请检查安装和授权后重新选择".into())
        };
        let candidates = if scope == Scope::Settings {
            offer
                .into_iter()
                .flat_map(|entries| entries.values())
                .filter(|p| p.peer.id != consumer.id)
                .map(|p| p.candidate(&range, d.dispatch))
                .collect()
        } else {
            Vec::new()
        };
        let valid = selected.filter(|_| problem.is_none());
        rows.push(ExchangeBinding {
            consumer_id: consumer.id.to_owned(),
            consumer_name: consumer.name.to_owned(),
            description: if consumer.id == native::ID {
                native::contract(d.id).map(|c| c.description)
            } else {
                None
            },
            consumer_revision: consumer.revision.to_owned(),
            kind: d.kind,
            dispatch: d.dispatch,
            id: d.id.to_owned(),
            name: d.name.to_owned(),
            version: d.version.to_owned(),
            required: d.required,
            granted: d.granted,
            selection: saved.selection,
            plugin_id: saved.plugin_id,
            provider_name: saved.provider_name,
            revision: valid.map(|p| p.peer.revision.to_owned()),
            waiting_for_dependencies: false,
            selected_version: valid.map(|p| p.version.to_owned()),
            problem,
            candidates,
        });
    }
    if scope != Scope::Ui {
        propagate_missing(&mut rows);
    }
    Ok(rows)
}

pub(super) fn component_bindings(
    db: &Connection,
    items: &[Installed],
) -> Result<Vec<ExchangeBinding>> {
    bindings(db, items, Scope::Ui)
}

/// 预览和运行共用必需依赖的传递规则。A 必需 B、B 必需 C 时，移除 C 后
/// A 也不可用。用队列反向传播，不在手机线程栈上递归未经限制的依赖图。
fn unavailable<'a>(required: impl Iterator<Item = (&'a str, Option<&'a str>)>) -> HashSet<String> {
    let mut missing = VecDeque::new();
    let mut dependents = HashMap::<&str, Vec<&str>>::new();
    for (consumer, provider) in required {
        if let Some(provider) = provider {
            dependents.entry(provider).or_default().push(consumer);
        } else {
            missing.push_back(consumer);
        }
    }
    let mut blocked = HashSet::new();
    while let Some(offline) = missing.pop_front() {
        if blocked.insert(offline.to_owned()) {
            if let Some(parents) = dependents.remove(offline) {
                missing.extend(parents);
            }
        }
    }
    blocked
}

fn propagate_missing(rows: &mut [ExchangeBinding]) {
    let blocked = unavailable(
        rows.iter()
            .filter(|row| row.required && row.kind != ExchangeKind::Component)
            .map(|row| {
                (
                    row.consumer_id.as_str(),
                    row.plugin_id.as_deref().filter(|_| row.revision.is_some()),
                )
            }),
    );
    for row in rows {
        // 可选依赖只让对应入口消失，不阻止使用者的其他操作。
        if row.kind != ExchangeKind::Component
            && row.revision.is_some()
            && row
                .plugin_id
                .as_ref()
                .is_some_and(|id| blocked.contains(id))
        {
            row.revision = None;
            row.waiting_for_dependencies = true;
            row.problem = Some("所选插件缺少必需依赖，请先完成它的设置".into());
        }
    }
}

impl PluginManager {
    pub async fn exchange_bindings(&self) -> Result<Vec<ExchangeBinding>> {
        let registry = self.registry.clone();
        blocking(move || {
            registry.with_db(|db| {
                let tx = db.transaction()?;
                let items = registry::exchange_items(&tx)?;
                let rows = bindings(&tx, &items, Scope::Settings)?;
                tx.commit()?;
                Ok(rows)
            })
        })
        .await
    }

    pub async fn select_exchange(&self, change: ExchangeChange) -> Result<Vec<ExchangeBinding>> {
        let registry = self.registry.clone();
        let mut ticket = self.execution.start(Uuid::new_v4().to_string(), None)?;
        blocking(move || {
            registry.with_db(|db| {
                ticket.check()?;
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let items = registry::exchange_items(&tx)?;
                let rows = bindings(&tx, &items, Scope::Settings)?;
                commit_selections(&registry, tx, &mut ticket, &items, &rows, &[change], None)
            })
        })
        .await
    }
}

/// 单项选择和批量确认使用同一套授权、选择令牌及版本复核。每个依赖至多
/// 写一次。批量计划还会检查新增边之间的环，不能仅检查原图和单条新增边。
fn save_selections(
    db: &Connection,
    items: &[Installed],
    rows: &[ExchangeBinding],
    changes: &[ExchangeChange],
) -> Result<()> {
    let mut installed: HashMap<_, _> = items
        .iter()
        .filter(|p| exchange_available(p) && super::valid_plugin_id(&p.manifest.id))
        .map(|item| (item.manifest.id.as_str(), Peer::from(item)))
        .collect();
    installed.insert(native::ID, Peer::native());
    let mut by_key: HashMap<_, _> = rows
        .iter()
        .map(|row| ((row.consumer_id.as_str(), row.kind, row.id.as_str()), row))
        .collect();
    for change in changes {
        if (change.consumer_id == native::ID || change.plugin_id.as_deref() == Some(native::ID))
            && (change.kind != ExchangeKind::Capability || native::contract(&change.id).is_none())
        {
            return Err(PluginError::Conflict);
        }
        let consumer = installed
            .get(change.consumer_id.as_str())
            .filter(|p| p.revision == change.consumer_revision)
            .ok_or(PluginError::Conflict)?;
        let row = by_key
            .remove(&(change.consumer_id.as_str(), change.kind, change.id.as_str()))
            .filter(|row| row.selection == change.selection)
            .ok_or(PluginError::Conflict)?;
        let provider = match (&change.plugin_id, &change.revision) {
            (Some(id), Some(revision)) => {
                if !row.granted {
                    return Err(PluginError::Denied("请先为当前插件授权这项依赖".into()));
                }
                let candidate = row
                    .candidates
                    .iter()
                    .find(|c| c.plugin_id == *id && c.revision == *revision)
                    .ok_or(PluginError::Conflict)?;
                if let Some(problem) = &candidate.problem {
                    return Err(PluginError::Denied(problem.clone()));
                }
                Some(*installed.get(id.as_str()).ok_or(PluginError::Conflict)?)
            }
            (None, None) => None,
            _ => return Err(PluginError::Conflict),
        };
        storage::save(db, change, *consumer, provider)?;
    }
    Ok(())
}

fn commit_selections(
    registry: &registry::Registry,
    tx: rusqlite::Transaction<'_>,
    ticket: &mut super::execution::Ticket,
    items: &[Installed],
    rows: &[ExchangeBinding],
    changes: &[ExchangeChange],
    ready_root: Option<&str>,
) -> Result<Vec<ExchangeBinding>> {
    let before = super::profiles::MemoryRoutes::capture(&tx, &Impact::new(items, rows))?;
    save_selections(&tx, items, rows, changes)?;
    let updated = bindings(&tx, items, Scope::Settings)?;
    plan::check_cycles(&updated, changes)?;
    components::check_cycles(items, &updated, changes)?;
    if ready_root.is_some_and(|id| {
        updated
            .iter()
            .any(|row| row.consumer_id == id && row.required && row.revision.is_none())
    }) {
        return Err(PluginError::Conflict);
    }
    let invalidated = before.changed(&tx, &Impact::new(items, &updated))?;
    ticket.before_commit()?;
    tx.commit()?;
    invalidated.cancel(ticket);
    let retired: HashMap<_, _> = changes
        .iter()
        .filter(|c| !c.selection.is_empty())
        .map(|c| (c.kind.scope(&c.consumer_id, &c.id), c.selection.as_str()))
        .collect();
    if !retired.is_empty() {
        ticket.invalidate_matching(|t| retired.get(&t.id) == Some(&t.revision.as_str()));
    }
    registry.stores.changed();
    if backend_selections(rows).ne(backend_selections(&updated)) {
        registry.automations.changed();
    }
    Ok(updated)
}

// 同一事务按同一份安装清单的声明顺序生成两次列表。重选会更新令牌；清除本来就
// 不可用的选择和纯界面改动不应使自动化丢掉已经排队的事件。
fn backend_selections(rows: &[ExchangeBinding]) -> impl Iterator<Item = &str> {
    rows.iter()
        .filter(|row| {
            row.consumer_id != native::ID
                && row.kind != ExchangeKind::Component
                && row.granted
                && row.revision.is_some()
        })
        .map(|row| row.selection.as_str())
}
