//! 改址先核对本次配置目标与机密流，再由配置事务在同一把写锁内替换两槽。
//! 一旦本机又改过，或新地址对应的凭据还没到，保留整条原渠道。

use super::*;
use crate::sync::docedit;
use crate::sync::ledger::Ledger;
use crate::sync::sources::{EndpointAction, EndpointLookup};

struct Endpoint {
    url: String,
    clock: Hlc,
    generation: Option<Hlc>,
}

fn conflict() -> AppError {
    AppError::Config("渠道凭据与新地址暂未对齐，已保留原地址和凭据。请同步另一台设备后重试".into())
}

/// 只看完整拉取后、上次已确认配置中地址发生变化的普通渠道。
/// 配置提交前的最终检查还会复核设置中的身份、地址和锁内读取的当前值。
pub(in crate::sync::streams) fn endpoint_lookup(
    ledger: &Ledger,
    dir: &std::path::Path,
    dk: &DataKey,
) -> Result<EndpointLookup, AppError> {
    let mut targets = BTreeMap::new();
    if let Some(mirror) = ledger.mirrors.get("settings") {
        for (path, leaf) in mirror.leaves() {
            let Some(id) = super::super::sec_channels::channel_endpoint(path) else {
                continue;
            };
            let Some(url) = leaf.value.as_ref().and_then(serde_json::Value::as_str) else {
                continue;
            };
            if crate::llm::registry::is_plugin_url(url)
                || ledger
                    .baselines
                    .get("settings")
                    .and_then(|doc| docedit::get_leaf(doc, path))
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|old| old.trim() == url.trim())
            {
                continue;
            }
            targets.insert(
                id.to_owned(),
                Endpoint {
                    url: url.trim().to_owned(),
                    clock: leaf.hlc.clone(),
                    generation: mirror.tombstone(&path[..3]).cloned(),
                },
            );
        }
    }
    if targets.is_empty() {
        // 正常情况不会查询。若等待写锁期间又发生了改址，不能拿旧快照授权。
        return Ok(Arc::new(|_, _, _, _, _| Err(conflict())));
    }
    let baseline = SecretBaseline::load(dir)?;
    let mirror = SecretMirror::load(dir, Some(dk));
    let device = ledger.device_id().to_owned();
    Ok(Arc::new(move |id, url, slot, current, token| {
        let target = targets.get(id).ok_or_else(conflict)?;
        if channel_id(slot) != Some(id) || url.trim() != target.url {
            return Err(conflict());
        }
        target.action(&device, &mirror, &baseline, slot, current, token)
    }))
}

