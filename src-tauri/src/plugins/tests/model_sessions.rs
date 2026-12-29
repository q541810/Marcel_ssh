use super::*;
use crate::plugins::execution::SLOTS;
use std::time::Duration;
use tokio::time::timeout;

fn model_bundle(code: &str) -> Vec<u8> {
    bundle_with("adapter", "1.0.0", code, |manifest| {
        manifest["api"] = "^2.1".into();
        manifest["permissions"]["required"] = serde_json::json!([MODEL_PROVIDER]);
        manifest["modelProvider"] = serde_json::json!({
            "endpoint":"https://example.invalid/model", "auth":"none",
            "modelsOp":2, "requestOp":3, "eventOp":4
        });
    })
}

async fn provider(manager: &PluginManager, code: &str) -> Installed {
    install_with_grants(manager, &model_bundle(code), vec![MODEL_PROVIDER.into()])
        .await
        .unwrap()
}

#[tokio::test]
async fn model_calls_are_bound_to_declared_ops_and_one_request_instance() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    // 分别回显操作号与实例内计数，检验同一份模块里的手动调用和两条流。
    let code = r#"(func (export "run") (param i32 i32) (result i32)
        global.get $count i32.const 1 i32.add global.set $count
        i32.const 0 local.get 0 i32.const 48 i32.add i32.store8
        i32.const 1 global.get $count i32.store8 i32.const 2)"#;
    let p = provider(&manager, code).await;
    assert_eq!(run(&manager, &p, "").await.unwrap(), "11");
    let mut a = manager.start_model("adapter", None).await.unwrap();
    assert_eq!(a.revision(), p.revision);
    assert_eq!(a.provider().endpoint, "https://example.invalid/model");
    assert_eq!(a.request("{}").await.unwrap(), "31");
    assert_eq!(run(&manager, &p, "").await.unwrap(), "12");
    let mut b = manager
        .start_model("adapter", Some(&p.revision))
        .await
        .unwrap();
    assert_eq!(b.request("{}").await.unwrap(), "31");
    assert_eq!(a.event("分片").await.unwrap(), "42");
    assert_eq!(b.event("1").await.unwrap(), "42");
    assert_eq!(a.event("[DONE]").await.unwrap(), "43");
    drop((a, b));
    let mut listing = manager.start_model("adapter", None).await.unwrap();
    assert_eq!(listing.models().await.unwrap(), "21");
    assert!(matches!(
        manager
            .run(
                "adapter".into(),
                p.revision,
                "models".into(),
                String::new(),
                request()
            )
            .await,
        Err(PluginError::Denied(_))
    ));
    drop(listing);
    assert_eq!(manager.counts().0, 0);
}

#[tokio::test]
async fn model_requires_local_permission_and_valid_current_package() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    assert!(matches!(
        manager.start_model("adapter", None).await,
        Err(PluginError::Denied(_))
    ));
    install(&manager, &bundle("adapter", "1.0.0", ECHO))
        .await
        .unwrap();
    assert!(matches!(
        manager.start_model("adapter", None).await,
        Err(PluginError::Denied(_))
    ));
    assert!(matches!(
        install(&manager, &model_bundle(ECHO)).await,
        Err(PluginError::Denied(_))
    ));
    provider(&manager, ECHO).await;
    let db = rusqlite::Connection::open(crate::data::DataSourceId::PluginRegistry.path(dir.path()))
        .unwrap();
    db.execute("UPDATE plugins SET grants='[]'", []).unwrap();
    assert!(matches!(
        manager.start_model("adapter", None).await,
        Err(PluginError::Incompatible(_))
    ));
    db.execute(
        r#"UPDATE plugins SET grants='["model.provider"]', archive=previous_archive"#,
        [],
    )
    .unwrap();
    assert!(manager.start_model("adapter", None).await.is_err());
    assert_eq!(manager.counts(), (0, 0));
}

