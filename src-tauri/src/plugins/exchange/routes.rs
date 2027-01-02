//! 快照只保存本轮允许的边，不携带插件设置、账号或包体。消费端选择另一实现时
//! 旧快照只能失败；即使两次选择的插件、修订都相同，也不能复用旧调用权。
use std::collections::BTreeMap;
use std::sync::Arc;

use rusqlite::{params, Connection};

use super::{
    bindings, blocking, collect_bindings, native, registry, storage, ExchangeBinding, ExchangeKind,
    Installed, Peer, PluginError, PluginManager, Result, Scope,
};
use crate::plugins::{valid_plugin_id, ExtensionTarget};

#[derive(Clone, Debug)]
pub(in crate::plugins) struct ExchangeRoute {
    pub target: ExtensionTarget,
    pub version: String,
    pub selection: String,
    source: ExtensionTarget,
    kind: ExchangeKind,
    id: String,
}

impl ExchangeRoute {
    fn from_binding(row: ExchangeBinding) -> Result<Self> {
        let consumer = ExtensionTarget {
            id: row.consumer_id,
            revision: row.consumer_revision,
            selection: None,
        };
        let provider = ExtensionTarget {
            id: row.plugin_id.ok_or(PluginError::Conflict)?,
            revision: row.revision.ok_or(PluginError::Conflict)?,
            selection: None,
        };
        let (source, target) = row.kind.direction(consumer, provider);
        Ok(Self {
            source,
            target,
            selection: row.selection,
            kind: row.kind,
            id: row.id,
            version: row.selected_version.ok_or(PluginError::Conflict)?,
        })
    }

    pub(in crate::plugins) fn module_id(&self) -> &str {
        &self.id
    }

    pub fn source(&self) -> ExtensionTarget {
        self.source.clone()
    }

    /// 事件的选择者是订阅方，调用的方向与服务相反。
    fn endpoints(&self) -> (&ExtensionTarget, &ExtensionTarget) {
        self.kind.direction(&self.source, &self.target)
    }

    pub fn scope(&self) -> String {
        self.kind.scope(&self.endpoints().0.id, &self.id)
    }

    /// 可在写入本机存储的同一事务中复核，避免先检查、再被另一进程换包。
    pub fn check(&self, db: &Connection) -> Result<()> {
        let (consumer, provider) = self.endpoints();
        let host = Peer::native();
        if consumer.id == provider.id
            || [consumer, provider]
                .iter()
                .any(|p| p.id != host.id && !valid_plugin_id(&p.id))
            || ((consumer.id == host.id || provider.id == host.id)
                && (self.kind != ExchangeKind::Capability
                    || native::contract(&self.id).is_none()
                    || (provider.id == host.id && self.version != native::VERSION)))
        {
            return Err(PluginError::Conflict);
        }
        // 内置端只认当前宿主的固定身份，另一端必须仍是原安装包。即使出现同名的
        // 损坏安装记录，也不能用它替代内置端的修订和摘要。
        let mut check = db.prepare_cached(
            "SELECT EXISTS(
               SELECT 1 FROM plugin_exchange_bindings b
               LEFT JOIN plugins c ON c.id=b.consumer_id AND c.revision=b.consumer_revision AND c.digest=b.consumer_digest
               LEFT JOIN plugins p ON p.id=b.plugin_id AND p.revision=b.revision AND p.digest=b.digest
               WHERE b.consumer_id=?1 AND b.kind=?2 AND b.id=?3 AND b.selection=?4
                 AND b.consumer_revision=?5 AND b.plugin_id=?6 AND b.revision=?7
                 AND CASE WHEN b.consumer_id=?8 THEN b.consumer_revision=?9 AND b.consumer_digest=?10 ELSE c.enabled=1 END
                 AND CASE WHEN b.plugin_id=?8 THEN b.revision=?9 AND b.digest=?10 ELSE p.enabled=1 END)",
        )?;
        let valid: bool = check.query_row(
            params![
                consumer.id,
                self.kind.as_str(),
                self.id,
                self.selection,
                consumer.revision,
                provider.id,
                provider.revision,
                host.id,
                host.revision,
                host.digest
            ],
            |row| row.get(0),
        )?;
        if !valid {
            return Err(PluginError::Conflict);
        }
        Ok(())
    }
}

