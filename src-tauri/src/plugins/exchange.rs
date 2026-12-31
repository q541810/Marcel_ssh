//! 插件之间的能力调用、事件订阅只在本机显式连接。依赖指向一项有版本的
//! 能力，安装顺序不参与选择。设置页和运行快照共用同一套匹配与授权检查。
mod impact;
mod routes;
mod storage;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, VecDeque};

use rusqlite::{Connection, TransactionBehavior};
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{manager::blocking, registry, Installed, PluginError, PluginManager, Result};

pub(super) use impact::{impact, Impact, Reach};
pub(crate) use routes::ExchangeSnapshot;
pub(super) use routes::{snapshot, ExchangeRoute};
pub(super) use storage::{advance, init};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ExchangeKind {
    Capability,
    Event,
}

impl ExchangeKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Capability => "capability",
            Self::Event => "event",
        }
    }

    fn scope(self, consumer: &str, id: &str) -> String {
        format!("exchange:{consumer}:{}:{id}", self.as_str())
    }

    /// 订阅由接收者配置，真正得到数据的是订阅者。运行与记忆隔离共用这个方向。
    fn direction<T>(self, consumer: T, provider: T) -> (T, T) {
        match self {
            Self::Capability => (consumer, provider),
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
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExchangeBinding {
    pub consumer_id: String,
    pub consumer_name: String,
    pub consumer_revision: String,
    pub kind: ExchangeKind,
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
    id: &'a str,
    name: &'a str,
    version: &'a str,
    permission: String,
}

fn imports(item: &Installed) -> impl Iterator<Item = Declaration<'_>> {
    item.manifest.services.iter().flat_map(|s| {
        s.requires
            .iter()
            .map(|d| Declaration {
                kind: ExchangeKind::Capability,
                id: &d.id,
                name: &d.name,
                version: &d.version,
                permission: d.permission(),
            })
            .chain(s.subscribes.iter().map(|d| Declaration {
                kind: ExchangeKind::Event,
                id: &d.id,
                name: &d.name,
                version: &d.version,
                permission: d.permission(),
            }))
    })
}

struct Offer<'a> {
    item: &'a Installed,
    version: &'a str,
    granted: bool,
}

impl Offer<'_> {
    fn problem(&self, required: &VersionReq) -> Option<String> {
        if !self.item.enabled {
            Some("插件已停用".into())
        } else if !self.item.services_available() {
            Some("插件与当前设备不兼容或需要重新授权".into())
        } else if !self.granted {
            Some("插件未获准提供此项能力".into())
        } else if !Version::parse(self.version).is_ok_and(|v| required.matches(&v)) {
            Some("版本不符合要求".into())
        } else {
            None
        }
    }

    fn candidate(&self, required: &VersionReq) -> ExchangeCandidate {
        ExchangeCandidate {
            plugin_id: self.item.manifest.id.clone(),
            name: self.item.manifest.name.clone(),
            revision: self.item.revision.clone(),
            version: self.version.to_owned(),
            problem: self.problem(required),
        }
    }
}

type Offers<'a> = HashMap<(ExchangeKind, &'a str), BTreeMap<&'a str, Offer<'a>>>;

fn offers(items: &[Installed]) -> Offers<'_> {
    let mut all = Offers::new();
    for item in items {
        let Some(services) = &item.manifest.services else {
            continue;
        };
        // 无法信任损坏记录中的名称；不可运行的合法候选仍可提示用户处理。
        if !super::valid_label(&item.manifest.name) || !super::valid_plugin_id(&item.manifest.id) {
            continue;
        }
        for (kind, id, version, permission) in services
            .provides
            .iter()
            .map(|p| (ExchangeKind::Capability, &p.id, &p.version, p.permission()))
            .chain(
                services
                    .publishes
                    .iter()
                    .map(|p| (ExchangeKind::Event, &p.id, &p.version, p.permission())),
            )
        {
            if !super::valid_label(version) {
                continue;
            }
            all.entry((kind, id)).or_default().insert(
                &item.manifest.id,
                Offer {
                    item,
                    version,
                    granted: item.grants.contains(&permission),
                },
            );
        }
    }
    all
}

