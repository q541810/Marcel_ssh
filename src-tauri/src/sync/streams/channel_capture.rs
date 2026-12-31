//! 配置捕获有两个入口：日常扫描和落地写锁内的二次捕获。两者都要在生成
//! 操作之前验证本机删除记录，不能把配置重置或旧备份里的缺项当成用户删除。

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;
use uuid::Uuid;

use super::super::core::{export_all_at, Hlc, Op, OpKind, Platform, ScopeRules, Seg};
use super::super::engine::ApplyMode;
use super::super::ledger::Ledger;
use super::super::sources::{pending_edit_guard, RemovalGuard, SourceAdapter};
use super::super::types::JoinStrategy;
use super::sec_channels::{channel_element, channel_endpoint};
use crate::config::{
    acknowledge_channel_removals, local_channel_removals, verify_channel_addresses,
};
use crate::error::AppError;

pub(super) type Receipts = BTreeMap<String, Uuid>;

pub(super) fn rejoined_channels(
    ledger: &Ledger,
    key: &str,
    joining: Option<JoinStrategy>,
) -> BTreeSet<String> {
    if key != "settings" || joining.is_none() {
        return BTreeSet::new();
    }
    ledger
        .mirrors
        .get(key)
        .into_iter()
        .flat_map(|m| m.tombstones())
        .filter_map(|(p, _)| channel_element(p).map(str::to_owned))
        .collect()
}

pub(super) fn removal_guard(
    key: &str,
    mode: ApplyMode,
    secrets: bool,
    dir: &Path,
) -> Option<RemovalGuard> {
    if key != "settings" {
        return None;
    }
    match mode {
        // 重新加入时旧账本已清空，不能证明本机当前值属于云端删除的那一代。
        ApplyMode::Join(JoinStrategy::Merge) => {
            Some(std::sync::Arc::new(|_, _| {
                Err(AppError::Config("云端已删除同编号渠道，但本机仍有凭据。请先核对渠道，再选择保留本机或按云端恢复".into()))
            }))
        }
        ApplyMode::Normal | ApplyMode::DeferEndpoints if secrets => Some(pending_edit_guard(dir)),
        _ => None,
    }
}

fn removal(op: &Op) -> Option<&str> {
    if op.source == "settings" && op.kind == OpKind::Tombstone {
        channel_element(&op.path)
    } else {
        None
    }
}

pub(super) fn has_held_channels(ledger: &Ledger) -> bool {
    ledger.held.iter().any(|op| removal(op).is_some())
}

/// 旧版在断网期间可能已把缺文件当作删除入队。这些操作没有本机提交证明，
/// 升级时一次性移到已有的待确认界面，连同同批的模型删除和顺序一起拦下。
pub(in crate::sync) fn hold_legacy_removals(ledger: &mut Ledger) {
    if ledger.st.channel_removals_checked {
        return;
    }
    ledger.st.channel_removals_checked = true;
    ledger.dirty.state = true;
    let batches: BTreeSet<_> = ledger
        .outbox
        .iter()
        .chain(&ledger.held)
        .filter(|op| removal(op).is_some())
        .map(|op| op.hlc.clone())
        .collect();
    if batches.is_empty() {
        return;
    }
    for op in std::mem::take(&mut ledger.outbox) {
        let selected = op.source == "settings"
            && batches.contains(&op.hlc)
            && matches!(op.path.as_slice(),
                [Seg::Key(a), Seg::Key(b), last] if a == "llmRegistry"
                    && (b == "channels" || b == "models")
                    && (last.is_order() || op.kind == OpKind::Tombstone));
        if selected {
            if !ledger.held.contains(&op) {
                ledger.held.push(op);
                ledger.dirty.held = true;
            }
            ledger.dirty.outbox = true;
        } else {
            ledger.outbox.push(op);
        }
    }
    // 旧待上传项已进入镜像，普通的大量删除还没有。只收回时间完全吻合的本机记录，
    // 使撤销时原有叶子可以重新落地，也防止快照绕开待确认队列。
    if let Some(mirror) = ledger.mirrors.get_mut("settings") {
        for op in &ledger.held {
            if op.source == "settings"
                && op.kind == OpKind::Tombstone
                && batches.contains(&op.hlc)
                && op.hlc.device == ledger.st.device_id
                && mirror.withhold_tombstone(&op.path, &op.hlc)
            {
                ledger.dirty.mirrors.insert("settings".into());
            }
        }
    }
}

