//! 全部凭据均为内存构造。路径只经 tempfile，禁止启动应用或依赖系统用户配置。
use super::*;
use crate::llm::registry::ChannelConfig;
use parking_lot::Mutex;
use std::collections::HashMap;
use tempfile::TempDir;
use uuid::Uuid;

const FIRST: &str = "https://first.invalid/v1";
const SECOND: &str = "https://other.invalid/v1";
const KEY: &str = "test-only-credential";
const HEADERS: &str = r#"{"X-Test":"test-only-header"}"#;

fn id() -> String {
    Uuid::new_v4().to_string()
}

fn recover_at_startup(dir: &Path, live: &Channels, loaded: bool) -> Result<bool, AppError> {
    super::recover_at_startup(dir, live, loaded, BTreeMap::new)
}

fn verify_headless(dir: &Path, settings: &AppSettings) -> Result<(), AppError> {
    super::verify_headless(dir, settings, BTreeMap::new)
}

fn settings(ids: &[&str]) -> AppSettings {
    let mut settings = AppSettings {
        llm_config: None,
        ..Default::default()
    };
    settings.llm_registry.channels = ids
        .iter()
        .map(|id| ChannelConfig {
            id: (*id).into(),
            base_url: FIRST.into(),
            name: "模拟".into(),
            ..Default::default()
        })
        .collect();
    settings
}

async fn setup(ids: &[&str]) -> (TempDir, JsonStore<AppSettings>) {
    let dir = tempfile::tempdir().unwrap();
    let store = JsonStore::new(dir.path(), settings(ids), None);
    store.save_current().await.unwrap();
    (dir, store)
}

fn expected(s: &AppSettings) -> Vec<ExpectedChannel> {
    s.llm_registry
        .channels
        .iter()
        .map(|c| ExpectedChannel {
            id: c.id.clone(),
            base_url: c.base_url.clone(),
            credential_version: keychain::channel_credential_version(&c.id),
        })
        .collect()
}

/// 双端测试使用相同的保存入口，只有凭据存储替换为各自独立的内存版本。
pub(crate) async fn save_simulated_address(
    settings: &JsonStore<AppSettings>,
    store: Arc<dyn SecretStore>,
    id: &str,
    url: &str,
) {
    let mut update = settings.begin_update().await;
    let before = expected(update.candidate());
    update
        .candidate_mut()
        .llm_registry
        .channels
        .iter_mut()
        .find(|item| item.id == id)
        .unwrap()
        .base_url = url.into();
    save_to(update, before, vec![], vec![], store)
        .await
        .unwrap();
}

/// 恢复后重新填写相同的两项。两台设备必须分别写各自的内存存储，不能共用进程缓存。
pub(crate) async fn confirm_simulated_pair(
    settings: &JsonStore<AppSettings>,
    store: Arc<dyn SecretStore>,
    id: &str,
    pair: (&str, &str),
) {
    let mut changes = Changes::default();
    changes.sync.origin = ChannelOrigin::Settings;
    for (slot, value) in SecretSlot::for_channel(id)
        .into_iter()
        .zip([pair.0, pair.1])
    {
        assert_eq!(store.get(&slot).unwrap().as_deref(), Some(value));
        changes
            .edits
            .push(Edit::Slot(slot, Some(Zeroizing::new(value.into()))));
    }
    commit(settings.begin_update().await, store, changes, None)
        .await
        .unwrap();
}

pub(crate) async fn clear_simulated_slot(
    settings: &JsonStore<AppSettings>,
    store: Arc<dyn SecretStore>,
    slot: SecretSlot,
) {
    let update = settings.begin_update().await;
    let before = expected(update.candidate());
    let change = match slot {
        SecretSlot::LlmChannel(channel_id) => ChannelEdit {
            channel_id,
            clear_api_key: true,
            headers: None,
        },
        SecretSlot::LlmChannelHeaders(channel_id) => ChannelEdit {
            channel_id,
            headers: Some(BTreeMap::new()),
            ..Default::default()
        },
        _ => panic!("仅允许模拟渠道凭据"),
    };
    save_to(update, before, vec![], vec![change], store)
        .await
        .unwrap();
}

// 这个替身额外支持让某个槽位的下一次写入或清除出错。没有任何系统后端。
#[derive(Default)]
struct Memory {
    data: Mutex<HashMap<SecretSlot, String>>,
    fail: Mutex<Option<SecretSlot>>,
    fail_at: Mutex<Vec<usize>>,
    operations: Mutex<Vec<SecretSlot>>,
}

impl Memory {
    fn pair(&self, id: &str) {
        let [key, headers] = SecretSlot::for_channel(id);
        self.data
            .lock()
            .extend([(key, KEY.to_string()), (headers, HEADERS.to_string())]);
    }
    fn write(&self, slot: &SecretSlot, value: Option<&str>) -> Result<(), AppError> {
        let index = {
            let mut log = self.operations.lock();
            log.push(slot.clone());
            log.len()
        };
        if self.fail_at.lock().contains(&index) {
            return Err(AppError::Config("模拟部分写入和回滚失败".into()));
        }
        let mut fail = self.fail.lock();
        if fail.as_ref() == Some(slot) {
            *fail = None;
            return Err(AppError::Config("模拟写入失败".into()));
        }
        let mut data = self.data.lock();
        if let Some(value) = value {
            data.insert(slot.clone(), value.to_string());
        } else {
            data.remove(slot);
        }
        Ok(())
    }
}

impl SecretStore for Memory {
    fn get(&self, slot: &SecretSlot) -> Result<Option<String>, AppError> {
        Ok(self.data.lock().get(slot).cloned())
    }
    fn set(&self, slot: &SecretSlot, value: &str) -> Result<(), AppError> {
        self.write(slot, Some(value))
    }
    fn delete(&self, slot: &SecretSlot) -> Result<(), AppError> {
        self.write(slot, None)
    }
}