/// 运行快照只匹配已选中的实现，不为每个依赖复制所有可选项。
fn bindings(
    db: &Connection,
    items: &[Installed],
    show_candidates: bool,
) -> Result<Vec<ExchangeBinding>> {
    let offers = offers(items);
    let mut choices = storage::choices(db)?;
    let mut rows = Vec::new();
    for item in items.iter().filter(|item| item.services_available()) {
        let consumer = &item.manifest.id;
        for d in imports(item) {
            let required = item.manifest.permissions.required.contains(&d.permission);
            let granted = item.grants.contains(&d.permission);
            let range = VersionReq::parse(d.version).map_err(|_| PluginError::Conflict)?;
            let choices_key = (consumer.clone(), d.kind, d.id.to_owned());
            let offer = offers.get(&(d.kind, d.id));
            let saved = choices.remove(&choices_key).unwrap_or_default();
            let selected = saved.plugin_id.as_deref().and_then(|id| offer?.get(id));
            let problem = if !granted {
                Some("尚未授权这项依赖".into())
            } else if saved.plugin_id.is_none() {
                required.then(|| "请先选择兼容的插件".into())
            } else if let Some(selected) = selected {
                selected.problem(&range).or_else(|| {
                    (!saved.matches(item, selected.item)).then(|| "原选择已失效，请重新选择".into())
                })
            } else {
                Some("所选插件不可用，请检查安装和授权后重新选择".into())
            };
            let candidates = if show_candidates {
                offer
                    .into_iter()
                    .flat_map(|entries| entries.values())
                    .filter(|p| p.item.manifest.id != *consumer)
                    .map(|p| p.candidate(&range))
                    .collect()
            } else {
                Vec::new()
            };
            let valid = selected.filter(|_| problem.is_none());
            rows.push(ExchangeBinding {
                consumer_id: consumer.clone(),
                consumer_name: item.manifest.name.clone(),
                consumer_revision: item.revision.clone(),
                kind: d.kind,
                id: d.id.to_owned(),
                name: d.name.to_owned(),
                version: d.version.to_owned(),
                required,
                granted,
                selection: saved.selection,
                plugin_id: saved.plugin_id,
                provider_name: saved.provider_name,
                revision: valid.map(|p| p.item.revision.clone()),
                waiting_for_dependencies: false,
                selected_version: valid.map(|p| p.version.to_owned()),
                problem,
                candidates,
            });
        }
    }
    propagate_missing(&mut rows);
    Ok(rows)
}

/// A 必需 B、B 必需 C 时，移除 C 后 A 也应显示不可用。可选依赖只让
/// 对应能力消失。用队列反向传播，不在手机线程栈上递归未经限制的依赖图。
fn propagate_missing(rows: &mut [ExchangeBinding]) {
    let mut missing = VecDeque::new();
    let mut dependents = HashMap::<String, Vec<usize>>::new();
    for (index, row) in rows.iter().enumerate() {
        if row.revision.is_some() {
            if let Some(provider) = &row.plugin_id {
                dependents.entry(provider.clone()).or_default().push(index);
            }
        } else if row.required {
            missing.push_back(row.consumer_id.clone());
        }
    }
    while let Some(offline) = missing.pop_front() {
        let Some(indices) = dependents.remove(&offline) else {
            continue;
        };
        for index in indices {
            let row = &mut rows[index];
            row.revision = None;
            row.waiting_for_dependencies = true;
            row.problem = Some("所选插件缺少必需依赖，请先完成它的设置".into());
            if row.required {
                missing.push_back(row.consumer_id.clone());
            }
        }
    }
}

/// 拒绝必需服务互相等待。可选的双向操作及服务发布回调是有效用法，
/// 只在实际执行链重入时拒绝，不能把订阅边当成同方向的同步调用。
fn required_cycle(rows: &[ExchangeBinding], change: &ExchangeChange, provider: &str) -> bool {
    if change.kind != ExchangeKind::Capability {
        return false;
    }
    // selected_version 只在双方修订与授权匹配时存在。下游配置未完成的连接
    // 仍算已选，已撤销、尚未重选的同名包不能在这里造成假环。
    let mut links = HashMap::<&str, Vec<&str>>::new();
    for row in rows.iter().filter(|row| {
        row.required && row.kind == ExchangeKind::Capability && row.selected_version.is_some()
    }) {
        if let Some(selected) = &row.plugin_id {
            links.entry(&row.consumer_id).or_default().push(selected);
        }
    }
    let mut pending = vec![provider];
    while let Some(id) = pending.pop() {
        if id == change.consumer_id {
            return true;
        }
        if let Some(next) = links.remove(id) {
            pending.extend(next);
        }
    }
    false
}

impl PluginManager {
    pub async fn exchange_bindings(&self) -> Result<Vec<ExchangeBinding>> {
        let registry = self.registry.clone();
        blocking(move || {
            registry.with_db(|db| {
                let tx = db.transaction()?;
                let items = registry::exchange_items(&tx)?;
                let rows = bindings(&tx, &items, true)?;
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
                let consumer = items
                    .iter()
                    .find(|p| {
                        p.manifest.id == change.consumer_id
                            && p.revision == change.consumer_revision
                            && p.services_available()
                    })
                    .ok_or(PluginError::Conflict)?;
                let rows = bindings(&tx, &items, true)?;
                let row = rows
                    .iter()
                    .find(|row| {
                        row.consumer_id == change.consumer_id
                            && row.kind == change.kind
                            && row.id == change.id
                            && row.selection == change.selection
                    })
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
                        if row.required && required_cycle(&rows, &change, id) {
                            return Err(PluginError::Denied(
                                "必需服务不能互相依赖，请先选择其他提供方".into(),
                            ));
                        }
                        Some(
                            items
                                .iter()
                                .find(|p| p.manifest.id == *id)
                                .ok_or(PluginError::Conflict)?,
                        )
                    }
                    (None, None) => None,
                    _ => return Err(PluginError::Conflict),
                };
                let before =
                    super::profiles::MemoryRoutes::capture(&tx, &Impact::new(&items, &rows))?;
                storage::save(&tx, &change, consumer, provider)?;
                let updated = bindings(&tx, &items, true)?;
                let invalidated = before.changed(&tx, &Impact::new(&items, &updated))?;
                ticket.before_commit()?;
                tx.commit()?;
                invalidated.cancel(&ticket);
                ticket.invalidate(
                    &change.kind.scope(&change.consumer_id, &change.id),
                    &change.selection,
                );
                Ok(updated)
            })
        })
        .await
    }
}