fn newer_endpoint(ledger: &Ledger, id: &str, stamp: &Hlc) -> bool {
    ledger.mirrors.get("settings").is_some_and(|mirror| {
        mirror
            .leaves()
            .any(|(p, v)| channel_endpoint(p) == Some(id) && &v.hlc > stamp)
    }) || ledger.outbox.iter().any(|op| {
        op.source == "settings" && channel_endpoint(&op.path) == Some(id) && &op.hlc > stamp
    })
}

pub(in crate::sync) async fn check_held_channels(
    ledger: &Ledger,
    settings: &crate::data::JsonStore<crate::config::AppSettings>,
) -> Result<(), AppError> {
    if !has_held_channels(ledger) {
        return Ok(());
    }
    let live = settings.read().await;
    for op in &ledger.held {
        if let Some(id) = removal(op) {
            if live.llm_registry.find_channel(id).is_some() || newer_endpoint(ledger, id, &op.hlc) {
                return Err(AppError::Config(
                    "待删除的渠道已重新出现。请先撤销这批删除，再核对模型设置".into(),
                ));
            }
        }
    }
    Ok(())
}

/// 镜像文件也可能一同丢失。只补缺，不制造一次新写入。地址和删除代次必须用原时钟，
/// 否则后续明确清空的机密无法匹配渠道。远端已有的新值和清空记录都优先。
fn restore_missing_leaves(ledger: &mut Ledger, rules: &ScopeRules, platform: Platform) {
    if let Some(baseline) = ledger.baselines.get("settings") {
        let prior = export_all_at(
            "settings",
            baseline,
            rules,
            platform,
            ledger.st.idmaps.entry("settings".into()).or_default(),
            &Hlc::zero_for(String::new()),
        );
        let mirror = ledger.mirrors.entry("settings".into()).or_default();
        for mut op in prior {
            if let Some(id) = channel_endpoint(&op.path) {
                if let Some(clock) = ledger.st.channel_clocks.get(id) {
                    op.hlc.clone_from(clock);
                }
                if let Some(removed) = ledger.st.channel_generations.get(id) {
                    if mirror.merge(&Op {
                        source: "settings".into(),
                        path: op.path[..3].to_vec(),
                        kind: OpKind::Tombstone,
                        hlc: removed.clone(),
                    }) {
                        ledger.dirty.mirrors.insert("settings".into());
                    }
                }
            }
            if mirror.leaf(&op.path).is_none() && mirror.merge(&op) {
                ledger.dirty.mirrors.insert("settings".into());
            }
        }
    }
}