fn queue(dir: &TempDir) -> std::path::PathBuf {
    DataSourceId::ChannelCredentialJobs.path(dir.path())
}

fn assert_only_addresses(dir: &TempDir) {
    let raw = std::fs::read_to_string(queue(dir)).unwrap();
    for forbidden in [FIRST, SECOND, KEY, "test-only-header"] {
        assert!(!raw.contains(forbidden));
    }
    let journal: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert!(journal["prepared"].is_null());
    let jobs = &journal["pending"];
    assert!(!jobs["endpoints"].as_object().unwrap().is_empty());
    assert!(jobs["legacy"].is_null());
    for field in ["remove", "cleared", "removed_locally", "paused"] {
        assert!(jobs[field].is_null() || jobs[field].as_object().unwrap().is_empty());
    }
}

#[tokio::test]
async fn restoring_an_older_address_requires_review_before_gui_mcp_or_sync_can_use_the_key() {
    let (a, b) = (id(), id());
    let (dir, store) = setup(&[&a, &b]).await;
    let mut old = store.snapshot().await;
    old.llm_registry
        .models
        .push(crate::llm::registry::ModelEntry {
            id: id(),
            channel_id: a.clone(),
            model_name: "simulated".into(),
            ..Default::default()
        });
    store.replace(old.clone()).await.unwrap();
    let original = std::fs::read(store.path()).unwrap();
    let mut update = store.begin_update().await;
    let before = expected(update.candidate());
    let channel = &mut update.candidate_mut().llm_registry.channels[0];
    channel.base_url = SECOND.into();
    channel.api_key = KEY.into();
    let headers = ChannelEdit {
        channel_id: a.clone(),
        headers: Some(serde_json::from_str(HEADERS).unwrap()),
        ..Default::default()
    };
    save(update, before, vec![], vec![headers]).await.unwrap();
    assert_only_addresses(&dir);
    std::fs::write(store.path(), original).unwrap();
    assert!(verify_headless(dir.path(), &old).is_err());
    let live = Channels::from_settings(&old);
    assert!(recover_at_startup(dir.path(), &live, true).unwrap());
    assert!(recover_at_startup(dir.path(), &live, true).unwrap());
    assert_eq!(keychain::channel_confirmation(&a), [true, true]);
    assert!(keychain::channel_key(&a, FIRST).is_err());
    let [key, header] = SecretSlot::for_channel(&a);
    assert_eq!(keychain::get(&key).unwrap().as_deref(), Some(KEY));
    assert_eq!(keychain::get(&header).unwrap().as_deref(), Some(HEADERS));
    let mut active = live.clone();
    assert!(verified_sync_channels(dir.path(), &mut active).is_some());
    assert!(!active.ordinary.contains_key(&a));
    assert!(active.ordinary.contains_key(&b));
    let restored = JsonStore::new(dir.path(), old, None);
    let mut edit = restored.begin_update().await;
    let before = expected(edit.candidate());
    edit.candidate_mut().llm_registry.channels[0].api_key = "confirmed-again".into();
    let headers = ChannelEdit {
        channel_id: a.clone(),
        headers: Some(serde_json::from_str(HEADERS).unwrap()),
        ..Default::default()
    };
    save(edit, before, vec![], vec![headers]).await.unwrap();
    assert!(!recover_at_startup(dir.path(), &live, true).unwrap());
    assert!(verify_headless(dir.path(), &restored.snapshot().await).is_ok());
    assert_eq!(
        keychain::channel_key(&a, FIRST).unwrap().as_deref(),
        Some("confirmed-again")
    );
    assert_only_addresses(&dir);
}

#[tokio::test]
async fn settings_save_issues_a_receipt_only_for_an_explicit_removal_and_old_ack_cannot_take_a_new_one(
) {
    use crate::config::{acknowledge_channel_removals, local_channel_removals};
    let channel = id();
    let (dir, store) = setup(&[&channel]).await;
    std::fs::create_dir_all(DataSourceId::SyncState.path(dir.path())).unwrap();
    let mut draft = store.begin_update().await;
    let before = expected(draft.candidate());
    draft.candidate_mut().llm_registry.remove_channel(&channel);
    assert!(save(draft, before, vec![], vec![]).await.is_err());
    assert!(local_channel_removals(dir.path()).unwrap().is_empty());
    let mut last = BTreeMap::new();
    for round in 0..2 {
        let mut draft = store.begin_update().await;
        let before = expected(draft.candidate());
        draft.candidate_mut().llm_registry.remove_channel(&channel);
        save(draft, before, vec![channel.clone()], vec![])
            .await
            .unwrap();
        let issued = local_channel_removals(dir.path()).unwrap();
        assert_eq!(issued.len(), 1);
        assert!(issued.contains_key(&channel));
        if round == 0 {
            last = issued;
            let mut fresh = store.begin_update().await;
            *fresh.candidate_mut() = settings(&[&channel]);
            save(fresh, vec![], vec![], vec![]).await.unwrap();
            assert!(local_channel_removals(dir.path()).unwrap().is_empty());
        } else {
            assert_ne!(last, issued);
            acknowledge_channel_removals(dir.path(), &last).unwrap();
            assert_eq!(local_channel_removals(dir.path()).unwrap(), issued);
            acknowledge_channel_removals(dir.path(), &issued).unwrap();
            assert!(!queue(&dir).exists());
        }
    }
}

