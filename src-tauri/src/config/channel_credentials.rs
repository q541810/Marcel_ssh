//! 渠道身份、设置和机密变更在同一写者锁内核对。配置确认后才动凭据，
//! 同步落地也走这里，绝不根据当前设备缺少哪些渠道去猜用户删了什么。
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use zeroize::{Zeroize, Zeroizing};

use super::channel_cleanup::{connection_accounts, Channels, Queue, SlotFlags};
use super::keychain::{self, SecretSlot};
use super::secret_store::{KeychainSecrets, SecretStore};
use super::AppSettings;
use crate::data::{CommitFailure, DataChangeBus, DataSourceId, JsonStore, UpdateGuard};
use crate::error::AppError;

/// 同步已证明这个编号经过删除、重建。提交前还须在写锁下复核旧槽位没有本机新值。
pub type ChannelRebuilds = BTreeMap<String, Arc<dyn Fn(&SecretSlot, &str) -> bool + Send + Sync>>;

/// 跨端同时改地址与凭据时，在设置写者锁内核对当前槽位，避免先切换地址再写鉴权。
pub enum EndpointAction {
    Keep,
    Clear,
    Set(Zeroizing<String>),
}

pub type EndpointLookup = Arc<
    dyn Fn(
            &str,
            &str,
            &SecretSlot,
            Option<&str>,
            Option<uuid::Uuid>,
        ) -> Result<EndpointAction, AppError>
        + Send
        + Sync,
>;

pub type RemovalGuard = Arc<dyn Fn(&SecretSlot, &str) -> Result<(), AppError> + Send + Sync>;

#[derive(Default, PartialEq, Eq)]
pub enum ChannelOrigin {
    #[default]
    Remote,
    Settings,
    History,
}

#[derive(Default)]
pub struct ChannelSync {
    pub origin: ChannelOrigin,
    /// 停止同步后再次加入，云端记录显示这些编号已经跨代，不能复用本机遗留值。
    pub rejoined: BTreeSet<String>,
    pub deletion_guard: Option<RemovalGuard>,
    pub rebuilds: ChannelRebuilds,
    pub endpoints: Option<EndpointLookup>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ExpectedChannel {
    id: String,
    base_url: String,
    #[serde(default)]
    credential_version: u64,
}

/// 仅作本次保存输入，绝不序列化回设置或进入同步配置。
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ChannelEdit {
    channel_id: String,
    #[serde(default)]
    clear_api_key: bool,
    headers: Option<BTreeMap<String, String>>,
}

impl Drop for ChannelEdit {
    fn drop(&mut self) {
        if let Some(map) = self.headers.take() {
            for (mut name, mut value) in map {
                name.zeroize();
                value.zeroize();
            }
        }
    }
}

pub(crate) fn is_masked_key(key: &str) -> bool {
    key == "sk-******" || key.contains("******") || key.chars().all(|c| c == '*') || key == "sk-"
}

fn conflict() -> AppError {
    AppError::Config("模型渠道已变化。请重新加载设置，核对后再保存".into())
}

fn invalid_credentials() -> AppError {
    AppError::Config("渠道凭据与当前渠道不匹配，请重新打开渠道设置".into())
}

fn check_intent(
    before: &AppSettings,
    after: &AppSettings,
    expected: &[ExpectedChannel],
    removed: &[String],
) -> Result<(), AppError> {
    let mut observed: Vec<_> = expected
        .iter()
        .map(|c| (c.id.as_str(), c.base_url.trim()))
        .collect();
    let mut current: Vec<_> = before
        .llm_registry
        .channels
        .iter()
        .map(|c| (c.id.as_str(), c.base_url.trim()))
        .collect();
    observed.sort_unstable();
    current.sort_unstable();
    if current != observed {
        return Err(conflict());
    }
    let desired: BTreeSet<_> = after
        .llm_registry
        .channels
        .iter()
        .map(|c| c.id.as_str())
        .collect();
    let actual: BTreeSet<_> = current
        .iter()
        .map(|(id, _)| *id)
        .filter(|id| !desired.contains(id))
        .collect();
    if actual.len() != removed.len() || actual != removed.iter().map(String::as_str).collect() {
        return Err(conflict());
    }
    Ok(())
}

enum Edit {
    Key {
        id: String,
        old: String,
        url: String,
        value: Zeroizing<String>,
    },
    Slot(SecretSlot, Option<Zeroizing<String>>),
}

#[derive(Default)]
struct Changes {
    edits: Vec<Edit>,
    edited_keys: BTreeSet<String>,
    versions: BTreeMap<String, u64>,
    sync: ChannelSync,
    from_sync: bool,
    pause: SlotFlags,
}

impl Changes {
    fn local_clears(&self) -> Vec<SecretSlot> {
        if self.from_sync {
            return Vec::new();
        }
        self.edits
            .iter()
            .filter_map(|edit| match edit {
                Edit::Slot(slot, None) => Some(slot.clone()),
                _ => None,
            })
            .collect()
    }

