//! 槽位级同步。捕获时只对照本机基线，落地前在写锁内复核当前值。

use std::collections::BTreeSet;
use zeroize::Zeroize;

use super::super::sec_channels::{channel_element, channel_endpoint, ChannelBindings};
use super::{
    AppError, CaptureSuppression, ChannelAccess, ChannelRevision, Op, SecretBaseline, SecretMirror,
    SecretOp, SecretSlot, SecretStreamDriver, StreamUpdate, SyncPhase, SyncTier, Zeroizing,
    ZeroizingString,
};

impl ChannelBindings {
    pub(super) fn record_value(&self, baseline: &mut SecretBaseline, account: &str, value: &str) {
        baseline.record_value(account, value, self.clear_tokens.get(account));
    }

    fn may_clear(&self, baseline: &SecretBaseline, slot: &SecretSlot) -> bool {
        let account = slot.account();
        channel_id(slot).is_none()
            || baseline.pending_clear(&account, self.clear_tokens.get(account.as_ref()))
            // 之前已被双方确认的单项清空，允许在之后明确改址时重新绑定。
            || (!baseline.knows(&account)
                && baseline.channel_version(&account).is_some_and(|v| v.route.is_some()))
    }
}

impl SecretStreamDriver {
    pub(super) async fn recheck_channel_uploads(
        &mut self,
        pending_config: &[Op],
        segments: &mut Vec<Vec<u8>>,
    ) -> Result<(), AppError> {
        let blocked: BTreeSet<_> = pending_config
            .iter()
            .filter_map(channel_dependency)
            .collect();
        let before = std::mem::take(&mut self.channels);
        let _guard = self.pin_channels().await;
        let count = self.pending_ops.len();
        let mut keep = Vec::with_capacity(count);
        for op in std::mem::take(&mut self.pending_ops) {
            let account = match &op {
                SecretOp::Set { account, .. } | SecretOp::Del { account, .. } => account,
                _ => {
                    keep.push(op);
                    continue;
                }
            };
            let slot = before
                .removed
                .get(account)
                .map(|(slot, _)| slot)
                .or_else(|| before.active.get(account).map(|(slot, _)| slot));
            if let Some(slot) = slot {
                let valid = if op.retires_channel() {
                    self.channels.removed.get(account) == before.removed.get(account)
                } else {
                    self.channels.active.get(account) == before.active.get(account)
                        && self.channels.clear_tokens.get(account)
                            == before.clear_tokens.get(account)
                };
                if !valid || channel_id(slot).is_some_and(|id| blocked.contains(id)) {
                    continue;
                }
                let current = self.secrets.get(slot)?.map(Zeroizing::new);
                match &op {
                    SecretOp::Set { value, .. }
                        if current
                            .as_ref()
                            .is_none_or(|v| v.as_str() != value.as_str()) =>
                    {
                        continue
                    }
                    SecretOp::Del { .. } if current.is_some() => continue,
                    _ => {}
                }
            }
            keep.push(op);
        }
        self.pending_ops = keep;
        if count != self.pending_ops.len() {
            // 重新封包时也要从待确认操作中排除这些项，否则上传后会错误推进基线。
            segments.zeroize();
            let ops = std::mem::take(&mut self.pending_ops);
            let keys = std::mem::take(&mut self.pending_key_baseline);
            *segments = self.stage_capture(ops, keys)?;
        }
        Ok(())
    }

    pub(super) async fn pin_channels(&mut self) -> Option<std::fs::File> {
        let context = self.channel_context.as_ref()?;
        let (guard, channels) = context
            .pin(&self.config_dir, &mut self.catalog, ChannelAccess::Sync)
            .await;
        self.channels = channels;
        guard
    }

    pub(super) fn active_revision(&self, account: &str) -> Option<ChannelRevision> {
        self.channels
            .active
            .get(account)?
            .1
            .clone()
            .map(ChannelRevision::active)
    }

    fn allows_slot(&self, slot: &SecretSlot) -> bool {
        self.channel_context.is_none()
            || channel_id(slot).is_none()
            || self.channels.active.contains_key(slot.account().as_ref())
    }

    /// 全量比对：把本机所有可枚举槽位与基线比一遍，返回要发布的操作。
    pub(super) fn diff_against_baseline(&mut self) -> Result<Vec<SecretOp>, AppError> {
        self.capture_slots(false)
    }