#[tokio::test]
async fn editing_then_cancelling_has_no_effect_and_deleting_only_touches_the_confirmed_channel() {
    let (a, b, outside) = (id(), id(), id());
    let (dir, store) = setup(&[&a, &b]).await;
    for id in [&a, &b, &outside] {
        for (slot, value) in SecretSlot::for_channel(id).iter().zip([KEY, HEADERS]) {
            keychain::set(slot, value).unwrap();
        }
    }
    let mut draft = store.begin_update().await;
    draft.candidate_mut().llm_registry.remove_channel(&a);
    drop(draft);
    let mut update = store.begin_update().await;
    let before = expected(update.candidate());
    update.candidate_mut().llm_registry.remove_channel(&a);
    assert!(save(update, before, vec![], vec![]).await.is_err());
    assert_eq!(store.read().await.llm_registry.channels.len(), 2);
    assert!(!queue(&dir).exists());
    for slot in SecretSlot::for_channel(&a) {
        assert!(keychain::has(&slot).unwrap());
    }
    let mut update = store.begin_update().await;
    let before = expected(update.candidate());
    update.candidate_mut().llm_registry.remove_channel(&a);
    save(update, before, vec![a.clone()], vec![]).await.unwrap();
    for slot in SecretSlot::for_channel(&a) {
        assert!(!keychain::has(&slot).unwrap());
    }
    assert!(keychain::channel_key(&a, FIRST).is_err());
    for id in [&b, &outside] {
        for (slot, value) in SecretSlot::for_channel(id).iter().zip([KEY, HEADERS]) {
            assert_eq!(keychain::get(slot).unwrap().as_deref(), Some(value));
        }
    }
    assert!(!queue(&dir).exists());
}

#[tokio::test]
async fn replacing_then_clearing_one_slot_keeps_the_other_out_of_json() {
    let a = id();
    let (dir, store) = setup(&[&a]).await;
    let mut update = store.begin_update().await;
    let before = expected(update.candidate());
    let channel = &mut update.candidate_mut().llm_registry.channels[0];
    channel.base_url = SECOND.into();
    channel.api_key = KEY.into();
    let headers = ChannelEdit {
        channel_id: a.clone(),
        headers: Some(serde_json::from_str(HEADERS).unwrap()),
        ..Default::default()
    };
    save(update, before, vec![], vec![headers]).await.unwrap();
    let [key, header] = SecretSlot::for_channel(&a);
    assert!(keychain::channel_key(&a, FIRST).is_err());
    assert_eq!(
        keychain::channel_key(&a, SECOND).unwrap().as_deref(),
        Some(KEY)
    );
    assert_eq!(keychain::get(&header).unwrap().as_deref(), Some(HEADERS));
    let raw = std::fs::read_to_string(store.path()).unwrap();
    assert!(!raw.contains(KEY) && !raw.contains("test-only-header"));
    assert!(store.read().await.llm_registry.channels[0]
        .api_key
        .is_empty());
    assert_only_addresses(&dir);

    let update = store.begin_update().await;
    let before = expected(update.candidate());
    let clear = ChannelEdit {
        channel_id: a.clone(),
        clear_api_key: true,
        headers: None,
    };
    save(update, before, vec![], vec![clear]).await.unwrap();
    assert!(!keychain::has(&key).unwrap());
    assert!(keychain::has(&header).unwrap());
    keychain::set(&key, KEY).unwrap();
    let update = store.begin_update().await;
    let before = expected(update.candidate());
    let clear = ChannelEdit {
        channel_id: a.clone(),
        headers: Some(BTreeMap::new()),
        ..Default::default()
    };
    save(update, before, vec![], vec![clear]).await.unwrap();
    assert!(keychain::has(&key).unwrap());
    assert!(!keychain::has(&header).unwrap());
    let journal = std::fs::read_to_string(queue(&dir)).unwrap();
    assert!(
        !journal.contains(KEY)
            && !journal.contains("test-only-header")
            && !journal.contains(SECOND)
    );
    assert!(!retry(&store, Arc::new(KeychainSecrets)).await.unwrap());
}

#[tokio::test]
async fn stale_drafts_cannot_move_delete_or_clear_even_after_a_suppressed_sync_write() {
    let a = id();
    let (_dir, store) = setup(&[&a]).await;
    let [key, header] = SecretSlot::for_channel(&a);
    keychain::set(&key, KEY).unwrap();
    for case in 0..4 {
        let mut update = store.begin_update().await;
        let before = expected(update.candidate());
        let mut removed = vec![];
        let mut edits = vec![];
        match case {
            0 => {
                update.candidate_mut().llm_registry.remove_channel(&a);
                removed.push(a.clone());
            }
            1 => update.candidate_mut().llm_registry.channels[0].base_url = SECOND.into(),
            2 => edits.push(ChannelEdit {
                channel_id: a.clone(),
                clear_api_key: true,
                headers: None,
            }),
            _ => update.candidate_mut().llm_registry.channels[0].api_key = "stale".into(),
        }
        {
            let _suppress = keychain::CaptureSuppression::new();
            keychain::set(&header, HEADERS).unwrap();
        }
        assert!(save(update, before, removed, edits).await.is_err());
        assert_eq!(keychain::get(&key).unwrap().as_deref(), Some(KEY));
        assert_eq!(keychain::get(&header).unwrap().as_deref(), Some(HEADERS));
        assert_eq!(store.read().await.llm_registry.channels[0].base_url, FIRST);
    }
    let mut update = store.begin_update().await;
    let mut before = expected(update.candidate());
    before[0].base_url = SECOND.into();
    update.candidate_mut().llm_registry.channels.clear();
    assert!(save(update, before, vec![a], vec![]).await.is_err());
    assert!(keychain::has(&key).unwrap());
}