impl Endpoint {
    fn action(
        &self,
        device: &str,
        mirror: &SecretMirror,
        baseline: &SecretBaseline,
        slot: &SecretSlot,
        current: Option<&str>,
        token: Option<uuid::Uuid>,
    ) -> Result<EndpointAction, AppError> {
        let account = slot.account();
        let Some(entry) = mirror.doc.secrets.get(account.as_ref()) else {
            return if current.is_none() {
                Ok(EndpointAction::Keep)
            } else {
                Err(conflict())
            };
        };
        if entry.channel.as_ref().map(|c| &c.removed_at) != self.generation.as_ref()
            || entry.channel.as_ref().is_some_and(|c| !c.active)
        {
            return if current.is_none() {
                Ok(EndpointAction::Keep)
            } else {
                Err(conflict())
            };
        }
        let version = baseline.channel_version(&account);
        let remote = entry.value.as_ref().map(ZeroizingString::as_str);
        if current.is_some() && version.is_some_and(|v| v.generation != self.generation) {
            return Err(conflict());
        }
        match &entry.route {
            Some(route) => {
                // 不能仅凭已经成功下载某些机密段，就认定本次改址的段已到。
                if route.endpoint != self.clock || channel_id(slot) != Some(route.id.as_str()) {
                    return if current.is_none() && remote.is_none() {
                        Ok(EndpointAction::Keep)
                    } else {
                        Err(conflict())
                    };
                }
                // 离线编辑可能在这一轮拉取前已上传。仍要对照改址方此前看到的写入。
                if version.is_some_and(|v| {
                    v.write.device == device
                        && v.route.as_ref().is_some_and(|r| r.endpoint != self.clock)
                        && !route.includes(&v.write)
                }) && current != remote
                {
                    return Err(conflict());
                }
            }
            None => {
                // 旧版首次合并只认同一明确发件方在新地址之后的新写入。
                // 两条流独立计数，同毫秒的先后关系不可靠。已有绑定不能降级。
                if current.is_none() && remote.is_none() {
                    return Ok(EndpointAction::Keep);
                }
                if !entry.legacy_for(&self.clock, mirror)
                    || version.is_some_and(|v| v.route.is_some() || v.write >= entry.hlc)
                    || (current.is_some() && current == remote)
                {
                    return Err(conflict());
                }
            }
        }
        if current == remote {
            return Ok(EndpointAction::Keep);
        }
        // 当前空槽可能是单机丢失，也可能是还没有发布的主动清空。
        // 前者只有前后两次写入都能核对同一代地址时，才允许接收新地址的凭据。
        let known = baseline.knows(&account);
        let pending_clear =
            baseline.pending_clear(&account, token.as_ref()) && (known || version.is_none());
        let unbound = known
            && (entry.route.is_none()
                || version.is_none_or(|v| {
                    v.generation != self.generation
                        || v.route
                            .as_ref()
                            .is_none_or(|r| channel_id(slot) != Some(r.id.as_str()))
                }));
        if current.map_or(pending_clear || unbound, |v| !baseline.matches(&account, v)) {
            return Err(AppError::Config(
                "本机渠道凭据在同步期间发生变化。请核对后重试改址".into(),
            ));
        }
        Ok(match &entry.value {
            Some(value) => EndpointAction::Set(value.0.clone()),
            None => EndpointAction::Clear,
        })
    }
}

impl MirrorEntry {
    fn legacy_for(&self, endpoint: &Hlc, mirror: &SecretMirror) -> bool {
        !endpoint.device.is_empty()
            && self.hlc.device == endpoint.device
            && self.hlc.ms > endpoint.ms
            && !mirror.doc.route_writers.contains(&endpoint.device)
    }
}

impl SecretStreamDriver {
    /// 只有发起改址的本机才可以重新绑定未变化的值。收到远端配置时不能替其
    /// 认领旧地址的凭据。上传失败后仍按上次已确认的地址时钟重试。
    pub(super) fn capture_route(
        &self,
        slot: &SecretSlot,
        baseline: &SecretBaseline,
    ) -> (Option<ChannelRoute>, bool) {
        let Some(id) = channel_id(slot) else {
            return (None, false);
        };
        let Some((endpoint, local)) = self.channel_context.as_ref().and_then(|c| c.endpoint(id))
        else {
            return (None, false);
        };
        let account = slot.account();
        let revision = self.active_revision(&account);
        let generation = revision.as_ref().map(|rev| &rev.removed_at);
        let version = baseline
            .channel_version(&account)
            .filter(|v| v.generation.as_ref() == generation);
        let old = version.and_then(|v| v.route.as_ref());
        let changed = local
            && (baseline.knows(&account) || version.is_some())
            && (version.is_some() || generation.is_none())
            && old.map_or_else(
                || {
                    self.unpublished_channels.contains(id)
                        || baseline.awaiting_binding(&account, id, endpoint)
                },
                // 地址段落后于机密段时，可能已收到新地址的清空。不能把它补发给旧地址。
                |r| r.endpoint < *endpoint,
            );
        (Some(ChannelRoute::next(id, endpoint, version)), changed)
    }

