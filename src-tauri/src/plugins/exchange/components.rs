//! 组件选择复用协作的版本、双边授权和选择令牌。静态 UI 没有服务实例，
//! 因此不要求 services，也不把服务依赖或订阅者当成组件的子树。
use std::collections::{HashMap, HashSet};

use super::{
    plan, Declaration, ExchangeBinding, ExchangeChange, ExchangeKind, Installed, Offer, Offers,
    PluginError, Result, Scope,
};
use crate::plugins::Device;

pub(super) fn available(item: &Installed) -> bool {
    item.enabled && !item.needs_regrant && item.problem.is_none() && item.manifest.needs_ui_212()
}

fn active_imports(item: &Installed, scope: Scope) -> HashSet<&str> {
    if scope == Scope::Backend {
        return HashSet::new();
    }
    item.granted_ui()
        .flat_map(|entry| entry.component_imports().map(|(name, _)| name))
        .collect()
}

pub(super) fn imports(item: &Installed, scope: Scope) -> impl Iterator<Item = Declaration<'_>> {
    let enabled = scope != Scope::Backend && available(item);
    let active = active_imports(item, scope);
    let mut seen = HashSet::new();
    item.manifest
        .ui
        .iter()
        .filter(move |entry| enabled && entry.supports(Device::CURRENT.platform))
        .flat_map(|entry| entry.component_imports())
        .filter(move |&(id, _)| seen.insert(id))
        .map(move |(id, version)| {
            let permission = format!("component.use:{id}");
            Declaration {
                kind: ExchangeKind::Component,
                dispatch: None,
                id,
                name: id,
                version,
                required: item.manifest.permissions.required.contains(&permission),
                granted: item.grants.contains(&permission) && active.contains(id),
            }
        })
}

pub(super) fn offers<'a>(item: &'a Installed, all: &mut Offers<'a>) {
    let permissions = &item.manifest.permissions;
    for entry in item
        .manifest
        .ui
        .iter()
        .filter(|entry| entry.is_component() && entry.supports(Device::CURRENT.platform))
    {
        let Some(version) = entry
            .version
            .as_deref()
            .filter(|v| crate::plugins::valid_label(v))
        else {
            continue;
        };
        let share = entry.component_share_permission();
        if !permissions.required.contains(&share) && !permissions.optional.contains(&share) {
            continue;
        }
        all.entry((ExchangeKind::Component, &entry.id))
            .or_default()
            .insert(
                &item.manifest.id,
                Offer {
                    peer: item.into(),
                    version,
                    available: available(item),
                    dispatch: None,
                    granted: item.grants.contains(&entry.permission())
                        && item.grants.contains(&share),
                },
            );
    }
}

/// 同一对插件可以互用不相关的组件。按「插件、定义」而非插件判断循环，
/// 还要计入中途经过的包内引用，不能只看两个对外分享的入口。
pub(super) fn cycles<'a>(
    items: &'a [Installed],
    selections: impl Iterator<Item = (&'a str, &'a str, &'a str)>,
) -> HashSet<(&'a str, &'a str)> {
    let targets: HashMap<_, _> = selections
        .map(|(owner, id, provider)| ((owner, id), provider))
        .collect();
    if targets.is_empty() {
        return HashSet::new();
    }
    // 多条边可共用同一长标识，按节点分配一次，避免在收集每条边时重复拼接。
    let mut names = HashMap::new();
    for item in items {
        let owner = item.manifest.id.as_str();
        for entry in item.granted_ui().filter(|entry| entry.is_component()) {
            names.insert((owner, entry.id.as_str()), format!("{owner}:{}", entry.id));
        }
    }
    let mut edges = Vec::new();
    for item in items {
        let owner = item.manifest.id.as_str();
        for entry in item.granted_ui().filter(|entry| entry.is_component()) {
            let source = names[&(owner, entry.id.as_str())].as_str();
            for (id, external) in entry.component_dependencies() {
                let provider = if external {
                    let Some(&provider) = targets.get(&(owner, id)) else {
                        continue;
                    };
                    provider
                } else {
                    owner
                };
                if let Some(target) = names.get(&(provider, id)) {
                    edges.push((source, target.as_str(), external.then_some((owner, id))));
                }
            }
        }
    }
    let cyclic = plan::cycles(edges.iter().map(|&(from, to, _)| (from, to)));
    edges
        .into_iter()
        .filter_map(|(from, to, binding)| binding.filter(|_| cyclic.contains(&(from, to))))
        .collect()
}

/// 只拒绝本次新增的成环选择，断开操作和不相关的已有选择不受影响。
pub(super) fn check_cycles(
    items: &[Installed],
    rows: &[ExchangeBinding],
    changes: &[ExchangeChange],
) -> Result<()> {
    let mut changed = changes
        .iter()
        .filter(|change| change.kind == ExchangeKind::Component && change.plugin_id.is_some())
        .peekable();
    if changed.peek().is_none() {
        return Ok(());
    }
    let cyclic = cycles(
        items,
        rows.iter()
            .filter(|row| row.kind == ExchangeKind::Component && row.revision.is_some())
            .filter_map(|row| {
                Some((
                    row.consumer_id.as_str(),
                    row.id.as_str(),
                    row.plugin_id.as_deref()?,
                ))
            }),
    );
    if changed.any(|change| cyclic.contains(&(change.consumer_id.as_str(), change.id.as_str()))) {
        return Err(PluginError::Denied(
            "组件不能循环引用，请改选其他提供方".into(),
        ));
    }
    Ok(())
}
