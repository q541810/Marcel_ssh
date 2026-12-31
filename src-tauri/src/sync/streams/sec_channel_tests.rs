//! 只用内存凭据、临时配置与合成机密流测试渠道生命周期。
use super::tests::{catalog, driver};
use super::*;
use crate::sync::secrets::MemorySecrets;

fn channel_time(ms: u64) -> Hlc {
    Hlc {
        ms,
        counter: 0,
        device: "synthetic-peer".into(),
    }
}

fn retirement(slot: &SecretSlot) -> SecretOp {
    SecretOp::Del {
        route: None,
        account: slot.account().into_owned(),
        hlc: channel_time(30),
        channel: Some(ChannelRevision {
            removed_at: channel_time(20),
            active: false,
            previous: Some(channel_time(10)),
        }),
    }
}

#[tokio::test]
async fn changed_endpoint_between_capture_and_upload_discards_only_that_channel() {
    use crate::config::settings::AppSettings;
    use crate::data::JsonStore;
    use crate::llm::registry::ChannelConfig;
    use crate::sync::core::Platform;
    use crate::sync::ledger::Ledger;
    use crate::sync::scopes::SETTINGS_RULES;

    let tmp = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::new());
    let settings = JsonStore::new(tmp.path(), AppSettings::default(), None);
    settings
        .mutate(|s| {
            s.llm_config = None;
            s.llm_registry.channels = vec![ChannelConfig {
                id: "ch1".into(),
                base_url: "https://original.invalid".into(),
                ..Default::default()
            }];
            Ok(())
        })
        .await
        .unwrap();
    let mut d = driver(tmp.path(), secrets.clone());
    let mut ledger = Ledger::fresh();
    ledger.set_identity("devA");
    let doc = serde_json::to_value(settings.snapshot().await).unwrap();
    ledger
        .capture_into("settings", &SETTINGS_RULES, Platform::Desktop, 1, &doc)
        .unwrap();
    ledger.set_applied("settings", true);
    d.set_channel_context(&settings, &ledger);
    for slot in SecretSlot::for_channel("ch1") {
        secrets.set(&slot, "test-channel").unwrap();
    }
    let search = SecretSlot::KeenableSearchApiKey;
    secrets.set(&search, "test-search").unwrap();
    let mut segments = d.capture().await.unwrap();
    assert_eq!(d.pending_ops.len(), 3);
    settings
        .mutate(|s| {
            s.llm_registry.channels[0].base_url = "https://changed.invalid".into();
            Ok(())
        })
        .await
        .unwrap();
    d.defer_unpublished_channels(&[], &mut segments)
        .await
        .unwrap();
    assert_eq!(d.pending_ops.len(), 1);
    let segment: SegmentIn = serde_json::from_slice(&segments[0]).unwrap();
    assert_eq!(segment.ops[0].identity(), search.account());
    assert_eq!(segment.ops.len(), 1);
    d.ack_capture().await.unwrap();
    let baseline = SecretBaseline::load(tmp.path()).unwrap();
    assert!(baseline.knows(&search.account()));
    for slot in SecretSlot::for_channel("ch1") {
        assert!(!baseline.knows(&slot.account()));
        assert_eq!(secrets.get(&slot).unwrap().as_deref(), Some("test-channel"));
    }
}

#[tokio::test]
async fn whole_channel_retirement_is_invisible_to_legacy_slot_deleters() {
    #[derive(Deserialize)]
    struct LegacySegment {
        ops: Vec<serde_json::Value>,
    }
    let tmp = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::new());
    let mut d = driver(tmp.path(), secrets.clone()).with_data_key(DataKey::generate().unwrap());
    let [key, headers] = SecretSlot::for_channel("ch1");
    let legacy = br#"{"format":1,"kind":"secret-ops","ops":[{"op":"set","account":"llm_channel_ch1","value":"old","hlc":{"ms":10,"counter":0,"device":"synthetic-peer"}}]}"#;
    d.apply_segment(legacy).await.unwrap();
    d.land(true).await.unwrap();
    assert_eq!(secrets.get(&key).unwrap().as_deref(), Some("old"));
    let bytes = d
        .encode_one(&[
            retirement(&key),
            retirement(&headers),
            SecretOp::Del {
                route: None,
                account: SecretSlot::WebSearchApiKey.account().into_owned(),
                hlc: channel_time(40),
                channel: None,
            },
        ])
        .unwrap();
    let legacy: LegacySegment = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(legacy.ops.len(), 1);
    assert_eq!(legacy.ops[0]["account"], "web_search_api_key");
    d.apply_segment(&bytes).await.unwrap();
    // 渠道仍在用。即使配置流本轮成功，历史删除也没有直接清空槽位的权限。
    for ready in [false, true] {
        d.land(ready).await.unwrap();
        assert_eq!(secrets.get(&key).unwrap().as_deref(), Some("old"));
    }
}