    pub(super) fn capture_slots(&mut self, joining: bool) -> Result<Vec<SecretOp>, AppError> {
        let mut baseline = SecretBaseline::load(&self.config_dir)?;
        let mut ops = Vec::new();

        for slot in SecretSlot::enumerable_slots(&self.catalog) {
            // `keys:master` 等槽位是 `SyncTier::Local`（设备绑定，注释原话「绝不进机密同步」）：
            // 机密流必须按分档过滤，否则会把主密钥上传并在对端覆盖，导致对端私钥全部解不开。
            if !self.should_export_slot(&slot) {
                continue;
            }
            let account = slot.account().into_owned();
            let channel = self.active_revision(&account);
            let (route, changed_address) = self.capture_route(&slot, &baseline);
            let current = self.secrets.get(&slot)?.map(Zeroizing::new);
            match current {
                Some(value) => {
                    if changed_address || !baseline.matches(&account, &value) {
                        ops.push(SecretOp::Set {
                            account,
                            channel,
                            route,
                            hlc: self.now_hlc(),
                            value: ZeroizingString(value),
                        });
                    }
                }
                None => {
                    // 刚复建的空槽不是用户在新一代中执行的显式清空。
                    if !joining
                        && (baseline.knows(&account) || changed_address)
                        && self.channels.may_clear(&baseline, &slot)
                        && channel.as_ref().is_none_or(|rev| {
                            baseline
                                .channel_version(&account)
                                .is_some_and(|v| v.generation.as_ref() == Some(&rev.removed_at))
                        })
                    {
                        let hlc = if let Some(target) = &route {
                            let token = self.channels.clear_tokens.get(&account).copied();
                            let sender = self.device.clone();
                            baseline.clear_clock(
                                &account,
                                token,
                                &target.endpoint,
                                channel.as_ref().map(|rev| &rev.removed_at),
                                &sender,
                                || self.now_hlc(),
                            )?
                        } else {
                            self.now_hlc()
                        };
                        ops.push(SecretOp::Del {
                            account,
                            channel,
                            route,
                            hlc,
                        });
                    }
                }
            }
        }
        // 只有配置明确删除、设置已提交且本机也已完成清理的槽位才能发布退役。
        // 不扫基线补猜，也不读取尚未清掉的旧值作为新写入上传。
        let mut retirements = Vec::new();
        for (account, (slot, removed_at)) in &self.channels.removed {
            if !baseline.knows(account) || self.secrets.get(slot)?.map(Zeroizing::new).is_some() {
                continue;
            }
            let version = baseline.channel_version(account);
            if version.is_some_and(|v| v.generation.as_ref().is_some_and(|g| g >= removed_at)) {
                continue;
            }
            retirements.push((
                account.clone(),
                ChannelRevision {
                    removed_at: removed_at.clone(),
                    active: false,
                    previous: version.map(|v| v.write.clone()),
                },
            ));
        }
        for (account, revision) in retirements {
            ops.push(SecretOp::Del {
                account,
                channel: Some(revision),
                route: None,
                hlc: self.now_hlc(),
            });
        }
        Ok(ops)
    }

    /// 保留的旧 Tavily 原槽不能被当成 Brave 的新值，也不能误发成删除。
    /// 加入时只记录真实槽位的基线，后续同步仍可用它复核是否被本机改过。
    fn should_export_slot(&self, slot: &SecretSlot) -> bool {
        slot.tier() == SyncTier::Secret
            && self.allows_slot(slot)
            && !(slot == &SecretSlot::WebSearchApiKey
                && crate::config::tavily_migration::retained_source(&self.config_dir)
                    .unwrap_or(true))
    }

    /// 把镜像里「本机认识、且与基线不同」的项落地到密钥链（含本机升级后才认识的槽位）。
    ///
    /// 只在实际写入时抑制广播，避免把用户同时修改的 Key 也静音。
    pub(super) fn land_mirror(
        &self,
        mirror: &SecretMirror,
        settings_ready: bool,
    ) -> Result<Vec<String>, AppError> {
        let mut baseline = SecretBaseline::load(&self.config_dir)?;
        let mut landed = Vec::new();

        // 另一端已发布这一代的退役且本机槽位也已清空，不再二次发布。
        // 不认识的账号、未完成的本机清理仍按原样保留，等显式事务重试。
        let mut acknowledged = false;
        if settings_ready {
            for (account, (slot, removed_at)) in &self.channels.removed {
                if !baseline.knows(account) {
                    continue;
                }
                let Some(entry) = mirror.doc.secrets.get(account) else {
                    continue;
                };
                if entry
                    .channel
                    .as_ref()
                    .is_some_and(|rev| !rev.active && &rev.removed_at == removed_at)
                    && self.secrets.get(slot)?.map(Zeroizing::new).is_none()
                {
                    baseline.remove(account);
                    acknowledged = true;
                }
            }
        }
        let result = self.apply_slots(
            mirror,
            settings_ready,
            &mut baseline,
            &mut landed,
            &mut acknowledged,
        );
        if !landed.is_empty() {
            // 其余槽位或私钥即使失败，已写入的 Key 也已生效。先通知并保存成功部分，
            // 下次不能把它误认为用户刚编辑过的值。
            self.report(StreamUpdate::SecretsChanged);
        }
        if acknowledged || !landed.is_empty() {
            baseline.save()?;
        }
        result?;
        Ok(landed)
    }

