//! 渠道地址和凭据走两条流。接收端不能把新凭据提前交给旧地址。

use super::*;
use crate::sync::backends::RemoteUpdates;
use crate::sync::storage::StorageError;
use crate::sync::store::StreamName;

const OLD_URL: &str = "https://old.invalid";
const NEW_URL: &str = "https://new.invalid";

async fn channel_pair() -> (Dev, Dev, Arc<ProbingBackend>) {
    let cloud = MemoryStorage::new();
    let clock = new_clock();
    let mut a = Dev::new("A", &cloud, &clock, Platform::Desktop).await;
    let mut probe = ProbingBackend::new(cloud, 4);
    probe.updates = Some(tokio::sync::watch::channel(RemoteUpdates::default()).0);
    let probe = Arc::new(probe);
    let mut b = Dev::new_with_backend("B", probe.clone(), &clock, Platform::Desktop).await;
    // 与私钥双设备用例一致，在创建 / 加入前安装机密驱动，复现正式工厂的设备标识。
    a.rebuild_engine_with_secrets();
    b.rebuild_engine_with_secrets();
    a.settings
        .mutate(|s| {
            s.llm_registry.channels.push(
                serde_json::from_value(json!({
                    "id": uuid::Uuid::new_v4().to_string(), "name": "test", "baseUrl": OLD_URL
                }))
                .unwrap(),
            );
            Ok(())
        })
        .await
        .unwrap();
    let (_, code) = a.create().await;
    b.join_code(&code).await.unwrap();
    set_credentials(&a, "old-key", "old-headers").await;
    enable_secrets(&mut a).await;
    (a, b, probe)
}

async fn enable_secrets(dev: &mut Dev) {
    dev.engine
        .enable_tier("secret", true, JoinStrategy::Merge)
        .await
        .unwrap();
}

async fn set_credentials(dev: &Dev, key: &str, headers: &str) {
    let id = dev.settings.read().await.llm_registry.channels[0]
        .id
        .clone();
    dev.secrets
        .set(&SecretSlot::LlmChannel(id.clone()), key)
        .unwrap();
    dev.secrets
        .set(&SecretSlot::LlmChannelHeaders(id), headers)
        .unwrap();
}

async fn edit_endpoint(a: &Dev) {
    a.settings
        .mutate(|s| {
            s.llm_registry.channels[0].base_url = NEW_URL.into();
            Ok(())
        })
        .await
        .unwrap();
    set_credentials(a, "new-key", "new-headers").await;
}

async fn switch_endpoint(a: &mut Dev) -> String {
    edit_endpoint(a).await;
    a.sync().await;
    let state = &a.engine.ledger.st;
    format::file_path(&state.device_id, FileKind::Segment, state.seq)
}

