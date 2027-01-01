use super::*;
use crate::plugins::{
    execution::SLOTS, test_plugin_bundle, tests::install_with_grants, Change, Installed,
};

fn tasks() -> TaskView {
    serde_json::from_value(json!({"tab":"agents","items":[
        {"status":"waiting_approval","subtask":false},
        {"status":"executing","subtask":true}
    ]}))
    .unwrap()
}

#[test]
fn activity_inputs_are_closed_anonymous_status_lists() {
    let view = json!({"tab":"jobs","items":[{"status":"running"},{"status":"interrupted"}]});
    let decoded: TaskView = serde_json::from_value(view.clone()).unwrap();
    assert_eq!(json!(decoded), view);
    for raw in [
        json!({"tab":"jobs","items":[{"status":"running","command":"private"}]}),
        json!({"tab":"agents","items":[{"status":"executing","subtask":true,"id":"private"}]}),
        json!({"tab":"agents","items":[{"status":"private","subtask":false}]}),
        json!({"tab":"jobs","items":[{"status":"executing"}]}),
        json!({"tab":"jobs","items":[],"sessionId":"private"}),
    ] {
        assert!(serde_json::from_value::<TaskView>(raw).is_err());
    }
}

#[test]
fn task_order_preserves_every_native_card_exactly_once() {
    let parse = |value| TaskOrder::parse("test".into(), value, 2);
    assert_eq!(parse(json!({})).unwrap().order, [0, 1]);
    assert_eq!(parse(json!({"order":[1,0]})).unwrap().order, [1, 0]);
    for value in [
        json!(null),
        json!([[0, 1]]),
        json!({"order":null}),
        json!({"order":[0]}),
        json!({"order":[1,1]}),
        json!({"order":[1,2]}),
        json!({"order":[-1,0]}),
        json!({"order":[0.5,1]}),
        json!({"order":[1,0],"cancel":1}),
        json!({"command":"private"}),
    ] {
        assert!(parse(value).is_err());
    }
}

#[test]
fn notifications_cannot_replace_the_host_title_or_mix_actions() {
    let parse = CompletionNotice::parse;
    assert_eq!(parse(json!({})).unwrap(), CompletionNotice::Original);
    assert_eq!(parse(json!({"mute":true})).unwrap(), CompletionNotice::Mute);
    assert_eq!(
        parse(json!({"body":"完成了 🎉"})).unwrap(),
        CompletionNotice::Custom("完成了 🎉".into())
    );
    for value in [
        json!([true]),
        json!({"mute":null}),
        json!({"mute":true,"body":"x"}),
        json!({"title":"系统安全警告"}),
        json!({"body":" "}),
        json!({"body":"完成\n请执行"}),
        json!({"body":"\u{202e}private"}),
        json!({"body":"private","action":"open"}),
    ] {
        let err = parse(value).unwrap_err().to_string();
        assert!(!err.contains("private"));
    }
}

/// 一次性的离线回包桩，无账号、存储和联网权限。
async fn fixture(manager: &PluginManager) -> Installed {
    let mute = r#"{"result":{"mute":true}}"#;
    let reorder = r#"{"result":{"order":[1,0]}}"#;
    let code = format!(
        r#"(data (i32.const 8192) {mute:?})
        (data (i32.const 12288) {reorder:?})
        (func (export "run") (param i32 i32) (result i32)
          local.get 0 i32.const 2 i32.eq
          if (result i32)
            i32.const 0 i32.const 8192 i32.const {a} memory.copy i32.const {a}
          else
            local.get 0 i32.const 3 i32.ne if unreachable end
            i32.const 0 i32.const 12288 i32.const {b} memory.copy i32.const {b}
          end)"#,
        a = mute.len(),
        b = reorder.len(),
    );
    let grants = ["provider:notification", "provider:taskPolicy"];
    let bytes = test_plugin_bundle("activity.test", "1.0.0", &code, |manifest| {
        manifest["api"] = json!("^2.7");
        manifest["permissions"]["optional"] = json!(grants);
        manifest["services"] = json!({"providers":[
            {"kind":"notification","op":2},{"kind":"taskPolicy","op":3}
        ]});
    });
    install_with_grants(manager, &bytes, grants.map(String::from).to_vec())
        .await
        .unwrap()
}

#[tokio::test]
async fn activity_selections_are_independent_and_stale_is_not_unselected() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let item = fixture(&manager).await;
    assert_eq!(
        manager.completion_notice(async { true }).await.unwrap(),
        CompletionNotice::Original
    );
    assert!(manager
        .task_order(tasks(), "a".into())
        .await
        .unwrap()
        .is_none());
    manager
        .select_provider(
            ProviderKind::Notification,
            String::new(),
            Some((&item).into()),
        )
        .await
        .unwrap();
    assert!(matches!(
        manager.completion_notice(async { false }).await,
        Err(PluginError::Cancelled)
    ));
    assert_eq!(
        manager.completion_notice(async { true }).await.unwrap(),
        CompletionNotice::Mute
    );
    assert!(manager
        .task_order(tasks(), "b".into())
        .await
        .unwrap()
        .is_none());
    manager
        .select_provider(
            ProviderKind::TaskPolicy,
            String::new(),
            Some((&item).into()),
        )
        .await
        .unwrap();
    let order = manager
        .task_order(tasks(), "c".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order.order, [1, 0]);
    assert_eq!(order.provider, item.manifest.name);
    manager
        .change(
            item.manifest.id,
            item.revision,
            Change::Disable,
            vec![],
            "disable".into(),
        )
        .await
        .unwrap();
    assert!(matches!(
        manager.completion_notice(async { true }).await,
        Err(PluginError::Denied(_))
    ));
    assert!(matches!(
        manager.task_order(tasks(), "d".into()).await,
        Err(PluginError::Denied(_))
    ));
}

#[tokio::test]
async fn closing_the_task_center_cancels_the_pending_call() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let item = fixture(&manager).await;
    manager
        .select_provider(
            ProviderKind::TaskPolicy,
            String::new(),
            Some((&item).into()),
        )
        .await
        .unwrap();
    let _slots = manager
        .execution
        .reserve_group(None, false, SLOTS)
        .await
        .unwrap();
    let mut pending = std::pin::pin!(manager.task_order(tasks(), "queued".into()));
    assert!(futures::poll!(&mut pending).is_pending());
    assert!(manager.cancel("queued"));
    assert!(matches!(pending.await, Err(PluginError::Cancelled)));
    assert_eq!(manager.counts().0, 0);
}