#[test]
fn newer_channel_generation_beats_late_retirement_and_old_unversioned_values() {
    let tmp = tempfile::tempdir().unwrap();
    let slot = SecretSlot::LlmChannel("ch1".into());
    let account = slot.account().into_owned();
    let renewed = SecretOp::Set {
        route: None,
        account: account.clone(),
        hlc: channel_time(21),
        value: ZeroizingString::new("new"),
        channel: Some(ChannelRevision::active(channel_time(20))),
    };
    for reverse in [false, true] {
        let mut mirror = SecretMirror::load(tmp.path(), None);
        let mut changes = [retirement(&slot), renewed.clone()];
        if reverse {
            changes.reverse();
        }
        for op in &changes {
            mirror.merge(op, &catalog());
        }
        for late in [
            SecretOp::Set {
                route: None,
                account: account.clone(),
                hlc: channel_time(999),
                value: ZeroizingString::new("old"),
                channel: None,
            },
            SecretOp::Del {
                route: None,
                account: account.clone(),
                hlc: channel_time(1000),
                channel: None,
            },
        ] {
            assert!(!mirror.merge(&late, &catalog()));
        }
        assert_eq!(
            mirror.doc.secrets[&account]
                .value
                .as_ref()
                .unwrap()
                .as_str(),
            "new"
        );
        assert_eq!(
            mirror.doc.retired_writes[&account],
            (channel_time(20), channel_time(10))
        );
    }
}

#[test]
fn rebuild_checks_require_both_matching_prior_write_and_unchanged_local_value() {
    use crate::sync::streams::sec_channels::rebuild_checks;
    let tmp = tempfile::tempdir().unwrap();
    let dk = DataKey::generate().unwrap();
    let [key, headers] = SecretSlot::for_channel("ch1");
    let mut mirror = SecretMirror::load(tmp.path(), None);
    mirror.merge(&retirement(&key), &catalog());
    mirror.save(Some(&dk)).unwrap();
    let mut baseline = SecretBaseline::load(tmp.path()).unwrap();
    let pending = BTreeMap::from([("ch1".to_string(), channel_time(20))]);
    let check = |dk| rebuild_checks(&pending, tmp.path(), dk).unwrap();
    for slot in [&key, &headers] {
        baseline.upsert(&slot.account(), "old");
    }
    baseline.save().unwrap();
    assert!(
        !check(Some(&dk))["ch1"](&key, "old"),
        "旧版摘要本身不构成删除依据"
    );
    baseline.confirm_channel(&key.account(), None, &channel_time(10), None);
    baseline.confirm_channel(&headers.account(), None, &channel_time(10), None);
    baseline.save().unwrap();
    assert!(!check(None)["ch1"](&key, "old"), "未开启机密同步");
    let confirmed = check(Some(&dk));
    assert!(confirmed["ch1"](&key, "old"));
    assert!(!confirmed["ch1"](&key, "edited"));
    assert!(
        !confirmed["ch1"](&headers, "old"),
        "只有同一个槽位的明确退役才有效"
    );
    baseline.confirm_channel(&key.account(), None, &channel_time(11), None);
    baseline.save().unwrap();
    assert!(
        !check(Some(&dk))["ch1"](&key, "old"),
        "离线编辑已经发布，不是同一笔写入"
    );
    baseline.confirm_channel(
        &key.account(),
        Some(channel_time(20)),
        &channel_time(10),
        None,
    );
    baseline.save().unwrap();
    assert!(!check(Some(&dk))["ch1"](&key, "old"), "已属于复建后的渠道");
}
