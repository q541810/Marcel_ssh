//! 机密流只认已提交到本机的普通渠道。渠道删除由配置流的精确墓碑授权，
//! 不能从「某账号不在今天的目录里」反推，尤其不能据此枚举、清空密钥链。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;

use super::super::core::{Hlc, OpKind, Seg};
use super::super::ledger::Ledger;
use super::super::sources::ChannelRebuilds;
use super::super::{core::crypto::DataKey, secret_baseline::SecretBaseline};
use super::sec::SecretMirror;
use crate::config::keychain::{channel_read_lock, SecretSlot, SecretSlotCatalog};
use crate::config::{
    channel_credentials::{initial_comparison_only, verified_sync_channels},
    settings::AppSettings,
    CredentialChannels,
};
use crate::data::JsonStore;
use crate::error::AppError;

pub(super) use super::super::scopes::channel_element;

/// 渠道地址在普通配置里按 id、字段同步。
pub(super) fn channel_endpoint(path: &[Seg]) -> Option<&str> {
    match path {
        [element @ .., Seg::Key(field)] if field == "baseUrl" => channel_element(element),
        _ => None,
    }
}

/// 改址配置一旦上传成功就会从队列移除。旧版基线只有摘要，无法分辨改址前后的
/// 相同值，故先在原有机密基线记住待确认的地址。只记录本机实际写出的地址，
/// 不使用加入时的零时钟快照，不读密钥链，不把机密或摘要带到配置流。
pub(super) fn remember_legacy_routes(ledger: &Ledger, dir: &Path) -> Result<(), AppError> {
    if !ledger.st.tiers.secret {
        return Ok(());
    }
    let mut bindings = ledger
        .outbox
        .iter()
        .filter_map(|op| {
            let id = channel_endpoint(&op.path)?;
            let OpKind::Set(Value::String(url)) = &op.kind else {
                return None;
            };
            (op.source == "settings"
                && op.hlc.ms != 0
                && op.hlc.device == ledger.device_id()
                && !crate::llm::registry::is_plugin_url(url)
                && ledger.mirrors.get("settings")?.leaf(&op.path)?.hlc == op.hlc)
                .then_some((id, &op.hlc))
        })
        .peekable();
    if bindings.peek().is_none() {
        return Ok(());
    }
    let mut baseline = SecretBaseline::load(dir)?;
    let mut changed = false;
    for (id, endpoint) in bindings {
        for slot in SecretSlot::for_channel(id) {
            changed |= baseline.bind_on_retry(&slot.account(), id, endpoint);
        }
    }
    if changed {
        baseline.save()?;
    }
    Ok(())
}

/// 本机已应用的渠道版本是独立的配置事实。第一次升级只有老镜像时先接纳其中
/// 的历史，不拿它当成刚收到的删除。待落地/已损坏的配置直到成功提交都不推进。
pub(super) fn remember_channels(ledger: &mut Ledger) {
    if ledger.needs_apply("settings") {
        return;
    }
    let mut clocks = latest_channel_fields(ledger);
    let mut generations = BTreeMap::new();
    if let Some(mirror) = ledger.mirrors.get("settings") {
        for (path, stamp) in mirror.tombstones() {
            if let Some(id) = channel_element(path).filter(|id| clocks.contains_key(*id)) {
                generations.insert(id.to_owned(), stamp.clone());
            }
        }
        for (path, leaf) in mirror.leaves() {
            if let Some(clock) = channel_endpoint(path).and_then(|id| clocks.get_mut(id)) {
                // 名称、排序等无关字段可以在另一端删除以后才写入。这些本机改动
                // 不说明本机已经见过删除，也不能把上次实际应用的地址时钟推后。
                clock.clone_from(&leaf.hlc);
            }
        }
    }
    if ledger.st.channel_clocks != clocks || ledger.st.channel_generations != generations {
        ledger.st.channel_clocks = clocks;
        ledger.st.channel_generations = generations;
        ledger.dirty.state = true;
    }
}

