//! 自动同步走真实引擎，只用内存云端统计请求和同时在读的数量。

use super::*;
use crate::sync::backends::RemoteUpdates;

#[tokio::test]
async fn pending_images_show_uploading_while_the_blob_is_in_flight() {
    use crate::sync::types::SyncPhase;
    let backend = Arc::new(ProbingBackend::new(MemoryStorage::new(), 4));
    let mut a = Dev::new_with_backend("A", backend.clone(), &new_clock(), Platform::Desktop).await;
    a.create().await;
    a.enable_conv_tier().await;
    let id = a.new_chat("图片进度", 0);
    crate::image_store::init(&std::env::temp_dir().join("marcel-test-images-sync"));
    for (i, kind) in [RoundKind::Local, RoundKind::Full].into_iter().enumerate() {
        let path = crate::image_store::save_image_bytes(&id, "image", i, &[i as u8]).unwrap();
        let images = serde_json::to_string(&[path]).unwrap();
        a.conv()
            .save_message_with_images(
                &id,
                "user",
                "图片",
                "2026-01-02T00:00:00Z",
                None,
                None,
                Some(&images),
            )
            .unwrap();
        let events = a.events.clone();
        events.statuses.lock().clear();
        *backend.on_blob_put.lock() = Some(Box::new(move || {
            let events = events.statuses.lock();
            let current = events.last().expect("传图前必须报告阶段");
            assert_eq!(current.state, SyncState::Syncing);
            assert_eq!(current.activity.unwrap().phase, SyncPhase::Uploading);
        }));
        a.engine.run_round(kind).await.unwrap();
        assert!(backend.on_blob_put.lock().is_none());
        assert_eq!(
            a.events.statuses.lock().last().unwrap().state,
            SyncState::Idle
        );
    }
    crate::image_store::delete_conversation_images(&id);
}