    fn apply_slots(
        &self,
        mirror: &SecretMirror,
        settings_ready: bool,
        baseline: &mut SecretBaseline,
        landed: &mut Vec<String>,
        acknowledged: &mut bool,
    ) -> Result<(), AppError> {
        let mut unresolved_clear = false;
        for (account, entry) in mirror.entries() {
            let Some(slot) = self
                .channels
                .active
                .get(account)
                .map(|(slot, _)| slot.clone())
                .or_else(|| SecretSlot::from_account(account, &self.catalog))
            else {
                // 本机不认识这个槽位（新版本加的 Key）：只留在加密镜像里，等本机升级认识了
                // 再由下一次全量比对 / 落地带出来。
                continue;
            };
            // `keys:master` 等槽位是 `SyncTier::Local`（设备绑定，注释原话「绝不进机密同步」）：
            // 即使旧版本把它们写进了镜像，也不能落到本机密钥链、更不能写进基线。
            if slot.tier() != SyncTier::Secret || !self.allows_slot(&slot) {
                continue;
            }
            // 配置落地在写者锁内可能又捕获到本机临时改址。发布前不能把另一端
            // 针对旧地址的机密写进新渠道，用同一轮的再次捕获先处理用户的改动。
            if channel_id(&slot).is_some_and(|id| self.unpublished_channels.contains(id))
                || !self.matches_route(&slot, entry, mirror, baseline, settings_ready)
            {
                continue;
            }
            let revision = self.active_revision(account);
            let version = baseline.channel_version(account);
            let is_channel = channel_id(&slot).is_some();
            // 未带标签的旧镜像只适用于从未删除的渠道。未追平、地址没落地、
            // 旧代删除或写入都不能趁重建时指向同名的新渠道。
            if entry.channel.as_ref().map(|r| &r.removed_at)
                != revision.as_ref().map(|r| &r.removed_at)
            {
                continue;
            }
            let older = revision.as_ref().is_some_and(|rev| {
                version.is_some_and(|v| v.generation.as_ref() < Some(&rev.removed_at))
            });
            if entry.channel.as_ref().is_some_and(|rev| !rev.active) {
                // 整渠道退役永不在这里删除在用槽位。跨代清理只能发生在明确复建的
                // 那次配置事务内，这里仅确认已清空的旧基线，随后重填相同的值也能发布。
                if settings_ready && older && self.secrets.get(&slot)?.map(Zeroizing::new).is_none()
                {
                    baseline.remove(account);
                    *acknowledged = true;
                }
                continue;
            } else if revision.is_some()
                && entry.value.is_none()
                && !version.is_some_and(|v| {
                    v.generation.as_ref() == revision.as_ref().map(|rev| &rev.removed_at)
                })
            {
                continue;
            }
            let known = baseline.knows(account);
            let needs_confirmation = is_channel
                && version.is_none_or(|v| {
                    v.write != entry.hlc || v.route.as_ref() != entry.route.as_ref()
                });
            match &entry.value {
                Some(value)
                    if !older
                        && !needs_confirmation
                        && baseline.matches(account, value.as_str()) =>
                {
                    continue
                }
                None if !known && (!needs_confirmation || entry.route.is_none()) => {
                    // 首次追平时可能只剩 Tavily 的删除记录。本机没有要删的 Key，
                    // 但必须停止旧版迁移，否则下次启动会重新填回并上传。
                    if slot == SecretSlot::TavilySearchApiKey {
                        crate::config::tavily_migration::observe_clear(&self.config_dir)?;
                    }
                    continue;
                }
                _ => {}
            }
            // 地址可能还停在旧配置。新值留在加密镜像中，不动基线，下一轮即使没有
            // 新机密段也会重新落地。删除不会把凭据发给旧地址，照常执行。
            if !settings_ready && entry.value.is_some() && is_channel {
                continue;
            }
            // 捕获后基线为空也是明确状态。若拉取期间刚填了 Key，先留给随后
            // 的二次捕获上传，不能让刚收到的旧值覆盖它。复核和写入之间不放行本机写者。
            self.report(StreamUpdate::Phase(SyncPhase::Applying));
            let _write = crate::config::keychain::write_guard();
            let current = self.secrets.get(&slot)?.map(Zeroizing::new);
            if is_channel
                && !known
                && version.is_none()
                && current.is_none()
                && entry.value.is_some()
                && baseline.pending_clear(account, self.channels.clear_tokens.get(account))
            {
                // 本机基线意外丢失。没有已确认的旧值，不能把清空发给对端，
                // 也不能让本机已清空的值被旧镜像自动填回。其余槽位照常处理。
                unresolved_clear = true;
                continue;
            }
            // 改址的两槽已在设置事务内一起写好。确认本轮新版本即可，不再写第二次，
            // 也不能让随后捕获把刚收到的新值或清空重新当成本机改动上传。
            if is_channel
                && current.as_ref().map(|s| s.as_str())
                    == entry.value.as_ref().map(ZeroizingString::as_str)
            {
                if current
                    .as_ref()
                    .map_or(known, |v| !baseline.matches(account, v))
                {
                    // 改址事务已替换或清空了凭据，首次确认时仍要通知界面刷新。
                    landed.push(account.clone());
                }
                match &entry.value {
                    Some(value) => {
                        self.channels
                            .record_value(baseline, account, value.as_str());
                        baseline.confirm_channel(
                            account,
                            revision.map(|r| r.removed_at),
                            &entry.hlc,
                            entry.route.clone(),
                        );
                    }
                    None => baseline.confirm_clear(
                        account,
                        revision.map(|r| r.removed_at),
                        &entry.hlc,
                        entry.route.clone(),
                    ),
                }
                *acknowledged = true;
                continue;
            }
            // 旧值仍在原槽，未记入基线时也不算本机新填的 Brave Key。
            // 旧客户端同步回来的同一把 Key 不能反过来改变它的归属。
            let retained = slot == SecretSlot::WebSearchApiKey
                && crate::config::tavily_migration::retained_source(&self.config_dir)?;
            if retained {
                // 对端删除 Brave 也不应删掉本机仍待迁移的 Tavily 旧值。
                let Some(remote) = &entry.value else { continue };
                if current
                    .as_ref()
                    .is_some_and(|old| remote.as_str() == old.as_str())
                {
                    continue;
                }
            }
            // 系统曾经丢失本机条目时，不上传删除，也不将它当作本机新改动拦下
            // 另一台设备之后明确换上的新值。既有镜像和地址不明的旧值不能借此复活。
            let missing = known
                && is_channel
                && current.is_none()
                && entry.route.is_some()
                && entry
                    .value
                    .as_ref()
                    .is_some_and(|value| !baseline.matches(account, value.as_str()))
                && settings_ready
                && !self.channels.may_clear(baseline, &slot);
            if !missing
                && (!retained || known)
                && current
                    .as_ref()
                    .map_or(known && !older, |v| !baseline.matches(account, v.as_str()))
            {
                continue;
            }
            let _suppress = CaptureSuppression::new();
            crate::config::tavily_migration::with_key_change(&self.config_dir, &slot, || {
                match &entry.value {
                    Some(value) => self.secrets.set(&slot, value.as_str()),
                    None => self.secrets.delete(&slot),
                }
            })?;
            match &entry.value {
                Some(value) => {
                    self.channels
                        .record_value(baseline, account, value.as_str());
                    if is_channel {
                        baseline.confirm_channel(
                            account,
                            revision.map(|rev| rev.removed_at),
                            &entry.hlc,
                            entry.route.clone(),
                        );
                    }
                }
                None => baseline.confirm_clear(
                    account,
                    revision.map(|rev| rev.removed_at),
                    &entry.hlc,
                    entry.route.clone(),
                ),
            }
            landed.push(account.clone());
        }
        if unresolved_clear {
            return Err(AppError::Config(
                "无法核对已清空的渠道凭据，已保留两端现状。请核对渠道，或重新开启机密同步以采用云端同名值".into(),
            ));
        }
        Ok(())
    }
}

pub(super) fn channel_id(slot: &SecretSlot) -> Option<&str> {
    match slot {
        SecretSlot::LlmChannel(id) | SecretSlot::LlmChannelHeaders(id) => Some(id),
        _ => None,
    }
}

pub(super) fn channel_dependency(op: &Op) -> Option<&str> {
    if op.source != "settings" {
        return None;
    }
    channel_endpoint(&op.path).or_else(|| channel_element(&op.path))
}
