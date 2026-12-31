//! 测试本机设置回落、离线重启与升级。只使用上层模拟设备的临时目录和内存凭据。
use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn startup_default_after_a_blank_file_cannot_retire_the_other_devices_only_channel() {
    let (mut pc, mut phone, id, _) = paired(false).await;
    // 模拟手机重启时设置文件只剩空白，启动迁移生成默认渠道并回写。没有从编辑器删除。
    let path = DataSourceId::Settings.path(phone.dir.path());
    std::fs::write(&path, b" \n").unwrap();
    let (mut fallback, _, legacy) = AppSettings::load_for_startup(&path).unwrap();
    crate::llm::registry::migrate_startup_settings(&mut fallback, legacy);
    phone.settings.replace(fallback).await.unwrap();
    phone.rebuild_engine_with_secrets();
    phone.sync().await;
    pc.sync().await;
    assert_pair(&pc, &id, Some(OLD));
    assert_channel(&pc, &id, Some(ORIGINAL)).await;
    assert_pair(&phone, &id, Some(NEW));
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_settings_restore_without_publishing_a_default_channel_or_changing_either_pair() {
    let (mut pc, mut phone, id, _) = paired(true).await;
    pc.settings
        .mutate(|s| {
            s.font_size = 19;
            Ok(())
        })
        .await
        .unwrap();
    pc.sync().await;
    phone
        .settings
        .mutate(|s| {
            s.font_size = 12;
            Ok(())
        })
        .await
        .unwrap();
    phone.sync().await;
    assert_eq!(pc.font_size().await, 19);
    assert_eq!(phone.font_size().await, 12);
    let path = DataSourceId::Settings.path(phone.dir.path());
    for content in [None, Some("  "), Some("{}"), Some("{")] {
        match content {
            Some(data) => std::fs::write(&path, data).unwrap(),
            None => std::fs::remove_file(&path).unwrap(),
        }
        let loaded = AppSettings::load_for_startup(&path);
        let valid = loaded.is_ok();
        let (mut settings, _, explicit) =
            loaded.unwrap_or_else(|_| (AppSettings::default(), false, false));
        let channels = crate::config::CredentialChannels::from_settings(&settings);
        assert!(crate::sync::prepare_settings_recovery(
            phone.dir.path(),
            &channels,
            valid,
            explicit
        )
        .unwrap());
        crate::config::channel_credentials::recover_at_startup(
            phone.dir.path(),
            &channels,
            false,
            Default::default,
        )
        .unwrap();
        settings.llm_config = None;
        crate::llm::registry::migrate_startup_settings(&mut settings, explicit);
        assert!(settings.llm_registry.channels.is_empty());
        phone.settings.replace(settings).await.unwrap();
        if content == Some("{") {
            // 同时损坏本地镜像时，已消费的远端版本不会重下，必须能从本机基线补全。
            LedgerFiles::new(phone.dir.path())
                .save_mirror("settings", &crate::sync::core::Mirror::default())
                .unwrap();
        }
        // 这里再模拟一次启动中断，下一次进程不再有上次的内存标记。
        phone.rebuild_engine_with_secrets();
        assert!(phone.engine.ledger.is_restoring("settings"));
        phone.sync().await;
        pc.sync().await;
        for dev in [&pc, &phone] {
            assert_pair(dev, &id, Some(OLD));
            assert_channel(dev, &id, Some(ORIGINAL)).await;
            assert_eq!(dev.settings.read().await.llm_registry.channels.len(), 1);
        }
        assert_eq!(pc.font_size().await, 19);
        assert_eq!(phone.font_size().await, 12);
    }
    check_clears_after_recovery(&mut pc, &mut phone, &id, OLD).await;
}

async fn check_clears_after_recovery(pc: &mut Dev, phone: &mut Dev, id: &str, pair: (&str, &str)) {
    use crate::config::channel_credentials::{clear_simulated_slot, confirm_simulated_pair};
    confirm_simulated_pair(&phone.settings, phone.secrets.clone(), id, pair).await;
    phone.sync().await;
    pc.sync().await;
    let [key, header] = SecretSlot::for_channel(id);
    clear_simulated_slot(&pc.settings, pc.secrets.clone(), key.clone()).await;
    pc.sync().await;
    phone.sync().await;
    assert_eq!(phone.secrets.get(&key).unwrap(), None);
    assert_eq!(phone.secrets.get(&header).unwrap().as_deref(), Some(pair.1));
    clear_simulated_slot(&phone.settings, phone.secrets.clone(), header).await;
    phone.sync().await;
    pc.sync().await;
    assert_pair(pc, id, None);
    assert_pair(phone, id, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn restore_keeps_the_recreated_channels_generation_when_its_mirror_was_lost() {
    let (mut pc, mut phone, id, _) = paired(true).await;
    publish_recreation(&mut pc, &id, REPLACEMENT, Some(NEW)).await;
    phone.sync().await;
    pc.sync().await;
    assert_pair(&phone, &id, Some(NEW));
    let original = phone.engine.ledger.st.channel_clocks[&id].clone();
    let generation = phone.engine.ledger.st.channel_generations[&id].clone();
    let mut blank = AppSettings::default();
    blank.llm_config = None;
    phone.settings.replace(blank).await.unwrap();
    LedgerFiles::new(phone.dir.path())
        .save_mirror("settings", &crate::sync::core::Mirror::default())
        .unwrap();
    phone.engine = SyncEngine::new(
        phone.deps_with_secrets("1.12.0", vec![DataSourceId::Settings]),
        phone.view.clone(),
    );
    phone.sync().await;
    assert_eq!(phone.engine.ledger.st.channel_clocks[&id], original);
    assert_eq!(phone.engine.ledger.st.channel_generations[&id], generation);
    assert_channel(&phone, &id, Some(REPLACEMENT)).await;
    check_clears_after_recovery(&mut pc, &mut phone, &id, NEW).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_older_endpoint_on_first_upgrade_cannot_override_the_other_devices_saved_address() {
    let (mut pc, mut phone, id, _) = paired(false).await;
    let dir = phone.dir.path();
    // 老版本没有本机地址记录，仍可利用上次同步的普通配置快照。
    std::fs::remove_file(DataSourceId::ChannelCredentialJobs.path(dir)).unwrap();
    phone
        .settings
        .mutate(|s| {
            s.llm_registry.channels[0].base_url = REPLACEMENT.into();
            Ok(())
        })
        .await
        .unwrap();
    let live = crate::config::CredentialChannels::from_settings(&phone.settings.snapshot().await);
    assert!(
        crate::config::channel_credentials::recover_at_startup(dir, &live, true, || {
            crate::sync::previous_channel_endpoints(dir)
        })
        .unwrap()
    );
    phone.rebuild_engine_with_secrets();
    assert!(phone.sync_err().await.contains("地址"));
    pc.sync().await;
    assert_channel(&pc, &id, Some(ORIGINAL)).await;
    assert_pair(&pc, &id, Some(OLD));
    assert_pair(&phone, &id, Some(NEW));
}

#[tokio::test(flavor = "multi_thread")]
async fn rejoining_after_same_address_recreation_never_reattaches_the_previous_generations_secrets()
{
    let (mut pc, mut phone, id, _) = paired(true).await;
    let code = manager_over(&mut pc).get_sync_code().await.unwrap();
    phone.engine.disable(false).await.unwrap();
    publish_recreation(&mut pc, &id, ORIGINAL, None).await;
    phone.join_code(&code).await.unwrap();
    phone
        .engine
        .enable_tier("secret", true, JoinStrategy::Merge)
        .await
        .unwrap();
    phone.sync().await;
    pc.sync().await;
    assert_pair(&pc, &id, None);
    assert_pair(&phone, &id, Some(OLD));
    let mut active =
        crate::config::CredentialChannels::from_settings(&phone.settings.snapshot().await);
    assert!(crate::config::channel_credentials::verified_sync_channels(
        phone.dir.path(),
        &mut active
    )
    .is_some());
    assert!(!active.ordinary.contains_key(&id));
}

#[tokio::test(flavor = "multi_thread")]
async fn rejoin_merge_cannot_delete_local_credentials_based_on_an_unrelated_older_cloud_removal() {
    let (mut pc, mut phone, id, _) = paired(false).await;
    let code = manager_over(&mut pc).get_sync_code().await.unwrap();
    phone.engine.disable(false).await.unwrap();
    crate::config::channel_credentials::save_simulated_address(
        &phone.settings,
        phone.secrets.clone(),
        &id,
        REPLACEMENT,
    )
    .await;
    retire(&pc, &id).await;
    pc.sync().await;
    assert!(phone.join_code(&code).await.is_err());
    assert_channel(&phone, &id, Some(REPLACEMENT)).await;
    assert_pair(&phone, &id, Some(NEW));
    phone
        .join_code_with(&code, JoinStrategy::Cloud)
        .await
        .unwrap();
    assert_channel(&phone, &id, None).await;
    assert_pair(&phone, &id, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_join_missing_a_listed_segment_must_not_drop_local_settings_or_credentials() {
    let cloud = MemoryStorage::new();
    let clock = new_clock();
    let probe = Arc::new(ProbingBackend::new(cloud.clone(), 4));
    let mut pc = Dev::new("PC", &cloud, &clock, Platform::Desktop).await;
    let mut phone = Dev::new_with_backend("Phone", probe.clone(), &clock, Platform::Android).await;
    for dev in [&mut pc, &mut phone] {
        dev.rebuild_engine_with_secrets();
        dev.settings
            .mutate(|s| {
                s.llm_config = None;
                Ok(())
            })
            .await
            .unwrap();
    }
    let (_, code) = pc.create().await;
    let id = Uuid::new_v4().to_string();
    for dev in [&pc, &phone] {
        edit(dev, |s| {
            s.llm_registry.channels.push(ordinary(&id, ORIGINAL))
        })
        .await;
    }
    write_pair(&phone, &id, NEW);
    pc.sync().await;
    let state = &pc.engine.ledger.st;
    let path = format::file_path(&state.device_id, FileKind::Segment, state.seq);
    assert!(cloud.peek(&path).is_some());
    *probe.swallowed.lock() = Some(path);
    assert!(phone
        .join_code_with(&code, JoinStrategy::Cloud)
        .await
        .is_err());
    assert_channel(&phone, &id, Some(ORIGINAL)).await;
    assert_pair(&phone, &id, Some(NEW));
    *probe.swallowed.lock() = None;
    phone
        .join_code_with(&code, JoinStrategy::Cloud)
        .await
        .unwrap();
    assert_channel(&phone, &id, Some(ORIGINAL)).await;
    assert_pair(&phone, &id, Some(NEW));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_older_settings_copy_cannot_delete_another_devices_channel_model_or_credentials() {
    let (mut pc, mut phone, id, _) = paired(false).await;
    let original = phone.settings.snapshot().await;
    let missing = Uuid::new_v4().to_string();
    let model = Uuid::new_v4().to_string();
    edit(&pc, |s| {
        s.llm_registry
            .channels
            .push(ordinary(&missing, REPLACEMENT));
        s.llm_registry
            .models
            .push(crate::llm::registry::ModelEntry {
                id: model.clone(),
                channel_id: missing.clone(),
                model_name: "fixture".into(),
                ..Default::default()
            });
        s.llm_registry.last_used_model_id = model.clone();
        s.llm_registry.slots.model_approval_model_id = model.clone();
    })
    .await;
    pc.sync().await;
    phone.sync().await;
    write_pair(&pc, &missing, NEW);
    write_pair(&phone, &missing, KEEP);
    phone.settings.replace(original).await.unwrap();
    phone.rebuild_engine_with_secrets();
    phone.sync().await;
    pc.sync().await;
    for dev in [&pc, &phone] {
        assert_channel(dev, &missing, Some(REPLACEMENT)).await;
        assert_channel(dev, &id, Some(ORIGINAL)).await;
        let settings = dev.settings.read().await;
        assert!(settings.llm_registry.find_model(&model).is_some());
        assert_eq!(settings.llm_registry.last_used_model_id, model);
        assert_eq!(settings.llm_registry.slots.model_approval_model_id, model);
    }
    assert_pair(&pc, &missing, Some(NEW));
    assert_pair(&phone, &missing, Some(KEEP));
}

#[tokio::test(flavor = "multi_thread")]
async fn confirmed_removal_survives_restart_and_only_authorizes_the_deleted_channel() {
    let (mut pc, mut phone, id, _) = paired(false).await;
    let second = Uuid::new_v4().to_string();
    edit(&pc, |s| {
        s.llm_registry.channels.push(ordinary(&second, REPLACEMENT))
    })
    .await;
    pc.sync().await;
    phone.sync().await;
    write_pair(&pc, &second, KEEP);
    retire(&phone, &id).await;
    let pending = || crate::config::local_channel_removals(phone.dir.path()).unwrap();
    assert!(pending().contains_key(&id));
    // 同一轮还有一个未经设置事务授权的缺项。不能因第一个渠道有收据就放行全部。
    phone
        .settings
        .mutate(|s| {
            s.llm_registry.remove_channel(&second);
            Ok(())
        })
        .await
        .unwrap();
    phone.rebuild_engine_with_secrets();
    phone.sync().await;
    pc.sync().await;
    assert_channel(&pc, &id, None).await;
    assert_pair(&pc, &id, None);
    assert_channel(&pc, &second, Some(REPLACEMENT)).await;
    assert_pair(&pc, &second, Some(KEEP));
    assert!(crate::config::local_channel_removals(phone.dir.path())
        .unwrap()
        .is_empty());
    assert!(crate::config::local_channel_removals(pc.dir.path())
        .unwrap()
        .is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn legacy_unpublished_removal_waits_for_confirmation_and_can_be_withdrawn_after_restart() {
    let (mut pc, mut phone, id, _) = paired(false).await;
    // 模拟老版本已经把一次意外缺失放进待上传队列，断网后用户升级。
    phone
        .settings
        .mutate(|s| {
            s.llm_registry.remove_channel(&id);
            Ok(())
        })
        .await
        .unwrap();
    let current = phone.adapter_doc("settings");
    let files = LedgerFiles::new(phone.dir.path());
    let ledger = &mut phone.engine.ledger;
    ledger
        .capture_into(
            "settings",
            &crate::sync::scopes::SETTINGS_RULES,
            Platform::Android,
            1_900_000_000_000,
            &current,
        )
        .unwrap();
    ledger.st.channel_removals_checked = false;
    ledger.dirty.state = true;
    ledger.flush(&files).unwrap();
    phone.rebuild_engine_with_secrets();
    assert_eq!(phone.status().state, SyncState::NeedsConfirm);
    assert!(phone
        .status()
        .held
        .unwrap()
        .iter()
        .any(|item| item.source == "modelChannels" && item.count == 1));
    phone.sync().await;
    pc.sync().await;
    assert_channel(&pc, &id, Some(ORIGINAL)).await;
    assert_pair(&pc, &id, Some(OLD));
    phone.rebuild_engine_with_secrets();
    phone.engine.confirm_held(false).await.unwrap();
    phone.sync().await;
    pc.sync().await;
    assert_channel(&pc, &id, Some(ORIGINAL)).await;
    assert_channel(&phone, &id, Some(ORIGINAL)).await;
    assert_pair(&pc, &id, Some(OLD));
    assert_pair(&phone, &id, Some(NEW));
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_addition_after_settings_loss_and_previous_channel_both_survive_recovery() {
    let (mut pc, mut phone, id, _) = paired(false).await;
    let fresh = Uuid::new_v4().to_string();
    let mut blank = AppSettings::default();
    blank.llm_config = None;
    phone.settings.replace(blank).await.unwrap();
    phone.engine = SyncEngine::new(
        phone.deps_with_secrets("1.12.0", vec![DataSourceId::Settings]),
        phone.view.clone(),
    );
    edit(&phone, |s| {
        s.llm_registry.channels.push(ordinary(&fresh, REPLACEMENT))
    })
    .await;
    write_pair(&phone, &fresh, KEEP);
    phone.sync().await;
    phone.sync().await;
    pc.sync().await;
    for dev in [&pc, &phone] {
        assert_channel(dev, &id, Some(ORIGINAL)).await;
        assert_channel(dev, &fresh, Some(REPLACEMENT)).await;
    }
    assert_pair(&pc, &id, Some(OLD));
    assert_pair(&phone, &fresh, Some(KEEP));
    assert_pair(&phone, &id, Some(NEW));
    assert_pair(&pc, &fresh, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn undo_from_a_phone_with_no_secret_cannot_retire_the_desktops_new_pair() {
    let (mut pc, mut phone, _, _) = paired(false).await;
    let id = Uuid::new_v4().to_string();
    edit(&pc, |s| {
        s.llm_registry.channels.push(ordinary(&id, ORIGINAL))
    })
    .await;
    pc.sync().await;
    phone.sync().await;
    let entry = phone
        .history()
        .into_iter()
        .find(|r| {
            r.source == "settings"
                && r.path.contains(&id)
                && r.new_value.as_deref() == Some("待删除的渠道")
                && r.old_value.is_none()
        })
        .unwrap();
    retire(&pc, &id).await;
    pc.sync().await;
    phone.sync().await;
    edit(&pc, |s| {
        s.llm_registry.channels.push(ordinary(&id, REPLACEMENT))
    })
    .await;
    write_pair(&pc, &id, NEW);
    pc.sync().await;
    phone.sync().await;
    assert_pair(&phone, &id, None);
    assert!(manager_over(&mut phone).undo(&entry.id).await.is_err());
    phone.sync().await;
    pc.sync().await;
    assert_channel(&phone, &id, Some(REPLACEMENT)).await;
    assert_channel(&pc, &id, Some(REPLACEMENT)).await;
    assert_pair(&pc, &id, Some(NEW));
}