fn latest_channel_fields(ledger: &Ledger) -> BTreeMap<String, Hlc> {
    let mut latest = BTreeMap::new();
    let Some(mirror) = ledger.mirrors.get("settings") else {
        return latest;
    };
    for (path, leaf) in mirror.leaves() {
        let Some(id) = path.get(..3).and_then(channel_element) else {
            continue;
        };
        let clock = latest
            .entry(id.to_owned())
            .or_insert_with(|| leaf.hlc.clone());
        if *clock < leaf.hlc {
            clock.clone_from(&leaf.hlc);
        }
    }
    // 已知删除不能再拿来证明以后一次同 ID 复建。仅需保留上次活跃渠道的时钟。
    for (path, when) in mirror.tombstones() {
        if let Some(id) = channel_element(path) {
            if latest.get(id).is_some_and(|h| h <= when) {
                latest.remove(id);
            }
        }
    }
    latest
}

/// 一次追平了删除及后续复建：本机上次确认的地址 < 远端整渠道删除 < 重新写入的地址。
/// 普通改地址、已分两轮落地、老快照回放和首次加入不满足此条件。
pub(super) fn pending_rebuilds(ledger: &Ledger) -> BTreeMap<String, Hlc> {
    let Some(mirror) = ledger.mirrors.get("settings") else {
        return BTreeMap::new();
    };
    mirror
        .leaves()
        .filter_map(|(path, endpoint)| {
            let id = channel_endpoint(path)?;
            endpoint.value.as_ref()?.as_str()?;
            let removed_at = mirror.tombstone(&path[..3])?;
            (removed_at.device != ledger.device_id()
                && ledger.st.channel_clocks.get(id)? < removed_at
                && &endpoint.hlc > removed_at)
                .then(|| (id.to_owned(), removed_at.clone()))
        })
        .collect()
}

