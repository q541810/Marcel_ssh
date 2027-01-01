//! 长任务等待输入与本机事件，包括进程间接管和重启恢复。
use super::*;

// 离线模块只比对协议帧。没有网络、账号、真实文件或宿主命令权限。
async fn waiting_job(host: &PluginManager, declares: &[&str], expected: Value) -> Installed {
    use crate::plugins::{package, tests::archive_with};
    let source = format!(
        r#"
        export async function run(op, data, host) {{
            const {{input}} = JSON.parse(data);
            const expected = {expected};
            if (input.checkpoint == null) {{
                if ('wake' in input) throw Error('unexpected');
                return {{result:{{checkpoint:{{phase:1}},progress:35,waitFor:expected.event}}}};
            }}
            if (input.checkpoint.phase === 1) {{
                if (!input.wake || Object.keys(input.wake).length !== Object.keys(expected).length ||
                    !Object.keys(expected).every(k => input.wake[k] === expected[k])) throw Error('bad input');
                return {{result:{{checkpoint:{{phase:2}},progress:70}}}};
            }}
            if ('wake' in input || input.checkpoint.phase !== 2) throw Error('replayed');
            await host.step({{storage:{{op:'set',key:'entered',value:'yes'}}}});
            return {{result:{{done:true}}}};
        }}
    "#
    );
    let manifest = json!({
        "id":"test.waiting","version":"1.0.0","name":"任务等待","formatVersion":1,
        "runtime":package::RUNTIME_JS,"platforms":[std::env::consts::OS],"api":"^2.8",
        "actions":[],"moduleSha256":package::digest(source.as_bytes()),"bufferBytes":4096,
        "permissions":{"required":[STORAGE_LOCAL,JOB],"optional":[]},
        "services":{"jobs":[{"id":"index","name":"任务","op":2,"waitFor":declares}]},
    });
    install_with_grants(
        host,
        &archive_with(manifest, source.into_bytes()),
        vec![STORAGE_LOCAL.into(), JOB.into()],
    )
    .await
    .unwrap()
}

async fn submit(host: &PluginManager, item: &Installed, record: &Value, text: &str) -> Result<()> {
    host.change_job(
        item.manifest.id.clone(),
        item.revision.clone(),
        "index".into(),
        Some(record["attempt"].as_str().unwrap().to_owned()),
        JobAction::Resume,
        Some(text.to_owned()),
    )
    .await
    .map(drop)
}

#[tokio::test]
async fn input_wait_does_not_keep_a_runtime_or_store_responses_and_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let text = "输入\n这次  ";
    let item = waiting_job(&host, &["input"], json!({"event":"input","text":text})).await;
    edit(&host, &item, None, JobAction::Start).await.unwrap();
    let saved = wait_for(&host, &item, |r| r["status"] != "running").await;
    assert_eq!(saved["waitFor"], "input");
    assert_eq!(saved["progress"], 35);
    assert!(saved.get("listening").is_none());
    wait_idle(&host).await;
    drop(host);
    let host = phone(dir.path());
    assert_eq!(row(&host, &item).await, saved);
    assert!(submit(&host, &item, &saved, "  ").await.is_err());
    assert!(submit(&host, &item, &saved, &"\n".repeat(2100))
        .await
        .is_err());
    assert!(edit(&host, &item, Some(&saved), JobAction::Resume)
        .await
        .is_err());
    assert_eq!(row(&host, &item).await, saved);
    let target = execution::Target::from(&ExtensionTarget::from(&item));
    let busy = host.execution.reserve_automation(&target, 1).await.unwrap();
    let (one, two) = tokio::join!(
        submit(&host, &item, &saved, text),
        submit(&host, &item, &saved, text)
    );
    assert_ne!(one.is_ok(), two.is_ok());
    host.registry
        .with_db(|db| {
            let raw: String =
                db.query_row("SELECT checkpoint FROM plugin_jobs", [], |r| r.get(0))?;
            assert_eq!(
                serde_json::from_str::<Value>(&raw).unwrap(),
                json!({"phase":1})
            );
            Ok(())
        })
        .unwrap();
    drop(busy);
    let done = wait_for(&host, &item, |r| r["status"] != "running").await;
    assert_eq!(done["status"], "completed");
    assert!(done.get("waitFor").is_none());
    assert!(stored(&host));
    wait_idle(&host).await;
}

