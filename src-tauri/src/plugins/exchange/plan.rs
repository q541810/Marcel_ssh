//! 依赖检查不执行插件、不探测账号，只为用户正在查看的插件补齐必需项。
//! 预览先列底层服务，再列使用它的插件。确认只传原插件和预览指纹；
//! 所有写入都由宿主在同一个写事务中重新推导。
use std::collections::{HashMap, HashSet};

use rusqlite::TransactionBehavior;
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    bindings, blocking, commit_selections, components, exchange_available, native, registry,
    ExchangeBinding, ExchangeCandidate, ExchangeChange, ExchangeKind, Installed, OfferIssue,
    PluginError, PluginManager, Result, Scope,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Status {
    Ready,
    Connect,
    Optional,
    Unauthorized,
    Ambiguous,
    Missing,
    Incompatible,
    Stale,
    Cycle,
    Blocked,
}

#[derive(Debug, Serialize)]
struct DependencyStep {
    binding: ExchangeBinding,
    status: Status,
    target: Option<ExchangeCandidate>,
    detail: &'static str,
}

#[derive(Debug, Serialize)]
pub struct DependencyPlan {
    fingerprint: String,
    ready: bool,
    steps: Vec<DependencyStep>,
}

/// 只认直接匹配的既有选择。即使它依赖的另一条连接还没配好，也不能把它
/// 当成空白项。主动断开过的行有选择令牌，不能因为另一个插件的检查就接回。
fn assess(row: &ExchangeBinding) -> (Status, Option<&ExchangeCandidate>, &'static str) {
    let result = |status, detail| (status, None, detail);
    if !row.granted {
        return result(
            Status::Unauthorized,
            "当前插件未获准使用此项，请先检查权限。",
        );
    }
    if let Some(id) = &row.plugin_id {
        if let Some(candidate) = row.candidates.iter().find(|c| {
            &c.plugin_id == id
                && c.problem.is_none()
                && Some(&c.version) == row.selected_version.as_ref()
        }) {
            if row.waiting_for_dependencies && !row.required {
                return (
                    Status::Optional,
                    Some(candidate),
                    "保留原选择，缺少下游依赖时跳过此项。",
                );
            }
            let detail = if row.waiting_for_dependencies {
                "保留原选择，补齐下游依赖后可用。"
            } else {
                "已连接，保留原选择。"
            };
            return (Status::Ready, Some(candidate), detail);
        }
        return result(Status::Stale, "原选择已失效，请手动核对并重新选择。");
    }
    if !row.required {
        return result(Status::Optional, "这项能力可选，保留未连接状态。");
    }
    if !row.selection.is_empty() {
        return result(Status::Stale, "之前已断开连接，恢复使用需手动选择。");
    }
    let mut valid = row.candidates.iter().filter(|item| item.problem.is_none());
    if let Some(candidate) = valid.next() {
        return if valid.next().is_some() {
            result(Status::Ambiguous, "有多个兼容选项，请手动选择。")
        } else {
            (
                Status::Connect,
                Some(candidate),
                "只有一个已授权的兼容选项，确认后连接。",
            )
        };
    }
    if row.candidates.is_empty() {
        result(Status::Missing, "本机没有其他插件提供此项能力。")
    } else if row
        .candidates
        .iter()
        .any(|c| c.issue == Some(OfferIssue::Unauthorized))
    {
        result(Status::Unauthorized, "请先核对提供此项能力的插件权限。")
    } else if row
        .candidates
        .iter()
        .all(|c| c.issue == Some(OfferIssue::Version))
    {
        result(Status::Incompatible, "本机提供的版本均不符合要求。")
    } else if row
        .candidates
        .iter()
        .all(|c| matches!(c.issue, Some(OfferIssue::Version | OfferIssue::Dispatch)))
    {
        result(
            Status::Incompatible,
            "本机没有版本和结果处理方式都匹配的事件来源。",
        )
    } else {
        result(
            Status::Blocked,
            "请检查提供方的启用状态、设备兼容性和授权。",
        )
    }
}

type Links<'a> = HashMap<&'a str, Vec<&'a str>>;

/// 显式栈避免安装大量互相依赖的包时占满手机线程栈。
fn postorder<'a>(links: &Links<'a>, roots: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    let mut order = Vec::new();
    let mut stack = Vec::new();
    for root in roots {
        stack.push((root, false));
        while let Some((id, finish)) = stack.pop() {
            if finish {
                order.push(id);
            } else if seen.insert(id) {
                stack.push((id, true));
                if let Some(deps) = links.get(id) {
                    stack.extend(deps.iter().rev().map(|&dep| (dep, false)));
                }
            }
        }
    }
    order
}