#[tokio::test]
async fn failed_header_deletion_survives_restart_and_only_retries_the_failed_slot() {
    let (a, b) = (id(), id());
    let (dir, store) = setup(&[&a, &b]).await;
    let mem = Arc::new(Memory::default());
    mem.pair(&a);
    mem.pair(&b);
    let [key, header] = SecretSlot::for_channel(&a);
    *mem.fail.lock() = Some(header.clone());
    let mut update = store.begin_update().await;
    update.candidate_mut().llm_registry.remove_channel(&a);
    synced(update, mem.clone(), Default::default())
        .await
        .unwrap();
    assert_eq!(mem.get(&key).unwrap(), None);
    assert!(mem.get(&header).unwrap().is_some());
    let journal = std::fs::read_to_string(queue(&dir)).unwrap();
    assert!(
        !journal.contains(KEY) && !journal.contains("test-only-header") && !journal.contains(FIRST)
    );
    let mut readd = store.begin_update().await;
    *readd.candidate_mut() = settings(&[&a, &b]);
    assert!(synced(readd, mem.clone(), Default::default())
        .await
        .is_err());
    let restarted = JsonStore::new(dir.path(), store.snapshot().await, None);
    recover_at_startup(
        dir.path(),
        &Channels::from_settings(&restarted.snapshot().await),
        true,
    )
    .unwrap();
    assert!(!retry(&restarted, mem.clone()).await.unwrap());
    assert!(!retry(&restarted, mem.clone()).await.unwrap());
    assert_eq!(*mem.operations.lock(), vec![key, header.clone(), header]);
    assert_eq!(mem.data.lock().len(), 2);
    assert_only_addresses(&dir);
}

#[tokio::test]
async fn restoring_a_backup_while_deletion_is_pending_does_not_reassign_the_failed_slot() {
    for blank_first in [false, true] {
        for slot_index in [0, 1] {
            let a = id();
            let (dir, store) = setup(&[&a]).await;
            let mut old = store.snapshot().await;
            old.llm_registry
                .models
                .push(crate::llm::registry::ModelEntry {
                    id: id(),
                    channel_id: a.clone(),
                    model_name: "simulated".into(),
                    ..Default::default()
                });
            let mem = Arc::new(Memory::default());
            save_simulated_address(&store, mem.clone(), &a, SECOND).await;
            mem.pair(&a);
            let slot = SecretSlot::for_channel(&a)[slot_index].clone();
            *mem.fail.lock() = Some(slot.clone());
            let mut edit = store.begin_update().await;
            let before = expected(edit.candidate());
            edit.candidate_mut().llm_registry.remove_channel(&a);
            save_to(edit, before, vec![a.clone()], vec![], mem.clone())
                .await
                .unwrap();
            assert_eq!(mem.data.lock().len(), 1);
            if blank_first {
                std::fs::write(store.path(), b" ").unwrap();
                recover_at_startup(dir.path(), &Channels::default(), false).unwrap();
            }
            store.replace(old.clone()).await.unwrap();
            assert!(verify_headless(dir.path(), &old).is_err());
            let mut live = Channels::from_settings(&old);
            assert!(recover_at_startup(dir.path(), &live, true).unwrap());
            assert!(keychain::channel_confirmation(&a)[slot_index]);
            assert!(verified_sync_channels(dir.path(), &mut live).is_some());
            assert!(!live.ordinary.contains_key(&a));
            mem.operations.lock().clear();
            assert!(!retry(&store, mem.clone()).await.unwrap());
            assert!(mem.operations.lock().is_empty());
            assert!(mem.get(&slot).unwrap().is_some());
        }
    }
}

#[tokio::test]
async fn previously_queued_work_cannot_remove_recreated_channels_or_unknown_accounts() {
    let (a, b) = (id(), id());
    let (dir, store) = setup(&[&a]).await;
    let mem = Arc::new(Memory::default());
    mem.pair(&a);
    mem.pair(&b);
    let [key, _] = SecretSlot::for_channel(&a);
    *mem.fail.lock() = Some(key.clone());
    let mut update = store.begin_update().await;
    update.candidate_mut().llm_registry.remove_channel(&a);
    synced(update, mem.clone(), Default::default())
        .await
        .unwrap();
    // 老版本或手工恢复了设置。重启只能取消旧清理，不能删除新凭据。
    let restored = JsonStore::new(dir.path(), settings(&[&a]), None);
    restored.save_current().await.unwrap();
    mem.pair(&a);
    mem.operations.lock().clear();
    recover_at_startup(
        dir.path(),
        &Channels::from_settings(&restored.snapshot().await),
        true,
    )
    .unwrap();
    assert!(!retry(&restored, mem.clone()).await.unwrap());
    assert_eq!(mem.data.lock().len(), 4);
    assert!(mem.operations.lock().is_empty());
}

#[tokio::test]
async fn draft_cannot_overwrite_aliased_plugin_or_ambiguous_slots() {
    let a = id();
    let alias = format!("headers_{a}");
    let (_dir, store) = setup(&[&a, &alias]).await;
    let mem = Arc::new(Memory::default());
    mem.pair(&a);
    let [key, _] = SecretSlot::for_channel(&a);
    let update = store.begin_update().await;
    let before = expected(update.candidate());
    let clear = ChannelEdit {
        channel_id: a.clone(),
        headers: Some(BTreeMap::new()),
        ..Default::default()
    };
    assert!(save(update, before, vec![], vec![clear]).await.is_err());
    let mut update = store.begin_update().await;
    update.candidate_mut().llm_registry.remove_channel(&a);
    synced(update, mem.clone(), Default::default())
        .await
        .unwrap();
    assert_eq!(*mem.operations.lock(), vec![key]);
    let dup = settings(&[&a, &a]);
    let mut after = dup.clone();
    assert!(check_intent(&dup, &dup, &expected(&dup), &[]).is_ok());
    assert!(!Channels::from_settings(&dup).ordinary.contains_key(&a));
    after.llm_registry.channels[0].api_key = KEY.into();
    assert!(Changes::take(&dup, &mut after, vec![]).is_err());

    let mut plugin = settings(&[&a]);
    plugin.llm_registry.channels[0].api_protocol = "plugin".into();
    plugin.llm_registry.channels[0].base_url = "https://marcel-plugin.invalid/demo".into();
    assert!(Channels::from_settings(&plugin).ordinary.is_empty());
    let clear = ChannelEdit {
        channel_id: a,
        clear_api_key: true,
        headers: None,
    };
    assert!(Changes::take(&plugin, &mut plugin.clone(), vec![clear]).is_err());
}