/// 调用方在同一读事务内固定宿主入口和下游选择，不能在调度前重新装配依赖。
/// 未选择插件才使用内置实现，失效或缺少传递依赖时报错。
pub(in crate::plugins) fn module_plan(
    db: &Connection,
    id: &str,
) -> Result<Option<(ExchangeRoute, ExchangeSnapshot)>> {
    let contract = native::contract(id).ok_or(PluginError::Conflict)?;
    if !storage::module_selected(db, id)? {
        return Ok(None);
    }
    let items = registry::exchange_items(db)?;
    let mut rows = collect_bindings(db, &items, Scope::Backend, std::slice::from_ref(contract))?;
    // 宿主入边只归本次调用，不能进入插件快照，否则同名反向调用会回到覆盖插件。
    let row = rows
        .pop()
        .filter(|row| row.consumer_id == native::ID && row.id == id)
        .ok_or(PluginError::Conflict)?;
    if let Some(problem) = &row.problem {
        return Err(PluginError::Denied(format!("「{}」：{problem}", row.name)));
    }
    let route = ExchangeRoute::from_binding(row)?;
    let snapshot = assemble_snapshot(&items, || Ok(rows))?;
    Ok(Some((route, snapshot)))
}

#[cfg(test)]
pub(in crate::plugins) fn module_route(db: &Connection, id: &str) -> Result<Option<ExchangeRoute>> {
    Ok(module_plan(db, id)?.map(|(route, _)| route))
}

#[derive(Debug, Default)]
struct Endpoints {
    revision: String,
    problem: Option<String>,
    required: Vec<ExchangeRoute>,
    // events 按发布者登记回调；依赖变化则应按订阅者登记选择，不能反向通知。
    optional_subscriptions: Vec<String>,
    calls: BTreeMap<String, Option<ExchangeRoute>>,
    events: BTreeMap<String, Vec<ExchangeRoute>>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ExchangeSnapshot(Arc<BTreeMap<String, Endpoints>>);

impl ExchangeSnapshot {
    fn endpoints(&self, id: &str, revision: &str) -> Result<&Endpoints> {
        let endpoints = self
            .0
            .get(id)
            .filter(|p| p.revision == revision)
            .ok_or(PluginError::Conflict)?;
        if let Some(problem) = &endpoints.problem {
            return Err(PluginError::Denied(problem.clone()));
        }
        Ok(endpoints)
    }

    pub(crate) fn check_required(&self, id: &str, revision: &str) -> Result<()> {
        self.endpoints(id, revision).map(|_| ())
    }

    pub(in crate::plugins) fn required_routes(
        &self,
        id: &str,
        revision: &str,
    ) -> Result<Vec<ExchangeRoute>> {
        Ok(self.endpoints(id, revision)?.required.clone())
    }

    /// A 依赖 B、B 依赖 C 时，C 被撤销也要使 A 的旧快照失效。
    /// 执行和界面只读共用这条路径，订阅按依赖方向验证发布者。
    pub(in crate::plugins) fn visit_required(
        &self,
        id: &str,
        revision: &str,
        mut visit: impl FnMut(ExchangeRoute) -> Result<()>,
    ) -> Result<()> {
        let mut pending = vec![(id.to_owned(), revision.to_owned())];
        let mut seen = std::collections::HashSet::new();
        while let Some((id, revision)) = pending.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            for route in self.required_routes(&id, &revision)? {
                let peer = if route.target.id == id {
                    &route.source
                } else {
                    &route.target
                };
                pending.push((peer.id.clone(), peer.revision.clone()));
                visit(route)?;
            }
        }
        Ok(())
    }

    /// 生命周期只关心本插件选定的直接依赖和沿必需边传递的选择，不包括
    /// 订阅本插件的其他插件，也不包括必需提供方自己的可选依赖。
    pub(in crate::plugins) fn dependency_selections(
        &self,
        id: &str,
        revision: &str,
    ) -> Result<Vec<String>> {
        let endpoints = self.endpoints(id, revision)?;
        let mut selections = endpoints.optional_subscriptions.clone();
        selections.extend(
            endpoints
                .calls
                .values()
                .flatten()
                .map(|route| route.selection.clone()),
        );
        self.visit_required(id, revision, |route| {
            selections.push(route.selection);
            Ok(())
        })?;
        selections.sort_unstable();
        selections.dedup();
        Ok(selections)
    }

