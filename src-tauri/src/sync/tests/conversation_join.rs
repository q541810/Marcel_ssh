//! 走打开 / 关闭档位的真实入口，两台设备共享内存存储，各自的对话库和账本独立。

use super::*;
use crate::sync::storage::StorageError;
use crate::sync::store::{ConvUpload, StreamName};

async fn cloud_only(dev: &mut Dev) {
    dev.engine
        .enable_tier("conversation", true, JoinStrategy::Cloud)
        .await
        .unwrap();
}

async fn close(dev: &mut Dev) {
    dev.engine
        .enable_tier("conversation", false, JoinStrategy::Merge)
        .await
        .unwrap();
}

fn pending(dev: &Dev) -> Option<ConvUpload> {
    dev.engine.ledger.st.stream(StreamName::Conv).conv_upload
}

async fn private_history() -> (Dev, Dev, MemoryStorage, String) {
    let (mut a, mut b, cloud) = paired_and_synced().await;
    a.enable_conv_tier().await;
    let id = b.new_chat("旧对话", 3);
    cloud_only(&mut b).await;
    a.sync().await;
    assert!(!a.conv_exists(&id));
    assert_eq!(b.conv().sync_pending_count().unwrap(), 0);
    close(&mut b).await;
    cloud.clear_calls();
    (a, b, cloud, id)
}

async fn interrupted_upload() -> (Dev, Dev, MemoryStorage, String) {
    let (a, mut b, cloud, id) = private_history().await;
    cloud.fail_next(StorageError::Network("上传时断网".into()));
    assert!(b
        .engine
        .enable_tier("conversation", true, JoinStrategy::Merge)
        .await
        .is_err());
    assert!(cloud
        .calls()
        .iter()
        .any(|call| call.starts_with("put ") && call.contains("/conv/seg-")));
    assert_eq!(pending(&b), Some(ConvUpload::Segments));
    assert!(b.status().pending_count > 0);
    assert!(b.conv_exists(&id));
    (a, b, cloud, id)
}