#[tokio::test]
async fn settings_file_failure_never_reaches_any_credentials() {
    let a = id();
    let (dir, store) = setup(&[&a]).await;
    let mem = Arc::new(Memory::default());
    mem.pair(&a);
    let original = std::fs::read(store.path()).unwrap();
    std::fs::remove_file(store.path()).unwrap();
    std::fs::create_dir(store.path()).unwrap();
    let mut update = store.begin_update().await;
    update.candidate_mut().llm_registry.channels.clear();
    assert!(synced(update, mem.clone(), Default::default())
        .await
        .is_err());
    assert_eq!(store.snapshot().await.llm_registry.channels[0].id, a);
    assert!(mem.operations.lock().is_empty());
    assert!(!queue(&dir).exists());
    std::fs::remove_dir(store.path()).unwrap();
    std::fs::write(store.path(), original).unwrap();
    assert!(!retry(&store, mem.clone()).await.unwrap());
    assert_eq!(mem.data.lock().len(), 2);
}

#[tokio::test]
async fn partial_edit_failure_restores_raw_settings_cache_old_url_and_draft_version() {
    let a = id();
    let (dir, store) = setup(&[&a]).await;
    let mem = Arc::new(Memory::default());
    let [key, header] = SecretSlot::for_channel(&a);
    keychain::set(&key, KEY).unwrap();
    mem.pair(&a);
    *mem.fail.lock() = Some(header.clone());
    let original = std::fs::read(store.path()).unwrap();
    let version = keychain::channel_credential_version(&a);
    let mut update = store.begin_update().await;
    let before = update.candidate().clone();
    let channel = &mut update.candidate_mut().llm_registry.channels[0];
    channel.api_key = "new-value".into();
    channel.base_url = SECOND.into();
    let edits = Changes::take(
        &before,
        update.candidate_mut(),
        vec![ChannelEdit {
            channel_id: a.clone(),
            headers: Some(BTreeMap::new()),
            ..Default::default()
        }],
    )
    .unwrap();
    assert!(commit(update, mem.clone(), edits, None).await.is_err());
    assert_eq!(std::fs::read(store.path()).unwrap(), original);
    assert_eq!(
        store.snapshot().await.llm_registry.channels[0].base_url,
        FIRST
    );
    assert_eq!(keychain::channel_credential_version(&a), version);
    assert_eq!(
        keychain::channel_key(&a, FIRST).unwrap().as_deref(),
        Some(KEY)
    );
    assert!(keychain::channel_key(&a, SECOND).is_err());
    assert_eq!(mem.get(&header).unwrap().as_deref(), Some(HEADERS));
    assert!(!queue(&dir).exists());
}

#[tokio::test]
async fn rebuild_checks_both_slots_before_any_mutation_and_rolls_back_partial_clear() {
    let a = id();
    let (dir, store) = setup(&[&a]).await;
    let mem = Arc::new(Memory::default());
    let [_, header] = SecretSlot::for_channel(&a);
    mem.pair(&a);
    for fail_header in [false, true] {
        let mut checks = ChannelRebuilds::new();
        checks.insert(
            a.clone(),
            Arc::new(move |slot, _| fail_header || matches!(slot, SecretSlot::LlmChannel(_))),
        );
        if fail_header {
            *mem.fail.lock() = Some(header.clone());
        }
        let mut update = store.begin_update().await;
        update.candidate_mut().llm_registry.channels[0].base_url = SECOND.into();
        assert!(synced(
            update,
            mem.clone(),
            ChannelSync {
                rebuilds: checks,
                ..Default::default()
            }
        )
        .await
        .is_err());
        if !fail_header {
            assert!(mem.operations.lock().is_empty());
        }
        assert_eq!(mem.data.lock().len(), 2);
        assert_eq!(
            store.snapshot().await.llm_registry.channels[0].base_url,
            FIRST
        );
        assert!(!queue(&dir).exists());
    }
}

#[tokio::test]
async fn only_preparations_matching_the_saved_file_become_deletions_even_after_self_repair() {
    for committed in [false, true] {
        let a = id();
        let (dir, store) = setup(&[&a]).await;
        let mem = Arc::new(Memory::default());
        mem.pair(&a);
        let before = Channels::from_settings(&store.snapshot().await);
        let after = settings(&[]);
        let text = serde_json::to_string_pretty(&after).unwrap();
        {
            let mut q = Queue::open(dir.path(), &before).unwrap();
            q.prepare(
                &before,
                &Channels::from_settings(&after),
                &text,
                None,
                &SlotFlags::new(),
                Default::default(),
                &[],
                false,
            )
            .unwrap();
            // 模拟准备记录已持久化后，在设置原子替换之前或之后终止进程。
            if committed {
                std::fs::write(store.path(), &text).unwrap();
            }
        }
        let boot = if committed {
            after
        } else {
            store.snapshot().await
        };
        assert!(!recover_at_startup(dir.path(), &Channels::from_settings(&boot), true).unwrap());
        // 另一项设置加载后自动修复，不能丢失刚刚核对过的操作。
        let restarted = JsonStore::new(dir.path(), boot, None);
        let mut text = std::fs::read_to_string(restarted.path()).unwrap();
        text.push('\n');
        std::fs::write(restarted.path(), text).unwrap();
        assert!(!retry(&restarted, mem.clone()).await.unwrap());
        assert_eq!(mem.data.lock().len(), if committed { 0 } else { 2 });
        if committed {
            assert!(!queue(&dir).exists());
        } else {
            assert_only_addresses(&dir);
        }
    }
}