/// 两遍遍历找出同一个强连通分量内的边。服务调用与组件嵌套分别构图。
/// 双向可选服务及发布者的订阅回调合法，实际回调重入仍由运行时拒绝。
pub(super) fn cycles<'a>(
    edges: impl Iterator<Item = (&'a str, &'a str)>,
) -> HashSet<(&'a str, &'a str)> {
    let mut links = Links::new();
    let mut reverse = Links::new();
    for (consumer, provider) in edges {
        links.entry(consumer).or_default().push(provider);
        reverse.entry(provider).or_default().push(consumer);
    }
    let order = postorder(&links, links.keys().copied());
    let mut groups = HashMap::new();
    let mut pending = Vec::new();
    for id in order.into_iter().rev() {
        pending.push(id);
        while let Some(peer) = pending.pop() {
            if let std::collections::hash_map::Entry::Vacant(entry) = groups.entry(peer) {
                entry.insert(id);
                if let Some(parents) = reverse.remove(peer) {
                    pending.extend(parents);
                }
            }
        }
    }
    let mut cyclic = HashSet::new();
    for (id, deps) in links {
        for dep in deps {
            if groups[dep] == groups[id] {
                cyclic.insert((id, dep));
            }
        }
    }
    cyclic
}

/// 手动选择与批量确认都在未提交的最终图上检查。其他不相关的旧连接
/// 不能妨碍用户解绑或修复。已撤销的同名包没有 selected_version。
pub(super) fn check_cycles(rows: &[ExchangeBinding], changes: &[ExchangeChange]) -> Result<()> {
    let cyclic = cycles(rows.iter().filter_map(|row| {
        if row.required && row.kind == ExchangeKind::Capability && row.selected_version.is_some() {
            Some((row.consumer_id.as_str(), row.plugin_id.as_deref()?))
        } else {
            None
        }
    }));
    if changes.iter().any(|change| {
        change.kind == ExchangeKind::Capability
            && change
                .plugin_id
                .as_deref()
                .is_some_and(|provider| cyclic.contains(&(change.consumer_id.as_str(), provider)))
    }) {
        return Err(PluginError::Denied(
            "必需服务不能互相依赖，请先选择其他提供方".into(),
        ));
    }
    Ok(())
}

fn resolve(
    root: &str,
    rows: &[ExchangeBinding],
    items: &[Installed],
    scope: Scope,
) -> Vec<DependencyStep> {
    let mut imports = HashMap::new();
    // 插件选用的是内置实现，不是宿主的替代选择。计划不能沿这条边替宿主装配。
    for row in rows
        .iter()
        .filter(|row| row.consumer_id != native::ID)
        .filter(|row| (row.kind == ExchangeKind::Component) == (scope == Scope::Ui))
    {
        imports
            .entry(row.consumer_id.as_str())
            .or_insert_with(Vec::new)
            .push(row);
    }
    let mut choices = HashMap::new();
    let mut depends = Links::new();
    let mut services = Vec::new();
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        let Some(needs) = imports.remove(id) else {
            continue;
        };
        let mut steps = Vec::new();
        for row in needs {
            let (status, target, detail) = assess(row);
            if let Some(target) = target.filter(|_| row.required) {
                let provider = target.plugin_id.as_str();
                depends.entry(id).or_default().push(provider);
                if row.kind == ExchangeKind::Capability {
                    services.push((id, provider));
                }
                pending.push(provider);
            }
            steps.push((row, status, target, detail));
        }
        choices.insert(id, steps);
    }
    let cyclic = cycles(services.into_iter());
    let component_cycles = components::cycles(
        items,
        rows.iter()
            .filter(|row| scope == Scope::Ui && row.kind == ExchangeKind::Component)
            .filter_map(|row| {
                let target = if let Some(selected) =
                    row.plugin_id.as_deref().filter(|_| row.revision.is_some())
                {
                    selected
                } else if choices.contains_key(row.consumer_id.as_str()) {
                    assess(row).1?.plugin_id.as_str()
                } else {
                    return None;
                };
                Some((row.consumer_id.as_str(), row.id.as_str(), target))
            }),
    );
    let mut required = Vec::new();
    for (&id, steps) in &mut choices {
        for (row, status, target, detail) in steps {
            if !row.required {
                continue;
            }
            if row.kind == ExchangeKind::Capability
                && target.is_some_and(|t| cyclic.contains(&(id, t.plugin_id.as_str())))
            {
                *status = Status::Cycle;
                *detail = "必需服务形成循环，请手动改选其中一个提供方。";
            } else if component_cycles.contains(&(id, row.id.as_str())) {
                *status = Status::Cycle;
                *detail = "组件形成循环引用，请手动改选其中一个提供方。";
            }
            let provider = target
                .filter(|_| matches!(*status, Status::Ready | Status::Connect))
                .map(|t| t.plugin_id.as_str());
            required.push((id, provider));
        }
    }
    let unavailable = super::unavailable(required.into_iter());
    let mut output = Vec::new();
    for id in postorder(&depends, std::iter::once(root)) {
        let Some(steps) = choices.remove(id) else {
            continue;
        };
        for (row, mut status, target, mut detail) in steps {
            if row.required
                && status != Status::Cycle
                && target.is_some_and(|t| unavailable.contains(t.plugin_id.as_str()))
            {
                status = Status::Blocked;
                detail = "请先处理所选插件的必需依赖。";
            }
            output.push(DependencyStep {
                binding: row.clone(),
                status,
                target: target.cloned(),
                detail,
            });
        }
    }
    output
}