    fn slot_flags(&self) -> SlotFlags {
        let mut flags = SlotFlags::new();
        for edit in &self.edits {
            match edit {
                Edit::Key { id, .. } | Edit::Slot(SecretSlot::LlmChannel(id), _) => {
                    flags.entry(id.clone()).or_default()[0] = true
                }
                Edit::Slot(SecretSlot::LlmChannelHeaders(id), _) => {
                    flags.entry(id.clone()).or_default()[1] = true
                }
                _ => unreachable!("只允许模型渠道凭据"),
            }
        }
        for id in self
            .sync
            .rebuilds
            .keys()
            .filter(|id| self.edited_keys.contains(*id))
        {
            flags.insert(id.clone(), [true; 2]);
        }
        flags
    }

    fn validate(
        &mut self,
        before: &Channels,
        after: &Channels,
        store: &dyn SecretStore,
        clear_tokens: &BTreeMap<String, uuid::Uuid>,
    ) -> Result<(), AppError> {
        if self.sync.origin == ChannelOrigin::History && !before.ids.is_subset(&after.ids) {
            return Err(AppError::Config(
                "旧记录无法核对渠道是否已经重建。请在模型设置中核对并删除渠道".into(),
            ));
        }
        for (id, version) in &self.versions {
            if keychain::channel_credential_version(id) != *version {
                return Err(conflict());
            }
        }
        for id in after.ordinary.keys() {
            let new_local = !self.from_sync && !before.ids.contains(id);
            for (index, slot) in SecretSlot::for_channel(id).into_iter().enumerate() {
                if new_local {
                    // 新建 ID 由编辑器生成，不允许借此认领或覆盖历史上恰好同名的账号。
                    if before.protects(&slot)
                        || !after.owns_exclusively(&slot)
                        || store.get(&slot)?.map(Zeroizing::new).is_some()
                    {
                        return Err(AppError::Config(
                            "新渠道编号与已保存的凭据冲突。原值已保留，请关闭后重新添加".into(),
                        ));
                    }
                } else if before.ordinary.contains_key(id)
                    && !before.owns_exclusively(&slot)
                    && after.owns_exclusively(&slot)
                    && store.get(&slot)?.map(Zeroizing::new).is_some()
                {
                    // 移除一个重名渠道并不证明共享槽位原来属于另一个渠道。
                    self.pause.entry(id.clone()).or_default()[index] = true;
                }
            }
        }
        if let Some(check) = &self.sync.deletion_guard {
            for id in before.ordinary.keys().filter(|id| !after.ids.contains(*id)) {
                for slot in SecretSlot::for_channel(id) {
                    if before.owns_exclusively(&slot) && !after.protects(&slot) {
                        if let Some(current) = store.get(&slot)?.map(Zeroizing::new) {
                            check(&slot, &current)?;
                        }
                    }
                }
            }
        }
        if self.from_sync {
            for (id, url) in &after.ordinary {
                let original = before.ordinary.get(id);
                if (self.sync.rebuilds.contains_key(id) && original.is_some())
                    || (original == Some(url) && !self.sync.rejoined.contains(id))
                {
                    continue;
                }
                for (index, slot) in SecretSlot::for_channel(id).into_iter().enumerate() {
                    if (original.is_some() && !before.owns_exclusively(&slot))
                        || !after.owns_exclusively(&slot)
                    {
                        return Err(conflict());
                    }
                    let current = store.get(&slot)?.map(Zeroizing::new);
                    let Some(lookup) = self.sync.endpoints.as_ref().filter(|_| original.is_some())
                    else {
                        // 仅配置同步、首次加入或恢复时不能替用户把本机旧凭据交给新地址。
                        // 新增渠道碰到同名遗留值也一样，只保留，不复用或清空。
                        if current.is_some() {
                            self.pause.entry(id.clone()).or_default()[index] = true;
                        }
                        continue;
                    };
                    let action = lookup(
                        id,
                        url,
                        &slot,
                        current.as_ref().map(|v| v.as_str()),
                        clear_tokens.get(slot.account().as_ref()).copied(),
                    )?;
                    let value = match action {
                        EndpointAction::Keep => continue,
                        EndpointAction::Clear => None,
                        EndpointAction::Set(key) => Some(key),
                    };
                    self.edits.push(Edit::Slot(slot, value));
                }
            }
        }
        for (id, proof) in &self.sync.rebuilds {
            if !before.ids.contains(id) || !after.ids.contains(id) {
                continue;
            }
            if !before.ordinary.contains_key(id) || !after.ordinary.contains_key(id) {
                return Err(conflict());
            }
            for slot in SecretSlot::for_channel(id) {
                if !before.owns_exclusively(&slot) || !after.owns_exclusively(&slot) {
                    return Err(conflict());
                }
                if let Some(previous) = store.get(&slot)?.map(Zeroizing::new) {
                    if !proof(&slot, &previous) {
                        return Err(AppError::Config(
                            "本机有尚未同步的新凭据，已暂停同名渠道重建。请先核对两端渠道".into(),
                        ));
                    }
                    self.edits.push(Edit::Slot(slot, None));
                }
            }
            self.edited_keys.insert(id.clone());
        }
        Ok(())
    }