#[tokio::test]
async fn interrupted_switch_pauses_requests_headless_and_sync_until_the_user_reenters_the_key() {
    let (a, b) = (id(), id());
    let (dir, store) = setup(&[&a, &b]).await;
    let [key, _] = SecretSlot::for_channel(&a);
    keychain::set(&key, KEY).unwrap();
    let before = Channels::from_settings(&store.snapshot().await);
    let mut next = store.snapshot().await;
    next.llm_registry.channels[0].base_url = SECOND.into();
    next.llm_registry
        .models
        .push(crate::llm::registry::ModelEntry {
            id: id(),
            channel_id: a.clone(),
            model_name: "simulated".into(),
            ..Default::default()
        });
    let text = serde_json::to_string_pretty(&next).unwrap();
    let after = Channels::from_settings(&next);
    let mut q = Queue::open(dir.path(), &before).unwrap();
    q.prepare(
        &before,
        &after,
        &text,
        None,
        &SlotFlags::from([(a.clone(), [true, false])]),
        Default::default(),
        &[],
        false,
    )
    .unwrap();
    std::fs::write(store.path(), text).unwrap();
    // 这里没有 GUI 负责恢复，独立 MCP 也必须先拦住这次请求。
    assert!(verify_headless(dir.path(), &next).is_err());
    assert!(recover_at_startup(dir.path(), &after, true).unwrap());
    assert!(keychain::channel_key(&a, SECOND).is_err());
    assert!(next.llm_registry.resolve_default().is_err());
    assert_eq!(keychain::get(&key).unwrap().as_deref(), Some(KEY));
    let mut live = after.clone();
    assert!(verified_sync_channels(dir.path(), &mut live).is_some());
    assert!(!live.ordinary.contains_key(&a));
    assert!(live.ordinary.contains_key(&b));
    let restart = JsonStore::new(dir.path(), next, None);
    assert!(!retry(&restart, Arc::new(KeychainSecrets)).await.unwrap());
    assert!(queue(&dir).exists());
    let mut edit = restart.begin_update().await;
    let before = expected(edit.candidate());
    edit.candidate_mut().llm_registry.channels[0].api_key = "confirmed".into();
    save(edit, before, vec![], vec![]).await.unwrap();
    assert_only_addresses(&dir);
    assert!(verify_headless(dir.path(), &restart.snapshot().await).is_ok());
    assert_eq!(
        keychain::channel_key(&a, SECOND).unwrap().as_deref(),
        Some("confirmed")
    );
}

#[tokio::test]
async fn missing_blank_or_damaged_settings_never_authorize_pending_removals() {
    for invalid in [None, Some(""), Some("not JSON"), Some("{}")] {
        let a = id();
        let (dir, store) = setup(&[&a]).await;
        let mem = Arc::new(Memory::default());
        mem.pair(&a);
        let [key, _] = SecretSlot::for_channel(&a);
        *mem.fail.lock() = Some(key.clone());
        let mut update = store.begin_update().await;
        update.candidate_mut().llm_registry.remove_channel(&a);
        synced(update, mem.clone(), Default::default())
            .await
            .unwrap();
        mem.operations.lock().clear();
        if let Some(text) = invalid {
            std::fs::write(store.path(), text).unwrap();
        } else {
            std::fs::remove_file(store.path()).unwrap();
        }
        assert!(retry(&store, mem.clone()).await.is_err());
        recover_at_startup(dir.path(), &Channels::default(), false).unwrap();
        store.save_current().await.unwrap();
        assert!(!retry(&store, mem.clone()).await.unwrap());
        assert!(mem.operations.lock().is_empty());
        assert_eq!(mem.get(&key).unwrap().as_deref(), Some(KEY));
    }
}

#[tokio::test]
async fn unparseable_or_foreign_journal_fails_closed_without_touching_credentials() {
    let a = id();
    let (dir, store) = setup(&[&a]).await;
    let mem = Arc::new(Memory::default());
    mem.pair(&a);
    for invalid in [
        "broken",
        r#"{"app":"other","pending":{"remove":{},"legacy":null},"prepared":null}"#,
    ] {
        std::fs::write(queue(&dir), invalid).unwrap();
        assert!(retry(&store, mem.clone()).await.is_err());
        let mut update = store.begin_update().await;
        update.candidate_mut().llm_registry.remove_channel(&a);
        assert!(synced(update, mem.clone(), Default::default())
            .await
            .is_err());
        assert_eq!(store.snapshot().await.llm_registry.channels.len(), 1);
        assert!(mem.operations.lock().is_empty());
    }
}

#[tokio::test]
async fn explicit_legacy_migration_is_retryable_and_cannot_replace_newer_local_input() {
    for changed in [false, true] {
        let a = id();
        let (dir, store) = setup(&[&a]).await;
        let mem = Arc::new(Memory::default());
        let legacy = SecretSlot::LegacyLlmApiKey;
        let [key, _] = SecretSlot::for_channel(&a);
        mem.set(&legacy, KEY).unwrap();
        *mem.fail.lock() = Some(key.clone());
        commit(
            store.begin_update().await,
            mem.clone(),
            Changes::default(),
            Some(a.clone()),
        )
        .await
        .unwrap();
        let raw = std::fs::read_to_string(queue(&dir)).unwrap();
        assert!(!raw.contains(KEY) && !raw.contains(FIRST));
        if changed {
            mem.set(&key, "newer").unwrap();
        }
        assert!(!retry(&store, mem.clone()).await.unwrap());
        assert_eq!(
            mem.get(&key).unwrap().as_deref(),
            Some(if changed { "newer" } else { KEY })
        );
        assert_eq!(mem.get(&legacy).unwrap().as_deref(), Some(KEY));
        assert_only_addresses(&dir);
    }
}

