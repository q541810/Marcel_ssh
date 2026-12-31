//! 同一渠道在手机和电脑上各有自己的机密存储。配置删除要先落盘，且只清目标的两个槽位。

use super::*;
use crate::llm::registry::ChannelConfig;
use crate::sync::sources::{AdapterUpdate, SourceAdapter};
use crate::sync::storage::StorageError;
use uuid::Uuid;

const OLD: (&str, &str) = ("retired-test-value", r#"{"X-Case":"retired"}"#);
const NEW: (&str, &str) = ("renewed-test-value", r#"{"X-Case":"renewed"}"#);
const KEEP: (&str, &str) = ("untouched-test-value", r#"{"X-Case":"untouched"}"#);
const ORIGINAL: &str = "https://original.invalid";
const REPLACEMENT: &str = "https://replacement.invalid";

fn ordinary(id: &str, url: &str) -> ChannelConfig {
    ChannelConfig {
        id: id.into(),
        name: "待删除的渠道".into(),
        base_url: url.into(),
        ..Default::default()
    }
}

fn write_pair(dev: &Dev, id: &str, (key, headers): (&str, &str)) {
    dev.secrets
        .set(&SecretSlot::LlmChannel(id.into()), key)
        .unwrap();
    dev.secrets
        .set(&SecretSlot::LlmChannelHeaders(id.into()), headers)
        .unwrap();
}

fn assert_pair(dev: &Dev, id: &str, pair: Option<(&str, &str)>) {
    let key = SecretSlot::LlmChannel(id.into());
    let headers = SecretSlot::LlmChannelHeaders(id.into());
    assert_eq!(
        dev.secrets.get(&key).unwrap().as_deref(),
        pair.map(|p| p.0),
        "{} 渠道 Key",
        dev.name
    );
    assert_eq!(
        dev.secrets.get(&headers).unwrap().as_deref(),
        pair.map(|p| p.1),
        "{} 渠道请求头",
        dev.name
    );
}

async fn assert_channel(dev: &Dev, id: &str, url: Option<&str>) {
    let settings = dev.settings.read().await;
    let channel = settings.llm_registry.find_channel(id);
    assert_eq!(channel.map(|c| c.base_url.as_str()), url, "{}", dev.name);
}

fn settings_adapter(dev: &Dev) -> Arc<dyn SourceAdapter> {
    dev.engine_deps_adapters()
        .into_iter()
        .find(|a| a.data_source() == DataSourceId::Settings)
        .unwrap()
}

async fn commit(
    adapter: &dyn SourceAdapter,
    change: impl FnOnce(&mut AppSettings) + Send,
) -> AdapterUpdate {
    let update = adapter
        .update_for_sync(
            Box::new(move |before| {
                let mut next = AppSettings::from_json_value(before)?;
                change(&mut next);
                Ok(Some(serde_json::to_value(next).unwrap()))
            }),
            crate::sync::sources::ChannelSync {
                origin: crate::sync::sources::ChannelOrigin::Settings,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(update.committed);
    update
}

/// 与同步记录的撤销入口一样，经正式适配器的事务和提交后通知写设置。
async fn edit(dev: &Dev, change: impl FnOnce(&mut AppSettings) + Send) {
    let adapter = settings_adapter(dev);
    let update = commit(adapter.as_ref(), change).await;
    adapter.after_apply(&update.before, &update.json).await;
}

async fn retire(dev: &Dev, id: &str) {
    edit(dev, |s| {
        s.llm_registry.remove_channel(id);
    })
    .await;
    assert_channel(dev, id, None).await;
    assert_pair(dev, id, None);
}

/// 两端使用独立临时目录和 MemorySecrets，云端只用内存。关闭机密同步的场景
/// 仍装配真实机密驱动，验证选择只同步设置时的行为。
async fn paired(with_secrets: bool) -> (Dev, Dev, String, MemoryStorage) {
    let cloud = MemoryStorage::new();
    let clock = new_clock();
    let mut pc = Dev::new("PC", &cloud, &clock, Platform::Desktop).await;
    let mut phone = Dev::new("Phone", &cloud, &clock, Platform::Android).await;
    let id = Uuid::new_v4().to_string();
    for dev in [&mut pc, &mut phone] {
        dev.rebuild_engine_with_secrets();
        dev.settings
            .mutate(|s| {
                // 两端均已完成旧版迁移，删掉最后一个渠道也不再创建默认渠道。
                s.llm_config = None;
                Ok(())
            })
            .await
            .unwrap();
    }
    edit(&pc, |s| {
        s.llm_registry.channels.push(ordinary(&id, ORIGINAL));
    })
    .await;
    let (_, code) = pc.create().await;
    phone.join_code(&code).await.unwrap();
    pc.sync().await;
    write_pair(&pc, &id, OLD);
    if with_secrets {
        for dev in [&mut pc, &mut phone] {
            dev.engine
                .enable_tier("secret", true, JoinStrategy::Merge)
                .await
                .unwrap();
        }
        assert_pair(&phone, &id, Some(OLD));
    } else {
        assert_pair(&phone, &id, None);
        write_pair(&phone, &id, NEW);
    }
    assert_channel(&phone, &id, Some(ORIGINAL)).await;
    (pc, phone, id, cloud)
}

#[tokio::test(flavor = "multi_thread")]
async fn config_only_deletion_on_phone_retires_local_credentials_without_a_vault_sweep() {
    let (mut pc, mut phone, id, _) = paired(false).await;
    let other = Uuid::new_v4().to_string();
    let plugin = Uuid::new_v4().to_string();
    let unknown = Uuid::new_v4().to_string();
    let revision = SecretSlot::PluginModelKey(Uuid::new_v4());
    edit(&pc, |s| {
        s.llm_registry.channels.extend([
            ChannelConfig {
                name: "停用但保留的渠道".into(),
                enabled: false,
                ..ordinary(&other, "https://disabled.invalid")
            },
            ChannelConfig {
                id: plugin.clone(),
                name: "插件渠道".into(),
                api_protocol: "plugin".into(),
                base_url: "https://marcel-plugin.invalid/example.demo".into(),
                ..Default::default()
            },
        ]);
    })
    .await;
    pc.sync().await;
    phone.sync().await;
    for dev in [&pc, &phone] {
        // 模拟一把从未出现在设置中的旧凭据，以及一个插件 id 下不归插件管理的同名旧槽。
        for guarded in [&other, &unknown, &plugin] {
            write_pair(dev, guarded, KEEP);
        }
        dev.secrets.set(&revision, "local-plugin").unwrap();
    }

    retire(&phone, &id).await;
    phone.sync().await;
    assert_pair(&pc, &id, Some(OLD));
    pc.sync().await;
    assert_channel(&pc, &id, None).await;
    assert_pair(&pc, &id, None);

    // 反向同步一次插件渠道移除，不能误删普通槽或本机插件授权。
    edit(&pc, |s| {
        s.llm_registry.remove_channel(&plugin);
    })
    .await;
    pc.sync().await;
    phone.sync().await;
    for dev in [&pc, &phone] {
        assert_channel(dev, &plugin, None).await;
        assert_channel(dev, &other, Some("https://disabled.invalid")).await;
        for guarded in [&other, &unknown, &plugin] {
            assert_pair(dev, guarded, Some(KEEP));
        }
        assert_eq!(
            dev.secrets.get(&revision).unwrap().as_deref(),
            Some("local-plugin")
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn delayed_cleanup_callback_does_not_delete_the_recreated_channel() {
    let (pc, _phone, id, _) = paired(false).await;
    let adapter = settings_adapter(&pc);
    let removal = commit(adapter.as_ref(), |s| {
        s.llm_registry.remove_channel(&id);
    })
    .await;
    // 写锁释放后另一次保存先完成，上一轮的 after_apply 最后才执行。
    edit(&pc, |s| {
        s.llm_registry.channels.push(ordinary(&id, REPLACEMENT));
    })
    .await;
    write_pair(&pc, &id, NEW);
    adapter.after_apply(&removal.before, &removal.json).await;
    assert_channel(&pc, &id, Some(REPLACEMENT)).await;
    assert_pair(&pc, &id, Some(NEW));
}

#[tokio::test(flavor = "multi_thread")]
async fn retirement_does_not_clear_a_working_channel_before_its_settings_arrive() {
    let (mut pc, mut phone, id, cloud) = paired(true).await;
    retire(&phone, &id).await;
    // 另一项机密同时到达，确认本轮确实处理了机密流。
    let search = SecretSlot::KeenableSearchApiKey;
    phone.secrets.set(&search, "synthetic-search").unwrap();
    phone.sync().await;
    let state = &phone.engine.ledger.st;
    let config = format::file_path(&state.device_id, FileKind::Segment, state.seq);
    cloud.fail_path(&config, StorageError::Network("模拟断网".into()));
    pc.sync_err().await;
    assert_channel(&pc, &id, Some(ORIGINAL)).await;
    assert_pair(&pc, &id, Some(OLD));
    assert_eq!(
        pc.secrets.get(&search).unwrap().as_deref(),
        Some("synthetic-search")
    );
    pc.rebuild_engine_with_secrets();
    pc.sync().await;
    assert_channel(&pc, &id, None).await;
    assert_pair(&pc, &id, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_phone_settings_commit_keeps_both_credentials_until_the_retry_commits() {
    let (mut pc, mut phone, id, _) = paired(true).await;
    retire(&pc, &id).await;
    pc.sync().await;

    // 在模拟手机自己的临时目录里挡住 settings 的原子替换，机密段仍能收到。
    let settings = phone.settings.path().to_owned();
    assert!(settings.starts_with(phone.dir.path()));
    let saved = settings.with_extension("previous");
    std::fs::rename(&settings, &saved).unwrap();
    std::fs::create_dir(&settings).unwrap();
    phone.sync_err().await;
    assert!(phone.engine.ledger.needs_apply("settings"));
    assert_channel(&phone, &id, Some(ORIGINAL)).await;
    assert_pair(&phone, &id, Some(OLD));

    std::fs::remove_dir(&settings).unwrap();
    std::fs::rename(saved, settings).unwrap();
    phone.rebuild_engine_with_secrets();
    phone.sync().await;
    assert_channel(&phone, &id, None).await;
    assert_pair(&phone, &id, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn undo_restores_only_the_channel_and_never_replays_retired_credentials() {
    let (mut pc, mut phone, id, cloud) = paired(true).await;
    retire(&pc, &id).await;
    pc.sync().await;
    phone.sync().await;
    assert_channel(&phone, &id, None).await;
    assert_pair(&phone, &id, None);
    let deletion = phone
        .history()
        .into_iter()
        .find(|item| {
            item.source == "settings"
                && item.path.contains(&id)
                && item.old_value.as_deref() == Some("待删除的渠道")
                && item.new_value.is_none()
        })
        .expect("手机收到渠道删除记录");
    manager_over(&mut phone).undo(&deletion.id).await.unwrap();
    phone.sync().await;
    pc.sync().await;
    for dev in [&mut pc, &mut phone] {
        dev.rebuild_engine_with_secrets();
        dev.sync().await;
        assert_channel(dev, &id, Some(ORIGINAL)).await;
        assert_pair(dev, &id, None);
    }

    // 新设备没有旧基线，不能只靠原设备的基线或本地队列挡住旧机密。
    let code = manager_over(&mut pc).get_sync_code().await.unwrap();
    let mut late = Dev::new("Late", &cloud, &pc.clock, Platform::Android).await;
    late.rebuild_engine_with_secrets();
    late.join_code(&code).await.unwrap();
    late.engine
        .enable_tier("secret", true, JoinStrategy::Merge)
        .await
        .unwrap();
    assert_channel(&late, &id, Some(ORIGINAL)).await;
    assert_pair(&late, &id, None);

    write_pair(&phone, &id, NEW);
    phone.sync().await;
    pc.sync().await;
    late.sync().await;
    assert_pair(&pc, &id, Some(NEW));
    assert_pair(&late, &id, Some(NEW));
}

/// 删除与重建必须分别发布，接收端才有机会区分「改地址」与「删掉后复用了原 ID」。
async fn publish_recreation(dev: &mut Dev, id: &str, url: &str, credentials: Option<(&str, &str)>) {
    retire(dev, id).await;
    dev.sync().await;
    edit(dev, |s| {
        s.llm_registry.channels.push(ordinary(id, url));
    })
    .await;
    if let Some(pair) = credentials {
        write_pair(dev, id, pair);
    }
    dev.sync().await;
    assert_channel(dev, id, Some(url)).await;
    assert_pair(dev, id, credentials);
}

async fn offline_recreation(url: &str, credentials: Option<(&str, &str)>) {
    let (mut pc, mut phone, id, _) = paired(true).await;
    publish_recreation(&mut pc, &id, url, credentials).await;

    // 手机一次追平两个版本。旧凭据不能留给新渠道，旧清理也不能删掉新凭据。
    phone.sync().await;
    assert_channel(&phone, &id, Some(url)).await;
    assert_pair(&phone, &id, credentials);
    phone.rebuild_engine_with_secrets();
    phone.sync().await;
    pc.sync().await;
    for dev in [&pc, &phone] {
        assert_channel(dev, &id, Some(url)).await;
        assert_pair(dev, &id, credentials);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_phone_never_assigns_old_credentials_to_a_recreated_endpoint() {
    offline_recreation(REPLACEMENT, None).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_phone_catches_up_with_recreated_channel_without_losing_the_new_pair() {
    offline_recreation(REPLACEMENT, Some(NEW)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn identical_recreation_still_retires_the_last_synced_credentials() {
    // 最终设置与离线前完全一致，只有中间的删除记录能证明这是一条新渠道。
    offline_recreation(ORIGINAL, None).await;
}

async fn offline_pc_conflict(with_secrets: bool, url: &str, local: (&str, &str)) {
    let (mut pc, mut phone, id, _) = paired(with_secrets).await;
    if with_secrets {
        write_pair(&pc, &id, local);
    }
    publish_recreation(&mut phone, &id, url, None).await;

    for retry in [false, true] {
        if retry {
            pc.rebuild_engine_with_secrets();
        }
        let error = pc.sync_err().await;
        assert!(error.contains("渠道"), "应提示核对渠道，实际为 {error}");
        assert!(!error.contains(local.0) && !error.contains(local.1));
        assert!(pc.engine.ledger.needs_apply("settings"));
        assert_channel(&pc, &id, Some(ORIGINAL)).await;
        assert_pair(&pc, &id, Some(local));

        // 电脑的上传可能比接收删除更早。手机也不能把旧渠道的编辑收到新渠道上。
        phone.sync().await;
        assert_channel(&phone, &id, Some(url)).await;
        assert_pair(&phone, &id, None);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn identical_recreation_preserves_an_offline_header_edit_and_the_unchanged_key() {
    // 只有第二个槽位冲突，第一个槽位也绝不能提前删掉。
    offline_pc_conflict(true, ORIGINAL, (OLD.0, NEW.1)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn new_endpoint_cannot_inherit_an_offline_key_edit_or_the_unchanged_headers() {
    offline_pc_conflict(true, REPLACEMENT, (NEW.0, OLD.1)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn config_only_recreation_preserves_both_unverified_desktop_credentials() {
    offline_pc_conflict(false, REPLACEMENT, OLD).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn enabling_secrets_after_phone_deletion_never_replays_the_old_pair() {
    let (mut pc, mut phone, id, _) = paired(true).await;
    phone
        .engine
        .enable_tier("secret", false, JoinStrategy::Merge)
        .await
        .unwrap();
    retire(&phone, &id).await;
    phone.sync().await;

    // 电脑尚未联网，云端仍有旧值。手机重启、重新合并时不能把旧值补回来。
    phone.rebuild_engine_with_secrets();
    phone
        .engine
        .enable_tier("secret", true, JoinStrategy::Merge)
        .await
        .unwrap();
    assert_channel(&phone, &id, None).await;
    assert_pair(&phone, &id, None);
    assert_pair(&pc, &id, Some(OLD));
    pc.sync().await;
    assert_channel(&pc, &id, None).await;
    assert_pair(&pc, &id, None);

    // 删后再次启用同一 ID，验证之前只是因渠道不存在而暂缓的机密也不会重放。
    edit(&phone, |s| {
        s.llm_registry.channels.push(ordinary(&id, ORIGINAL));
    })
    .await;
    phone.sync().await;
    pc.sync().await;
    for dev in [&pc, &phone] {
        assert_channel(dev, &id, Some(ORIGINAL)).await;
        assert_pair(dev, &id, None);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn unrelated_settings_refresh_after_recreation_preserves_the_new_pair() {
    let (mut pc, mut phone, id, _) = paired(true).await;
    publish_recreation(&mut phone, &id, ORIGINAL, Some(NEW)).await;
    pc.sync().await;
    assert_pair(&pc, &id, Some(NEW));
    pc.rebuild_engine_with_secrets();
    let hidden = !pc.settings.read().await.hide_thinking_display;
    edit(&phone, |s| s.hide_thinking_display = hidden).await;
    phone.sync().await;
    pc.sync().await;
    assert_eq!(pc.settings.read().await.hide_thinking_display, hidden);
    for dev in [&pc, &phone] {
        assert_channel(dev, &id, Some(ORIGINAL)).await;
        assert_pair(dev, &id, Some(NEW));
    }
}

async fn held_channel_deletion() -> (Dev, Dev, Vec<String>) {
    let (mut pc, mut phone, first, _) = paired(true).await;
    let mut ids = vec![first];
    ids.extend((1..crate::sync::ledger::MASS_DELETE_MIN).map(|_| Uuid::new_v4().to_string()));
    edit(&pc, |s| {
        for id in &ids[1..] {
            s.llm_registry.channels.push(ordinary(id, ORIGINAL));
        }
    })
    .await;
    for id in &ids[1..] {
        write_pair(&pc, id, OLD);
    }
    pc.sync().await;
    phone.sync().await;
    for id in &ids {
        assert_pair(&phone, id, Some(OLD));
    }
    edit(&phone, |s| {
        for id in &ids {
            s.llm_registry.remove_channel(id);
        }
    })
    .await;
    phone.sync().await;
    assert_eq!(phone.status().state, SyncState::NeedsConfirm);
    pc.sync().await;
    for id in &ids {
        assert_channel(&phone, id, None).await;
        assert_pair(&phone, id, None);
        assert_channel(&pc, id, Some(ORIGINAL)).await;
        assert_pair(&pc, id, Some(OLD));
    }
    phone.rebuild_engine_with_secrets();
    (pc, phone, ids)
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_a_held_mass_deletion_keeps_the_active_credentials_on_both_devices() {
    let (mut pc, mut phone, ids) = held_channel_deletion().await;
    // 手机尚未放行删除，电脑仍在正常使用渠道并换了一对凭据。
    write_pair(&pc, &ids[0], NEW);
    pc.sync().await;
    phone.engine.confirm_held(false).await.unwrap();
    assert_eq!(phone.status().state, SyncState::Idle);
    pc.sync().await;
    phone.sync().await;
    for dev in [&pc, &phone] {
        for (i, id) in ids.iter().enumerate() {
            assert_channel(dev, id, Some(ORIGINAL)).await;
            assert_pair(dev, id, Some(if i == 0 { NEW } else { OLD }));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn approving_a_held_mass_deletion_retires_both_slots_on_the_other_device() {
    let (mut pc, mut phone, ids) = held_channel_deletion().await;
    phone.engine.confirm_held(true).await.unwrap();
    assert_eq!(phone.status().state, SyncState::Idle);
    pc.sync().await;
    phone.sync().await;
    for dev in [&pc, &phone] {
        for id in &ids {
            assert_channel(dev, id, None).await;
            assert_pair(dev, id, None);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn address_only_sync_keeps_private_device_values_but_requires_confirmation_on_the_receiver() {
    use crate::config::{channel_credentials::verified_sync_channels, CredentialChannels};
    let (mut pc, mut phone, id, _cloud) = paired(false).await;
    crate::config::channel_credentials::save_simulated_address(
        &pc.settings,
        pc.secrets.clone(),
        &id,
        REPLACEMENT,
    )
    .await;
    pc.sync().await;
    phone.sync().await;
    assert_channel(&phone, &id, Some(REPLACEMENT)).await;
    assert_pair(&phone, &id, Some(NEW));
    assert_pair(&pc, &id, Some(OLD));
    let dir = phone.settings.path().parent().unwrap().to_owned();
    let mut active = CredentialChannels::from_settings(&phone.settings.snapshot().await);
    assert!(verified_sync_channels(&dir, &mut active).is_some());
    assert!(!active.ordinary.contains_key(&id));
    phone.rebuild_engine_with_secrets();
    phone.sync().await;
    assert_pair(&phone, &id, Some(NEW));
    let mut active = CredentialChannels::from_settings(&phone.settings.snapshot().await);
    assert!(verified_sync_channels(&dir, &mut active).is_some());
    assert!(!active.ordinary.contains_key(&id));
}

#[tokio::test(flavor = "multi_thread")]
async fn undoing_an_old_add_cannot_delete_the_recreated_channels_new_credentials() {
    let (pc, _, id, _cloud) = paired(false).await;
    write_pair(&pc, &id, NEW);
    let mut target = pc.settings.snapshot().await;
    target.llm_registry.remove_channel(&id);
    let result = settings_adapter(&pc)
        .update_for_sync(
            Box::new(move |_| Ok(Some(serde_json::to_value(&target).unwrap()))),
            crate::sync::sources::history_channel_guard(),
        )
        .await;
    assert!(result.is_err());
    assert_channel(&pc, &id, Some(ORIGINAL)).await;
    assert_pair(&pc, &id, Some(NEW));
}

#[tokio::test(flavor = "multi_thread")]
async fn local_edit_during_pull_prevents_remote_removal_of_both_values() {
    let (_, phone, id, _cloud) = paired(true).await;
    let mut target = phone.settings.snapshot().await;
    target.llm_registry.remove_channel(&id);
    let guard = crate::sync::sources::pending_edit_guard(phone.settings.path().parent().unwrap());
    write_pair(&phone, &id, (OLD.0, NEW.1));
    let result = settings_adapter(&phone)
        .update_for_sync(
            Box::new(move |_| Ok(Some(serde_json::to_value(&target).unwrap()))),
            crate::sync::sources::ChannelSync {
                deletion_guard: Some(guard),
                ..Default::default()
            },
        )
        .await;
    assert!(result.is_err());
    assert_channel(&phone, &id, Some(ORIGINAL)).await;
    assert_pair(&phone, &id, Some((OLD.0, NEW.1)));
}

#[tokio::test(flavor = "multi_thread")]
async fn losing_device_entries_never_publishes_deletes_and_a_new_remote_value_can_land() {
    let (mut pc, mut phone, id, _) = paired(true).await;
    // 模拟系统返回空槽，没有走用户的「清空」操作，也没有变更配置。
    for slot in SecretSlot::for_channel(&id) {
        phone.secrets.delete(&slot).unwrap();
    }
    phone.rebuild_engine_with_secrets();
    phone.sync().await;
    pc.sync().await;
    assert_pair(&pc, &id, Some(OLD));
    assert_pair(&phone, &id, None);
    write_pair(&pc, &id, NEW);
    pc.sync().await;
    phone.sync().await;
    assert_pair(&phone, &id, Some(NEW));
    assert_pair(&pc, &id, Some(NEW));
}

#[tokio::test(flavor = "multi_thread")]
async fn explicit_clear_survives_restart_but_never_removes_a_subsequent_value_twice() {
    let (mut pc, mut phone, id, _) = paired(true).await;
    let [key, headers] = SecretSlot::for_channel(&id);
    crate::config::channel_credentials::clear_simulated_slot(
        &pc.settings,
        pc.secrets.clone(),
        key.clone(),
    )
    .await;
    pc.rebuild_engine_with_secrets();
    pc.sync().await;
    phone.sync().await;
    for dev in [&pc, &phone] {
        assert!(dev.secrets.get(&key).unwrap().is_none());
        assert_eq!(dev.secrets.get(&headers).unwrap().as_deref(), Some(OLD.1));
    }
    phone.secrets.set(&key, NEW.0).unwrap();
    phone.sync().await;
    pc.sync().await;
    assert_pair(&pc, &id, Some((NEW.0, OLD.1)));
    // 现在原本清空过的设备在系统层面丢失了新值，旧的清空不能再用一次。
    pc.secrets.delete(&key).unwrap();
    pc.rebuild_engine_with_secrets();
    pc.sync().await;
    phone.sync().await;
    assert_pair(&phone, &id, Some((NEW.0, OLD.1)));
    // 再次点清空请求头仍然是一个新的、独立的操作。
    crate::config::channel_credentials::clear_simulated_slot(
        &phone.settings,
        phone.secrets.clone(),
        headers.clone(),
    )
    .await;
    phone.sync().await;
    pc.sync().await;
    assert!(pc.secrets.get(&headers).unwrap().is_none());
    assert_eq!(phone.secrets.get(&key).unwrap().as_deref(), Some(NEW.0));
}

#[tokio::test(flavor = "multi_thread")]
async fn one_device_losing_a_slot_cannot_block_an_authenticated_remote_move() {
    let (mut pc, mut phone, id, _) = paired(true).await;
    let [key, _] = SecretSlot::for_channel(&id);
    phone.secrets.delete(&key).unwrap();
    crate::config::channel_credentials::save_simulated_address(
        &pc.settings,
        pc.secrets.clone(),
        &id,
        REPLACEMENT,
    )
    .await;
    write_pair(&pc, &id, NEW);
    pc.sync().await;
    phone.sync().await;
    assert_channel(&phone, &id, Some(REPLACEMENT)).await;
    assert_pair(&phone, &id, Some(NEW));
    assert_pair(&pc, &id, Some(NEW));
}

#[path = "channel_recovery.rs"]
mod channel_recovery;