    /// 长任务可能在另一进程恢复，须核对启动时可到达的协作双方和具体选择。
    /// 仅遍历这个入口相关的边；无关插件的切换不会使任务失效。
    pub(in crate::plugins) fn job_routes(
        &self,
        root: &ExtensionTarget,
    ) -> Result<Vec<ExchangeRoute>> {
        let mut routes = BTreeMap::new();
        let mut pending = vec![(root.clone(), true)];
        let mut seen = std::collections::HashSet::new();
        while let Some((item, can_send)) = pending.pop() {
            if !seen.insert((item.id.clone(), can_send)) {
                continue;
            }
            let endpoints = self.endpoints(&item.id, &item.revision)?;
            // 必需订阅按依赖方向验证发布者是否就绪。发布者没有接收本任务
            // 数据的路径时，其余可选服务及订阅者与这份检查点无关。
            for route in &endpoints.required {
                let peer = if route.target.id == item.id {
                    &route.source
                } else {
                    &route.target
                };
                pending.push((peer.clone(), false));
                routes.insert(&route.selection, route.clone());
            }
            if !can_send {
                continue;
            }
            for route in endpoints
                .calls
                .values()
                .flatten()
                .chain(endpoints.events.values().flatten())
            {
                pending.push((route.target.clone(), true));
                routes.insert(&route.selection, route.clone());
            }
        }
        Ok(routes.into_values().collect())
    }

    /// 从实际调度使用的快照注入依赖，不列出候选包或其他会话的连接。
    /// 读取版本和订阅数后，后续步骤与结果也必须受所观察的选择约束。
    pub(in crate::plugins) fn modules(
        &self,
        id: &str,
        revision: &str,
        chain: &crate::plugins::dispatch::Chain,
    ) -> Result<String> {
        let endpoints = self.endpoints(id, revision)?;
        let mut services = BTreeMap::new();
        let mut events = BTreeMap::new();
        for (name, route) in &endpoints.calls {
            if let Some(route) = route {
                chain.observe_store(self, route)?;
                services.insert(name, serde_json::json!({"version":route.version}));
            }
        }
        for (name, routes) in &endpoints.events {
            for route in routes {
                chain.observe_store(self, route)?;
            }
            events.insert(name, serde_json::json!({"listeners":routes.len()}));
        }
        Ok(serde_json::json!({"modules":{"services":services,"events":events}}).to_string())
    }

    /// 只暴露已授权、已选择且双方都就绪的能力标识。
    pub(in crate::plugins) fn available(&self, id: &str, revision: &str) -> Result<Vec<String>> {
        Ok(self
            .endpoints(id, revision)?
            .calls
            .iter()
            .filter(|(_, route)| route.is_some())
            .map(|(name, _)| name.clone())
            .collect())
    }

    pub(in crate::plugins) fn call(
        &self,
        id: &str,
        revision: &str,
        capability: &str,
    ) -> Result<Option<ExchangeRoute>> {
        self.endpoints(id, revision)?
            .calls
            .get(capability)
            .cloned()
            .ok_or_else(|| PluginError::Denied("插件未获准调用这项能力".into()))
    }

    pub(in crate::plugins) fn subscribers(
        &self,
        id: &str,
        revision: &str,
        event: &str,
    ) -> Result<Vec<ExchangeRoute>> {
        self.endpoints(id, revision)?
            .events
            .get(event)
            .cloned()
            .ok_or_else(|| PluginError::Denied("插件未获准发布此事件".into()))
    }

    pub(in crate::plugins) fn targets(
        &self,
        id: &str,
        revision: &str,
    ) -> Result<Vec<ExtensionTarget>> {
        let endpoints = self.endpoints(id, revision)?;
        let mut targets = BTreeMap::new();
        for route in endpoints
            .calls
            .values()
            .flatten()
            .chain(endpoints.events.values().flatten())
        {
            // 纯函数没有插件实例，只参与授权和取消，不计入调度的峰值名额。
            if route.target.id != native::ID {
                targets.insert(&route.target.id, &route.target);
            }
        }
        Ok(targets.into_values().cloned().collect())
    }
}

