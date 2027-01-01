//! 模拟自动化只写本次单元测试的临时存储。不连接 SSH、模型或外部服务。
use super::*;

const ID: &str = "test.automation";
const TIMER: &str = "automation:timer";
const CONNECT: &str = "automation:login";
const FILES: &str = "automation:files";
const WRITE: &str = r#"{"storage":{"op":"set","key":"ran","value":"yes"}}"#;
const FINISH: &str = r#"{"result":{}}"#;

async fn install_trigger(host: &PluginManager, steps: &[&str], grant: &str) -> Installed {
    let bytes = bundle_with(ID, "1.0.0", &script(steps), |m| {
        m["api"] = json!("^2.6");
        m["actions"] = json!([]);
        m["permissions"]["optional"] = json!([CONNECT, FILES, TIMER, STORAGE_LOCAL]);
        m["services"] = json!({"automations": [
            {"id":"login","name":"连接时","event":"connected","op":2},
            {"id":"files","name":"文件变更","event":"filesChanged","op":3},
            {"id":"timer","name":"定时","event":"timer","op":4,"intervalSeconds":1}
        ]});
    });
    install_with_grants(host, &bytes, vec![grant.into(), STORAGE_LOCAL.into()])
        .await
        .unwrap()
}

async fn until(predicate: impl Fn() -> bool) {
    timeout(DEADLINE, async {
        while !predicate() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("自动化未在期限内执行");
}

fn wrote(host: &PluginManager) -> bool {
    host.registry
        .current(ID)
        .unwrap()
        .unwrap()
        .services
        .unwrap()
        .has_data
}

#[tokio::test]
async fn lifecycle_startup_and_environment_only_run_the_granted_entry() {
    for event in [
        "appStarted",
        "activated",
        "networkOffline",
        "appStopping",
        "deactivated",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let bytes = bundle_with(ID, "1.0.0", &script(&[WRITE, FINISH]), |m| {
            m["api"] = json!("^2.13");
            m["actions"] = json!([]);
            m["permissions"]["optional"] = json!([CONNECT, STORAGE_LOCAL]);
            m["services"] = json!({"automations": [
                {"id":"login","name":"生命周期","event":event,"op":2}
            ]});
        });
        install_with_grants(&host, &bytes, vec![CONNECT.into(), STORAGE_LOCAL.into()])
            .await
            .unwrap();
        let worker = tokio::spawn(host.clone().run_automations());
        if event == "networkOffline" {
            assert!(!wrote(&host));
            host.plugin_environment(true, false, false);
        }
        if matches!(event, "appStopping" | "deactivated") {
            let closing = host.clone();
            timeout(DEADLINE, async {
                while !worker.is_finished() {
                    let closing = closing.clone();
                    tokio::task::spawn_blocking(move || closing.finish_automations())
                        .await
                        .unwrap();
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        }
        until(|| wrote(&host)).await;
        host.shutdown();
        worker.await.unwrap();
    }
}

#[tokio::test]
async fn a_corrupt_summary_does_not_drop_other_automation_subscriptions() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    install_trigger(&host, &[WRITE, FINISH], CONNECT).await;
    let bytes = bundle_with("test.bad", "1.0.0", &script(&[FINISH]), |m| {
        m["api"] = json!("^2.13");
        m["actions"] = json!([]);
        m["permissions"]["optional"] = json!([CONNECT]);
        m["services"] =
            json!({"automations":[{"id":"login","name":"连接时","event":"connected","op":2}]});
    });
    install_with_grants(&host, &bytes, vec![CONNECT.into()])
        .await
        .unwrap();
    host.registry
        .with_db(|db| {
            db.execute(
                "UPDATE plugins SET digest=CAST(X'ff' AS TEXT) WHERE id='test.bad'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(host.registry.automation_snapshot().unwrap().len(), 1);
    let worker = tokio::spawn(host.clone().run_automations());
    host.notify_automation(AutomationEvent::Connected);
    until(|| wrote(&host)).await;
    host.shutdown();
    worker.await.unwrap();
}

#[tokio::test]
async fn granting_a_trigger_checks_room_for_its_complete_event_before_execution() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let mut manifest = install_trigger(&host, &[FINISH], CONNECT).await.manifest;
    let grants = vec![TIMER.to_owned(), FILES.to_owned()];
    let settings = serde_json::Map::new();
    let expected = crate::plugins::workflow::initial_input(
        &settings,
        None,
        &grants,
        json!({"event":"filesChanged"}),
        None,
    )
    .unwrap();
    manifest.buffer_bytes = expected.len() as u32;
    manifest.check_settings_size(&settings, &grants).unwrap();
    manifest.buffer_bytes -= 1;
    assert!(matches!(
        manifest.check_settings_size(&settings, &grants),
        Err(PluginError::Limit(_))
    ));
    manifest
        .check_settings_size(&settings, &grants[..1])
        .unwrap();
}

#[tokio::test]
async fn only_granted_trigger_can_invoke_an_automation_only_package() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let worker = tokio::spawn(host.clone().run_automations());
    let item = install_trigger(&host, &[WRITE, FINISH], CONNECT).await;
    let denied = host
        .invoke_extension(
            &ExtensionTarget::from(&item),
            ExtensionCall::Automation("files"),
            json!({"event":"filesChanged"}),
            ExtensionContext::default(),
        )
        .await;
    assert!(matches!(denied, Err(PluginError::Denied(_))));
    for malformed in [
        json!({"event":"filesChanged"}),
        json!({"event":"connected","path":"private"}),
        json!({}),
    ] {
        let result = host
            .invoke_extension(
                &ExtensionTarget::from(&item),
                ExtensionCall::Automation("login"),
                malformed,
                ExtensionContext::default(),
            )
            .await;
        assert!(matches!(result, Err(PluginError::Invalid(_))));
    }
    assert!(!wrote(&host));
    host.notify_automation(AutomationEvent::Connected);
    until(|| wrote(&host)).await;
    host.shutdown();
    worker.await.unwrap();
}

#[tokio::test]
async fn permission_change_cancels_inflight_automation_and_reloads_grants() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let item = install_trigger(&host, &[LONG_WAIT, WRITE, FINISH], CONNECT).await;
    let worker = tokio::spawn(host.clone().run_automations());
    host.notify_automation(AutomationEvent::Connected);
    until(|| host.counts().0 == 1).await;
    host.notify_automation(AutomationEvent::Connected);
    host.change(
        ID.into(),
        item.revision,
        Change::Permissions,
        vec![FILES.into(), STORAGE_LOCAL.into()],
        request(),
    )
    .await
    .unwrap();
    until(|| host.counts().0 == 0).await;
    assert!(!wrote(&host));
    host.notify_automation(AutomationEvent::FilesChanged);
    until(|| host.counts().0 == 1).await;
    host.shutdown();
    worker.await.unwrap();
    until(|| host.counts().0 == 0).await;
    assert!(!wrote(&host));
}

#[tokio::test]
async fn restored_timer_runs_without_a_session_or_foreground_request() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    install_trigger(&host, &[WRITE, FINISH], TIMER).await;
    host.shutdown();
    drop(host);
    let host = PluginManager::new(dir.path());
    let worker = tokio::spawn(host.clone().run_automations());
    assert!(!wrote(&host));
    until(|| wrote(&host)).await;
    host.shutdown();
    worker.await.unwrap();
}