#[tokio::test]
async fn event_wait_ignores_older_and_unrelated_events_stops_and_only_rearms_by_user() {
    use crate::plugins::AutomationEvent::{Connected, Disconnected};
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let item = waiting_job(&host, &["connected"], json!({"event":"connected"})).await;
    host.notify_automation(Connected);
    edit(&host, &item, None, JobAction::Start).await.unwrap();
    let waiting = wait_for(&host, &item, |r| r["status"] != "running").await;
    assert_eq!(waiting["waitFor"], "connected");
    assert_eq!(waiting["listening"], true);
    wait_idle(&host).await;
    host.wake_jobs(&[(Connected, 1), (Disconnected, 2)].into())
        .await;
    assert_eq!(row(&host, &item).await, waiting);
    assert!(submit(&host, &item, &waiting, "伪造唤醒").await.is_err());
    assert!(edit(&host, &item, Some(&waiting), JobAction::Resume)
        .await
        .is_err());
    let paused = edit(&host, &item, Some(&waiting), JobAction::Pause)
        .await
        .unwrap();
    assert_ne!(paused["attempt"], waiting["attempt"]);
    assert!(paused.get("listening").is_none());
    host.wake_jobs(&[(Connected, 2)].into()).await;
    assert_eq!(row(&host, &item).await, paused);
    let armed = edit(&host, &item, Some(&paused), JobAction::Resume)
        .await
        .unwrap();
    assert_eq!(armed["listening"], true);
    assert_eq!(armed["status"], "paused");
    host.shutdown();
    drop(host);
    let host = phone(dir.path());
    let reopened = row(&host, &item).await;
    assert_eq!(reopened["waitFor"], "connected");
    assert!(reopened.get("listening").is_none());
    host.notify_automation(Connected);
    let latest = edit(&host, &item, Some(&reopened), JobAction::Resume)
        .await
        .unwrap();
    assert_eq!(latest["listening"], true);
    host.wake_jobs(&[(Connected, 1)].into()).await;
    assert_eq!(row(&host, &item).await, latest);
    let driver = tokio::spawn(host.clone().run_automations());
    host.notify_automation(Disconnected);
    host.notify_automation(Connected);
    host.notify_automation(Connected);
    let final_row = wait_for(&host, &item, |r| {
        r["status"] == "completed" || r["status"] == "failed"
    })
    .await;
    assert_eq!(final_row["status"], "completed");
    assert_ne!(final_row["attempt"], latest["attempt"]);
    assert!(stored(&host));
    wait_idle(&host).await;
    host.shutdown();
    driver.await.unwrap();
}

#[tokio::test]
async fn unrelated_package_refresh_does_not_drop_an_already_registered_job_event() {
    use crate::plugins::{tests::ECHO, AutomationEvent::Connected};
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let item = waiting_job(&host, &["connected"], json!({"event":"connected"})).await;
    edit(&host, &item, None, JobAction::Start).await.unwrap();
    let waiting = wait_for(&host, &item, |r| r["status"] == "paused").await;
    assert_eq!(waiting["listening"], true);
    host.notify_automation(Connected);
    // 刚好在调度器读取通知前，安装另一个无关包，刷新普通自动化的订阅。
    let other = bundle_with("test.unrelated", "1.0.0", ECHO, |_| {});
    install_with_grants(&host, &other, vec![]).await.unwrap();
    let driver = tokio::spawn(host.clone().run_automations());
    let completed = wait_for(&host, &item, |r| r["status"] == "completed").await;
    assert_ne!(completed["attempt"], waiting["attempt"]);
    assert!(stored(&host));
    wait_idle(&host).await;
    host.shutdown();
    driver.await.unwrap();
}

#[cfg(not(mobile))]
#[tokio::test]
async fn second_desktop_can_pause_or_take_over_a_listener_without_delivering_twice() {
    use crate::plugins::AutomationEvent::Connected;
    let dir = tempfile::tempdir().unwrap();
    let a = phone(dir.path());
    let b = phone(dir.path());
    let item = waiting_job(&a, &["connected"], json!({"event":"connected"})).await;
    edit(&a, &item, None, JobAction::Start).await.unwrap();
    let armed = wait_for(&a, &item, |r| r["listening"] == true).await;
    let elsewhere = row(&b, &item).await;
    assert_eq!(elsewhere["otherListener"], true);
    assert!(elsewhere.get("listening").is_none());
    assert_eq!(elsewhere["attempt"], armed["attempt"]);
    let paused = edit(&b, &item, Some(&elsewhere), JobAction::Pause)
        .await
        .unwrap();
    assert!(paused.get("otherListener").is_none());
    a.wake_jobs(&[(Connected, 1)].into()).await;
    assert_eq!(row(&a, &item).await, paused);
    let resumed = edit(&a, &item, Some(&paused), JobAction::Resume)
        .await
        .unwrap();
    let current = edit(&b, &item, Some(&resumed), JobAction::Resume)
        .await
        .unwrap();
    assert_ne!(resumed["attempt"], current["attempt"]);
    assert_eq!(current["listening"], true);
    assert_eq!(row(&a, &item).await["otherListener"], true);
    a.wake_jobs(&[(Connected, 2)].into()).await;
    assert_eq!(row(&b, &item).await, current);
    b.wake_jobs(&[(Connected, 1)].into()).await;
    wait_for(&a, &item, |r| r["status"] == "completed").await;
    wait_idle(&b).await;
    a.shutdown();
    b.shutdown();
}

#[tokio::test]
async fn undeclared_or_cancelled_event_waits_never_invoke_another_slice() {
    use crate::plugins::AutomationEvent::FilesChanged;
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let expected = json!({"event":"filesChanged"});
    let item = waiting_job(&host, &["input"], expected.clone()).await;
    edit(&host, &item, None, JobAction::Start).await.unwrap();
    let failed = wait_for(&host, &item, |r| r["status"] != "running").await;
    assert_eq!(failed["status"], "failed");
    assert!(failed.get("waitFor").is_none());
    let item = waiting_job(&host, &["filesChanged"], expected).await;
    edit(&host, &item, None, JobAction::Start).await.unwrap();
    let armed = wait_for(&host, &item, |r| r["status"] != "running").await;
    assert_eq!(armed["listening"], true);
    let cancelled = edit(&host, &item, Some(&armed), JobAction::Cancel)
        .await
        .unwrap();
    assert!(cancelled.get("waitFor").is_none());
    host.wake_jobs(&[(FilesChanged, 1)].into()).await;
    assert_eq!(row(&host, &item).await, cancelled);
    assert!(!stored(&host));
    host.registry
        .with_db(|db| {
            let rows: usize =
                db.query_row("SELECT COUNT(*) FROM plugin_job_waits", [], |r| r.get(0))?;
            assert_eq!(rows, 0);
            Ok(())
        })
        .unwrap();
}