/// 必需项未就绪时阻止该插件的入口，但不阻塞其他插件。订阅者尚未完成
/// 自己的依赖配置时不接收事件，以免它的错误拖累发布者。
fn attach(all: &mut BTreeMap<String, Endpoints>, row: ExchangeBinding) -> Result<()> {
    let owner = all.get_mut(&row.consumer_id).ok_or(PluginError::Conflict)?;
    if !row.granted || row.revision.is_none() {
        if row.granted && row.kind == ExchangeKind::Capability {
            owner.calls.insert(row.id.clone(), None);
        }
        if row.required && owner.problem.is_none() {
            owner.problem = Some(format!(
                "插件「{}」的必需依赖「{}」尚未就绪，请在「本机插件」中检查授权并选择兼容的提供方",
                row.consumer_name, row.name,
            ));
        }
        return Ok(());
    }
    let required = row.required;
    let route = ExchangeRoute::from_binding(row)?;
    if required {
        owner.required.push(route.clone());
    } else if route.kind == ExchangeKind::Event {
        owner.optional_subscriptions.push(route.selection.clone());
    }
    match route.kind {
        ExchangeKind::Capability => {
            owner.calls.insert(route.id.clone(), Some(route));
        }
        ExchangeKind::Component => return Err(PluginError::Conflict),
        ExchangeKind::Event => {
            all.get_mut(&route.source.id)
                .and_then(|p| p.events.get_mut(&route.id))
                .ok_or(PluginError::Conflict)?
                .push(route);
        }
    }
    Ok(())
}

pub(in crate::plugins) fn snapshot(
    db: &Connection,
    items: Option<&[Installed]>,
) -> Result<ExchangeSnapshot> {
    let loaded;
    let items = if let Some(items) = items {
        items
    } else {
        loaded = registry::exchange_items(db)?;
        &loaded
    };
    assemble_snapshot(items, || bindings(db, items, Scope::Backend))
}

/// 普通快照在没有协作端点时不查选择表；宿主调用则复用已核验的同一批连接。
fn assemble_snapshot(
    items: &[Installed],
    load_rows: impl FnOnce() -> Result<Vec<ExchangeBinding>>,
) -> Result<ExchangeSnapshot> {
    let mut endpoints = BTreeMap::new();
    for item in items
        .iter()
        .filter(|item| item.services_available() && valid_plugin_id(&item.manifest.id))
    {
        let Some(s) = item
            .manifest
            .services
            .as_ref()
            .filter(|s| s.has_contracts())
        else {
            continue;
        };
        let events = s
            .publishes
            .iter()
            .filter(|p| item.grants.contains(&p.permission()))
            .map(|p| (p.id.clone(), Vec::new()))
            .collect();
        endpoints.insert(
            item.manifest.id.clone(),
            Endpoints {
                revision: item.revision.clone(),
                events,
                ..Endpoints::default()
            },
        );
    }
    if !endpoints.is_empty() {
        let rows = load_rows()?;
        if rows
            .iter()
            .any(|row| row.plugin_id.as_deref() == Some(native::ID) && row.revision.is_some())
        {
            // 必需依赖、长任务及 modules 查询都能遍历到此叶子，但没有宿主的出边。
            endpoints.insert(
                native::ID.into(),
                Endpoints {
                    revision: native::REVISION.into(),
                    ..Endpoints::default()
                },
            );
        }
        // 先处理必需依赖缺失，再接入已授权的订阅者。保留同一事件内按插件 id
        // 的顺序，即使调用方为同一事务提供的 items 尚未排序。
        let mut subscriptions = Vec::new();
        for row in rows {
            if row.kind == ExchangeKind::Event && row.revision.is_some() {
                subscriptions.push(row);
            } else {
                attach(&mut endpoints, row)?;
            }
        }
        subscriptions.sort_unstable_by(|a, b| a.consumer_id.cmp(&b.consumer_id));
        for row in subscriptions {
            if endpoints
                .get(&row.consumer_id)
                .is_some_and(|p| p.problem.is_none())
            {
                attach(&mut endpoints, row)?;
            }
        }
    }
    Ok(ExchangeSnapshot(Arc::new(endpoints)))
}

impl PluginManager {
    pub(crate) async fn exchange_snapshot(&self) -> Result<ExchangeSnapshot> {
        let registry = self.registry.clone();
        blocking(move || {
            registry.with_db(|db| {
                let tx = db.transaction()?;
                let result = snapshot(&tx, None)?;
                tx.commit()?;
                Ok(result)
            })
        })
        .await
    }
}