#[tokio::test]
async fn replacing_the_same_bytes_revokes_a_stream_and_denies_stale_retry() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let old = provider(&manager, ECHO).await;
    let mut stream = manager.start_model("adapter", None).await.unwrap();
    let signal = stream.cancel_receiver();
    assert_eq!(stream.request("中文 🦀").await.unwrap(), "中文 🦀");
    let new = provider(&manager, ECHO).await;
    assert_ne!(old.revision, new.revision);
    assert!(*signal.borrow());
    assert!(matches!(
        stream.event("迟到").await,
        Err(PluginError::Cancelled)
    ));
    assert!(matches!(
        manager.start_model("adapter", Some(&old.revision)).await,
        Err(PluginError::Conflict)
    ));
    let mut listing = manager
        .start_model("adapter", Some(&new.revision))
        .await
        .unwrap();
    assert_eq!(listing.models().await.unwrap(), "{}");
    manager.shutdown();
    assert!(*listing.cancel_receiver().borrow());
    assert!(matches!(
        listing.models().await,
        Err(PluginError::Cancelled)
    ));
    assert_eq!(manager.counts(), (0, 0));
}

#[tokio::test]
async fn failed_upgrade_preserves_the_open_model_stream_and_guest_failure_ends_only_one() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let p = provider(&manager, COUNT).await;
    let mut live = manager.start_model("adapter", None).await.unwrap();
    assert_eq!(live.request("start").await.unwrap(), "1");
    let bad = model_bundle(&format!(
        r#"(func (export "_initialize") unreachable) {ECHO}"#
    ));
    assert!(matches!(
        install_with_grants(&manager, &bad, vec![MODEL_PROVIDER.into()]).await,
        Err(PluginError::Runtime(_))
    ));
    let mut second = manager
        .start_model("adapter", Some(&p.revision))
        .await
        .unwrap();
    // 超过插件自己声明的缓冲区。出错的流不能再次调用，另一条流仍保留状态。
    assert!(matches!(
        second.request(&"x".repeat(4097)).await,
        Err(PluginError::Limit(_))
    ));
    assert!(matches!(
        second.event("again").await,
        Err(PluginError::Cancelled)
    ));
    assert_eq!(live.event("continue").await.unwrap(), "2");
    drop(live);
    assert_eq!(manager.counts(), (0, 0));
}

#[tokio::test]
async fn full_stream_pool_respects_shared_budget_and_disable_can_still_cancel_everyone() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let p = provider(&manager, ECHO).await;
    let mut streams = Vec::new();
    for _ in 0..SLOTS {
        streams.push(manager.start_model("adapter", None).await.unwrap());
    }
    let disable = async {
        until_running(&manager, SLOTS + 2).await;
        change(&manager, &p, Change::Disable).await.unwrap();
    };
    // 不先释放已经拿到的名额。漏掉排队中的调用会永远等在这里。
    let (model, manual, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(
            manager.start_model("adapter", Some(&p.revision)),
            run(&manager, &p, ""),
            disable
        )
    })
    .await
    .unwrap();
    assert!(matches!(
        model,
        Err(PluginError::Cancelled | PluginError::Conflict)
    ));
    assert!(matches!(manual, Err(PluginError::Cancelled)));
    for mut stream in streams {
        assert!(*stream.cancel_receiver().borrow());
        assert!(matches!(
            stream.event("迟到").await,
            Err(PluginError::Cancelled)
        ));
    }
    assert!(matches!(
        manager.start_model("adapter", None).await,
        Err(PluginError::Denied(_))
    ));
    assert_eq!(manager.counts(), (0, 0));
}

#[tokio::test]
async fn dropping_event_future_stops_guest_and_only_returns_slot_after_it_exits() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    provider(&manager, LOOP).await;
    let mut stream = manager.start_model("adapter", None).await.unwrap();
    let mut reserved = Vec::new();
    for _ in 1..SLOTS {
        reserved.push(manager.execution.reserve(None).await.unwrap());
    }
    let signal = stream.cancel_receiver();
    // 模拟 LlmManager 在 await 过程中丢掉模型调用，保留外面的对象也不能复用。
    assert!(timeout(Duration::from_millis(50), stream.event("loop"))
        .await
        .is_err());
    assert!(signal.has_changed().is_err());
    assert_eq!(manager.counts(), (0, 0));
    assert!(matches!(
        stream.event("again").await,
        Err(PluginError::Cancelled)
    ));
    // 正常超时预算 2 秒，如果后台没看见取消，唯一的名额无法提前归还。
    let _recovered = timeout(Duration::from_secs(1), manager.execution.reserve(None))
        .await
        .unwrap()
        .unwrap();
    drop(reserved);
}