#[tokio::test]
async fn stale_process_cannot_overwrite_an_externally_restored_endpoint_and_remove_its_key() {
    let a = id();
    let (dir, store) = setup(&[&a]).await;
    let mem = Arc::new(Memory::default());
    mem.pair(&a);
    let mut newer = store.snapshot().await;
    newer.llm_registry.channels[0].base_url = SECOND.into();
    let second = JsonStore::new(dir.path(), newer, None);
    second.save_current().await.unwrap();
    let bytes = std::fs::read(second.path()).unwrap();
    let mut update = store.begin_update().await;
    update.candidate_mut().llm_registry.channels.clear();
    assert!(synced(update, mem.clone(), Default::default())
        .await
        .is_err());
    assert!(mem.operations.lock().is_empty());
    assert_eq!(std::fs::read(second.path()).unwrap(), bytes);
    assert!(!queue(&dir).exists());
}

#[tokio::test]
async fn connection_password_name_collision_is_protected_on_save_cleanup_retry_and_sync() {
    for retrying in [false, true] {
        let a = id();
        let (dir, store) = setup(&[&a]).await;
        let [key, header] = SecretSlot::for_channel(&a);
        let mem = Arc::new(Memory::default());
        mem.pair(&a);
        let connection = DataSourceId::Connections.path(dir.path());
        let import = || {
            std::fs::write(
                &connection,
                serde_json::to_vec(&serde_json::json!({"connections":[{"id":key.account()}]}))
                    .unwrap(),
            )
            .unwrap()
        };
        if retrying {
            *mem.fail.lock() = Some(key.clone());
        } else {
            import();
            let live = Channels::from_settings(&store.snapshot().await);
            recover_at_startup(dir.path(), &live, true).unwrap();
            assert!(keychain::channel_key(&a, FIRST).is_err());
            let mut filtered = live.clone();
            assert!(verified_sync_channels(dir.path(), &mut filtered).is_some());
            assert!(!filtered.owns_exclusively(&key));
            let mut draft = store.begin_update().await;
            let before = expected(draft.candidate());
            draft.candidate_mut().llm_registry.channels[0].api_key = "new-value".into();
            assert!(save(draft, before, vec![], vec![]).await.is_err());
        }
        let mut update = store.begin_update().await;
        update.candidate_mut().llm_registry.channels.clear();
        synced(update, mem.clone(), Default::default())
            .await
            .unwrap();
        if retrying {
            import();
            mem.operations.lock().clear();
            assert!(!retry(&store, mem.clone()).await.unwrap());
            assert!(mem.operations.lock().is_empty());
        } else {
            assert_eq!(*mem.operations.lock(), vec![header]);
        }
        assert_eq!(mem.get(&key).unwrap().as_deref(), Some(KEY));
        assert!(!queue(&dir).exists());
    }
}

#[tokio::test]
async fn uncertain_rollback_protects_even_the_previous_address_and_survives_missing_settings() {
    let a = id();
    let (dir, store) = setup(&[&a]).await;
    let old = store.snapshot().await;
    let mut next = old.clone();
    next.llm_registry.channels[0].base_url = SECOND.into();
    let before = Channels::from_settings(&old);
    let flags = SlotFlags::from([(a.clone(), [true; 2])]);
    let mut q = Queue::open(dir.path(), &before).unwrap();
    q.prepare(
        &before,
        &Channels::from_settings(&next),
        &serde_json::to_string_pretty(&next).unwrap(),
        None,
        &flags,
        Default::default(),
        &[],
        false,
    )
    .unwrap();
    // 旧 JSON 已恢复，但在完成机密回滚前进程退出，摘要与新地址不再匹配。
    assert!(recover_at_startup(dir.path(), &before, true).unwrap());
    assert_eq!(keychain::channel_confirmation(&a), [true; 2]);
    assert!(keychain::channel_key(&a, FIRST).is_err());
    std::fs::write(
        store.path(),
        r#"{"fontSize":{},"llmRegistry":{"channels":[]}}"#,
    )
    .unwrap();
    assert!(recover_at_startup(dir.path(), &Channels::default(), false).unwrap());
    store.save_current().await.unwrap();
    assert!(recover_at_startup(dir.path(), &before, true).unwrap());
    let mut edit = store.begin_update().await;
    let versions = expected(edit.candidate());
    edit.candidate_mut().llm_registry.channels[0].api_key = "sk-******".into();
    assert!(save(edit, versions, vec![], vec![]).await.is_err());
    let mut edit = store.begin_update().await;
    let versions = expected(edit.candidate());
    edit.candidate_mut().llm_registry.channels[0].api_key = "confirmed".into();
    save(edit, versions, vec![], vec![]).await.unwrap();
    assert_eq!(keychain::channel_confirmation(&a), [false, true]);
    assert!(keychain::channel_key(&a, FIRST).is_err());
    let edit = store.begin_update().await;
    let versions = expected(edit.candidate());
    let confirm = ChannelEdit {
        channel_id: a.clone(),
        headers: Some(BTreeMap::new()),
        clear_api_key: false,
    };
    save(edit, versions, vec![], vec![confirm]).await.unwrap();
    assert_eq!(
        keychain::channel_key(&a, FIRST).unwrap().as_deref(),
        Some("confirmed")
    );
    assert!(!retry(&store, Arc::new(KeychainSecrets)).await.unwrap());
    assert!(Queue::open(dir.path(), &before)
        .unwrap()
        .paused()
        .is_empty());
}

