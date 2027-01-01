//! 临时插件库、独立执行器和真实 QuickJS 调用。连接收发由 driver 的内存通道单测覆盖。
use super::*;
use crate::plugins::{
    tests::{install_with_grants, javascript_bundle},
    AutomationEvent, Change, ExchangeChange,
};
use tokio::time::timeout;

const JOB: &str = "job:index";
const JS: &str = r#"
    export async function run(op, wire, host) {
        const {input} = JSON.parse(wire);
        if (op === 2) return {result:{text:'ok'}};
        if (input.checkpoint === null) {
            const {storage} = await host.step({storage:{op:'get',key:'entered'}});
            if (storage.value !== null) throw Error('replayed');
            await host.step({storage:{op:'set',key:'entered',value:'yes'}});
            return {result:{checkpoint:{cursor:1},waitFor:'reconnected',progress:25}};
        }
        if (input.checkpoint.cursor !== 1 || input.wake?.event !== 'reconnected') throw Error('wrong wake');
        return {result:{done:true}};
    }
"#;

fn spec(m: &mut Value, mode: &str, restore: bool) {
    m["api"] = json!("^2.13");
    m["permissions"] = json!({"required":[],"optional":[JOB,STORAGE_LOCAL,"tool:check"]});
    m["services"] = json!({
        "jobs":[{"id":"index","name":"索引","op":1,"waitFor":["reconnected"],
            "service":{"start":mode,"restore":restore}}],
        "tools":[{"id":"check","name":"核对","description":"核对索引","op":2,
            "parameters":{"type":"object","properties":{},"additionalProperties":false}}],
    });
}

fn grants() -> Vec<String> {
    vec![JOB.into(), STORAGE_LOCAL.into(), "tool:check".into()]
}

async fn install(host: &PluginManager, mode: &str, restore: bool) -> Installed {
    let bytes = javascript_bundle("demo.service", "1.0.0", JS, |m| spec(m, mode, restore));
    install_with_grants(host, &bytes, grants()).await.unwrap()
}

async fn row(host: &PluginManager, item: &Installed) -> Option<PluginJob> {
    host.jobs(item.manifest.id.clone(), item.revision.clone())
        .await
        .unwrap()
        .pop()
}