/// 配置通用合并会把没有可见叶子的元素移除。但镜像缺失或某个旧版本写了整个
/// 空列表都不代表用户删除了渠道。进入设置事务前再核对每个消失的 ID。
pub(super) fn verify_removals(
    ledger: &Ledger,
    before: &Value,
    after: &Value,
) -> Result<(), AppError> {
    fn ids(doc: &Value) -> BTreeSet<&str> {
        doc.pointer("/llmRegistry/channels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|c| c.get("id")?.as_str())
            .collect()
    }
    let mut missing = ids(before);
    if missing.is_empty() {
        return Ok(());
    }
    let kept = ids(after);
    missing.retain(|id| !kept.contains(id));
    if missing.is_empty() {
        return Ok(());
    }
    if let Some(mirror) = ledger.mirrors.get("settings") {
        let live = latest_channel_fields(ledger);
        for (path, removed_at) in mirror.tombstones() {
            let Some(id) = channel_element(path) else {
                continue;
            };
            if !live.contains_key(id)
                && ledger
                    .st
                    .channel_clocks
                    .get(id)
                    .is_none_or(|known| known < removed_at)
            {
                missing.remove(id);
            }
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(AppError::Config(
            "同步没有收到完整的渠道删除记录，已保留本机设置和凭据".into(),
        ))
    }
}

/// 仅返回核验旧值的闭包，既不读系统凭据，也不把摘要、机密或闭包写进配置流。
/// 空槽无需授权。未知旧值、尚未上传的编辑、关闭机密同步等均保留并提示冲突。
pub(super) fn rebuild_checks(
    pending: &BTreeMap<String, Hlc>,
    dir: &Path,
    dk: Option<&DataKey>,
) -> Result<ChannelRebuilds, AppError> {
    let mut checks = ChannelRebuilds::new();
    if pending.is_empty() {
        return Ok(checks);
    }
    let baseline = dk
        .map(|_| SecretBaseline::load(dir).map(Arc::new))
        .transpose()?;
    let mut receipts = SecretMirror::load(dir, dk).retired_writes();
    for (id, removed_at) in pending {
        let baseline = baseline.clone();
        let removed_at = removed_at.clone();
        let prior: BTreeMap<_, _> = SecretSlot::for_channel(id)
            .into_iter()
            .filter_map(|slot| {
                let account = slot.account().into_owned();
                let (generation, write) = receipts.remove(&account)?;
                (generation == removed_at).then_some((account, write))
            })
            .collect();
        checks.insert(
            id.clone(),
            Arc::new(move |slot: &SecretSlot, value: &str| {
                let Some(baseline) = &baseline else {
                    return false;
                };
                let account = slot.account();
                let Some(version) = baseline.channel_version(&account) else {
                    return false;
                };
                version.generation.as_ref() < Some(&removed_at)
                    && prior.get(account.as_ref()) == Some(&version.write)
                    && baseline.matches(&account, value)
            }),
        );
    }
    Ok(checks)
}

/// 配置流刚确认的渠道版本。每轮可能捕获两次，中间也可能处理了远端的删除。
pub(super) struct ChannelContext {
    settings: JsonStore<AppSettings>,
    device: String,
    active: BTreeMap<String, (String, Option<Hlc>, Hlc)>,
    removed: BTreeMap<String, Hlc>,
}

#[derive(Default)]
pub(super) struct ChannelBindings {
    /// 映射里没有该账号 = 当前不可用。值为 None = 从未删过的第一代。
    pub active: BTreeMap<String, (SecretSlot, Option<Hlc>)>,
    pub removed: BTreeMap<String, (SecretSlot, Hlc)>,
    /// 本机设置事务提交过的单槽清空。编号不传给其他设备。
    pub clear_tokens: BTreeMap<String, uuid::Uuid>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ChannelAccess {
    Sync,
    InitialSnapshot,
}

impl ChannelContext {
    pub fn endpoint(&self, id: &str) -> Option<(&Hlc, bool)> {
        let (_, _, clock) = self.active.get(id)?;
        Some((clock, clock.device == self.device))
    }

    pub fn new(settings: &JsonStore<AppSettings>, ledger: &Ledger) -> Self {
        let mut this = Self {
            settings: settings.clone(),
            device: ledger.device_id().to_owned(),
            active: BTreeMap::new(),
            removed: BTreeMap::new(),
        };
        if ledger.needs_apply("settings") {
            return this;
        }
        let Some(mirror) = ledger.mirrors.get("settings") else {
            return this;
        };
        let Some(channels) = ledger
            .baselines
            .get("settings")
            .and_then(|v| v.pointer("/llmRegistry/channels"))
            .and_then(Value::as_array)
        else {
            return this;
        };
        let mut excluded: BTreeSet<_> = ledger
            .held
            .iter()
            .filter(|op| op.source == "settings")
            .filter_map(|op| channel_element(&op.path))
            .collect();
        let mut endpoints = BTreeMap::new();
        for channel in channels {
            let Some(id) = channel.get("id").and_then(Value::as_str) else {
                return this;
            };
            let Some(url) = channel.get("baseUrl").and_then(Value::as_str) else {
                return this;
            };
            if endpoints.insert(id, url.trim()).is_some() {
                excluded.insert(id);
            }
        }
        let mut generations = BTreeMap::new();
        for (path, hlc) in mirror.tombstones() {
            if let Some(id) = channel_element(path) {
                generations.insert(id, hlc);
            }
        }
        // 同 ID 的任何字段在墓碑之后更新，按配置流的规则都表示渠道已经复活。
        let mut alive = BTreeSet::new();
        let mut addresses = BTreeMap::new();
        for (path, entry) in mirror.leaves() {
            let Some(id) = path.get(..3).and_then(channel_element) else {
                continue;
            };
            if generations.get(id).is_none_or(|h| entry.hlc > **h) {
                alive.insert(id);
            }
            if channel_endpoint(path).is_some() {
                if let Some(url) = entry.value.as_ref().and_then(Value::as_str) {
                    if !crate::llm::registry::is_plugin_url(url) {
                        addresses.insert(id, (url.trim(), &entry.hlc));
                    }
                }
            } else if matches!(path.get(3), Some(Seg::Key(k)) if k == "apiProtocol")
                && entry
                    .value
                    .as_ref()
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.trim() == "plugin")
            {
                excluded.insert(id);
            }
        }
        for (id, (address, endpoint)) in addresses {
            if excluded.contains(id) {
                continue;
            }
            let generation = generations.get(id).copied().cloned();
            if alive.contains(id) {
                // 只改了名称也能让配置元素可见，但旧地址尚不能代表复建后的渠道。
                if generation.as_ref().is_none_or(|when| endpoint > when)
                    && endpoints.get(id) == Some(&address)
                {
                    this.active.insert(
                        id.to_owned(),
                        (address.to_owned(), generation, endpoint.clone()),
                    );
                }
            } else if !endpoints.contains_key(id) {
                if let Some(removed_at) = generation {
                    this.removed.insert(id.to_owned(), removed_at);
                }
            }
        }
        this
    }

    /// 与设置事务的文件锁顺序相同。只在本地读写槽位时持有，联网前释放。
    /// 缺文件、快照不一致或无法读锁时，独立的密码、私钥等仍正常同步。
    pub async fn pin(
        &self,
        dir: &Path,
        catalog: &mut SecretSlotCatalog,
        access: ChannelAccess,
    ) -> (Option<File>, ChannelBindings) {
        catalog.channel_ids.clear();
        if self.active.is_empty() && self.removed.is_empty() {
            return Default::default();
        }
        let dir = dir.to_owned();
        let settings = self.settings.clone();
        let Ok(Some((guard, live, clear_tokens))) = tokio::task::spawn_blocking(move || {
            let guard = channel_read_lock(&dir).ok()?;
            let mut live = CredentialChannels::from_settings(&settings.blocking_read());
            // 首次合并要在拉取前辨认本机原值。若设置文件暂时不可用，仍可为内存设置
            // 和已确认的配置基线双重匹配的旧渠道计算本机摘要，避免重试时把它认作
            // 用户刚填的新值。实际文件冲突、存在中断事务，或涉及上传、落地均不放行。
            let clear_tokens = verified_sync_channels(&dir, &mut live).or_else(|| {
                (access == ChannelAccess::InitialSnapshot
                    && initial_comparison_only(&dir, &mut live))
                .then(BTreeMap::new)
            })?;
            Some((guard, live, clear_tokens))
        })
        .await
        else {
            log::warn!("同步：无法核对已保存的渠道设置，跳过本次渠道凭据读写");
            return Default::default();
        };
        let mut bindings = self.bind(&live, catalog);
        bindings.clear_tokens = clear_tokens;
        if access == ChannelAccess::InitialSnapshot {
            bindings.removed.clear();
        }
        (Some(guard), bindings)
    }

    fn bind(&self, live: &CredentialChannels, catalog: &mut SecretSlotCatalog) -> ChannelBindings {
        let mut bindings = ChannelBindings::default();
        // 手工 ID 可使渠道 X 的请求头与 headers_X 的 API Key 共用账号。
        // 保留历史归属也不冒险：旧镜像里的值不能落到另一种用途的同名槽位上。
        let mut reserved: BTreeSet<_> = catalog.connection_ids.iter().cloned().collect();
        let mut removed = BTreeMap::new();
        for (id, hlc) in &self.removed {
            for slot in SecretSlot::for_channel(id) {
                let account = slot.account().into_owned();
                if !reserved.insert(account.clone())
                    || live.protects(&slot)
                    || live.ids.contains(id)
                {
                    removed.remove(&account);
                    continue;
                }
                removed.insert(account, (slot, hlc.clone()));
            }
        }
        bindings.removed = removed;
        for (id, (endpoint, generation, _)) in &self.active {
            if live.ordinary.get(id) != Some(endpoint) {
                continue;
            }
            catalog.channel_ids.push(id.clone());
            for slot in SecretSlot::for_channel(id) {
                let account = slot.account().into_owned();
                if !reserved.contains(&account) && live.owns_exclusively(&slot) {
                    bindings.active.insert(account, (slot, generation.clone()));
                }
            }
        }
        bindings
    }
}

/// 用户拒绝发送大量删除时，云端从未删除这些渠道。恢复配置前撤销对应的
/// 本机摘要，避免已清空的槽位被后续比对误判为用户单独清空了凭据。
/// 不删除或改写任何凭据；恢复时仍由普通机密落地流程复核新填的值。
pub(in crate::sync) async fn withdraw_held_channels(
    ledger: &Ledger,
    settings: &JsonStore<AppSettings>,
    dir: &Path,
) -> Result<(), AppError> {
    if !ledger.st.tiers.secret {
        return Ok(());
    }
    let mut withdrawn = BTreeMap::new();
    for op in &ledger.held {
        if op.source != "settings" || op.kind != OpKind::Tombstone {
            continue;
        }
        let Some(id) = channel_element(&op.path) else {
            continue;
        };
        let Some(mirror) = ledger.mirrors.get("settings") else {
            continue;
        };
        let field = |name: &str| {
            let mut path = op.path.clone();
            path.push(Seg::Key(name.into()));
            mirror.leaf(&path)?.value.as_ref()?.as_str()
        };
        if field("baseUrl").is_some_and(|url| !crate::llm::registry::is_plugin_url(url))
            && !field("apiProtocol").is_some_and(|p| p.trim() == "plugin")
        {
            withdrawn.insert(id.to_owned(), op.hlc.clone());
        }
    }
    if withdrawn.is_empty() {
        return Ok(());
    }
    let context = ChannelContext {
        settings: settings.clone(),
        device: ledger.device_id().to_owned(),
        active: BTreeMap::new(),
        removed: withdrawn,
    };
    let (guard, bindings) = context
        .pin(dir, &mut SecretSlotCatalog::default(), ChannelAccess::Sync)
        .await;
    let Some(_guard) = guard else {
        return Err(AppError::Config(
            "无法核对已保存的渠道设置，请稍后重试撤销删除".into(),
        ));
    };
    let mut baseline = SecretBaseline::load(dir)?;
    let mut changed = false;
    for account in bindings.removed.keys() {
        if baseline.knows(account) {
            baseline.remove(account);
            changed = true;
        }
    }
    if changed {
        baseline.save()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::registry::ChannelConfig;
    use crate::sync::core::Op;
    use serde_json::json;

    fn stamp(ms: u64) -> Hlc {
        Hlc {
            ms,
            counter: 0,
            device: "peer".into(),
        }
    }

    fn field(id: &str, ms: u64, url: Option<&str>) -> Op {
        let mut path = vec![
            Seg::Key("llmRegistry".into()),
            Seg::Key("channels".into()),
            Seg::Id { id: id.into() },
        ];
        let kind = if let Some(url) = url {
            path.push(Seg::Key("baseUrl".into()));
            OpKind::Set(json!(url))
        } else {
            OpKind::Tombstone
        };
        Op {
            path,
            source: "settings".into(),
            kind,
            hlc: stamp(ms),
        }
    }

    fn initial_ledger() -> Ledger {
        let mut ledger = Ledger::fresh();
        ledger.set_identity("self");
        ledger.set_baseline(
            "settings",
            json!({
                "llmRegistry": { "channels": [{"id":"a", "baseUrl":"https://a.invalid"}] }
            }),
        );
        ledger
            .mirrors
            .entry("settings".into())
            .or_default()
            .merge(&field("a", 10, Some("https://a.invalid")));
        ledger.set_applied("settings", true);
        remember_channels(&mut ledger);
        ledger
    }

    #[test]
    fn rebuild_requires_a_fresh_whole_channel_tombstone_and_later_field() {
        let mut ledger = initial_ledger();
        ledger.set_applied("settings", false);
        ledger
            .mirrors
            .get_mut("settings")
            .unwrap()
            .merge(&field("a", 5, None));
        assert!(pending_rebuilds(&ledger).is_empty(), "历史快照");
        ledger
            .mirrors
            .get_mut("settings")
            .unwrap()
            .merge(&field("a", 20, None));
        assert!(pending_rebuilds(&ledger).is_empty(), "只有删除");
        ledger.mirrors.get_mut("settings").unwrap().merge(&field(
            "a",
            21,
            Some("https://a.invalid"),
        ));
        remember_channels(&mut ledger);
        assert_eq!(
            pending_rebuilds(&ledger)["a"],
            stamp(20),
            "同一地址的撤销也跨代"
        );
        ledger.set_applied("settings", true);
        remember_channels(&mut ledger);
        assert!(pending_rebuilds(&ledger).is_empty(), "已落地的不再触发");
        ledger.mirrors.get_mut("settings").unwrap().merge(&field(
            "a",
            30,
            Some("https://new.invalid"),
        ));
        assert!(pending_rebuilds(&ledger).is_empty(), "普通改网址");
    }

    #[test]
    fn later_offline_rename_neither_masks_nor_proves_recreation() {
        let mut ledger = initial_ledger();
        let mut rename = field("a", 40, Some("offline name"));
        *rename.path.last_mut().unwrap() = Seg::Key("name".into());
        rename.hlc.device = "self".into();
        ledger.mirrors.get_mut("settings").unwrap().merge(&rename);
        remember_channels(&mut ledger);
        ledger.set_applied("settings", false);
        ledger
            .mirrors
            .get_mut("settings")
            .unwrap()
            .merge(&field("a", 20, None));
        assert!(
            pending_rebuilds(&ledger).is_empty(),
            "仅改名不能替代复建时的地址"
        );
        ledger.mirrors.get_mut("settings").unwrap().merge(&field(
            "a",
            30,
            Some("https://a.invalid"),
        ));
        assert_eq!(pending_rebuilds(&ledger)["a"], stamp(20));
        ledger.set_applied("settings", true);
        remember_channels(&mut ledger);
        assert!(pending_rebuilds(&ledger).is_empty());
    }

    #[test]
    fn missing_mirror_or_empty_array_cannot_authorize_deleting_a_local_channel() {
        let mut ledger = initial_ledger();
        let before = ledger.baselines["settings"].clone();
        let after = json!({"llmRegistry":{"channels":[]}});
        assert!(verify_removals(&ledger, &before, &after).is_err());
        ledger.mirrors.clear();
        assert!(verify_removals(&ledger, &before, &after).is_err());
        ledger
            .mirrors
            .entry("settings".into())
            .or_default()
            .merge(&field("a", 9, None));
        assert!(verify_removals(&ledger, &before, &after).is_err());
        ledger
            .mirrors
            .get_mut("settings")
            .unwrap()
            .merge(&field("a", 12, None));
        assert!(verify_removals(&ledger, &before, &after).is_ok());
        ledger.mirrors.get_mut("settings").unwrap().merge(&field(
            "a",
            16,
            Some("https://new.invalid"),
        ));
        assert!(verify_removals(&ledger, &before, &after).is_err());
    }

    #[test]
    fn ambiguous_accounts_and_plugin_only_channels_never_retire_ordinary_credentials() {
        let tmp = tempfile::tempdir().unwrap();
        let mut settings = AppSettings::default();
        settings.llm_registry.channels = vec![ChannelConfig {
            id: "headers_a".into(),
            base_url: "https://b.invalid".into(),
            ..Default::default()
        }];
        let live = CredentialChannels::from_settings(&settings);
        let ctx = ChannelContext {
            settings: JsonStore::new(tmp.path(), settings, None),
            device: "self".into(),
            active: BTreeMap::from([(
                "headers_a".into(),
                ("https://b.invalid".into(), None, stamp(10)),
            )]),
            removed: BTreeMap::from([("a".into(), stamp(9))]),
        };
        let bindings = ctx.bind(&live, &mut SecretSlotCatalog::default());
        let [key, headers] = SecretSlot::for_channel("a");
        assert!(bindings.removed.contains_key(key.account().as_ref()));
        assert!(!bindings.removed.contains_key(headers.account().as_ref()));
        assert!(!bindings.active.contains_key(headers.account().as_ref()));
        let mut ledger = initial_ledger();
        let mirror = ledger.mirrors.get_mut("settings").unwrap();
        mirror.merge(&field("a", 12, Some("https://marcel-plugin.invalid/demo")));
        mirror.merge(&field("a", 13, None));
        ledger.set_baseline("settings", json!({"llmRegistry":{"channels":[]}}));
        assert!(ChannelContext::new(&ctx.settings, &ledger)
            .removed
            .is_empty());
    }

    #[test]
    fn missing_held_or_uncommitted_settings_never_authorize_retirement() {
        let tmp = tempfile::tempdir().unwrap();
        let settings = JsonStore::new(tmp.path(), AppSettings::default(), None);
        let mut ledger = initial_ledger();
        let removal = field("a", 22, None);
        ledger.mirrors.get_mut("settings").unwrap().merge(&removal);
        assert!(
            ChannelContext::new(&settings, &ledger).removed.is_empty(),
            "仍有渠道"
        );
        ledger.baselines.clear();
        assert!(
            ChannelContext::new(&settings, &ledger).removed.is_empty(),
            "缺基线"
        );
        ledger.set_baseline("settings", json!({"llmRegistry":{"channels":[]}}));
        ledger.held.push(removal);
        assert!(
            ChannelContext::new(&settings, &ledger).removed.is_empty(),
            "待确认"
        );
        ledger.held.clear();
        ledger.set_applied("settings", false);
        assert!(
            ChannelContext::new(&settings, &ledger).removed.is_empty(),
            "未提交"
        );
        ledger.set_applied("settings", true);
        assert_eq!(
            ChannelContext::new(&settings, &ledger).removed["a"],
            stamp(22)
        );
    }

    #[tokio::test]
    async fn unavailable_file_permits_only_a_verified_initial_comparison_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let mut initial = AppSettings::default();
        initial.llm_registry.channels = vec![ChannelConfig {
            id: "a".into(),
            base_url: "https://a.invalid".into(),
            ..Default::default()
        }];
        let settings = JsonStore::new(tmp.path(), initial, None);
        let ctx = ChannelContext::new(&settings, &initial_ledger());
        let mut catalog = SecretSlotCatalog::default();
        let (guard, live) = ctx.pin(tmp.path(), &mut catalog, ChannelAccess::Sync).await;
        assert!(guard.is_none() && live.active.is_empty() && catalog.channel_ids.is_empty());
        let (guard, snapshot) = ctx
            .pin(tmp.path(), &mut catalog, ChannelAccess::InitialSnapshot)
            .await;
        assert!(guard.is_some());
        assert_eq!(snapshot.active.len(), 2);
        assert!(snapshot.removed.is_empty());
        drop(guard);
        let journal = crate::data::DataSourceId::ChannelCredentialJobs.path(tmp.path());
        std::fs::create_dir_all(journal).unwrap();
        let (guard, blocked) = ctx
            .pin(tmp.path(), &mut catalog, ChannelAccess::InitialSnapshot)
            .await;
        assert!(guard.is_none() && blocked.active.is_empty() && catalog.channel_ids.is_empty());
    }

    #[tokio::test]
    async fn withdrawing_bulk_removal_only_forgets_the_exact_missing_ordinary_pair() {
        let tmp = tempfile::tempdir().unwrap();
        let settings = JsonStore::new(tmp.path(), AppSettings::default(), None);
        settings
            .mutate(|s| {
                s.llm_config = None;
                s.llm_registry.channels = vec![ChannelConfig {
                    id: "kept".into(),
                    base_url: "https://kept.invalid".into(),
                    ..Default::default()
                }];
                Ok(())
            })
            .await
            .unwrap();
        let mut ledger = initial_ledger();
        let mirror = ledger.mirrors.get_mut("settings").unwrap();
        mirror.merge(&field(
            "plugin",
            10,
            Some("https://marcel-plugin.invalid/demo"),
        ));
        mirror.merge(&field("kept", 10, Some("https://kept.invalid")));
        let mut baseline = SecretBaseline::load(tmp.path()).unwrap();
        for id in ["a", "kept", "plugin", "unknown"] {
            ledger.held.push(field(id, 20, None));
            for slot in SecretSlot::for_channel(id) {
                baseline.upsert(&slot.account(), "test-only");
            }
        }
        baseline.save().unwrap();
        ledger.st.tiers.secret = false;
        withdraw_held_channels(&ledger, &settings, tmp.path())
            .await
            .unwrap();
        assert_eq!(
            SecretBaseline::load(tmp.path()).unwrap().accounts().len(),
            8
        );
        ledger.st.tiers.secret = true;
        withdraw_held_channels(&ledger, &settings, tmp.path())
            .await
            .unwrap();
        let after = SecretBaseline::load(tmp.path()).unwrap();
        for id in ["a", "kept", "plugin", "unknown"] {
            for slot in SecretSlot::for_channel(id) {
                assert_eq!(after.knows(&slot.account()), id != "a");
            }
        }
    }
}