/// 恢复期间不捕获默认设置。但用户可能已经在这台设备离线新增了渠道，
/// 仅把镜像从未见过的这些渠道及其模型作为新内容合入，不能整页覆盖或把它们删掉。
pub(super) fn protect_offline_additions(
    ledger: &mut Ledger,
    current: &Value,
    rules: &ScopeRules,
    platform: Platform,
    wall: u64,
) -> Result<(), AppError> {
    restore_missing_leaves(ledger, rules, platform);
    let Some(mirror) = ledger.mirrors.get("settings").filter(|m| !m.is_empty()) else {
        return Err(AppError::Config(
            "还未取得可恢复的设置，已保留本机数据。请检查同步存储后重试".into(),
        ));
    };
    let mut fresh: BTreeSet<_> = rows(current, "channels").iter().filter_map(id).collect();
    if fresh.is_empty() {
        return Ok(());
    }
    for p in mirror
        .leaves()
        .map(|(p, _)| p)
        .chain(mirror.tombstones().map(|(p, _)| p))
    {
        if let Some(key) = p.get(..3).and_then(channel_element) {
            fresh.remove(key);
        }
    }
    if fresh.is_empty() {
        return Ok(());
    }
    let models: BTreeSet<_> = rows(current, "models")
        .iter()
        .filter(|row| {
            row.get("channelId")
                .and_then(Value::as_str)
                .is_some_and(|v| fresh.contains(v))
        })
        .filter_map(id)
        .collect();
    let stamp = ledger.clock.now(wall);
    let ops = export_all_at(
        "settings",
        current,
        rules,
        platform,
        ledger.st.idmaps.entry("settings".into()).or_default(),
        &stamp,
    );
    for op in ops {
        if !matches!(op.path.get(..3),
            Some([Seg::Key(a), Seg::Key(b), Seg::Id {id}]) if a == "llmRegistry"
               && ((b == "channels" && fresh.contains(id.as_str()))
                   || (b == "models" && models.contains(id.as_str()))))
        {
            continue;
        }
        ledger
            .mirrors
            .entry("settings".into())
            .or_default()
            .merge(&op);
        ledger.outbox.push(op);
        ledger.dirty.outbox = true;
        ledger.dirty.mirrors.insert("settings".into());
        ledger.dirty.state = true;
    }
    Ok(())
}

fn rows<'a>(doc: &'a Value, name: &str) -> &'a [Value] {
    doc.get("llmRegistry")
        .and_then(|r| r.get(name))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn id(row: &Value) -> Option<&str> {
    row.get("id")?.as_str().filter(|id| !id.is_empty())
}

fn missing_ids<'a>(previous: &'a Value, current: &Value) -> BTreeSet<&'a str> {
    let present: BTreeSet<_> = rows(current, "channels").iter().filter_map(id).collect();
    rows(previous, "channels")
        .iter()
        .filter_map(id)
        .filter(|key| !present.contains(key))
        .collect()
}

/// 只修改用于计算差异的副本，真实设置仍由常规落地事务恢复。旧备份中的
/// 其它非渠道设置和新建渠道仍可保留，关联模型及其选择不能被当成用户清空。
fn protect_missing(
    previous: &Value,
    current: &Value,
    protected: &BTreeSet<&str>,
) -> Result<Value, AppError> {
    let mut next = current.clone();
    let conflict = || AppError::Config("渠道设置不完整，已暂停上传变更，请核对本机设置".into());
    let registry = next.get_mut("llmRegistry").ok_or_else(conflict)?;
    let mut recovered_models = BTreeSet::new();
    for name in ["channels", "models"] {
        let target = registry
            .get_mut(name)
            .and_then(Value::as_array_mut)
            .ok_or_else(conflict)?;
        for (index, row) in rows(previous, name).iter().enumerate() {
            let Some(key) = id(row) else { continue };
            let existing = target.iter().find(|item| id(item) == Some(key));
            if name == "channels" {
                if !protected.contains(key) {
                    continue;
                }
            } else {
                if !row
                    .get("channelId")
                    .and_then(Value::as_str)
                    .is_some_and(|c| protected.contains(c))
                {
                    continue;
                }
                if let Some(item) = existing {
                    if item.get("channelId") != row.get("channelId") {
                        return Err(conflict());
                    }
                    continue;
                }
                recovered_models.insert(key);
            }
            target.insert(index.min(target.len()), row.clone());
        }
    }
    let old = &previous["llmRegistry"];
    if old["lastUsedModelId"]
        .as_str()
        .is_some_and(|v| recovered_models.contains(v))
        && registry["lastUsedModelId"]
            .as_str()
            .is_none_or(str::is_empty)
    {
        registry["lastUsedModelId"] = old["lastUsedModelId"].clone();
    }
    if let Some(slots) = old["slots"].as_object() {
        for (slot, model) in slots {
            if model.as_str().is_some_and(|v| recovered_models.contains(v))
                && registry["slots"][slot].as_str().is_none_or(str::is_empty)
            {
                registry["slots"][slot] = model.clone();
            }
        }
    }
    if !recovered_models.is_empty()
        && !rows(previous, "subagentModels").is_empty()
        && rows(current, "subagentModels").is_empty()
    {
        registry["subagentModels"] = old["subagentModels"].clone();
    }
    Ok(next)
}