#[tokio::test]
async fn sync_activity_distinguishes_checking_from_a_transfer_and_clears_on_error() {
    let (mut a, mut b, cloud) = paired_and_synced().await;
    // 加入时 A 还会合并 B 的初始配置。先让 B 接收完最后一次合并。
    b.sync().await;
    a.sync().await;
    b.sync().await;
    let phases = || {
        b.events
            .statuses
            .lock()
            .iter()
            .filter_map(|s| {
                let status = serde_json::to_value(s).unwrap();
                if s.state != SyncState::Syncing {
                    assert!(status["activity"].is_null());
                    return None;
                }
                assert!(status["activity"]["startedAtMs"].is_u64());
                Some(status["activity"]["phase"].as_str().unwrap().to_owned())
            })
            .collect::<Vec<_>>()
    };
    b.events.statuses.lock().clear();
    b.engine.run_round(RoundKind::Full).await.unwrap();
    let idle = phases();
    assert_eq!(idle, ["preparing", "checking"]);
    b.events.statuses.lock().clear();
    a.add_conn("new-server", "new", "1.1.1.1", "root").await;
    a.sync().await;
    b.engine.run_round(RoundKind::Full).await.unwrap();
    let changed = phases();
    assert!(changed.iter().any(|p| p == "downloading"));
    assert!(changed.iter().any(|p| p == "applying"));
    b.events.statuses.lock().clear();
    cloud.fail_next_n(
        crate::sync::storage::StorageError::Network("断网".into()),
        3,
    );
    assert!(b.engine.run_round(RoundKind::Full).await.is_err());
    assert!(phases().iter().any(|p| p == "checking"));
    assert_eq!(b.status().state, SyncState::Error);
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_notices_only_wake_enabled_streams_and_stop_with_sync() {
    use crate::sync::store::StreamName;
    let cloud = MemoryStorage::new();
    let clock = new_clock();
    let mut a = Dev::new("A", &cloud, &clock, Platform::Desktop).await;
    let (tx, _) = tokio::sync::watch::channel(RemoteUpdates::default());
    let mut probe = ProbingBackend::new(cloud.clone(), 4);
    probe.updates = Some(tx.clone());
    let b = Dev::new_with_backend("B", Arc::new(probe), &clock, Platform::Android).await;
    let (_, code) = a.create().await;
    let mgr = SyncManager::with_deps(b.deps("1.17.0", vec![]), b.bus.clone(), None);
    let timing = Timing {
        debounce: Duration::from_millis(30),
        periodic: Duration::from_secs(600),
        active: Duration::from_secs(600),
        ..Timing::default()
    };
    tokio::spawn(mgr.take_actor(timing).unwrap());
    mgr.join_code(code, JoinStrategy::Merge).await.unwrap();
    a.add_conn("live", "收到主动通知", "1.1.1.1", "root").await;
    a.sync().await;
    cloud.clear_calls();
    tx.send_modify(|s| {
        s.listening = true;
        s.revisions.insert(StreamName::Conv, 1);
    });
    wait_until("监听就绪", || mgr.status().remote_listening).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(cloud.calls().is_empty(), "关着的档位不触发拉取");
    for i in 1..=100 {
        tx.send_modify(|s| {
            s.revisions.insert(StreamName::Config, i);
        });
    }
    wait_until("定时未到也能收到", || {
        futures::executor::block_on(b.conn("live")).is_some()
    })
    .await;
    tx.send_modify(|s| s.listening = false);
    wait_until("断开后恢复定时检查", || {
        !mgr.status().remote_listening
    })
    .await;
    assert_eq!(
        cloud
            .calls()
            .iter()
            .filter(|c| *c == "list devices")
            .count(),
        1
    );
    assert!(mgr.status().last_error.is_none());
    mgr.sync_now().await.unwrap();
    mgr.disable(false).await.unwrap();
    assert_eq!(tx.receiver_count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn periodic_sync_keeps_working_after_the_watcher_goes_offline() {
    let cloud = MemoryStorage::new();
    let clock = new_clock();
    let mut a = Dev::new("A", &cloud, &clock, Platform::Desktop).await;
    let (tx, _) = tokio::sync::watch::channel(RemoteUpdates::default());
    let mut probe = ProbingBackend::new(cloud.clone(), 4);
    probe.updates = Some(tx.clone());
    let b = Dev::new_with_backend("B", Arc::new(probe), &clock, Platform::Android).await;
    let (_, code) = a.create().await;
    let mgr = SyncManager::with_deps(b.deps("1.17.0", vec![]), b.bus.clone(), None);
    let timing = Timing {
        periodic: Duration::from_millis(150),
        ..Timing::default()
    };
    tokio::spawn(mgr.take_actor(timing).unwrap());
    mgr.join_code(code, JoinStrategy::Merge).await.unwrap();
    tx.send_modify(|s| s.listening = true);
    wait_until("监听就绪", || mgr.status().remote_listening).await;
    tx.send_modify(|s| s.listening = false);
    wait_until("监听断开", || !mgr.status().remote_listening).await;

    // A 没有通知能力。B 也不做任何操作，全靠原来的定时检查。
    a.add_conn("later", "断开后上传", "1.1.1.1", "root").await;
    a.sync().await;
    wait_until("未收到通知仍能拉到之后的改动", || {
        futures::executor::block_on(b.conn("later")).is_some()
    })
    .await;
    assert!(mgr.status().last_error.is_none());
    mgr.disable(false).await.unwrap();
}

#[tokio::test]
async fn targeted_notices_fetch_only_changed_directories_then_full_checks_cover_missed_peers() {
    use crate::sync::store::StreamName::{Config, Conv, Sec};
    let cloud = MemoryStorage::new();
    let clock = new_clock();
    let mut a = Dev::new("A", &cloud, &clock, Platform::Desktop).await;
    let mut c = Dev::new("C", &cloud, &clock, Platform::Desktop).await;
    let (tx, _) = tokio::sync::watch::channel(RemoteUpdates::default());
    let mut probe = ProbingBackend::new(cloud.clone(), 4);
    probe.updates = Some(tx.clone());
    let mut b = Dev::new_with_backend("B", Arc::new(probe), &clock, Platform::Android).await;
    a.add_conn("a", "原始 A", "1.1.1.1", "root").await;
    let (_, code) = a.create().await;
    c.join_code(&code).await.unwrap();
    c.add_conn("c", "原始 C", "2.2.2.2", "root").await;
    c.sync().await;
    b.rebuild_engine_with_secrets();
    b.join_code(&code).await.unwrap();
    b.enable_conv_tier().await;
    b.engine
        .enable_tier("secret", true, JoinStrategy::Merge)
        .await
        .unwrap();
    let aid = a.status().device_id.unwrap();
    let cid = c.status().device_id.unwrap();
    let own = b.status().device_id.unwrap();
    a.edit_conn("a", |c| c.name = "A 改名".into()).await;
    a.sync().await;
    c.edit_conn("c", |c| c.name = "C 改名".into()).await;
    c.sync().await;
    cloud.clear_calls();
    tx.send_modify(|s| {
        s.listening = true;
        s.signal(Config, Some(own.clone()));
    });
    assert!(!b.engine.next_remote_change().await);
    tx.send_modify(|s| s.signal(Config, Some(aid.clone())));
    assert!(b.engine.next_remote_change().await);
    // 本机先上传一轮不能吃掉下一轮的远端通知。
    b.engine.run_round(RoundKind::Local).await.unwrap();
    b.engine.run_round(RoundKind::Remote).await.unwrap();
    let lists = || {
        cloud
            .calls()
            .into_iter()
            .filter(|p| p.starts_with("list "))
            .collect::<Vec<_>>()
    };
    assert_eq!(lists(), vec![format!("list devices/{aid}")]);
    assert_eq!(b.conn("a").await.unwrap().name, "A 改名");
    assert_eq!(b.conn("c").await.unwrap().name, "原始 C");
    cloud.clear_calls();
    b.sync().await;
    assert_eq!(lists().len(), 7);
    assert_eq!(b.conn("c").await.unwrap().name, "C 改名");

    cloud.clear_calls();
    tx.send_modify(|s| s.signal(Conv, Some(aid.clone())));
    assert!(b.engine.next_remote_change().await);
    tx.send_modify(|s| {
        s.signal(Conv, Some(aid.clone()));
        s.signal(Sec, Some(cid.clone()));
    });
    assert!(b.engine.next_remote_change().await);
    b.engine.run_round(RoundKind::Remote).await.unwrap();
    let mut actual = lists();
    actual.sort();
    let mut expected = vec![
        format!("list devices/{aid}/conv"),
        format!("list devices/{cid}/sec"),
    ];
    expected.sort();
    assert_eq!(actual, expected);

    cloud.clear_calls();
    tx.send_modify(|s| {
        s.signal(Config, Some(aid.clone()));
        s.signal(Conv, Some("unknown".into()));
    });
    assert!(b.engine.next_remote_change().await);
    b.engine.run_round(RoundKind::Remote).await.unwrap();
    assert_eq!(lists().len(), 7, "新设备要完整发现，不能直接用通知里的地址");
}

#[tokio::test]
async fn only_a_single_next_segment_notice_can_skip_the_history_listing() {
    use crate::sync::store::StreamName::Conv;
    let cloud = MemoryStorage::new();
    let clock = new_clock();
    let mut a = Dev::new("A", &cloud, &clock, Platform::Desktop).await;
    let (tx, _) = tokio::sync::watch::channel(RemoteUpdates::default());
    let mut probe = ProbingBackend::new(cloud.clone(), 4);
    probe.updates = Some(tx.clone());
    let mut b = Dev::new_with_backend("B", Arc::new(probe), &clock, Platform::Android).await;
    let (_, code) = a.create().await;
    let id = a.new_chat("起始标题", 1);
    a.enable_conv_tier().await;
    b.join_code(&code).await.unwrap();
    b.enable_conv_tier().await;
    let peer = a.status().device_id.unwrap();
    let start = conv_cursor(&b, &peer).seg;
    let path = |n| format::stream_segment_path(&peer, format::RemoteStream::Conv, start + n);
    let hint = |n| {
        let size = cloud.peek(&path(n)).map_or(0, |bytes| bytes.len() as u64);
        tx.send_modify(|s| s.notify(Conv, Some(peer.clone()), Some((start + n, size))));
    };
    let listed = || cloud.calls().contains(&format!("list devices/{peer}/conv"));

    seed_conv_segment(&a, &cloud, &id, start + 1, 1);
    cloud.clear_calls();
    hint(1);
    assert!(b.engine.next_remote_change().await);
    b.engine.run_round(RoundKind::Remote).await.unwrap();
    assert_eq!(b.conv_title(&id), Some(seeded_title(1)));
    assert_eq!(cloud.calls(), vec![format!("get {}", path(1))]);

    // 只有通知、文件还读不到时不得记账。
    hint(2);
    assert!(b.engine.next_remote_change().await);
    b.engine.run_round(RoundKind::Remote).await.unwrap();
    assert_eq!(conv_cursor(&b, &peer).seg, start + 1);

    for n in 2..=5 {
        seed_conv_segment(&a, &cloud, &id, start + n, n);
    }
    cloud.clear_calls();
    hint(3);
    assert!(b.engine.next_remote_change().await);
    b.engine.run_round(RoundKind::Remote).await.unwrap();
    assert!(listed(), "序号跳跃要重新列目录");
    assert!(cloud.calls().contains(&format!("get {}", path(2))));
    assert_eq!(b.conv_title(&id), Some(seeded_title(5)));

    // watch 合并掉的早一条可能包含其它改动，不能只相信最后一条。
    cloud.clear_calls();
    tx.send_modify(|s| s.signal(Conv, Some(peer.clone())));
    hint(6);
    assert!(b.engine.next_remote_change().await);
    b.engine.run_round(RoundKind::Remote).await.unwrap();
    assert!(listed());
    cloud.clear_calls();
    hint(6);
    assert!(b.engine.next_remote_change().await);
    hint(6);
    assert!(b.engine.next_remote_change().await);
    b.engine.run_round(RoundKind::Remote).await.unwrap();
    assert!(listed(), "防抖窗口内重复通知也应走目录");
    cloud.clear_calls();
    b.sync().await;
    assert!(listed(), "定时完整检查不走捷径");
}

#[tokio::test]
async fn one_peer_three_tiers_share_discovery_and_list_in_parallel() {
    let cloud = MemoryStorage::new();
    let clock = new_clock();
    let probe = Arc::new(ProbingBackend::new(cloud.clone(), 4));
    let mut a = Dev::new("A", &cloud, &clock, Platform::Desktop).await;
    let mut b = Dev::new_with_backend("B", probe.clone(), &clock, Platform::Android).await;
    a.add_conn("c1", "服务器", "1.1.1.1", "root").await;
    let (_, code) = a.create().await;
    b.rebuild_engine_with_secrets();
    b.join_code(&code).await.unwrap();
    b.enable_conv_tier().await;
    b.engine
        .enable_tier("secret", true, JoinStrategy::Merge)
        .await
        .unwrap();

    // A 只开配置，不根据旧文件头的档位猜测它以后还会不会开别的档。
    cloud.clear_calls();
    probe.max_lists.store(0, Ordering::SeqCst);
    b.sync().await;
    let calls = cloud.calls();
    let peak = probe.max_lists.load(Ordering::SeqCst);
    assert_eq!(calls.len(), 4, "列目录峰值 {peak}，请求 {calls:?}");
    assert_eq!(peak, 3);
    assert_eq!(calls.iter().filter(|c| *c == "list devices").count(), 1);
    assert!(calls.iter().all(|c| c.starts_with("list ")));

    // 下一轮必须重新发现设备。
    let mut c = Dev::new("C", &cloud, &clock, Platform::Desktop).await;
    c.join_code(&code).await.unwrap();
    c.add_conn("c2", "新设备", "2.2.2.2", "root").await;
    c.sync().await;
    probe.max_lists.store(0, Ordering::SeqCst);
    b.sync().await;
    assert_eq!(probe.max_lists.load(Ordering::SeqCst), probe.parallel);
    assert!(b.conn("c2").await.is_some());
}

#[tokio::test]
async fn parallel_config_reads_stop_at_the_first_unreadable_segment() {
    let cloud = MemoryStorage::new();
    let clock = new_clock();
    let probe = Arc::new(ProbingBackend::new(cloud.clone(), 3));
    let mut a = Dev::new("A", &cloud, &clock, Platform::Desktop).await;
    let mut b = Dev::new_with_backend("B", probe.clone(), &clock, Platform::Desktop).await;
    let (_, code) = a.create().await;
    b.join_code(&code).await.unwrap();
    let peer = "ffffffffffffffffffffffffffffffff";
    // 旧文件头没有 tiers。上传失败留下的序号空洞合法，列出来却读不到的文件不能跳过。
    for seq in [2, 4, 5, 6, 7, 8] {
        write_foreign_segment(&cloud, &a.secrets, peer, seq, 1, json!([]));
    }
    let fourth = format::file_path(peer, FileKind::Segment, 4);
    *probe.swallowed.lock() = Some(fourth);
    b.sync().await;
    assert_eq!(b.engine.ledger.cursor(peer).seg, 2);
    *probe.swallowed.lock() = None;
    write_foreign_segment(&cloud, &a.secrets, peer, 4, 2, json!([]));
    b.sync().await;
    assert_eq!(b.status().state, SyncState::NeedsUpgrade);
    assert_eq!(b.engine.ledger.cursor(peer).seg, 2);

    write_foreign_segment(&cloud, &a.secrets, peer, 4, 1, json!([]));
    b.rebuild_engine("1.17.0", Vec::new());
    probe.max_inflight.store(0, Ordering::SeqCst);
    b.sync().await;
    assert_eq!(b.engine.ledger.cursor(peer).seg, 8);
    assert_eq!(probe.max_inflight.load(Ordering::SeqCst), probe.parallel);
}

#[tokio::test(flavor = "multi_thread")]
async fn local_upload_schedules_a_pull_without_a_manual_refresh() {
    let (mut a, mut b, cloud) = paired_and_synced().await;
    // 先把 B 加入时的待传队列清空，否则首次 sync_now 本身就会安排提前复查。
    b.sync().await;
    a.sync().await;
    let mgr = SyncManager::with_deps(b.deps("1.12.0", vec![]), b.bus.clone(), None);
    let timing = Timing {
        debounce: Duration::from_millis(20),
        active: Duration::from_millis(80),
        periodic: Duration::from_secs(600),
        ..Timing::default()
    };
    tokio::spawn(mgr.take_actor(timing).unwrap());
    cloud.clear_calls();
    mgr.sync_now().await.unwrap();
    assert!(cloud.calls().iter().all(|c| c.starts_with("list ")));
    a.edit_conn("c1", |c| c.name = "另一台刚改的".into()).await;
    a.sync().await;
    // 本机不同字段也在改。只等调度器，周期计时远比本用例的超时长。
    b.edit_conn("c2", |c| c.name = "本机修改".into()).await;
    wait_until("上传后主动检查另一台的改动", || {
        futures::executor::block_on(b.conn("c1")).unwrap().name == "另一台刚改的"
    })
    .await;
    a.sync().await;
    assert_eq!(a.conn("c2").await.unwrap().name, "本机修改");
}

#[tokio::test]
async fn transient_discovery_failure_does_not_block_other_streams() {
    let (mut a, mut b, cloud) = paired_and_synced().await;
    a.enable_conv_tier().await;
    b.enable_conv_tier().await;
    let id = a.new_chat("配置流失败时也能收到", 1);
    a.sync().await;
    b.sync().await;
    a.conv().update_conversation_title(&id, "新标题").unwrap();
    a.edit_conn("c1", |c| c.name = "重试后收到".into()).await;
    a.sync().await;
    cloud.clear_calls();
    cloud.fail_next(crate::sync::storage::StorageError::Network(
        "暂时离线".into(),
    ));
    assert!(b.sync_err().await.contains("暂时离线"));
    assert_eq!(b.conv_title(&id).as_deref(), Some("新标题"));
    assert_ne!(b.conn("c1").await.unwrap().name, "重试后收到");
    b.sync().await;
    assert_eq!(b.conn("c1").await.unwrap().name, "重试后收到");
}

#[tokio::test]
async fn legacy_snapshot_only_peer_resumes_from_its_persisted_cursor() {
    use crate::sync::store::StreamName;
    use crate::sync::streams::{seal_stream_file, StreamFileKind};

    let (mut a, mut b, cloud) = paired_and_synced().await;
    let id = a.new_chat("旧快照", 1);
    a.enable_conv_tier().await;
    let device = a.status().device_id.unwrap();
    let prefix = StreamName::Conv.remote_dir(&device);
    // 保留一包真实的加密对话数据，只发布旧版 snap 目录和 index，没有增量段。
    let part_path = cloud
        .paths()
        .into_iter()
        .find(|p| p.starts_with(&prefix) && p.ends_with("/part-0000.msync"))
        .unwrap();
    let part = cloud.peek(&part_path).unwrap();
    let seq = format::parse_device_rel_path(&part_path).unwrap().seq;
    cloud.delete(&prefix).await.unwrap();
    let legacy = format::snapshot_dir(&device, format::RemoteStream::Conv, seq);
    let index = json!({
        "format": 1, "kind": "conv-index", "device": device, "seq": seq,
        "conversations": [{"id": id, "parts": [0], "db": "conversations"}],
        "parts": [{"index": 0, "db": "conversations"}],
    });
    let dk = crypto::DataKey::from_b64(&a.secrets.get(&SecretSlot::SyncDataKey).unwrap().unwrap())
        .unwrap();
    let sealed = seal_stream_file(
        &dk,
        StreamName::Conv,
        StreamFileKind::SnapshotIndex,
        &device,
        seq,
        None,
        &serde_json::to_vec(&index).unwrap(),
    )
    .unwrap();
    cloud.insert(&format!("{legacy}/index.msync"), &sealed);
    cloud.insert(&format!("{legacy}/part-0000.msync"), &part);
    b.enable_conv_tier().await;
    assert_eq!(b.conv_message_count(&id), 2);
    assert_eq!(conv_cursor(&b, &device).snap, seq);
    b.rebuild_engine("1.17.0", vec![]);
    cloud.clear_calls();
    b.sync().await;
    assert_eq!(conv_cursor(&b, &device).seg, seq);
    assert!(!cloud
        .calls()
        .iter()
        .any(|s| s.starts_with("get ") && s.contains("/snap-")));
    seed_conv_segment(&a, &cloud, &id, seq + 1, 5);
    b.sync().await;
    assert_eq!(b.conv_title(&id), Some(seeded_title(5)));
}

#[tokio::test]
async fn conversation_segment_pauses_on_new_format_and_retries_old_layout_in_order() {
    use crate::sync::store::StreamName;
    use crate::sync::streams::{seal_stream_file, StreamFileKind};

    let (mut a, mut b, cloud) = paired_and_synced().await;
    let id = a.new_chat("原始标题", 1);
    a.enable_conv_tier().await;
    b.enable_conv_tier().await;
    let peer = a.status().device_id.unwrap();
    let first = conv_cursor(&b, &peer).seg + 1;
    let dk = crypto::DataKey::from_b64(&a.secrets.get(&SecretSlot::SyncDataKey).unwrap().unwrap())
        .unwrap();
    let replace_first = |plain: &[u8]| {
        let sealed = seal_stream_file(
            &dk,
            StreamName::Conv,
            StreamFileKind::Segment,
            &peer,
            first,
            None,
            plain,
        )
        .unwrap();
        let path = format::stream_segment_path(&peer, format::RemoteStream::Conv, first);
        cloud.insert(&path, &sealed);
    };
    // 后一段虽然已预取到，也不能越过前面的未来格式、损坏文件或错误的类型。
    seed_conv_segment(&a, &cloud, &id, first + 1, 2);
    replace_first(br#"{"ops":{"future":true},"format":4294967297}"#);
    b.sync().await;
    assert_eq!(b.status().state, SyncState::NeedsUpgrade);
    assert!(b.status().last_error.is_none());
    assert_eq!(conv_cursor(&b, &peer).seg, first - 1);

    for (plain, reason) in [
        (br#"{"ops":[]}"#.as_slice(), "缺少 format"),
        (br#"{"format":1,"ops":[],"kind":"other"}"#, "类型不对"),
    ] {
        replace_first(plain);
        assert!(b.sync_err().await.contains(reason));
        assert_eq!(conv_cursor(&b, &peer).seg, first - 1);
        assert_eq!(b.conv_title(&id).as_deref(), Some("原始标题"));
    }
    replace_first(br#"{"ops":[],"format":1}"#);
    b.sync().await;
    assert_eq!(b.status().state, SyncState::Idle);
    assert_eq!(conv_cursor(&b, &peer).seg, first + 1);
    assert_eq!(b.conv_title(&id), Some(seeded_title(2)));
}