async fn until(
    host: &PluginManager,
    item: &Installed,
    condition: impl Fn(&PluginJob) -> bool,
) -> PluginJob {
    timeout(Duration::from_secs(10), async {
        loop {
            if let Some(r) = row(host, item).await.filter(|r| condition(r)) {
                return r;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

async fn edit(
    host: &PluginManager,
    item: &Installed,
    old: Option<&PluginJob>,
    action: JobAction,
) -> Option<PluginJob> {
    host.change_job(
        item.manifest.id.clone(),
        item.revision.clone(),
        "index".into(),
        old.map(|r| r.attempt.clone()),
        action,
        None,
    )
    .await
    .unwrap()
    .pop()
}

async fn ready(host: &PluginManager) {
    host.reconcile_services(true, false, true).await;
}

async fn demand(host: &PluginManager, item: &Installed) {
    host.demand_services(&item.manifest.id, &item.revision)
        .await;
}

async fn idle(host: &PluginManager) {
    timeout(Duration::from_secs(5), async {
        while host.execution.counts().0 != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[test]
fn service_schema_needs_213_and_rejects_private_events_invalid_modes_and_routes() {
    for declaration in [
        json!(null),
        json!([]),
        json!(["auto"]),
        json!({}),
        json!({"start":{"auto":null}}),
        json!({"start":"on_demand"}),
        json!({"start":"manual","typo":true}),
        json!({"start":"manual","background":null}),
        json!({"start":"auto","restore":"yes"}),
        json!({"start":"auto","route":null}),
        json!({"start":"auto","route":"missing"}),
    ] {
        assert!(parse(|m| m["services"]["jobs"][0]["service"] = declaration).is_err());
    }
    for event in [
        "activated",
        "deactivated",
        "updated",
        "accountChanged",
        "dependencyChanged",
        "message",
    ] {
        assert!(parse(|m| {
            m["services"]["jobs"][0]["service"] = json!({"start":"auto"});
            m["services"]["jobs"][0]["waitFor"] = json!([event]);
        })
        .is_err());
    }
    for private in [
        AutomationEvent::Activated,
        AutomationEvent::Deactivated,
        AutomationEvent::Updated,
        AutomationEvent::AccountChanged,
        AutomationEvent::DependencyChanged,
        AutomationEvent::Timer,
    ] {
        assert!(JobWait::from_event(private).is_none());
    }
    for mut manifest in [
        parse(|m| m["services"]["jobs"][0]["service"] = json!({"start":"onDemand"})).unwrap(),
        parse(|m| {
            m["services"]["jobs"][0]["waitFor"] =
                json!(["foreground", "networkOnline", "reconnected"])
        })
        .unwrap(),
    ] {
        manifest.platforms = vec!["windows".into(), "android".into()];
        let releases = [Release {
            manifest: &manifest,
            withdrawn: false,
        }];
        for platform in ["windows", "android"] {
            let current = Device {
                platform,
                ..Device::CURRENT
            };
            let old = Device {
                api: "2.12.99",
                ..current
            };
            assert_eq!(
                current.select_compatible(&manifest.id, &releases, None),
                Some(0)
            );
            assert_eq!(old.select_compatible(&manifest.id, &releases, None), None);
        }
    }
}

#[test]
fn managed_route_requires_separate_network_grant_and_fixed_get() {
    let stream = |m: &mut Value| {
        m["services"]["jobs"][0]["service"] = json!({"start":"manual","route":"inbox"});
        m["services"]["routes"] = json!([{"id":"inbox","name":"消息","method":"GET",
            "endpoint":"https://example.invalid/inbox","stream":"websocket"}]);
        m["permissions"]["optional"] = json!([JOB, STORAGE_LOCAL, "network:inbox"]);
    };
    for changes in [
        json!({"method":"POST","stream":"http"}),
        json!({"stream":null}),
        json!({"queryKeys":["q"]}),
        json!({"pathKeys":["path"]}),
        json!({"headerKeys":["X-Request-Id"]}),
    ] {
        assert!(parse(|m| {
            stream(m);
            m["services"]["routes"][0]
                .as_object_mut()
                .unwrap()
                .extend(changes.as_object().unwrap().clone());
        })
        .is_err());
    }
    assert!(parse(|m| {
        stream(m);
        m["permissions"] = json!({"required":[JOB,STORAGE_LOCAL],"optional":["network:inbox"]});
    })
    .is_err());
    let manifest = parse(stream).unwrap();
    assert!(manifest
        .check_grants(&[JOB.into(), STORAGE_LOCAL.into()])
        .is_err());
    assert!(manifest
        .check_grants(&[JOB.into(), STORAGE_LOCAL.into(), "network:inbox".into()])
        .is_ok());
    let job = &manifest.services.as_ref().unwrap().jobs[0];
    assert!(waiting::extra_capacity(job, Some(JobWait::Message)).is_ok());
    assert!(job.valid_input(
        &json!({"jobId":"index","checkpoint":{},"wake":{"event":"message","text":"消息"}})
    ));
    assert!(!job.valid_input(&json!({"jobId":"index","checkpoint":{},"wake":{"event":"message"}})));
    assert!(!job.valid_input(&json!({"jobId":"index","checkpoint":{},"wake":{"event":"message","text":"消息","route":"other"}})));
}

#[test]
fn timer_and_message_frames_are_disjoint() {
    assert!(Step::parse(json!({"checkpoint":{},"waitFor":"message","send":"hi"})).is_ok());
    assert!(Step::parse(json!({"checkpoint":{},"waitFor":"timer","delaySeconds":1})).is_ok());
    for invalid in [
        json!({"checkpoint":{},"waitFor":"timer","delaySeconds":0}),
        json!({"checkpoint":{},"waitFor":"timer","delaySeconds":1.5}),
        json!({"checkpoint":{},"waitFor":"timer","delaySeconds":1,"send":"hi"}),
        json!({"checkpoint":{},"waitFor":"message","delaySeconds":1}),
        json!({"checkpoint":{},"waitFor":"message","send":null}),
        json!({"checkpoint":{},"waitFor":"input","send":"hi"}),
        json!({"checkpoint":{},"send":"hi"}),
    ] {
        assert!(Step::parse(invalid).is_err());
    }
}

#[tokio::test]
async fn auto_service_deduplicates_and_user_pause_stop_and_clear_survive_refresh() {
    let tmp = tempfile::tempdir().unwrap();
    let mut a = PluginManager::new(tmp.path());
    a.execution = Execution::with_slots(2);
    let b = PluginManager::new(tmp.path());
    let item = install(&a, "auto", true).await;
    tokio::join!(ready(&a), ready(&a));
    let first = until(&a, &item, |r| r.listening).await;
    assert_eq!(first.wait_for, Some(JobWait::Reconnected));
    assert_eq!(first.progress, Some(25));
    let target = Target::from(&ExtensionTarget::from(&item));
    let slot = timeout(
        Duration::from_secs(1),
        a.execution.reserve_automation(&target, 1),
    )
    .await
    .unwrap()
    .unwrap();
    drop(slot);
    ready(&b).await;
    let other = row(&b, &item).await.unwrap();
    assert_eq!(other.attempt, first.attempt);
    assert!(!other.listening);
    if !cfg!(mobile) {
        assert!(other.other_listener);
    }
    let paused = edit(&a, &item, Some(&first), JobAction::Pause)
        .await
        .unwrap();
    idle(&a).await;
    tokio::join!(ready(&a), ready(&b), demand(&a, &item));
    a.wake_jobs(&[(AutomationEvent::Reconnected, 10)].into())
        .await;
    let row1 = row(&a, &item).await.unwrap();
    assert_eq!(row1.attempt, paused.attempt);
    assert!(!row1.listening && !row1.suspended);
    let resumed = edit(&a, &item, Some(&paused), JobAction::Resume)
        .await
        .unwrap();
    assert!(resumed.listening);
    let stopped = edit(&b, &item, Some(&resumed), JobAction::Cancel)
        .await
        .unwrap();
    ready(&a).await;
    assert_eq!(row(&a, &item).await.unwrap().status, "cancelled");
    assert!(edit(&a, &item, Some(&stopped), JobAction::Clear)
        .await
        .is_none());
    ready(&b).await;
    assert!(row(&a, &item).await.is_none());
    let next = a
        .change(
            item.manifest.id.clone(),
            item.revision.clone(),
            Change::Permissions,
            grants(),
            Uuid::new_v4().to_string(),
        )
        .await
        .unwrap()
        .unwrap();
    ready(&a).await;
    assert!(row(&a, &next).await.is_none());
    idle(&a).await;
    a.shutdown();
    b.shutdown();
}

#[tokio::test]
async fn demand_uses_only_a_real_authorized_call_and_manual_never_starts_implicitly() {
    let tmp = tempfile::tempdir().unwrap();
    let host = PluginManager::new(tmp.path());
    let item = install(&host, "onDemand", true).await;
    demand(&host, &item).await;
    assert!(row(&host, &item).await.is_none());
    let scheduler = tokio::spawn(host.clone().run_automations());
    timeout(Duration::from_secs(5), async {
        while !host.registry.automations.running() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    host.demand_services(&item.manifest.id, "not-current").await;
    let target = ExtensionTarget::from(&item);
    assert!(host
        .invoke_extension(
            &target,
            ExtensionCall::Tool("missing"),
            json!({"arguments":{}}),
            ExtensionContext::default()
        )
        .await
        .is_err());
    assert!(row(&host, &item).await.is_none());
    host.invoke_extension(
        &target,
        ExtensionCall::Tool("check"),
        json!({"arguments":{}}),
        ExtensionContext::default(),
    )
    .await
    .unwrap();
    let armed = until(&host, &item, |r| r.listening).await;
    edit(&host, &item, Some(&armed), JobAction::Cancel)
        .await
        .unwrap();
    demand(&host, &item).await;
    assert_eq!(row(&host, &item).await.unwrap().status, "cancelled");
    let bytes = javascript_bundle("demo.manual", "1.0.0", JS, |m| spec(m, "manual", false));
    let manual = install_with_grants(&host, &bytes, grants()).await.unwrap();
    ready(&host).await;
    demand(&host, &manual).await;
    assert!(row(&host, &manual).await.is_none());
    edit(&host, &manual, None, JobAction::Start).await.unwrap();
    let active = until(&host, &manual, |r| r.listening).await;
    let revoked = host
        .change(
            manual.manifest.id.clone(),
            manual.revision.clone(),
            Change::Permissions,
            vec![STORAGE_LOCAL.into()],
            Uuid::new_v4().to_string(),
        )
        .await
        .unwrap()
        .unwrap();
    idle(&host).await;
    host.wake_jobs(&[(AutomationEvent::Reconnected, 2)].into())
        .await;
    assert!(row(&host, &revoked).await.is_none());
    assert!(host
        .change_job(
            manual.manifest.id,
            manual.revision,
            "index".into(),
            Some(active.attempt),
            JobAction::Resume,
            None
        )
        .await
        .is_err());
    host.shutdown();
    scheduler.await.unwrap();
}

#[tokio::test]
async fn only_armed_waits_restore_and_only_when_opted_in() {
    for restore in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let first = PluginManager::new(tmp.path());
        let item = install(&first, "auto", restore).await;
        ready(&first).await;
        let before = until(&first, &item, |r| r.listening).await;
        first.shutdown();
        idle(&first).await;
        drop(first);
        let second = PluginManager::new(tmp.path());
        second.notify_automation(AutomationEvent::Reconnected);
        ready(&second).await;
        let current = row(&second, &item).await.unwrap();
        assert_eq!(current.listening, restore);
        assert_eq!(current.attempt != before.attempt, restore);
        second
            .wake_jobs(
                &[
                    (AutomationEvent::Reconnected, 1),
                    (AutomationEvent::Updated, 2),
                ]
                .into(),
            )
            .await;
        assert_eq!(row(&second, &item).await.unwrap().attempt, current.attempt);
        if restore {
            second
                .wake_jobs(&[(AutomationEvent::Reconnected, 3)].into())
                .await;
            until(&second, &item, |r| r.status == "completed").await;
        }
        idle(&second).await;
        second.shutdown();
    }
}

#[cfg(not(mobile))]
#[tokio::test]
async fn foreign_process_lease_expires_but_an_executing_slice_is_never_replayed() {
    let tmp = tempfile::tempdir().unwrap();
    let host = PluginManager::new(tmp.path());
    let item = install(&host, "auto", true).await;
    ready(&host).await;
    let first = until(&host, &item, |r| r.listening).await;
    host.shutdown();
    idle(&host).await;
    let other = PluginManager::new(tmp.path());
    other
        .registry
        .with_db(|db| {
            db.execute(
                "UPDATE plugin_jobs SET owner=?1,status='running',updated_at=?2",
                params![u32::MAX, now()],
            )?;
            Ok(())
        })
        .unwrap();
    ready(&other).await;
    let live = row(&other, &item).await.unwrap();
    assert!(live.other_listener);
    assert_eq!(live.attempt, first.attempt);
    other
        .registry
        .with_db(|db| {
            db.execute("UPDATE plugin_jobs SET updated_at=0", [])?;
            Ok(())
        })
        .unwrap();
    ready(&other).await;
    let restored = until(&other, &item, |r| r.listening).await;
    assert_ne!(restored.attempt, first.attempt);
    other.shutdown();
    idle(&other).await;
    let restarted = PluginManager::new(tmp.path());
    restarted
        .registry
        .with_db(|db| {
            waiting::disarm(db, &item.revision, "index")?;
            db.execute(
                "UPDATE plugin_jobs SET status='running',owner=?1,updated_at=0",
                [u32::MAX],
            )?;
            Ok(())
        })
        .unwrap();
    ready(&restarted).await;
    let expired = row(&restarted, &item).await.unwrap();
    assert_eq!(expired.status, "interrupted");
    assert_eq!(expired.attempt, restored.attempt);
    idle(&restarted).await;
}

#[tokio::test]
async fn dependencies_must_be_ready_and_reselection_invalidates_the_listener() {
    let tmp = tempfile::tempdir().unwrap();
    let host = PluginManager::new(tmp.path());
    let peer = PluginManager::new(tmp.path());
    let bytes = javascript_bundle("demo.consumer", "1.0.0", JS, |m| {
        spec(m, "auto", true);
        m["services"]["requires"] = json!([{"id":"echo","name":"响应","version":"^1"}]);
        m["permissions"]["required"] = json!(["require:echo"]);
    });
    let mut g = grants();
    g.push("require:echo".into());
    let item = install_with_grants(&host, &bytes, g).await.unwrap();
    ready(&host).await;
    assert!(row(&host, &item).await.is_none());
    let provider = javascript_bundle("demo.provider", "1.0.0", JS, |m| {
        m["permissions"]["required"] = json!(["provide:echo"]);
        m["services"] = json!({"provides":[{"id":"echo","name":"响应","op":1,"version":"1.0.0",
            "parameters":{"type":"object"},"returns":{"type":"object"}}]});
    });
    let provider = install_with_grants(&host, &provider, vec!["provide:echo".into()])
        .await
        .unwrap();
    for connect in [true, false] {
        let edge = peer.exchange_bindings().await.unwrap().pop().unwrap();
        peer.select_exchange(ExchangeChange {
            consumer_id: edge.consumer_id,
            consumer_revision: edge.consumer_revision,
            id: edge.id,
            kind: edge.kind,
            selection: edge.selection,
            plugin_id: connect.then(|| provider.manifest.id.clone()),
            revision: connect.then(|| provider.revision.clone()),
        })
        .await
        .unwrap();
        ready(&host).await;
        if connect {
            until(&host, &item, |r| r.listening).await;
        } else {
            let invalidated = row(&host, &item).await.unwrap();
            assert_eq!(invalidated.status, "failed");
            assert!(!invalidated.listening);
        }
    }
    idle(&host).await;
}

#[tokio::test]
async fn offline_suspends_only_the_armed_service_and_user_can_override_resume() {
    let tmp = tempfile::tempdir().unwrap();
    let host = PluginManager::new(tmp.path());
    // 授权但只等待本机事件，绝不发起握手。切换在线状态与注册消息监听走同一策略。
    let bytes = javascript_bundle("demo.online", "1.0.0", JS, |m| {
        spec(m, "auto", false);
        m["services"]["jobs"][0]["service"]["route"] = json!("feed");
        m["services"]["routes"] = json!([{"id":"feed","name":"订阅","method":"GET",
            "stream":"http","endpoint":"https://example.invalid/feed"}]);
        m["permissions"]["optional"]
            .as_array_mut()
            .unwrap()
            .push(json!("network:feed"));
    });
    let mut permissions = grants();
    permissions.push("network:feed".into());
    let item = install_with_grants(&host, &bytes, permissions)
        .await
        .unwrap();
    host.reconcile_services(true, false, false).await;
    assert!(row(&host, &item).await.is_none());
    ready(&host).await;
    let first = until(&host, &item, |r| r.listening).await;
    host.reconcile_services(true, false, false).await;
    idle(&host).await;
    let paused = row(&host, &item).await.unwrap();
    assert!(paused.suspended && !paused.listening);
    host.wake_jobs(&[(AutomationEvent::Reconnected, 1)].into())
        .await;
    ready(&host).await;
    let current = row(&host, &item).await.unwrap();
    assert!(current.listening && !current.suspended);
    assert_ne!(first.attempt, current.attempt);
    host.reconcile_services(true, false, false).await;
    idle(&host).await;
    edit(&host, &item, Some(&current), JobAction::Pause)
        .await
        .unwrap();
    ready(&host).await;
    let stopped = row(&host, &item).await.unwrap();
    assert_eq!(stopped.status, "paused");
    assert!(!stopped.suspended && !stopped.listening);
    idle(&host).await;
}

#[tokio::test]
async fn online_event_that_reactivates_a_service_is_delivered_once() {
    let tmp = tempfile::tempdir().unwrap();
    let host = PluginManager::new(tmp.path());
    let source = JS.replace("reconnected", "networkOnline");
    let bytes = javascript_bundle("demo.online", "1.0.0", &source, |m| {
        spec(m, "auto", false);
        let job = &mut m["services"]["jobs"][0];
        job["service"]["route"] = json!("feed");
        job["waitFor"] = json!(["networkOnline"]);
        m["services"]["routes"] = json!([{"id":"feed","name":"订阅","method":"GET",
            "stream":"http","endpoint":"https://example.invalid/feed"}]);
        m["permissions"]["optional"]
            .as_array_mut()
            .unwrap()
            .push(json!("network:feed"));
    });
    let mut permissions = grants();
    permissions.push("network:feed".into());
    let item = install_with_grants(&host, &bytes, permissions)
        .await
        .unwrap();
    ready(&host).await;
    until(&host, &item, |r| r.listening).await;
    host.reconcile_services(true, false, false).await;
    idle(&host).await;
    ready(&host).await;
    host.wake_jobs(&[(AutomationEvent::NetworkOnline, 2)].into())
        .await;
    until(&host, &item, |r| r.status == "completed").await;
    idle(&host).await;
}

#[tokio::test]
async fn timer_has_no_instance_and_cannot_wake_a_paused_service() {
    let tmp = tempfile::tempdir().unwrap();
    let mut host = PluginManager::new(tmp.path());
    host.execution = Execution::with_slots(2);
    let source = r#"export function run(op,wire){
        const {input} = JSON.parse(wire);
        if (!input.checkpoint) return {result:{checkpoint:{i:1},waitFor:'timer',delaySeconds:1}};
        if (input.wake.event !== 'timer' || input.checkpoint.i !== 1) throw Error('invalid timer');
        return {result:{done:true}};
    }"#;
    let bytes = javascript_bundle("demo.timer", "1.0.0", source, |m| {
        spec(m, "auto", true);
        m["services"]["jobs"][0]["waitFor"] = json!(["timer"]);
    });
    let item = install_with_grants(&host, &bytes, grants()).await.unwrap();
    ready(&host).await;
    let live = until(&host, &item, |r| r.listening).await;
    let target = Target::from(&ExtensionTarget::from(&item));
    let slot = timeout(
        Duration::from_millis(500),
        host.execution.reserve_automation(&target, 1),
    )
    .await
    .unwrap()
    .unwrap();
    let paused = edit(&host, &item, Some(&live), JobAction::Pause)
        .await
        .unwrap();
    drop(slot);
    idle(&host).await;
    ready(&host).await;
    assert!(!row(&host, &item).await.unwrap().listening);
    edit(&host, &item, Some(&paused), JobAction::Resume)
        .await
        .unwrap();
    until(&host, &item, |r| r.status == "completed").await;
    idle(&host).await;
}
