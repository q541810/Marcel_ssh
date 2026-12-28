//! 走真实的 SQLite、图片桶和截断流程，只替换同步服务的网络取图。
use super::*;
use crate::image_store;

const TARGET: &str = "2026-01-01T00:00:01Z";
const LATER: &str = "2026-01-01T00:00:02Z";

fn with_conversation(test: impl std::ops::AsyncFnOnce(&AppState, &str)) {
    let _lock = image_store::test_lock();
    let dir = tempfile::tempdir().unwrap();
    image_store::init(dir.path());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let state = crate::agent::agent_loop::isolated_test_state(dir.path());
            let db = &state.conversation_db;
            let id = db.create_conversation("conn", "rollback").unwrap().id;
            test(&state, &id).await;
            db.delete_conversation(&id).unwrap();
        });
}

fn add_synced(state: &AppState, id: &str, timestamp: &str, paths: &[&str]) {
    let db = &state.conversation_db;
    let user = db
        .save_message(id, "user", "看图", timestamp, None, None)
        .unwrap();
    let refs: Vec<_> = paths
        .iter()
        .enumerate()
        .map(|(i, path)| {
            serde_json::json!({
                "rel": path, "device": "peer", "blob": format!("{i:064x}")
            })
        })
        .collect();
    db.sync_set_images(&user.id, &serde_json::to_string(&refs).unwrap())
        .unwrap();
}

#[test]
fn rollback_joins_inflight_thumbnail_and_excludes_new_turn() {
    with_conversation(async |state, id| {
        let path = image_store::relative_path(id, "pending", 0);
        add_synced(state, id, TARGET, &[&path]);
        let db = &state.conversation_db;
        db.save_message(id, "assistant", "回答", LATER, None, None)
            .unwrap();

        let thumbnail = ensure_synced_image(state, &path, |_, _| async {
            // 让撤回拿到会话占用，挂到这次下载后面。
            tokio::task::yield_now().await;
            assert!(matches!(
                state.conversation_activity.try_turn(id),
                Err(AppError::ConversationBusy(_))
            ));
            assert!(db.sync_blob_ref_for(&path).unwrap().is_some());
            Ok(Some(b"photo".to_vec()))
        });
        let rollback = truncate_conversation(state, id.into(), TARGET.into(), |_, _| async {
            panic!("不能重复请求缩略图已在下载的图片")
        });
        let (preview, result) = tokio::join!(biased; thumbnail, rollback);
        preview.unwrap();
        assert_eq!(result.unwrap().deleted_messages, 2);
        assert!(!state.conversation_activity.is_busy(id));
        assert!(db.sync_blob_ref_for(&path).unwrap().is_none());
        assert_eq!(image_store::read_image_bytes(&path).unwrap(), b"photo");
    });
}

#[test]
fn rollback_missing_sync_image_preserves_history_and_retries_only_missing_files() {
    with_conversation(async |state, id| {
        let first = image_store::relative_path(id, "target", 0);
        let last = image_store::relative_path(id, "target", 1);
        add_synced(state, id, TARGET, &[&first, &last]);
        let later = image_store::relative_path(id, "later", 0);
        add_synced(state, id, LATER, &[&later]);
        let db = &state.conversation_db;
        db.insert_plan_snapshot(id, "task", "{}").unwrap();

        let failed = truncate_conversation(state, id.into(), TARGET.into(), |_, blob| async move {
            Ok((blob == "0".repeat(64)).then(|| b"first".to_vec()))
        })
        .await;
        assert!(matches!(failed, Err(AppError::Other(s)) if s.contains("已保留原消息")));
        assert!(!state.conversation_activity.is_busy(id));
        assert_eq!(db.load_messages(id).unwrap().len(), 2);
        assert!(db.has_any_plan_snapshot(id).unwrap());
        assert!(db.sync_blob_ref_for(&last).unwrap().is_some());
        assert_eq!(image_store::read_image_bytes(&first).unwrap(), b"first");
        let retried =
            truncate_conversation(state, id.into(), TARGET.into(), |device, blob| async move {
                assert_eq!(device, "peer");
                assert_eq!(blob, format!("{:064x}", 1), "跳过已缓存的第一张和后续消息");
                Ok(Some(b"last".to_vec()))
            })
            .await
            .unwrap();
        assert_eq!(retried.deleted_messages, 2);
        assert_eq!(image_store::read_image_bytes(&last).unwrap(), b"last");
        assert!(!image_store::absolute_path(&later).unwrap().exists());
    });
}

#[test]
fn rollback_preserves_new_messages_synced_while_fetching() {
    with_conversation(async |state, id| {
        let target = image_store::relative_path(id, "target", 0);
        add_synced(state, id, TARGET, &[&target]);
        let db = &state.conversation_db;
        let later = image_store::save_image_bytes(id, "later", 0, b"keep").unwrap();
        add_synced(state, id, LATER, &[&later]);
        db.insert_plan_snapshot(id, "task", "{}").unwrap();
        let result = truncate_conversation(state, id.into(), TARGET.into(), |_, _| async {
            // 对话同步允许向忙碌会话插入新消息，即使其时间戳落在既有两条之间。
            assert!(state.conversation_activity.is_busy(id));
            db.save_message(id, "user", "另一设备的新消息", TARGET, None, None)
                .unwrap();
            Ok(Some(b"target".to_vec()))
        })
        .await;
        assert!(matches!(result, Err(AppError::Other(s)) if s.contains("刷新")));
        assert_eq!(db.load_messages(id).unwrap().len(), 3);
        assert!(db.has_any_plan_snapshot(id).unwrap());
        assert!(db.sync_blob_ref_for(&target).unwrap().is_some());
        assert_eq!(image_store::read_image_bytes(&later).unwrap(), b"keep");
        assert!(!state.conversation_activity.is_busy(id));
    });
}

#[test]
fn rollback_plain_text_and_missing_local_image_do_not_need_sync() {
    with_conversation(async |state, id| {
        let db = &state.conversation_db;
        for local in [false, true] {
            let path = image_store::relative_path(id, "missing", 0);
            let paths = local.then(|| serde_json::json!([path]).to_string());
            let user = db
                .save_message_with_images(
                    id,
                    "user",
                    "本机消息",
                    TARGET,
                    None,
                    None,
                    paths.as_deref(),
                )
                .unwrap();
            if local {
                let refs = serde_json::json!([{"rel":path,"device":"self","blob":"a".repeat(64)}]);
                db.sync_set_images(&user.id, &refs.to_string()).unwrap();
            }
            add_synced(
                state,
                id,
                LATER,
                &[&image_store::relative_path(id, "later", 0)],
            );
            let result = truncate_conversation(state, id.into(), TARGET.into(), |_, _| async {
                panic!("本机图片与之后的消息都不需要同步取图")
            })
            .await
            .unwrap();
            assert_eq!(result.deleted_messages, 2);
        }
    });
}