fn preview(
    id: &str,
    revision: &str,
    items: &[Installed],
    rows: &[ExchangeBinding],
) -> Result<DependencyPlan> {
    if !items
        .iter()
        .any(|item| item.manifest.id == id && item.revision == revision && exchange_available(item))
    {
        return Err(PluginError::Conflict);
    }
    let mut steps = resolve(id, rows, items, Scope::Backend);
    steps.extend(resolve(id, rows, items, Scope::Ui));
    let ready = steps.iter().all(|step| {
        !step.binding.required || matches!(step.status, Status::Ready | Status::Connect)
    });
    // 只比较涉及的插件与依赖，含所有候选修订、授权状态、版本及原选择令牌。
    // 快照未包含服务配置、账号凭据、实际调用入参和包体。
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, &(id, revision, ready, &steps))
        .map_err(|_| PluginError::Storage)?;
    Ok(DependencyPlan {
        fingerprint: format!("{:x}", hash.finalize()),
        ready,
        steps,
    })
}

impl DependencyPlan {
    fn confirmed(self, fingerprint: &str) -> Result<Vec<ExchangeChange>> {
        if self.fingerprint != fingerprint {
            return Err(PluginError::Conflict);
        }
        if !self.ready {
            return Err(PluginError::Denied("请先解决未就绪的必需依赖".into()));
        }
        let mut changes = Vec::new();
        for step in self
            .steps
            .into_iter()
            .filter(|step| step.status == Status::Connect)
        {
            let target = step.target.ok_or(PluginError::Conflict)?;
            let binding = step.binding;
            changes.push(ExchangeChange {
                consumer_id: binding.consumer_id,
                consumer_revision: binding.consumer_revision,
                kind: binding.kind,
                id: binding.id,
                selection: binding.selection,
                plugin_id: Some(target.plugin_id),
                revision: Some(target.revision),
            });
        }
        if changes.is_empty() {
            return Err(PluginError::Denied("没有需要新增的连接".into()));
        }
        Ok(changes)
    }
}

impl PluginManager {
    pub async fn dependency_plan(&self, id: String, revision: String) -> Result<DependencyPlan> {
        let registry = self.registry.clone();
        blocking(move || {
            registry.with_db(|db| {
                let tx = db.transaction()?;
                let items = registry::exchange_items(&tx)?;
                let rows = bindings(&tx, &items, Scope::Settings)?;
                let plan = preview(&id, &revision, &items, &rows)?;
                tx.commit()?;
                Ok(plan)
            })
        })
        .await
    }

    pub async fn apply_dependencies(
        &self,
        id: String,
        revision: String,
        fingerprint: String,
    ) -> Result<Vec<ExchangeBinding>> {
        let registry = self.registry.clone();
        let mut ticket = self.execution.start(Uuid::new_v4().to_string(), None)?;
        blocking(move || {
            registry.with_db(|db| {
                ticket.check()?;
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let items = registry::exchange_items(&tx)?;
                let rows = bindings(&tx, &items, Scope::Settings)?;
                let changes = preview(&id, &revision, &items, &rows)?.confirmed(&fingerprint)?;
                commit_selections(
                    &registry,
                    tx,
                    &mut ticket,
                    &items,
                    &rows,
                    &changes,
                    Some(&id),
                )
            })
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_chains_do_not_recurse_and_cycles_do_not_swallow_their_dependents() {
        let names: Vec<_> = (0..8192).map(|i| i.to_string()).collect();
        let mut edges: Vec<_> = names
            .windows(2)
            .map(|pair| (pair[0].as_str(), pair[1].as_str()))
            .collect();
        let graph = edges.iter().map(|&(a, b)| (a, vec![b])).collect();
        assert!(postorder(&graph, std::iter::once("0"))
            .iter()
            .copied()
            .eq(names.iter().rev().map(String::as_str)));
        edges.extend([("8191", "8189"), ("8191", "8188"), ("0", "8188")]);
        assert_eq!(
            cycles(edges.into_iter()),
            HashSet::from([
                ("8188", "8189"),
                ("8189", "8190"),
                ("8190", "8191"),
                ("8191", "8189"),
                ("8191", "8188")
            ])
        );
    }
}