    pub(super) fn matches_route(
        &self,
        slot: &SecretSlot,
        entry: &MirrorEntry,
        mirror: &SecretMirror,
        baseline: &SecretBaseline,
        ready: bool,
    ) -> bool {
        let Some(route) = entry.route.as_ref() else {
            let Some(id) = channel_id(slot) else {
                return true;
            };
            if entry
                .channel
                .as_ref()
                .is_some_and(|revision| !revision.active)
            {
                return true;
            }
            // 即使加密镜像丢失后仅找回旧段，本机确认过的地址仍禁止降级。
            let account = slot.account();
            if baseline
                .channel_version(&account)
                .is_some_and(|v| v.route.is_some())
            {
                return false;
            }
            let Some((clock, _)) = self
                .channel_context
                .as_ref()
                .and_then(|ctx| ctx.endpoint(id))
            else {
                return self.channel_context.is_none();
            };
            if baseline.awaiting_binding(&account, id, clock) {
                return false;
            }
            // 同一渠道另一槽已绑定也能证明新版本正在使用这个地址。
            if SecretSlot::for_channel(id).iter().any(|s| {
                mirror
                    .doc
                    .secrets
                    .get(s.account().as_ref())
                    .and_then(|e| e.route.as_ref())
                    .is_some_and(|r| r.id == id && &r.endpoint == clock)
            }) {
                return false;
            }
            return entry.legacy_for(clock, mirror);
        };
        if channel_id(slot) != Some(route.id.as_str()) {
            return false;
        }
        self.channel_context
            .as_ref()
            .and_then(|ctx| ctx.endpoint(&route.id))
            .is_some_and(|(clock, _)| {
                clock == &route.endpoint
                // 保留已有单槽显式清空语义。晚到的旧地址清空不能删掉新地址值。
                || (!ready && entry.value.is_none() && clock < &route.endpoint)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{catalog, driver};
    use super::*;
    use crate::config::settings::AppSettings;
    use crate::data::JsonStore;
    use crate::llm::registry::ChannelConfig;
    use crate::sync::core::{OpKind, Seg};
    use crate::sync::secrets::MemorySecrets;
    use serde_json::json;
    use std::path::Path;

    const OLD: &str = "https://one.invalid";
    const NEW: &str = "https://two.invalid";

    fn time(ms: u64) -> Hlc {
        Hlc {
            ms,
            counter: 0,
            device: "pc".into(),
        }
    }
    fn route(ms: u64) -> ChannelRoute {
        ChannelRoute {
            id: "ch1".into(),
            endpoint: time(ms),
            previous: (ms > 1).then(|| time(2)),
            observed: BTreeMap::new(),
        }
    }
    fn ledger(local: &str, baseline_url: &str) -> Ledger {
        let mut ledger = Ledger::fresh();
        ledger.set_identity(local);
        ledger.set_baseline(
            "settings",
            json!({
                "llmRegistry": { "channels": [{"id":"ch1", "baseUrl":baseline_url}] }
            }),
        );
        ledger
            .mirrors
            .entry("settings".into())
            .or_default()
            .merge(&Op {
                source: "settings".into(),
                path: vec![
                    Seg::Key("llmRegistry".into()),
                    Seg::Key("channels".into()),
                    Seg::Id { id: "ch1".into() },
                    Seg::Key("baseUrl".into()),
                ],
                hlc: time(3),
                kind: OpKind::Set(json!(NEW)),
            });
        ledger.set_applied("settings", true);
        ledger
    }

    fn old_baseline(dir: &Path) -> SecretBaseline {
        let mut baseline = SecretBaseline::load(dir).unwrap();
        for slot in SecretSlot::for_channel("ch1") {
            baseline.upsert(&slot.account(), "original");
            baseline.confirm_channel(&slot.account(), None, &time(2), Some(route(1)));
        }
        baseline.save().unwrap();
        baseline
    }
    fn pair(route: Option<ChannelRoute>) -> [SecretOp; 2] {
        let [key, headers] = SecretSlot::for_channel("ch1");
        [
            SecretOp::Set {
                account: key.account().into_owned(),
                hlc: time(4),
                channel: None,
                route: route.clone(),
                value: ZeroizingString::new("replacement"),
            },
            SecretOp::Del {
                account: headers.account().into_owned(),
                hlc: time(5),
                channel: None,
                route,
            },
        ]
    }

    #[test]
    fn only_the_target_address_and_unchanged_local_pair_authorize_a_switch() {
        let tmp = tempfile::tempdir().unwrap();
        let dk = DataKey::generate().unwrap();
        let ledger = ledger("phone", OLD);
        let [key, headers] = SecretSlot::for_channel("ch1");
        let mut baseline = old_baseline(tmp.path());
        let mut mirror = SecretMirror::load(tmp.path(), None);
        for op in pair(Some(route(1))) {
            mirror.merge(&op, &catalog());
        }
        mirror.save(Some(&dk)).unwrap();
        let pending = endpoint_lookup(&ledger, tmp.path(), &dk).unwrap();
        assert!(
            pending("ch1", NEW, &key, Some("original"), None).is_err(),
            "机密仍对应旧地址"
        );
        for op in pair(Some(route(3))) {
            mirror.merge(&op, &catalog());
        }
        let mut late = pair(Some(route(1)));
        if let SecretOp::Set { hlc, .. } = &mut late[0] {
            *hlc = time(999);
        }
        assert!(
            !mirror.merge(&late[0], &catalog()),
            "旧地址写入不能跨代覆盖"
        );
        if let SecretOp::Set { route, .. } = &mut late[0] {
            *route = None;
        }
        assert!(
            !mirror.merge(&late[0], &catalog()),
            "已绑定来源的无地址旧段不能覆盖新值"
        );
        mirror.save(Some(&dk)).unwrap();
        let lookup = endpoint_lookup(&ledger, tmp.path(), &dk).unwrap();
        assert!(
            matches!(lookup("ch1", NEW, &key, Some("original"), None), Ok(EndpointAction::Set(value)) if value.as_str() == "replacement")
        );
        assert!(matches!(
            lookup("ch1", NEW, &headers, Some("original"), None),
            Ok(EndpointAction::Clear)
        ));
        assert!(matches!(
            lookup("ch1", NEW, &headers, None, None),
            Ok(EndpointAction::Keep)
        ));
        assert!(lookup("ch1", OLD, &key, Some("original"), None).is_err());
        assert!(lookup(
            "ch1",
            NEW,
            &SecretSlot::WebSearchApiKey,
            Some("original"),
            None
        )
        .is_err());
        assert!(lookup("ch1", NEW, &key, Some("edited"), None).is_err());
        assert!(matches!(
            lookup("ch1", NEW, &key, None, None),
            Ok(EndpointAction::Set(_))
        ));
        assert!(lookup("ch1", NEW, &key, None, Some(uuid::Uuid::new_v4())).is_err());
        let local = Hlc {
            device: "phone".into(),
            ..time(6)
        };
        baseline.confirm_channel(&key.account(), None, &local, Some(route(1)));
        baseline.save().unwrap();
        let conflict = endpoint_lookup(&ledger, tmp.path(), &dk).unwrap();
        assert!(
            conflict("ch1", NEW, &key, Some("original"), None).is_err(),
            "离线修改已在本轮上传"
        );
    }

    #[test]
    fn unbound_updates_from_a_different_old_phone_lose_in_either_order() {
        let tmp = tempfile::tempdir().unwrap();
        let modern = pair(Some(route(3)));
        for authoritative in &modern {
            let account = authoritative.identity();
            let late = Hlc {
                device: "legacy-phone".into(),
                ..time(999)
            };
            for stale in [
                SecretOp::Set {
                    account: account.clone(),
                    hlc: late.clone(),
                    channel: None,
                    route: None,
                    value: ZeroizingString::new("old-endpoint"),
                },
                SecretOp::Del {
                    account: account.clone(),
                    hlc: late,
                    channel: None,
                    route: None,
                },
            ] {
                for order in [[authoritative, &stale], [&stale, authoritative]] {
                    let mut mirror = SecretMirror::load(tmp.path(), None);
                    for op in order {
                        mirror.merge(op, &catalog());
                    }
                    let winner = &mirror.doc.secrets[&account];
                    assert_eq!(&winner.hlc, authoritative.hlc());
                    assert_eq!(winner.route.as_ref(), Some(&route(3)));
                    assert_eq!(
                        winner.value.is_some(),
                        matches!(authoritative, SecretOp::Set { .. })
                    );
                }
            }
        }
    }

    #[test]
    fn old_format_cannot_authorize_a_different_or_unproven_destination() {
        let tmp = tempfile::tempdir().unwrap();
        let endpoint = Endpoint {
            url: NEW.into(),
            generation: None,
            clock: time(3),
        };
        let [key, _] = SecretSlot::for_channel("ch1");
        let mut baseline = SecretBaseline::load(tmp.path()).unwrap();
        baseline.upsert(&key.account(), "original");
        for write in [
            time(2),
            Hlc {
                counter: 99,
                ..time(3)
            },
            Hlc {
                device: String::new(),
                ..time(4)
            },
            Hlc {
                device: "other-phone".into(),
                ..time(4)
            },
        ] {
            let mut mirror = SecretMirror::load(tmp.path(), None);
            let [mut op, _] = pair(None);
            if let SecretOp::Set { hlc, .. } = &mut op {
                *hlc = write;
            }
            mirror.merge(&op, &catalog());
            assert!(endpoint
                .action("phone", &mirror, &baseline, &key, Some("original"), None)
                .is_err());
        }
        // 即使旧镜像被单独找回，已经确认过新协议绑定的本机也不能退回无绑定格式。
        let mut mirror = SecretMirror::load(tmp.path(), None);
        mirror.merge(&pair(None)[0], &catalog());
        let bound = old_baseline(tmp.path());
        assert!(endpoint
            .action("phone", &mirror, &bound, &key, Some("original"), None)
            .is_err());
    }

    #[test]
    fn multiple_writes_before_an_address_change_remember_the_offline_author() {
        let tmp = tempfile::tempdir().unwrap();
        let [key, _] = SecretSlot::for_channel("ch1");
        let account = key.account();
        let mut phone = old_baseline(tmp.path());
        let first = Hlc {
            device: "phone".into(),
            ..time(2)
        };
        phone.confirm_channel(&account, None, &first, Some(route(1)));
        phone.save().unwrap();
        let mut pc = SecretBaseline::load(tmp.path()).unwrap();
        let intermediate = ChannelRoute::next("ch1", &time(1), pc.channel_version(&account));
        pc.upsert(&account, "intermediate");
        pc.confirm_channel(&account, None, &time(3), Some(intermediate));
        let next = ChannelRoute::next("ch1", &time(4), pc.channel_version(&account));
        let mut mirror = SecretMirror::load(tmp.path(), None);
        mirror.merge(&pair(Some(next))[0], &catalog());
        let target = Endpoint {
            url: NEW.into(),
            generation: None,
            clock: time(4),
        };
        assert!(matches!(
            target.action("phone", &mirror, &phone, &key, Some("original"), None),
            Ok(EndpointAction::Set(_))
        ));
        let unseen = Hlc {
            device: "phone".into(),
            ..time(5)
        };
        phone.confirm_channel(&account, None, &unseen, Some(route(1)));
        assert!(target
            .action("phone", &mirror, &phone, &key, Some("original"), None)
            .is_err());
    }

    #[test]
    fn legacy_first_merge_accepts_a_new_write_but_not_a_known_binding_downgrade() {
        let tmp = tempfile::tempdir().unwrap();
        let endpoint = Endpoint {
            url: NEW.into(),
            generation: None,
            clock: time(3),
        };
        let [key, _] = SecretSlot::for_channel("ch1");
        let mut baseline = SecretBaseline::load(tmp.path()).unwrap();
        baseline.upsert(&key.account(), "original");
        let mut mirror = SecretMirror::load(tmp.path(), None);
        mirror.merge(&pair(None)[0], &catalog());
        assert!(matches!(
            endpoint.action("phone", &mirror, &baseline, &key, Some("original"), None),
            Ok(EndpointAction::Set(_))
        ));
        mirror.doc.route_writers.insert("pc".into());
        assert!(endpoint
            .action("phone", &mirror, &baseline, &key, Some("original"), None)
            .is_err());
        let new_generation = Endpoint {
            generation: Some(time(2)),
            ..endpoint
        };
        assert!(new_generation
            .action("phone", &mirror, &baseline, &key, Some("original"), None)
            .is_err());
    }

    async fn current_settings(dir: &Path) -> JsonStore<AppSettings> {
        let settings = JsonStore::new(dir, AppSettings::default(), None);
        settings
            .mutate(|s| {
                s.llm_config = None;
                s.llm_registry.channels = vec![ChannelConfig {
                    id: "ch1".into(),
                    base_url: NEW.into(),
                    ..Default::default()
                }];
                Ok(())
            })
            .await
            .unwrap();
        settings
    }

    #[tokio::test]
    async fn same_address_accepts_the_other_devices_newer_key_and_explicit_clear() {
        let tmp = tempfile::tempdir().unwrap();
        let settings = current_settings(tmp.path()).await;
        let secrets = Arc::new(MemorySecrets::new());
        let [key, headers] = SecretSlot::for_channel("ch1");
        let mut d = driver(tmp.path(), secrets.clone());
        d.set_channel_context(&settings, &ledger("pc", NEW));
        let mut mirror = SecretMirror::load(tmp.path(), None);
        let guard = d.pin_channels().await;
        for slot in [&key, &headers] {
            mirror.merge(
                &SecretOp::Set {
                    account: slot.account().into_owned(),
                    hlc: time(3),
                    channel: None,
                    route: Some(route(3)),
                    value: ZeroizingString::new("original"),
                },
                &catalog(),
            );
        }
        assert_eq!(d.land_mirror(&mirror, true).unwrap().len(), 2);
        for mut op in pair(Some(route(3))) {
            match &mut op {
                SecretOp::Set { hlc, .. } | SecretOp::Del { hlc, .. } => {
                    hlc.device = "phone".into()
                }
                _ => unreachable!(),
            }
            assert!(mirror.merge(&op, &catalog()));
        }
        assert_eq!(d.land_mirror(&mirror, true).unwrap().len(), 2);
        assert_eq!(secrets.get(&key).unwrap().as_deref(), Some("replacement"));
        assert!(secrets.get(&headers).unwrap().is_none());
        let mut missing_binding = SecretMirror::load(tmp.path(), None);
        for slot in [&key, &headers] {
            missing_binding.merge(
                &SecretOp::Set {
                    account: slot.account().into_owned(),
                    hlc: time(999),
                    channel: None,
                    route: None,
                    value: ZeroizingString::new("stale"),
                },
                &catalog(),
            );
        }
        assert!(d.land_mirror(&missing_binding, true).unwrap().is_empty());
        assert_eq!(secrets.get(&key).unwrap().as_deref(), Some("replacement"));
        assert!(secrets.get(&headers).unwrap().is_none());
        drop(guard);
        assert!(d.capture().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn acknowledged_single_slot_clear_rebinds_after_an_address_change() {
        let tmp = tempfile::tempdir().unwrap();
        let settings = current_settings(tmp.path()).await;
        let secrets = Arc::new(MemorySecrets::new());
        let [_, headers] = SecretSlot::for_channel("ch1");
        let mut baseline = SecretBaseline::load(tmp.path()).unwrap();
        baseline.confirm_clear(&headers.account(), None, &time(2), Some(route(1)));
        baseline.save().unwrap();
        let mut d = driver(tmp.path(), secrets);
        d.set_channel_context(&settings, &ledger("pc", NEW));
        assert!(!d.capture().await.unwrap().is_empty());
        assert_eq!(d.pending_ops.len(), 1, "从未设置的空槽不能补发删除");
        let op = &d.pending_ops[0];
        assert!(matches!(op, SecretOp::Del { route: Some(target), .. } if *target == route(3)));
        let mut mirror = SecretMirror::load(tmp.path(), None);
        mirror.merge(op, &catalog());
        let remote = tempfile::tempdir().unwrap();
        let phone = old_baseline(remote.path());
        let target = Endpoint {
            url: NEW.into(),
            generation: None,
            clock: time(3),
        };
        assert!(matches!(
            target.action("phone", &mirror, &phone, &headers, Some("original"), None),
            Ok(EndpointAction::Clear)
        ));
        d.ack_capture().await.unwrap();
        assert!(d.capture().await.unwrap().is_empty());
        // 反向到达时，新地址的清空已生效，原地址的作者也不能重新认领这次清空。
        let mut ahead = SecretBaseline::load(tmp.path()).unwrap();
        ahead.confirm_clear(&headers.account(), None, &time(6), Some(route(5)));
        ahead.save().unwrap();
        assert!(d.capture().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn legacy_baseline_retries_after_the_address_was_published_without_credentials() {
        use crate::sync::streams::sec_channels::remember_legacy_routes;
        let tmp = tempfile::tempdir().unwrap();
        let settings = current_settings(tmp.path()).await;
        let secrets = Arc::new(MemorySecrets::new());
        let mut baseline = SecretBaseline::load(tmp.path()).unwrap();
        for slot in SecretSlot::for_channel("ch1") {
            secrets.set(&slot, "original").unwrap();
            baseline.upsert(&slot.account(), "original");
        }
        baseline.save().unwrap();
        let mut state = ledger("pc", NEW);
        let path = state.mirrors["settings"].leaves().next().unwrap().0.clone();
        state.outbox.push(Op {
            source: "settings".into(),
            path,
            hlc: time(3),
            kind: OpKind::Set(json!(NEW)),
        });
        state.st.tiers.secret = false;
        remember_legacy_routes(&state, tmp.path()).unwrap();
        let no_secret = SecretBaseline::load(tmp.path()).unwrap();
        for slot in SecretSlot::for_channel("ch1") {
            assert!(!no_secret.awaiting_binding(&slot.account(), "ch1", &time(3)));
        }
        state.st.tiers.secret = true;
        state.set_applied("settings", false);
        remember_legacy_routes(&state, tmp.path()).unwrap();
        state.outbox.clear();
        state.set_applied("settings", true);
        let mut d = driver(tmp.path(), secrets);
        d.set_channel_context(&settings, &state);
        assert!(!d.capture().await.unwrap().is_empty());
        assert_eq!(d.pending_ops.len(), 2);
        d.ack_capture().await.unwrap();
        let done = SecretBaseline::load(tmp.path()).unwrap();
        for slot in SecretSlot::for_channel("ch1") {
            assert!(!done.awaiting_binding(&slot.account(), "ch1", &time(3)));
        }
        assert!(d.capture().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn atomic_switch_confirmed_without_a_second_write_or_echo() {
        let tmp = tempfile::tempdir().unwrap();
        let settings = current_settings(tmp.path()).await;
        let secrets = Arc::new(MemorySecrets::new());
        let [key, headers] = SecretSlot::for_channel("ch1");
        secrets.set(&key, "replacement").unwrap();
        old_baseline(tmp.path());
        let mut d = driver(tmp.path(), secrets.clone());
        d.set_channel_context(&settings, &ledger("phone", NEW));
        let mut mirror = SecretMirror::load(tmp.path(), None);
        for op in pair(Some(route(3))) {
            mirror.merge(&op, &catalog());
        }
        let guard = d.pin_channels().await;
        d.land_mirror(&mirror, true).unwrap();
        drop(guard);
        let baseline = SecretBaseline::load(tmp.path()).unwrap();
        assert!(baseline.matches(&key.account(), "replacement"));
        assert_eq!(
            baseline.channel_version(&key.account()).unwrap().write,
            time(4)
        );
        assert!(!baseline.knows(&headers.account()));
        assert!(d.capture().await.unwrap().is_empty());
        assert_eq!(secrets.len(), 1);
    }

    #[tokio::test]
    async fn only_the_address_author_republishes_unchanged_values_once_after_ack() {
        let tmp = tempfile::tempdir().unwrap();
        let settings = current_settings(tmp.path()).await;
        let secrets = Arc::new(MemorySecrets::new());
        for slot in SecretSlot::for_channel("ch1") {
            secrets.set(&slot, "original").unwrap();
        }
        old_baseline(tmp.path());
        let mut d = driver(tmp.path(), secrets);
        d.set_channel_context(&settings, &ledger("phone", NEW));
        assert!(d.capture().await.unwrap().is_empty(), "收件人不能认领旧值");
        d.set_channel_context(&settings, &ledger("pc", NEW));
        for _ in 0..2 {
            assert!(!d.capture().await.unwrap().is_empty(), "未确认可重试");
            assert_eq!(d.pending_ops.len(), 2);
            assert!(d.pending_ops.iter().all(
                |op| matches!(op, SecretOp::Set { route: Some(target), .. } if *target == route(3))
            ));
        }
        d.ack_capture().await.unwrap();
        assert!(d.capture().await.unwrap().is_empty(), "确认后不重复发布");
    }

    #[tokio::test]
    async fn lost_clear_ack_reuses_original_timestamp_and_cannot_erase_a_newer_refill() {
        let tmp = tempfile::tempdir().unwrap();
        let settings = current_settings(tmp.path()).await;
        let secrets = Arc::new(MemorySecrets::new());
        let [key, _] = SecretSlot::for_channel("ch1");
        let mut baseline = SecretBaseline::load(tmp.path()).unwrap();
        baseline.upsert(&key.account(), "original");
        baseline.confirm_channel(&key.account(), None, &time(4), Some(route(3)));
        baseline.save().unwrap();
        secrets.set(&key, "original").unwrap();
        crate::config::channel_credentials::clear_simulated_slot(
            &settings,
            secrets.clone(),
            key.clone(),
        )
        .await;
        let build = || {
            let mut d = driver(tmp.path(), secrets.clone());
            d.set_channel_context(&settings, &ledger("pc", NEW));
            d
        };
        let mut d = build();
        let mut first = d.capture().await.unwrap();
        d.defer_unpublished_channels(&[], &mut first).await.unwrap();
        assert_eq!(d.pending_ops.len(), 1);
        let mut other = SecretMirror::load(tmp.path(), None);
        assert!(other.merge(&d.pending_ops[0], &catalog()));
        let first_clock = d.pending_ops[0].hlc().clone();
        // 发送已到达，发送端在收到成功回执前退出。另一端收到了删除并重新填写。
        drop(d);
        let mut later = first_clock.clone();
        later.counter += 1;
        later.device = "phone".into();
        assert!(other.merge(
            &SecretOp::Set {
                account: key.account().into_owned(),
                route: Some(route(3)),
                channel: None,
                value: ZeroizingString::new("replacement"),
                hlc: later,
            },
            &catalog()
        ));
        let mut retry = build();
        let mut batch = retry.capture().await.unwrap();
        assert_eq!(retry.pending_ops.len(), 1);
        assert_eq!(retry.pending_ops[0].hlc(), &first_clock);
        assert!(!other.merge(&retry.pending_ops[0], &catalog()));
        assert_eq!(
            other.doc.secrets[key.account().as_ref()]
                .value
                .as_ref()
                .unwrap()
                .as_str(),
            "replacement"
        );

        // 在已封包、尚未上传的窗口内，用户再次点击清空，同一空槽也不能沿用旧的操作。
        crate::config::channel_credentials::clear_simulated_slot(
            &settings,
            secrets.clone(),
            key.clone(),
        )
        .await;
        retry
            .defer_unpublished_channels(&[], &mut batch)
            .await
            .unwrap();
        assert!(batch.is_empty());
        assert!(retry.capture().await.unwrap().len() == 1);
        assert!(retry.pending_ops[0].hlc() > &first_clock);
    }

    #[tokio::test]
    async fn missing_baseline_neither_replays_an_old_value_nor_infers_a_remote_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let settings = current_settings(tmp.path()).await;
        let secrets = Arc::new(MemorySecrets::new());
        let [key, _] = SecretSlot::for_channel("ch1");
        secrets.set(&key, "original").unwrap();
        crate::config::channel_credentials::clear_simulated_slot(
            &settings,
            secrets.clone(),
            key.clone(),
        )
        .await;
        let mut d = driver(tmp.path(), secrets.clone());
        d.set_channel_context(&settings, &ledger("pc", NEW));
        let mut mirror = SecretMirror::load(tmp.path(), None);
        assert!(mirror.merge(&pair(Some(route(3)))[0], &catalog()));
        assert!(d.capture().await.unwrap().is_empty());
        let guard = d.pin_channels().await;
        assert!(d.land_mirror(&mirror, true).is_err());
        assert!(secrets.get(&key).unwrap().is_none());
        drop(guard);
        // 明确选择重新加入时，仍遵守云端同名值优先。
        d.export_full_for_join(JoinStrategy::Merge).await.unwrap();
        let _guard = d.pin_channels().await;
        d.land_mirror(&mirror, true).unwrap();
        assert_eq!(secrets.get(&key).unwrap().as_deref(), Some("replacement"));
    }
}