pub(super) fn capture(
    ledger: &mut Ledger,
    adapter: &dyn SourceAdapter,
    platform: Platform,
    wall: u64,
    current: &Value,
    dir: &Path,
) -> Result<Receipts, AppError> {
    let key = adapter.key();
    let mut receipts = Receipts::new();
    let mut guarded = None;
    if key == "settings" && ledger.mirrors.get(key).is_none_or(|m| m.is_empty()) {
        restore_missing_leaves(ledger, adapter.rules(), platform);
    }
    if let Some(previous) = ledger.baselines.get(key).filter(|_| key == "settings") {
        let prior: BTreeMap<_, _> = rows(previous, "channels")
            .iter()
            .filter_map(|row| Some((id(row)?, row.get("baseUrl")?.as_str()?)))
            .collect();
        verify_channel_addresses(
            dir,
            rows(current, "channels").iter().filter_map(|row| {
                let key = id(row)?;
                let url = row.get("baseUrl")?.as_str()?;
                (prior.get(key).is_some_and(|old| *old != url)).then_some((key, url))
            }),
        )?;
        let mut missing = missing_ids(previous, current);
        if !missing.is_empty() {
            receipts = local_channel_removals(dir)?;
            receipts.retain(|id, _| missing.remove(id.as_str()));
            if !missing.is_empty() {
                guarded = Some(protect_missing(previous, current, &missing)?);
                ledger.set_applied(key, false);
            }
        }
    }
    if !receipts.is_empty() {
        recover_queued_removals(ledger, &receipts);
    }
    ledger.capture_into(
        key,
        adapter.rules(),
        platform,
        wall,
        guarded.as_ref().unwrap_or(current),
    )?;
    Ok(receipts)
}

/// 账本落盘顺序是待上传、待确认、镜像、基线。断电后若旧基线仍有已入队的渠道，
/// 沿用原来的删除时间，不能制造一条更晚的删除压过另一台设备的重建。
fn recover_queued_removals(ledger: &mut Ledger, receipts: &Receipts) {
    let mut recorded = BTreeSet::new();
    for (ops, held) in [(&ledger.outbox, false), (&ledger.held, true)] {
        for op in ops {
            if op.source != "settings" || op.kind != OpKind::Tombstone {
                continue;
            }
            let Some(key) = channel_element(&op.path) else {
                continue;
            };
            if !receipts.contains_key(key)
                || newer_endpoint(ledger, key, &op.hlc)
                || ledger
                    .st
                    .channel_clocks
                    .get(key)
                    .is_some_and(|clock| clock >= &op.hlc)
            {
                continue;
            }
            if !held {
                ledger
                    .mirrors
                    .entry("settings".into())
                    .or_default()
                    .merge(op);
                ledger.dirty.mirrors.insert("settings".into());
            }
            recorded.insert(key);
        }
    }
    if !recorded.is_empty() {
        if let Some(channels) = ledger
            .baselines
            .get_mut("settings")
            .and_then(|doc| doc.pointer_mut("/llmRegistry/channels"))
            .and_then(Value::as_array_mut)
        {
            channels.retain(|row| id(row).is_none_or(|v| !recorded.contains(v)));
            ledger.dirty.baselines.insert("settings".into());
        }
    }
}

/// 调用者已经将待上传 / 待确认操作和基线全部持久化。锁争用时宁可多留一张
/// 本机收据，同 ID 渠道重新出现时，凭据事务也会在提交前撤销旧收据。
pub(super) async fn acknowledge(dir: &Path, receipts: Receipts) {
    let dir = dir.to_owned();
    if !matches!(
        tokio::task::spawn_blocking(move || { acknowledge_channel_removals(&dir, &receipts) })
            .await,
        Ok(Ok(()))
    ) {
        log::warn!("本机渠道删除记录待核对，已保留原记录");
    }
}