    fn take(
        before: &AppSettings,
        after: &mut AppSettings,
        credentials: Vec<ChannelEdit>,
    ) -> Result<Self, AppError> {
        let mut result = Self::default();
        let channels = Channels::from_settings(after);
        for channel in &mut after.llm_registry.channels {
            let value = Zeroizing::new(std::mem::take(&mut channel.api_key));
            if value.is_empty() || is_masked_key(&value) {
                if !value.is_empty() && keychain::channel_confirmation(&channel.id)[0] {
                    return Err(AppError::Config(
                        "请重新输入完整密钥，或明确清空原密钥".into(),
                    ));
                }
                continue;
            }
            let id = &channel.id;
            if !channels.ordinary.contains_key(id)
                || !channels.owns_exclusively(&SecretSlot::LlmChannel(id.clone()))
            {
                return Err(invalid_credentials());
            }
            let old = before
                .llm_registry
                .model_channel(id)?
                .map(|c| c.base_url.clone())
                .unwrap_or_default();
            result.edited_keys.insert(id.clone());
            result.edits.push(Edit::Key {
                id: id.clone(),
                old,
                url: channel.base_url.clone(),
                value,
            });
        }
        let mut seen = BTreeSet::new();
        for change in credentials {
            let id = &change.channel_id;
            if !seen.insert(id.clone()) || !channels.ordinary.contains_key(id) {
                return Err(invalid_credentials());
            }
            let [key, headers] = SecretSlot::for_channel(id);
            if change.clear_api_key {
                // 新建渠道没有已有 Key，不能拿一个从未保存的 ID 去清理别的凭据。
                if !result.edited_keys.insert(id.clone())
                    || !channels.owns_exclusively(&key)
                    || before.check_ordinary_credentials(id).is_err()
                {
                    return Err(invalid_credentials());
                }
                result.edits.push(Edit::Slot(key, None));
            }
            if let Some(map) = change.headers.as_ref() {
                if !channels.owns_exclusively(&headers) {
                    return Err(invalid_credentials());
                }
                let value = if map.is_empty() {
                    if before.llm_registry.find_channel(id).is_none() {
                        continue;
                    }
                    None
                } else {
                    Some(Zeroizing::new(
                        serde_json::to_string(map).map_err(|_| invalid_credentials())?,
                    ))
                };
                result.edits.push(Edit::Slot(headers, value));
            }
        }
        Ok(result)
    }
}

enum Undo {
    Key(keychain::ChannelKeyChange),
    Slot(SecretSlot, Option<Zeroizing<String>>),
}

fn put(
    store: &dyn SecretStore,
    slot: &SecretSlot,
    value: Option<&Zeroizing<String>>,
) -> Result<(), AppError> {
    match value {
        Some(value) => store.set(slot, value),
        None => store.delete(slot),
    }
}

fn apply_one(store: &dyn SecretStore, edit: Edit) -> Result<Undo, AppError> {
    match edit {
        Edit::Key {
            id,
            old,
            url,
            value,
        } => keychain::replace_channel_endpoint(&id, &old, &url, value).map(Undo::Key),
        Edit::Slot(slot, value) => {
            let previous = store.get(&slot)?.map(Zeroizing::new);
            put(store, &slot, value.as_ref())?;
            Ok(Undo::Slot(slot, previous))
        }
    }
}

fn apply_edits(store: &dyn SecretStore, edits: Vec<Edit>) -> Result<(), CommitFailure> {
    let mut saved = Vec::new();
    let mut versions = BTreeMap::new();
    for edit in edits {
        if let Edit::Key { id, .. }
        | Edit::Slot(SecretSlot::LlmChannel(id) | SecretSlot::LlmChannelHeaders(id), _) = &edit
        {
            versions
                .entry(id.clone())
                .or_insert_with(|| keychain::channel_credential_version(id));
        }
        match apply_one(store, edit) {
            Ok(undo) => saved.push(undo),
            Err(_) => {
                let mut failed = false;
                for undo in saved.into_iter().rev() {
                    let result = match undo {
                        Undo::Key(change) => keychain::restore_channel_endpoint(change),
                        Undo::Slot(slot, value) => put(store, &slot, value.as_ref()),
                    };
                    failed |= result.is_err();
                }
                if !failed {
                    for (id, version) in versions {
                        keychain::restore_channel_version(&id, version);
                    }
                }
                return Err(CommitFailure {
                    recovery_needed: failed,
                    error: AppError::Config(if failed {
                        "旧凭据未能完整恢复，受影响渠道已暂停使用。请检查系统密钥存储后重新填写"
                            .into()
                    } else {
                        "渠道凭据未保存，原设置已保留。请检查系统密钥存储后重试".into()
                    }),
                });
            }
        }
    }
    Ok(())
}

pub(crate) async fn save(
    update: UpdateGuard<'_, AppSettings>,
    expected: Vec<ExpectedChannel>,
    removed: Vec<String>,
    credentials: Vec<ChannelEdit>,
) -> Result<bool, AppError> {
    save_to(
        update,
        expected,
        removed,
        credentials,
        Arc::new(KeychainSecrets),
    )
    .await
}

async fn save_to(
    mut update: UpdateGuard<'_, AppSettings>,
    expected: Vec<ExpectedChannel>,
    removed: Vec<String>,
    credentials: Vec<ChannelEdit>,
    store: Arc<dyn SecretStore>,
) -> Result<bool, AppError> {
    let previous = update.current().await.clone();
    check_intent(&previous, update.candidate(), &expected, &removed)?;
    update.candidate().check_plugin_bindings(&previous)?;
    let touched: BTreeSet<_> = credentials.iter().map(|c| c.channel_id.clone()).collect();
    let mut edits = Changes::take(&previous, update.candidate_mut(), credentials)?;
    edits.sync.origin = ChannelOrigin::Settings;
    let after = Channels::from_settings(update.candidate());
    for channel in expected {
        let id = channel.id;
        if touched.contains(&id)
            || edits.edited_keys.contains(&id)
            || !after.ids.contains(&id)
            || after
                .ordinary
                .get(&id)
                .is_some_and(|url| url != channel.base_url.trim())
        {
            edits.versions.insert(id, channel.credential_version);
        }
    }
    commit(update, store, edits, None).await
}

pub(crate) async fn synced(
    update: UpdateGuard<'_, AppSettings>,
    store: Arc<dyn SecretStore>,
    sync: ChannelSync,
) -> Result<bool, AppError> {
    commit(
        update,
        store,
        Changes {
            sync,
            from_sync: true,
            ..Default::default()
        },
        None,
    )
    .await
}

/// 仅调用于本机旧配置迁移；没有明确来源的新装或回落配置不经过这里。
pub(crate) async fn migrate(settings: &JsonStore<AppSettings>, id: String) -> Result<(), AppError> {
    commit(
        settings.begin_update().await,
        Arc::new(KeychainSecrets),
        Changes::default(),
        Some(id),
    )
    .await
    .map(|_| ())
}

async fn commit(
    update: UpdateGuard<'_, AppSettings>,
    store: Arc<dyn SecretStore>,
    mut changes: Changes,
    migrate: Option<String>,
) -> Result<bool, AppError> {
    let mut before = Channels::from_settings(&*update.current().await);
    let mut after = Channels::from_settings(update.candidate());
    if before == after
        && changes.edits.is_empty()
        && changes.sync.rebuilds.is_empty()
        && changes.sync.rejoined.is_empty()
        && migrate.is_none()
    {
        return update.commit().await;
    }
    let force = migrate.is_some()
        || !changes.edits.is_empty()
        || !changes.sync.rebuilds.is_empty()
        || !changes.sync.rejoined.is_empty();
    update
        .commit_locked(
            force,
            Box::new(move |plan| {
                let dir = plan.path().parent().ok_or_else(conflict)?;
                let lock = Arc::new(keychain::channel_change_lock(dir)?);
                // 其他进程或手工还原可能已经换过账号。检查必须在跨进程锁内完成。
                if migrate.is_none()
                    && plan.path().try_exists().map_err(|_| conflict())?
                    && !verified_settings(dir, &before)
                {
                    return Err(conflict());
                }
                let reserved = connection_accounts(dir)?;
                before.reserve(&reserved);
                after.reserve(&reserved);
                let _guard = keychain::write_guard();
                let mut queue = Queue::open(dir, &before)?;
                if changes.sync.endpoints.is_some()
                    && queue.paused().keys().any(|id| {
                        before
                            .ordinary
                            .get(id)
                            .is_some_and(|old| after.ordinary.get(id).is_some_and(|new| new != old))
                    })
                {
                    return Err(conflict());
                }
                changes.validate(&before, &after, store.as_ref(), &queue.clear_tokens())?;
                let editing = changes.slot_flags();
                for (id, flags) in &editing {
                    for (edited, slot) in flags.iter().copied().zip(SecretSlot::for_channel(id)) {
                        if edited
                            && (!after.owns_exclusively(&slot)
                                || (!before.ids.contains(id) && before.protects(&slot)))
                        {
                            return Err(invalid_credentials());
                        }
                    }
                }
                let local_clears = changes.local_clears();
                queue.prepare(
                    &before,
                    &after,
                    plan.text(),
                    migrate,
                    &editing,
                    changes.pause,
                    &local_clears,
                    changes.sync.origin == ChannelOrigin::Settings
                        && DataSourceId::SyncState.path(dir).is_dir(),
                )?;
                let installed =
                    match plan.install(&lock, || apply_edits(store.as_ref(), changes.edits)) {
                        Ok(receipt) => receipt,
                        Err(failure) => {
                            queue.abort(failure.recovery_needed);
                            if failure.recovery_needed {
                                for (id, flags) in queue.paused() {
                                    keychain::set_channel_paused(id, *flags);
                                }
                            }
                            return Err(failure.error);
                        }
                    };
                for (id, old) in &before.ordinary {
                    if !after.ids.contains(id) {
                        keychain::retire_channel(id);
                    } else if let Some(url) = after.ordinary.get(id) {
                        keychain::move_channel_endpoint(id, old, url);
                    }
                }
                for (id, url) in &after.ordinary {
                    if changes.from_sync
                        && (before.ordinary.get(id) != Some(url)
                            || changes.sync.rejoined.contains(id)
                            || changes.sync.rebuilds.contains_key(id))
                    {
                        // 旧配置或环境变量可能只在预热缓存中有临时值，不能随同步交给另一个地址。
                        keychain::forget_cached_key(id);
                    }
                    if !before.ids.contains(id) {
                        keychain::move_channel_endpoint(id, "", url);
                    }
                }
                after.install_read_guards();
                for id in before.ids.union(&after.ids) {
                    keychain::set_channel_paused(
                        id,
                        queue.after_install().get(id).copied().unwrap_or_default(),
                    );
                }
                queue.finish(store.as_ref());
                Ok(installed)
            }),
        )
        .await
}

/// 只认已保存的普通渠道清单。读取失败、文件缺失、空白或与内存不符时不开工。
pub(crate) fn verified_settings(dir: &Path, live: &Channels) -> bool {
    let path = DataSourceId::Settings.path(dir);
    let Ok(raw) = std::fs::read(path).map(Zeroizing::new) else {
        return false;
    };
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Document {
        llm_registry: Registry,
    }
    #[derive(Deserialize)]
    struct Registry {
        channels: Vec<crate::llm::registry::ChannelConfig>,
    }
    let Ok(mut doc) = serde_json::from_slice::<Document>(&raw) else {
        return false;
    };
    for c in &mut doc.llm_registry.channels {
        c.api_key.zeroize();
    }
    Channels::from_channels(&doc.llm_registry.channels) == *live
}

/// 启动自愈写盘之前固定上次跨存储提交的结果。这里只核对本机文件，不读写密钥。
pub(crate) fn recover_at_startup(
    dir: &Path,
    live: &Channels,
    loaded: bool,
    previous: impl FnOnce() -> BTreeMap<String, String>,
) -> Result<bool, AppError> {
    let mut guarded = live.clone();
    guarded.reserve(&connection_accounts(dir)?);
    guarded.install_read_guards();
    if live.ordinary.is_empty()
        && !DataSourceId::ChannelCredentialJobs
            .path(dir)
            .try_exists()
            .map_err(|_| conflict())?
    {
        return Ok(false);
    }
    let _lock = keychain::channel_change_lock(dir)?;
    let mut queue = Queue::open(dir, &guarded)?;
    let trusted = loaded && verified_settings(dir, live);
    if trusted {
        queue.check_addresses(&guarded, previous);
    } else if !live.ordinary.is_empty() {
        return Err(conflict());
    }
    queue.checkpoint(trusted)?;
    for id in &live.ids {
        keychain::set_channel_paused(id, queue.paused().get(id).copied().unwrap_or_default());
    }
    Ok(!queue.paused().is_empty())
}

/// 与独立委派一样，由调用方先持渠道共享文件锁。只跳过不确定的渠道。
pub(crate) fn verified_sync_channels(
    dir: &Path,
    live: &mut Channels,
) -> Option<BTreeMap<String, uuid::Uuid>> {
    if !verified_settings(dir, live) {
        return None;
    }
    let reserved = connection_accounts(dir).ok()?;
    live.reserve(&reserved);
    let queue = Queue::open(dir, live).ok()?;
    live.ordinary
        .retain(|id, url| !queue.paused().contains_key(id) && !queue.address_changed(id, url));
    Some(queue.clear_tokens())
}

/// 文件不可用时，仅允许为首次合并记下比较摘要。不能用来授权上传或落地。
pub(crate) fn initial_comparison_only(dir: &Path, live: &mut Channels) -> bool {
    !DataSourceId::Settings.path(dir).is_file() && Queue::permits_snapshot(dir, live)
}

pub(crate) fn verify_headless(
    dir: &Path,
    settings: &AppSettings,
    previous: impl FnOnce() -> BTreeMap<String, String>,
) -> Result<(), AppError> {
    let Some(model) = settings.llm_registry.default_model() else {
        return Ok(());
    };
    let mut live = Channels::from_settings(settings);
    if !live.ids.contains(&model.channel_id)
        || settings
            .llm_registry
            .model_channel(&model.channel_id)?
            .is_some_and(|channel| channel.is_plugin())
    {
        return Ok(());
    }
    live.reserve(&connection_accounts(dir)?);
    if SecretSlot::for_channel(&model.channel_id)
        .iter()
        .any(|slot| !live.owns_exclusively(slot))
    {
        return Err(invalid_credentials());
    }
    let mut queue = Queue::open(dir, &live)?;
    queue.check_addresses(&live, previous);
    if queue.paused().contains_key(&model.channel_id) {
        return Err(AppError::Config(
            "渠道凭据需要确认，请先在应用内核对服务地址并重新保存".into(),
        ));
    }
    Ok(())
}

async fn retry(
    settings: &JsonStore<AppSettings>,
    secrets: Arc<dyn SecretStore>,
) -> Result<bool, AppError> {
    let dir = settings.path().parent().ok_or_else(conflict)?.to_owned();
    if !DataSourceId::ChannelCredentialJobs
        .path(&dir)
        .try_exists()
        .map_err(|_| conflict())?
    {
        return Ok(false);
    }
    let update = settings.begin_update().await;
    let mut live = Channels::from_settings(update.candidate());
    tokio::task::spawn_blocking(move || {
        let _lock = keychain::channel_change_lock(&dir)?;
        let _guard = keychain::write_guard();
        if !verified_settings(&dir, &live) {
            return Err(conflict());
        }
        live.reserve(&connection_accounts(&dir)?);
        Ok(Queue::open(&dir, &live)?.finish(secrets.as_ref()))
    })
    .await
    .map_err(|_| conflict())?
}

/// 旧版导入可带任意连接编号，连接列表改变时更新读保护。此处只读编号，不读写机密。
async fn refresh_owners(settings: &JsonStore<AppSettings>) {
    let Some(dir) = settings.path().parent().map(Path::to_owned) else {
        return;
    };
    let update = settings.begin_update().await;
    let mut live = Channels::from_settings(update.candidate());
    let _ = tokio::task::spawn_blocking(move || {
        if let Ok(accounts) = connection_accounts(&dir) {
            live.reserve(&accounts);
            live.install_read_guards();
        }
    })
    .await;
}

/// 每个 GUI 进程一个工作循环。平时等待设置提交；确有失败时才按退避间隔重试。
pub(crate) async fn retry_worker(
    settings: JsonStore<AppSettings>,
    bus: DataChangeBus,
    mut report: impl FnMut(bool) + Send,
) {
    let mut events = bus.subscribe();
    drop(bus);
    let mut delay = 5;
    loop {
        let pending = retry(&settings, Arc::new(KeychainSecrets))
            .await
            .unwrap_or_else(|_| {
                log::warn!("渠道凭据重试暂缓，等待下次核对本机设置");
                true
            });
        report(pending);
        if !pending {
            delay = 5;
        }
        let wait_for_commit = async {
            loop {
                match events.recv().await {
                    Ok(change) if change.source == DataSourceId::Settings => return true,
                    Ok(change) if change.source != DataSourceId::Connections => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return false,
                    _ => {
                        refresh_owners(&settings).await;
                        return true;
                    }
                }
            }
        };
        tokio::select! {
            changed = wait_for_commit => if !changed { return },
            _ = tokio::time::sleep(Duration::from_secs(delay)), if pending => {
                delay = (delay * 2).min(300);
            }
        }
    }
}

#[cfg(test)]
#[path = "channel_credentials_tests.rs"]
mod tests;

#[cfg(test)]
pub(crate) use tests::{clear_simulated_slot, confirm_simulated_pair, save_simulated_address};
