//! 云端优先重开时，续聊不能把离线标题或上次见过的旧标题写回云端。

use super::*;
use crate::sync::storage::StorageError;
use crate::sync::store::StreamName;

async fn close(dev: &mut Dev) {
    dev.engine
        .enable_tier("conversation", false, JoinStrategy::Merge)
        .await
        .unwrap();
}

async fn cloud_only(dev: &mut Dev) {
    dev.engine
        .enable_tier("conversation", true, JoinStrategy::Cloud)
        .await
        .unwrap();
}

async fn shared_chat() -> (Dev, Dev, MemoryStorage, String) {
    let (mut a, mut b, cloud) = paired_and_synced().await;
    a.enable_conv_tier().await;
    let id = a.new_chat("原始标题", 1);
    a.sync().await;
    b.enable_conv_tier().await;
    assert_eq!(b.conv_title(&id).as_deref(), Some("原始标题"));
    (a, b, cloud, id)
}

fn segment(dev: &Dev, seq: u64) -> String {
    format::stream_segment_path(
        &dev.engine.ledger.st.device_id,
        format::RemoteStream::Conv,
        seq,
    )
}

async fn interrupt_cloud_rejoin(b: &mut Dev, cloud: &MemoryStorage, path: &str) {
    assert!(cloud.peek(path).is_some());
    cloud.clear_calls();
    cloud.fail_path(path, StorageError::Network("读取旧对话时断网".into()));
    assert!(b
        .engine
        .enable_tier("conversation", true, JoinStrategy::Cloud)
        .await
        .is_err());
    assert!(cloud.calls().contains(&format!("get {path}")));
    b.rebuild_engine("1.12.0", Vec::new());
}

async fn fail_rename_upload(b: &mut Dev, cloud: &MemoryStorage, id: &str) {
    let next = segment(b, b.engine.ledger.st.stream(StreamName::Conv).seq + 1);
    b.conv()
        .update_conversation_title(id, "未发布的改名")
        .unwrap();
    cloud.fail_put(&next, StorageError::Network("上传改名时断网".into()));
    assert!(b.engine.run_round(RoundKind::Local).await.is_err());
    assert!(cloud.calls().contains(&format!("put {next}")));
    assert!(cloud.peek(&next).is_none());
    assert_eq!(b.conv().sync_pending_count().unwrap(), 1);
}

async fn reply_and_check(a: &mut Dev, b: &mut Dev, id: &str, expected: &str) {
    b.conv()
        .save_message(id, "user", "重开后续聊", "2026-01-02T00:00:00Z", None, None)
        .unwrap();
    // 先触发本机写入的自动上传，下一轮才有机会重新拉取。
    b.engine.run_round(RoundKind::Local).await.unwrap();
    a.sync().await;
    assert_eq!(a.conv_title(id).as_deref(), Some(expected));
    b.sync().await;
    a.sync().await;
    for dev in [a, b] {
        assert_eq!(dev.conv_title(id).as_deref(), Some(expected));
        let messages = dev.conv().load_messages(id).unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[2].content, "重开后续聊");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn reply_before_rejoin_finishes_preserves_the_newer_remote_title() {
    for read_original_first in [false, true] {
        let (mut a, mut b, cloud, id) = shared_chat().await;
        let original = a.engine.ledger.st.stream(StreamName::Conv).seq;
        close(&mut b).await;
        b.conv()
            .update_conversation_title(&id, "B 离线改名")
            .unwrap();
        a.conv()
            .update_conversation_title(&id, "A 的新标题")
            .unwrap();
        a.sync().await;
        let latest = a.engine.ledger.st.stream(StreamName::Conv).seq;
        assert!(latest > original);
        // 同时覆盖原始段没读到、已读到原始段却没读到后续改名两种中断位置。
        let path = segment(
            &a,
            if read_original_first {
                latest
            } else {
                original
            },
        );
        interrupt_cloud_rejoin(&mut b, &cloud, &path).await;
        reply_and_check(&mut a, &mut b, &id, "A 的新标题").await;
    }
}

/// 模拟旧库升级后保留下来的队列，只保留旧版记录的四列，改名也记作普通更新。
/// 业务操作始终走 ConversationDb，这里只构造测试库里的旧版同步元数据。
fn emulate_legacy_change(dev: &Dev, id: &str) {
    let db = rusqlite::Connection::open(DataSourceId::Conversations.path(dev.dir.path())).unwrap();
    let changed = db
        .execute(
            "INSERT OR REPLACE INTO sync_changelog(seq, tbl, row_id, op)
             SELECT seq, tbl, row_id, op FROM sync_changelog
             WHERE tbl='conversations' AND row_id=?1 AND op='u'",
            [id],
        )
        .unwrap();
    assert_eq!(changed, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn legacy_rename_without_previous_clock_or_title_cannot_escape_on_rejoin() {
    let (mut a, mut b, cloud, id) = shared_chat().await;
    close(&mut b).await;
    b.conv()
        .update_conversation_title(&id, "旧版离线改名")
        .unwrap();
    emulate_legacy_change(&b, &id);
    b.rebuild_engine("1.12.0", Vec::new());
    let path = segment(&a, a.engine.ledger.st.stream(StreamName::Conv).seq);
    interrupt_cloud_rejoin(&mut b, &cloud, &path).await;
    reply_and_check(&mut a, &mut b, &id, "原始标题").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_first_rename_after_full_export_recovers_our_published_title() {
    let (mut a, mut b, cloud) = paired_and_synced().await;
    a.enable_conv_tier().await;
    let id = b.new_chat("仅全量上传的标题", 1);
    cloud_only(&mut b).await;
    assert_eq!(b.conv().sync_pending_count().unwrap(), 0);
    close(&mut b).await;
    // 旧记录只经过全量导出，没有后续增量给它写本机行时钟。
    b.enable_conv_tier().await;
    a.sync().await;
    assert_eq!(a.conv_title(&id).as_deref(), Some("仅全量上传的标题"));
    fail_rename_upload(&mut b, &cloud, &id).await;
    close(&mut b).await;
    b.rebuild_engine("1.12.0", Vec::new());
    cloud_only(&mut b).await;
    assert_eq!(b.conv_title(&id), a.conv_title(&id));
    reply_and_check(&mut a, &mut b, &id, "仅全量上传的标题").await;
}
