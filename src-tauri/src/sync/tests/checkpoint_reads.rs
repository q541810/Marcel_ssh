use super::*;
use crate::sync::store::StreamName;

#[tokio::test]
async fn checkpoint_prefetch_obeys_backend_limit_and_rechecks_cached_parts_after_failure() {
    let cloud = MemoryStorage::new();
    let clock = new_clock();
    let probe = Arc::new(ProbingBackend::new(cloud.clone(), 3));
    let mut a = Dev::new("A", &cloud, &clock, Platform::Desktop).await;
    let mut b = Dev::new_with_backend("B", probe.clone(), &clock, Platform::Android).await;
    let (_, code) = a.create().await;
    let mut ids = Vec::new();
    for i in 0..4 {
        let id = a.new_chat(&format!("预取 {i}"), 1);
        a.conv()
            .save_message(
                &id,
                "assistant",
                &"x".repeat(130 * 1024),
                "2026-01-01T00:00:00Z",
                None,
                None,
            )
            .unwrap();
        ids.push(id);
    }
    a.enable_conv_tier().await;
    b.join_code(&code).await.unwrap();
    let device = a.status().device_id.unwrap();
    let parts: Vec<_> = cloud
        .paths()
        .into_iter()
        .filter(|p| p.contains("/conv/checkpoint-") && p.contains("/part-"))
        .collect();
    assert_eq!(parts.len(), 4);
    let sizes: Vec<_> = parts
        .iter()
        .map(|p| cloud.peek(p).unwrap().len() as u64)
        .collect();

    // 最后一包长度没变，摘要不符。已经验过的前三包仍然不能写入业务库。
    let original = cloud.peek(&parts[3]).unwrap();
    let mut bad = original.clone();
    bad[0] ^= 1;
    cloud.insert(&parts[3], &bad);
    probe.max_inflight.store(0, Ordering::SeqCst);
    let err = b
        .engine
        .enable_tier("conversation", true, JoinStrategy::Merge)
        .await
        .expect_err("坏包不能通过校验");
    assert!(crate::sync::engine::plain_error(&err).contains("密文摘要"));
    assert_eq!(probe.max_inflight.load(Ordering::SeqCst), 3);
    assert!(ids.iter().all(|id| !b.conv_exists(id)));
    assert!(!b
        .engine
        .ledger
        .st
        .stream(StreamName::Conv)
        .cursors
        .contains_key(&device));

    // 重启前再损坏缓存的第 0 包。第 1、2 包先被复用，进度从它们的实际字节数接着算。
    cloud.insert(&parts[3], &original);
    let cache = DataSourceId::SyncState
        .path(b.dir.path())
        .join("checkpoint-cache");
    let dir = std::fs::read_dir(cache)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::write(dir.join("part-0000.msync"), b"broken").unwrap();
    b.rebuild_engine("1.12.0", Vec::new());
    b.events.statuses.lock().clear();
    cloud.clear_calls();
    b.sync().await;
    let calls = cloud.calls();
    for (i, path) in parts.iter().enumerate() {
        assert_eq!(calls.contains(&format!("get {path}")), i == 0 || i == 3);
    }
    let mut progress = b
        .events
        .statuses
        .lock()
        .iter()
        .filter_map(|s| s.streams.iter().find(|stream| stream.key == "conv"))
        .filter_map(|stream| stream.progress.as_ref())
        .filter(|p| p.label == "正在下载对话快照")
        .map(|p| (p.done, p.bytes_done.unwrap()))
        .collect::<Vec<_>>();
    progress.dedup();
    let cached = sizes[1] + sizes[2];
    assert_eq!(
        progress,
        vec![
            (2, cached),
            (3, cached + sizes[0]),
            (4, sizes.iter().sum::<u64>())
        ]
    );
    for id in ids {
        assert_eq!(b.conv_message_count(&id), 3);
    }
}