#[tokio::test]
async fn address_and_both_synchronized_credentials_commit_as_one_or_all_three_roll_back() {
    let a = id();
    let (dir, store) = setup(&[&a]).await;
    let mem = Arc::new(Memory::default());
    mem.pair(&a);
    let [key, header] = SecretSlot::for_channel(&a);
    *mem.fail.lock() = Some(header.clone());
    for failed in [true, false] {
        let changes = ChannelSync {
            endpoints: Some(Arc::new(|_, url, slot, current, _| {
                assert_eq!(url, SECOND);
                match slot {
                    SecretSlot::LlmChannel(_) => assert_eq!(current, Some(KEY)),
                    SecretSlot::LlmChannelHeaders(_) => assert_eq!(current, Some(HEADERS)),
                    _ => unreachable!(),
                }
                Ok(EndpointAction::Set(Zeroizing::new("updated".to_owned())))
            })),
            ..Default::default()
        };
        let mut update = store.begin_update().await;
        update.candidate_mut().llm_registry.channels[0].base_url = SECOND.into();
        let result = synced(update, mem.clone(), changes).await;
        assert_eq!(result.is_err(), failed);
        let after = store.snapshot().await;
        assert!(verified_settings(
            dir.path(),
            &Channels::from_settings(&after)
        ));
        assert_eq!(
            after.llm_registry.channels[0].base_url,
            if failed { FIRST } else { SECOND }
        );
        assert_eq!(
            mem.get(&key).unwrap().as_deref(),
            Some(if failed { KEY } else { "updated" })
        );
        assert_eq!(
            mem.get(&header).unwrap().as_deref(),
            Some(if failed { HEADERS } else { "updated" })
        );
        if failed {
            assert!(!queue(&dir).exists());
        } else {
            assert_only_addresses(&dir);
        }
    }
}

#[tokio::test]
async fn failed_credential_rollback_pauses_both_slots_even_if_settings_were_restored() {
    let a = id();
    let (dir, store) = setup(&[&a]).await;
    let mem = Arc::new(Memory::default());
    mem.pair(&a);
    *mem.fail_at.lock() = vec![2, 3];
    let mut update = store.begin_update().await;
    update.candidate_mut().llm_registry.channels[0].base_url = SECOND.into();
    let changes = ChannelSync {
        endpoints: Some(Arc::new(|_, _, _, _, _| {
            Ok(EndpointAction::Set(Zeroizing::new("target".into())))
        })),
        ..Default::default()
    };
    assert!(synced(update, mem.clone(), changes).await.is_err());
    let before = Channels::from_settings(&store.snapshot().await);
    assert_eq!(before.ordinary.get(&a).unwrap(), FIRST);
    assert!(verified_settings(dir.path(), &before));
    assert_eq!(keychain::channel_confirmation(&a), [true; 2]);
    assert!(recover_at_startup(dir.path(), &before, true).unwrap());
    assert!(!retry(&store, mem.clone()).await.unwrap());
    let mut available = before.clone();
    assert!(verified_sync_channels(dir.path(), &mut available).is_some());
    assert!(available.ordinary.is_empty());
    assert_eq!(mem.operations.lock().len(), 3);
}

#[tokio::test]
async fn cache_only_credentials_cannot_follow_a_remote_address_change() {
    let a = id();
    let (dir, store) = setup(&[&a]).await;
    let mut input = KEY.to_owned();
    keychain::take_initial_channel_key(&a, &mut input);
    assert_eq!(
        keychain::channel_key(&a, FIRST).unwrap().as_deref(),
        Some(KEY)
    );
    let mut update = store.begin_update().await;
    update.candidate_mut().llm_registry.channels[0].base_url = SECOND.into();
    synced(update, Arc::new(KeychainSecrets), Default::default())
        .await
        .unwrap();
    assert_eq!(keychain::channel_key(&a, SECOND).unwrap(), None);
    assert_only_addresses(&dir);
}

#[tokio::test]
async fn local_address_edit_does_not_get_mistaken_for_unconfirmed_remote_reassignment() {
    let a = id();
    let (dir, store) = setup(&[&a]).await;
    let [key, headers] = SecretSlot::for_channel(&a);
    keychain::set(&key, KEY).unwrap();
    keychain::set(&headers, HEADERS).unwrap();
    let mut update = store.begin_update().await;
    let before = expected(update.candidate());
    update.candidate_mut().llm_registry.channels[0].base_url = SECOND.into();
    save(update, before, vec![], vec![]).await.unwrap();
    assert_eq!(
        keychain::channel_key(&a, SECOND).unwrap().as_deref(),
        Some(KEY)
    );
    assert_eq!(keychain::get(&headers).unwrap().as_deref(), Some(HEADERS));
    assert_only_addresses(&dir);
}

#[tokio::test]
async fn new_local_id_cannot_adopt_or_overwrite_dormant_slots() {
    let a = id();
    for slot in SecretSlot::for_channel(&a) {
        let (_dir, store) = setup(&[]).await;
        let mem = Arc::new(Memory::default());
        mem.data.lock().insert(slot.clone(), KEY.to_string());
        for replacement in ["", "new-value"] {
            let mut draft = store.begin_update().await;
            let mut next = settings(&[&a]);
            next.llm_registry.channels[0].api_key = replacement.into();
            *draft.candidate_mut() = next;
            assert!(save_to(draft, vec![], vec![], vec![], mem.clone())
                .await
                .is_err());
            assert_eq!(mem.get(&slot).unwrap().as_deref(), Some(KEY));
            assert!(store.read().await.llm_registry.channels.is_empty());
            assert!(mem.operations.lock().is_empty());
        }
    }
}

#[tokio::test]
async fn deleting_both_aliases_never_guesses_who_owned_the_shared_account() {
    let a = id();
    let alias = format!("headers_{a}");
    let (_dir, store) = setup(&[&a, &alias]).await;
    let mem = Arc::new(Memory::default());
    mem.pair(&a);
    mem.pair(&alias);
    let mut update = store.begin_update().await;
    update.candidate_mut().llm_registry.channels.clear();
    synced(update, mem.clone(), Default::default())
        .await
        .unwrap();
    let ambiguous = SecretSlot::LlmChannelHeaders(a).account().into_owned();
    for slot in mem.operations.lock().iter() {
        assert_ne!(slot.account(), ambiguous);
    }
    assert_eq!(mem.operations.lock().len(), 2);
}
