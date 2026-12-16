use super::*;

#[tokio::test]
async fn batched_segments_still_require_authentication_and_cannot_skip_a_missing_file() {
    let cloud = MemoryStorage::new();
    let clock = new_clock();
    let probe = Arc::new(ProbingBackend::new(cloud.clone(), 4));
    let mut a = Dev::new("A", &cloud, &clock, Platform::Desktop).await;
    let mut b = Dev::new_with_backend("B", probe.clone(), &clock, Platform::Android).await;
    let (_, code) = a.create().await;
    let id = a.new_chat("起点", 1);
    a.enable_conv_tier().await;
    b.join_code(&code).await.unwrap();
    b.enable_conv_tier().await;
    let peer = a.status().device_id.unwrap();
    let (first, last) = seed_conv_segments(&a, &cloud, &id, 32);
    let path = |seq| format::stream_segment_path(&peer, format::RemoteStream::Conv, seq);
    let batch = |start| {
        (start..=last)
            .map(|n| cloud.peek(&path(n)).unwrap())
            .collect::<Vec<_>>()
    };
    let mut parts = batch(first);
    *parts[2].last_mut().unwrap() ^= 1;
    *probe.batch.lock() = Some(parts);
    *probe.swallowed.lock() = Some(path(first + 2));
    cloud.clear_calls();
    b.sync().await;
    assert!(probe.batch.lock().is_none());
    assert_eq!(conv_cursor(&b, &peer).seg, first + 1);
    assert_eq!(b.conv_title(&id), Some(seeded_title(1)));
    assert!(!cloud.calls().contains(&format!("get {}", path(first))));

    // 同长度的坏包不能通过验密。逐文件复核可以恢复时，后续段仍按序落地。
    *probe.swallowed.lock() = None;
    let mut parts = batch(first + 2);
    *parts[0].last_mut().unwrap() ^= 1;
    *probe.batch.lock() = Some(parts);
    cloud.clear_calls();
    b.sync().await;
    assert!(cloud.calls().contains(&format!("get {}", path(first + 2))));
    assert!(!cloud.calls().contains(&format!("get {}", path(last))));
    assert_eq!(conv_cursor(&b, &peer).seg, last);
    assert_eq!(b.conv_title(&id), Some(seeded_title(31)));
}