async fn assert_channel(dev: &Dev, url: &str, key: &str, headers: Option<&str>) {
    let settings = dev.settings.read().await;
    let channel = &settings.llm_registry.channels[0];
    assert_eq!(channel.base_url, url);
    let api = SecretSlot::LlmChannel(channel.id.clone());
    let custom = SecretSlot::LlmChannelHeaders(channel.id.clone());
    assert_eq!(dev.secrets.get(&api).unwrap().as_deref(), Some(key));
    assert_eq!(dev.secrets.get(&custom).unwrap().as_deref(), headers);
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_config_pull_defers_channel_updates_but_not_private_keys_or_search() {
    let (mut a, mut b, probe) = channel_pair().await;
    enable_secrets(&mut b).await;
    let search = SecretSlot::KeenableSearchApiKey;
    a.secrets.set(&search, "search").unwrap();
    let pem = crate::ssh::key_store::tests_support::sample_key(None);
    let key = a.dir_key_store.import_text(&pem, "跳板机", None).unwrap();
    let path = switch_endpoint(&mut a).await;
    probe
        .inner
        .fail_path(&path, StorageError::Network("断网".into()));
    b.sync_err().await;
    assert_channel(&b, OLD_URL, "old-key", Some("old-headers")).await;
    assert_eq!(b.secrets.get(&search).unwrap().as_deref(), Some("search"));
    assert!(b.dir_key_store.has(&key.id));

    b.rebuild_engine_with_secrets();
    probe.inner.clear_calls();
    b.sync().await;
    assert_channel(&b, NEW_URL, "new-key", Some("new-headers")).await;
    assert!(!probe.inner.calls().iter().any(|c| c.contains("/sec/")));
}

#[tokio::test(flavor = "multi_thread")]
async fn incomplete_config_pull_defers_values_and_still_applies_channel_deletes() {
    let (mut a, mut b, probe) = channel_pair().await;
    enable_secrets(&mut b).await;
    let path = switch_endpoint(&mut a).await;
    let bytes = probe.inner.peek(&path).unwrap();
    *probe.swallowed.lock() = Some(path.clone());
    b.sync().await; // 列出了段，读取时却已消失。保留原有的静默重试语义。
    assert_channel(&b, OLD_URL, "old-key", Some("old-headers")).await;

    let id = a.settings.read().await.llm_registry.channels[0].id.clone();
    crate::config::channel_credentials::clear_simulated_slot(
        &a.settings,
        a.secrets.clone(),
        SecretSlot::LlmChannelHeaders(id),
    )
    .await;
    a.sync().await;
    *probe.swallowed.lock() = None;
    probe.inner.insert(&path, b"broken");
    b.sync_err().await;
    assert_channel(&b, OLD_URL, "old-key", None).await;

    let state = &a.engine.ledger.st;
    write_foreign_segment(
        &probe.inner,
        &a.secrets,
        &state.device_id,
        state.seq,
        2,
        json!([]),
    );
    b.sync().await;
    assert_eq!(b.status().state, SyncState::NeedsUpgrade);
    assert_channel(&b, OLD_URL, "old-key", None).await;
    probe.inner.insert(&path, &bytes);
    b.sync().await;
    assert_channel(&b, NEW_URL, "new-key", None).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_secret_segment_holds_only_the_endpoint_change_and_retries() {
    let (mut a, mut b, probe) = channel_pair().await;
    enable_secrets(&mut b).await;
    a.settings
        .mutate(|s| {
            s.font_size = 23;
            Ok(())
        })
        .await
        .unwrap();
    switch_endpoint(&mut a).await;
    let state = &a.engine.ledger.st;
    *probe.swallowed.lock() = Some(format::stream_segment_path(
        &state.device_id,
        format::RemoteStream::Sec,
        state.stream(StreamName::Sec).seq,
    ));
    b.sync().await;
    assert_eq!(b.font_size().await, 23);
    assert_channel(&b, OLD_URL, "old-key", Some("old-headers")).await;
    assert!(b.engine.ledger.needs_apply("settings"));
    *probe.swallowed.lock() = None;
    b.sync().await;
    assert_channel(&b, NEW_URL, "new-key", Some("new-headers")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_settings_during_initial_merge_never_upload_the_old_channel_values() {
    let (mut a, mut b, _) = channel_pair().await;
    set_credentials(&b, "local-key", "local-headers").await;
    switch_endpoint(&mut a).await;
    // 同 JsonStore 的写入失败测试，在临时配置目录用同名目录挡住原子替换。
    let settings = b.settings.path().to_owned();
    std::fs::remove_file(&settings).unwrap();
    std::fs::create_dir(&settings).unwrap();
    assert!(b
        .engine
        .enable_tier("secret", true, JoinStrategy::Merge)
        .await
        .is_err());
    assert!(b.engine.ledger.needs_apply("settings"));
    assert_channel(&b, OLD_URL, "local-key", Some("local-headers")).await;
    a.sync().await;
    assert_channel(&a, NEW_URL, "new-key", Some("new-headers")).await;
    std::fs::remove_dir(&settings).unwrap();
    b.rebuild_engine_with_secrets();
    b.sync().await;
    assert_channel(&b, NEW_URL, "new-key", Some("new-headers")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn targeted_notices_check_channel_settings_and_credentials_together() {
    for notice in [StreamName::Config, StreamName::Sec] {
        let (mut a, mut b, probe) = channel_pair().await;
        enable_secrets(&mut b).await;
        b.enable_conv_tier().await;
        let path = switch_endpoint(&mut a).await;
        probe.inner.clear_calls();
        probe.updates.as_ref().unwrap().send_modify(|s| {
            s.signal(notice, Some(a.engine.ledger.st.device_id.clone()));
        });
        assert!(b.engine.next_remote_change().await);
        b.engine.run_round(RoundKind::Remote).await.unwrap();
        assert_channel(&b, NEW_URL, "new-key", Some("new-headers")).await;
        let calls = probe.inner.calls();
        assert!(calls.iter().any(|c| c.contains("/sec/")));
        assert!(calls.iter().any(|c| c.contains(&path)));
        assert!(!calls
            .iter()
            .any(|c| c.starts_with("list ") && c.ends_with("/conv")));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_endpoint_upload_holds_its_credentials_but_still_publishes_search() {
    let (mut a, mut b, probe) = channel_pair().await;
    enable_secrets(&mut b).await;
    a.sync().await;
    edit_endpoint(&a).await;
    let search = SecretSlot::KeenableSearchApiKey;
    a.secrets.set(&search, "search").unwrap();
    probe
        .inner
        .fail_next(StorageError::Network("地址上传失败".into()));
    a.sync_err().await;
    assert!(!a.engine.ledger.outbox.is_empty());
    b.sync().await;
    assert_channel(&b, OLD_URL, "old-key", Some("old-headers")).await;
    assert_eq!(b.secrets.get(&search).unwrap().as_deref(), Some("search"));
    a.rebuild_engine_with_secrets();
    a.sync().await;
    b.sync().await;
    assert_channel(&b, NEW_URL, "new-key", Some("new-headers")).await;
}