#[tokio::test(flavor = "multi_thread")]
async fn clicking_enable_again_retries_the_failed_full_upload_once() {
    let (mut a, mut b, cloud, id) = interrupted_upload().await;
    b.enable_conv_tier().await;
    a.sync().await;
    assert_eq!(a.conv_message_count(&id), 6);
    assert_eq!(pending(&b), None);
    let uploaded = cloud.paths();
    b.enable_conv_tier().await;
    b.sync().await;
    assert_eq!(cloud.paths(), uploaded);
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_replays_history_and_keeps_new_incremental_edits() {
    let (mut a, mut b, _cloud, id) = interrupted_upload().await;
    b.rebuild_engine("1.12.0", Vec::new());
    let fresh = b.new_chat("断网后新建", 1);
    b.engine.run_round(RoundKind::Local).await.unwrap();
    a.sync().await;
    assert_eq!(a.conv_message_count(&id), 6);
    assert_eq!(a.conv_message_count(&fresh), 2);
    assert_eq!(pending(&b), None);
    b.conv().delete_conversation_cascade(&id).unwrap();
    b.sync().await;
    a.sync().await;
    assert!(!a.conv_exists(&id));
    assert_eq!(a.conv_message_count(&fresh), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn losing_the_second_segment_recovers_both_databases_without_duplicate_messages() {
    let (mut a, mut b, cloud) = paired_and_synced().await;
    a.enable_conv_tier().await;
    let id = b.new_chat("先发对话", 2);
    let ctx = crate::memory::model::BatchContext::new(crate::memory::model::Source::User, None);
    let memory = b
        .memory_store
        .apply(&ctx, &[new_memory("第二段", "原有的记忆")])
        .unwrap()
        .remove(0)
        .memory_id;
    cloud_only(&mut b).await;
    a.sync().await;
    close(&mut b).await;
    let second =
        format::stream_segment_path(&b.engine.ledger.st.device_id, format::RemoteStream::Conv, 2);
    cloud.fail_put(&second, StorageError::Network("第二段失败".into()));
    assert!(b
        .engine
        .enable_tier("conversation", true, JoinStrategy::Merge)
        .await
        .is_err());
    a.sync().await;
    assert_eq!(a.conv_message_count(&id), 4);
    assert!(a.memory_store.get(&memory).unwrap().is_none());
    b.rebuild_engine("1.12.0", Vec::new());
    b.sync().await;
    a.sync().await;
    assert_eq!(a.conv_message_count(&id), 4);
    assert_eq!(
        a.memory_store.get(&memory).unwrap().unwrap().content,
        "原有的记忆"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_upload_cannot_ack_a_previously_failed_deletion() {
    let (mut a, mut b, cloud) = paired_and_synced().await;
    a.enable_conv_tier().await;
    b.enable_conv_tier().await;
    let deleted = b.new_chat("删除没传上去", 1);
    let kept = b.new_chat("留着", 1);
    b.sync().await;
    a.sync().await;
    b.conv().delete_conversation_cascade(&deleted).unwrap();
    cloud.fail_next(StorageError::Network("删除断网".into()));
    assert!(b.engine.run_round(RoundKind::Local).await.is_err());
    close(&mut b).await;
    b.enable_conv_tier().await;
    a.sync().await;
    assert!(!a.conv_exists(&deleted));
    assert_eq!(a.conv_message_count(&kept), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn interrupted_checkpoint_retries_without_publishing_the_segments_again() {
    let (mut a, mut b, cloud, id) = private_history().await;
    let device = &b.engine.ledger.st.device_id;
    let manifest = format!(
        "{}/manifest.msync",
        format::committed_snapshot_dir(device, 1)
    );
    cloud.fail_put(&manifest, StorageError::Network("检查点阶段断网".into()));
    assert!(b
        .engine
        .enable_tier("conversation", true, JoinStrategy::Merge)
        .await
        .is_err());
    assert_eq!(pending(&b), Some(ConvUpload::Checkpoint));
    cloud.clear_calls();
    b.rebuild_engine("1.12.0", Vec::new());
    b.sync().await;
    a.sync().await;
    assert!(cloud.peek(&manifest).is_some());
    assert!(!cloud
        .calls()
        .iter()
        .any(|c| c.starts_with("put ") && c.contains("/conv/seg-")));
    assert_eq!(a.conv_message_count(&id), 6);
}

#[tokio::test(flavor = "multi_thread")]
async fn abandoning_a_half_checkpoint_does_not_block_new_peers_or_publish_private_history() {
    for close_first in [false, true] {
        let (mut a, mut b, cloud) = paired_and_synced().await;
        let original = b.new_chat("已发出段", 2);
        let device = b.engine.ledger.st.device_id.clone();
        let dir = format::committed_snapshot_dir(&device, 1);
        let manifest = format!("{dir}/manifest.msync");
        let part = format!("{dir}/part-0000.msync");
        cloud.fail_put(&manifest, StorageError::Network("清单写入中断".into()));
        assert!(b
            .engine
            .enable_tier("conversation", true, JoinStrategy::Merge)
            .await
            .is_err());
        assert!(cloud.peek(&part).is_some() && cloud.peek(&manifest).is_none());
        assert!(a
            .engine
            .enable_tier("conversation", true, JoinStrategy::Cloud)
            .await
            .is_err());
        assert!(!a.conv_exists(&original), "检查点未提交，接收方不能跳过它");
        if close_first {
            close(&mut b).await;
            b.rebuild_engine("1.12.0", Vec::new());
        }
        let private = b.new_chat("改选云端前新建", 1);
        cloud_only(&mut b).await;
        assert!(cloud.peek(&part).is_none() && cloud.peek(&manifest).is_none());
        let fresh = b.new_chat("重开后新建", 1);
        b.sync().await;
        a.sync().await;
        assert_eq!(a.conv_message_count(&original), 4, "已经发布的增量仍可读取");
        assert_eq!(a.conv_message_count(&fresh), 2);
        assert!(b.conv_exists(&private) && !a.conv_exists(&private));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_with_an_empty_checkpoint_retries_cleanup_after_the_network_returns() {
    let (_a, mut b, cloud, _id) = private_history().await;
    let dir = format::committed_snapshot_dir(&b.engine.ledger.st.device_id, 1);
    let part = format!("{dir}/part-0000.msync");
    cloud.fail_put(&part, StorageError::Network("首包中断".into()));
    assert!(b
        .engine
        .enable_tier("conversation", true, JoinStrategy::Merge)
        .await
        .is_err());
    // 内存后端用隐藏文件保留目录。列目录的结果与 SFTP 只剩空目录时一样。
    let hidden = format!("{dir}/.part.tmp");
    cloud.insert(&hidden, b"partial");
    assert!(cloud.list(&dir).await.unwrap().is_empty());
    cloud.fail_next(StorageError::Network("关闭时仍然断网".into()));
    close(&mut b).await;
    assert!(!b.status().tiers.conversation);
    assert!(cloud.peek(&hidden).is_some());
    b.rebuild_engine("1.12.0", Vec::new());
    b.sync().await;
    assert!(cloud.peek(&hidden).is_none());
    assert!(!b.status().tiers.conversation);
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_the_only_conversation_before_retry_drops_the_half_checkpoint() {
    let (mut a, mut b, cloud, id) = private_history().await;
    let dir = format::committed_snapshot_dir(&b.engine.ledger.st.device_id, 1);
    let manifest = format!("{dir}/manifest.msync");
    let part = format!("{dir}/part-0000.msync");
    cloud.fail_put(&manifest, StorageError::Network("清单写入失败".into()));
    assert!(b
        .engine
        .enable_tier("conversation", true, JoinStrategy::Merge)
        .await
        .is_err());
    assert!(cloud.peek(&part).is_some());
    b.conv().delete_conversation_cascade(&id).unwrap();
    b.rebuild_engine("1.12.0", Vec::new());
    b.sync().await;
    a.sync().await;
    assert!(!a.conv_exists(&id));
    assert!(cloud.peek(&part).is_none() && cloud.peek(&manifest).is_none());
    assert_eq!(pending(&b), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_after_a_lost_confirmation_preserves_a_published_checkpoint() {
    let (_a, mut b, cloud, _id) = private_history().await;
    let dir = format::committed_snapshot_dir(&b.engine.ledger.st.device_id, 1);
    let manifest = format!("{dir}/manifest.msync");
    let part = format!("{dir}/part-0000.msync");
    cloud.fail_put(&manifest, StorageError::Network("清单确认丢失".into()));
    assert!(b
        .engine
        .enable_tier("conversation", true, JoinStrategy::Merge)
        .await
        .is_err());
    cloud.insert(&manifest, b"committed");
    let before = cloud.peek(&part).unwrap();
    close(&mut b).await;
    assert_eq!(cloud.peek(&part).unwrap(), before);
    assert_eq!(cloud.peek(&manifest).unwrap(), b"committed");
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_or_switching_to_cloud_cancels_the_old_upload() {
    for close_first in [true, false] {
        let (mut a, mut b, cloud, id) = interrupted_upload().await;
        if close_first {
            close(&mut b).await;
            b.rebuild_engine("1.12.0", Vec::new());
            b.sync().await;
            assert_eq!(pending(&b), None);
        }
        cloud_only(&mut b).await;
        b.rebuild_engine("1.12.0", Vec::new());
        b.sync().await;
        a.sync().await;
        assert_eq!(pending(&b), None);
        assert!(b.conv_exists(&id) && !a.conv_exists(&id));
        assert!(!cloud.paths().iter().any(|p| p.contains("/conv/")));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_rejoin_restores_an_unchanged_remote_title_and_keeps_private_history() {
    let (mut a, mut b, cloud) = paired_and_synced().await;
    let id = a.new_chat("云端标题", 2);
    let deleted = a.new_chat("云端将删除", 1);
    a.enable_conv_tier().await;
    b.enable_conv_tier().await;
    close(&mut b).await;
    b.conv()
        .update_conversation_title(&id, "关闭时改了")
        .unwrap();
    b.conv()
        .update_conversation_title(&deleted, "改过又被删")
        .unwrap();
    a.conv().delete_conversation_cascade(&deleted).unwrap();
    a.sync().await;
    let private = b.new_chat("留在本机", 1);
    let before = cloud.paths();
    cloud_only(&mut b).await;
    assert_eq!(b.conv_title(&id).as_deref(), Some("云端标题"));
    assert_eq!(b.conv_message_count(&id), 4);
    assert!(!b.conv_exists(&deleted));
    assert_eq!(b.conv_message_count(&private), 2);
    assert_eq!(cloud.paths(), before, "重开不能上传旧改动或发布检查点");
    b.conv()
        .save_message(&id, "user", "继续聊", "2026-01-02T00:00:00Z", None, None)
        .unwrap();
    b.sync().await;
    a.sync().await;
    assert_eq!(a.conv_title(&id).as_deref(), Some("云端标题"));
    assert_eq!(a.conv_message_count(&id), 5);
    assert!(!a.conv_exists(&private));
    cloud.clear_calls();
    b.rebuild_engine("1.12.0", Vec::new());
    b.sync().await;
    assert!(!cloud
        .calls()
        .iter()
        .any(|c| c.starts_with("get ") && c.contains("/conv/")));
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_rejoin_includes_our_own_last_upload_only_during_recovery() {
    let (mut a, mut b, cloud) = paired_and_synced().await;
    a.enable_conv_tier().await;
    b.enable_conv_tier().await;
    let id = b.new_chat("B 已上传", 1);
    b.sync().await;
    a.sync().await;
    close(&mut b).await;
    b.conv()
        .update_conversation_title(&id, "B 离线修改")
        .unwrap();
    cloud_only(&mut b).await;
    assert_eq!(b.conv_title(&id).as_deref(), Some("B 已上传"));
    cloud.clear_calls();
    b.sync().await;
    let own = format!("devices/{}/conv", b.engine.ledger.st.device_id);
    assert!(!cloud.calls().iter().any(|c| c.contains(&own)));
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_rejoin_restores_memory_and_skips_unrelated_private_rows() {
    use crate::memory::model::{BatchContext, MemoryPatch, Source, WriteOp};
    let (mut a, mut b, cloud) = paired_and_synced().await;
    a.enable_conv_tier().await;
    let ctx = BatchContext::new(Source::User, None);
    let id = a
        .memory_store
        .apply(&ctx, &[new_memory("已同步记忆", "原内容")])
        .unwrap()
        .remove(0)
        .memory_id;
    a.sync().await;
    b.enable_conv_tier().await;
    close(&mut b).await;
    b.memory_store
        .apply(
            &ctx,
            &[WriteOp::Update {
                id: id.clone(),
                expected_version: None,
                patch: MemoryPatch {
                    content: Some("本机修改".into()),
                    ..Default::default()
                },
            }],
        )
        .unwrap();
    cloud_only(&mut b).await;
    assert_eq!(b.memory_store.get(&id).unwrap().unwrap().content, "原内容");
    close(&mut b).await;
    let private = b.new_chat("本机新增", 2);
    cloud.clear_calls();
    cloud_only(&mut b).await;
    assert!(!cloud
        .calls()
        .iter()
        .any(|c| c.starts_with("get ") && c.contains("/conv/")));
    a.sync().await;
    assert!(b.conv_exists(&private) && !a.conv_exists(&private));
}

#[tokio::test(flavor = "multi_thread")]
async fn interrupted_cloud_rejoin_resumes_and_defers_running_conversations() {
    let (mut a, mut b, cloud) = paired_and_synced().await;
    a.enable_conv_tier().await;
    let id = a.new_chat("原版", 1);
    a.sync().await;
    b.enable_conv_tier().await;
    close(&mut b).await;
    b.conv().update_conversation_title(&id, "临时改名").unwrap();
    let segment = cloud
        .paths()
        .into_iter()
        .find(|p| p.contains("/conv/seg-"))
        .unwrap();
    cloud.fail_path(&segment, StorageError::Network("重读时断网".into()));
    assert!(b
        .engine
        .enable_tier("conversation", true, JoinStrategy::Cloud)
        .await
        .is_err());
    b.rebuild_engine("1.12.0", Vec::new());
    b.set_running(&id, true);
    b.sync().await;
    assert_eq!(b.conv_title(&id).as_deref(), Some("临时改名"));
    b.set_running(&id, false);
    b.sync().await;
    assert_eq!(b.conv_title(&id).as_deref(), Some("原版"));
    assert_eq!(b.conv_message_count(&id), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn replying_during_cloud_rejoin_does_not_publish_a_stale_title() {
    for interrupted in [false, true] {
        let (mut a, mut b, cloud) = paired_and_synced().await;
        a.enable_conv_tier().await;
        let id = a.new_chat("同步原题", 1);
        a.sync().await;
        b.enable_conv_tier().await;
        close(&mut b).await;
        b.conv().update_conversation_title(&id, "离线标题").unwrap();
        let db = b.conversation_db.clone();
        let edit_id = id.clone();
        let reply = move || {
            db.save_message(&edit_id, "user", "续聊", "2026-01-02T00:00:00Z", None, None)
                .unwrap();
        };
        if interrupted {
            let seg = cloud
                .paths()
                .into_iter()
                .find(|p| p.contains("/conv/seg-"))
                .unwrap();
            cloud.fail_path(&seg, StorageError::Network("重开断网".into()));
            assert!(b
                .engine
                .enable_tier("conversation", true, JoinStrategy::Cloud)
                .await
                .is_err());
            b.rebuild_engine("1.12.0", Vec::new());
            reply();
            b.sync().await;
        } else {
            *b.events.on_check.lock() = Some(Box::new(reply));
            cloud_only(&mut b).await;
        }
        a.sync().await;
        assert_eq!(b.conv_title(&id).as_deref(), Some("同步原题"));
        assert_eq!(a.conv_title(&id), b.conv_title(&id));
        assert_eq!(a.conv_message_count(&id), 3);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_rejoin_uses_the_last_confirmed_clock_after_a_failed_local_rename() {
    let (mut a, mut b, cloud) = paired_and_synced().await;
    a.enable_conv_tier().await;
    let id = a.new_chat("原版", 1);
    a.sync().await;
    b.enable_conv_tier().await;
    b.conv().update_conversation_title(&id, "未发布").unwrap();
    cloud.fail_next(StorageError::Network("上传失败".into()));
    assert!(b.engine.run_round(RoundKind::Local).await.is_err());
    close(&mut b).await;
    b.rebuild_engine("1.12.0", Vec::new());
    cloud_only(&mut b).await;
    a.sync().await;
    assert_eq!(a.conv_title(&id).as_deref(), Some("原版"));
    assert_eq!(b.conv_title(&id), a.conv_title(&id));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_rename_wins_after_the_first_replayed_segment_was_already_applied() {
    let (mut a, mut b, cloud) = paired_and_synced().await;
    a.enable_conv_tier().await;
    let id = a.new_chat("原始标题", 1);
    let pinned = a.new_chat("待置顶", 1);
    let archived = a.new_chat("待归档", 1);
    a.sync().await;
    b.enable_conv_tier().await;
    close(&mut b).await;
    b.conv()
        .update_conversation_title(&id, "关闭时的修改")
        .unwrap();
    a.conv()
        .update_conversation_title(&id, "A 后来改的")
        .unwrap();
    a.conv()
        .update_conversation_title(&pinned, "云端标题一")
        .unwrap();
    a.conv()
        .update_conversation_title(&archived, "云端标题二")
        .unwrap();
    a.conv().archive_conversation(&pinned).unwrap();
    a.conv().set_conversation_pinned(&archived, true).unwrap();
    a.sync().await;
    let segment = format::stream_segment_path(
        &a.engine.ledger.st.device_id,
        format::RemoteStream::Conv,
        a.engine.ledger.st.stream(StreamName::Conv).seq,
    );
    cloud.fail_path(&segment, StorageError::Network("第二段断网".into()));
    assert!(b
        .engine
        .enable_tier("conversation", true, JoinStrategy::Cloud)
        .await
        .is_err());
    assert_eq!(b.conv_title(&id).as_deref(), Some("原始标题"));
    b.rebuild_engine("1.12.0", Vec::new());
    b.conv()
        .update_conversation_title(&id, "B 重开后明确改名")
        .unwrap();
    b.conv().set_conversation_pinned(&pinned, true).unwrap();
    b.conv().archive_conversation(&archived).unwrap();
    b.engine.run_round(RoundKind::Local).await.unwrap();
    b.sync().await;
    a.sync().await;
    assert_eq!(b.conv_title(&id).as_deref(), Some("B 重开后明确改名"));
    assert_eq!(a.conv_title(&id), b.conv_title(&id));
    for dev in [&a, &b] {
        let first = dev.conv().get_conversation(&pinned).unwrap().unwrap();
        assert!(first.pinned);
        assert!(first.archived_at.is_none());
        assert_eq!(first.title, "云端标题一");
        let second = dev.conv().get_conversation(&archived).unwrap().unwrap();
        assert!(second.archived_at.is_some());
        assert!(!second.pinned);
        assert_eq!(second.title, "云端标题二");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn editing_during_cloud_rejoin_wins_over_the_replayed_old_version() {
    let (mut a, mut b, _cloud) = paired_and_synced().await;
    a.enable_conv_tier().await;
    let id = a.new_chat("原版", 1);
    a.sync().await;
    b.enable_conv_tier().await;
    close(&mut b).await;
    b.conv()
        .update_conversation_title(&id, "关闭时改名")
        .unwrap();
    let db = b.conversation_db.clone();
    let edit_id = id.clone();
    *b.events.on_check.lock() = Some(Box::new(move || {
        db.update_conversation_title(&edit_id, "开启后改名")
            .unwrap();
    }));
    cloud_only(&mut b).await;
    a.sync().await;
    assert_eq!(a.conv_title(&id).as_deref(), Some("开启后改名"));
    assert_eq!(b.conv_title(&id), a.conv_title(&id));
}
