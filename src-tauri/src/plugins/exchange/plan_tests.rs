//! 按用户路径从本地临时库安装、检查、确认，再从实际调用和事件快照复核。
use super::*;

async fn preview(host: &PluginManager, item: &Installed) -> Value {
    let plan = host
        .dependency_plan(item.manifest.id.clone(), item.revision.clone())
        .await
        .unwrap();
    serde_json::to_value(plan).unwrap()
}

async fn apply(
    host: &PluginManager,
    item: &Installed,
    plan: &Value,
) -> Result<Vec<ExchangeBinding>> {
    host.apply_dependencies(
        item.manifest.id.clone(),
        item.revision.clone(),
        plan["fingerprint"].as_str().unwrap().to_owned(),
    )
    .await
}

/// 每个节点按名称提供一个服务，可要求另一个节点。安装顺序不决定调用顺序。
async fn node(host: &PluginManager, id: &str, needs: Option<&str>) -> Installed {
    let offer = format!("provide:{id}");
    let mut services = json!({
        "provides":[{"id":id,"name":"测试","version":"1.3.1","op":2}]
    });
    let mut grants = vec![offer.as_str()];
    let dependency;
    if let Some(name) = needs {
        dependency = format!("require:{name}");
        grants.push(&dependency);
        services["requires"] = json!([{"id":name,"name":"下游","version":"^1"}]);
    }
    install(host, &declarations(id, &grants, &[], services), &grants).await
}

#[tokio::test]
async fn unique_chain_is_reviewed_bottom_up_and_frozen_for_the_next_task_only() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let root = node(&host, "report", Some("render")).await;
    let relay = node(&host, "render", Some("convert")).await;
    let leaf = node(&host, "convert", None).await;
    let original = host.exchange_snapshot().await.unwrap();
    let draft = preview(&host, &root).await;
    assert_eq!(draft["ready"], true);
    let steps = draft["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2);
    for (step, (consumer, target)) in steps.iter().zip([(&relay, &leaf), (&root, &relay)]) {
        assert_eq!(step["status"], "connect");
        assert_eq!(step["binding"]["consumerId"], consumer.manifest.id);
        assert_eq!(step["binding"]["selection"], "");
        assert_eq!(step["target"]["pluginId"], target.manifest.id);
        assert_eq!(step["target"]["version"], "1.3.1");
    }
    assert_eq!(preview(&host, &root).await, draft);
    assert!(host
        .exchange_bindings()
        .await
        .unwrap()
        .iter()
        .all(|r| r.plugin_id.is_none()));
    let outside = node(&host, "other", Some("absent")).await;
    let rows = apply(&host, &root, &draft).await.unwrap();
    assert_eq!(rows.len(), 3);
    assert!(row(&host, &outside, Capability).await.plugin_id.is_none());
    assert!(original.check_required("report", &root.revision).is_err());
    let restored = PluginManager::new(dir.path());
    let snap = restored.exchange_snapshot().await.unwrap();
    snap.check_required("report", &root.revision).unwrap();
    let to_leaf = snap
        .call("render", &relay.revision, "convert")
        .unwrap()
        .unwrap();
    verify(&restored, &to_leaf).unwrap();
    assert!(matches!(
        apply(&host, &root, &draft).await,
        Err(PluginError::Conflict)
    ));
    let done = preview(&host, &root).await;
    assert_eq!(done["ready"], true);
    assert!(done["steps"]
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s["status"] == "ready"));
    assert!(matches!(
        apply(&host, &root, &done).await,
        Err(PluginError::Denied(_))
    ));
    assert_eq!(restored.exchange_bindings().await.unwrap(), rows);
    let down = row(&host, &relay, Capability).await;
    host.select_exchange(change(&down, None)).await.unwrap();
    assert!(verify(&restored, &to_leaf).is_err());
    let revoked = preview(&host, &root).await;
    assert_eq!(revoked["ready"], false);
    assert_eq!(revoked["steps"][0]["status"], "stale");
    assert_eq!(revoked["steps"][1]["status"], "blocked");
    assert!(apply(&host, &root, &revoked).await.is_err());
}

#[tokio::test]
async fn direct_manual_choices_survive_downstream_repair_and_multiple_matches() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let root = node(&host, "root", Some("relay")).await;
    let relay = node(&host, "relay", Some("backend")).await;
    let manual = choose(&host, &root, Capability, &relay).await;
    assert!(manual.waiting_for_dependencies);
    let broken = preview(&host, &root).await;
    assert_eq!(broken["steps"][0]["status"], "missing");
    assert_eq!(broken["steps"][1]["status"], "blocked");
    // 即使新加了一个已就绪的实现，原选择也只补自己的下游。
    let grants = ["provide:relay"];
    install(
        &host,
        &declarations(
            "alternative",
            &grants,
            &[],
            json!({
                "provides":[{"id":"relay","name":"另一个实现","version":"1.9.0","op":2}]
            }),
        ),
        &grants,
    )
    .await;
    assert_eq!(preview(&host, &root).await["ready"], false);
    node(&host, "backend", None).await;
    let fixed = preview(&host, &root).await;
    assert_eq!(fixed["steps"][0]["status"], "connect");
    assert_eq!(fixed["steps"][1]["status"], "ready");
    assert_eq!(fixed["steps"][1]["binding"]["selection"], manual.selection);
    apply(&host, &root, &fixed).await.unwrap();
    let complete = row(&host, &root, Capability).await;
    assert_eq!(complete.selection, manual.selection);
    assert_eq!(complete.revision, Some(relay.revision));
}

#[tokio::test]
async fn diagnostics_distinguish_permissions_versions_ambiguity_and_optional_degradation() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let consumer = install(&host, &importer("client", true), IMPORTS).await;
    let optional = install(&host, &importer("maybe", false), &IMPORTS[..1]).await;
    let initial = preview(&host, &consumer).await;
    assert_eq!(initial["steps"][0]["status"], "missing");
    // 版本不符的服务不能引导用户去多授一项无用的权限，同一包的事件可用。
    install(&host, &exporter("old", "1.1.0"), &EXPORTS[1..]).await;
    let incompatible = preview(&host, &consumer).await;
    assert_eq!(incompatible["steps"][0]["status"], "incompatible");
    assert_eq!(incompatible["steps"][1]["status"], "connect");
    assert!(apply(&host, &consumer, &incompatible).await.is_err());
    assert!(row(&host, &consumer, Event).await.selection.is_empty());
    install(&host, &exporter("locked", "1.2.0"), &[]).await;
    let denied = preview(&host, &consumer).await;
    assert_eq!(denied["steps"][0]["status"], "unauthorized");
    let first = install(&host, &exporter("first", "1.2.9"), &EXPORTS[..1]).await;
    let one = preview(&host, &consumer).await;
    assert_eq!(one["ready"], true);
    assert_eq!(one["steps"][0]["target"]["pluginId"], "first");
    assert_eq!(one["steps"][1]["target"]["pluginId"], "old");
    let skip = preview(&host, &optional).await;
    assert_eq!(skip["ready"], true);
    assert_eq!(skip["steps"][0]["status"], "optional");
    assert_eq!(skip["steps"][1]["status"], "unauthorized");
    assert!(apply(&host, &optional, &skip).await.is_err());
    install(&host, &exporter("second", "1.9.9"), &EXPORTS[..1]).await;
    let ambiguous = preview(&host, &consumer).await;
    assert_eq!(ambiguous["steps"][0]["status"], "ambiguous");
    assert_eq!(ambiguous["ready"], false);
    assert!(apply(&host, &consumer, &ambiguous).await.is_err());
    assert!(matches!(
        apply(&host, &consumer, &one).await,
        Err(PluginError::Conflict)
    ));
    let chosen = choose(&host, &consumer, Capability, &first).await;
    let explicit = preview(&host, &consumer).await;
    assert_eq!(explicit["steps"][0]["status"], "ready");
    assert_eq!(explicit["steps"][0]["target"]["pluginId"], "first");
    apply(&host, &consumer, &explicit).await.unwrap();
    assert_eq!(row(&host, &consumer, Capability).await, chosen);
    assert!(host
        .exchange_snapshot()
        .await
        .unwrap()
        .available("maybe", &optional.revision)
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn stale_provider_never_redirects_and_clearing_a_required_link_is_sticky() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let consumer = install(&host, &importer("reader", true), IMPORTS).await;
    let provider = install(&host, &exporter("source", "1.3.1"), EXPORTS).await;
    let first = preview(&host, &consumer).await;
    apply(&host, &consumer, &first).await.unwrap();
    install(&host, &exporter("replacement", "1.5.0"), EXPORTS).await;
    host.change(
        provider.manifest.id,
        provider.revision,
        Change::Remove,
        vec![],
        request(),
    )
    .await
    .unwrap();
    let stale = preview(&host, &consumer).await;
    assert_eq!(stale["ready"], false);
    assert_eq!(stale["steps"][0]["status"], "stale");
    assert_eq!(stale["steps"][1]["status"], "stale");
    assert!(apply(&host, &consumer, &stale).await.is_err());
    assert_eq!(
        row(&host, &consumer, Capability).await.plugin_id.as_deref(),
        Some("source")
    );
    let old = row(&host, &consumer, Capability).await;
    host.select_exchange(change(&old, None)).await.unwrap();
    let cleared = preview(&host, &consumer).await;
    assert_eq!(cleared["steps"][0]["status"], "stale");
    assert!(cleared["steps"][0]["binding"]["pluginId"].is_null());
}

#[tokio::test]
async fn pure_service_cycle_is_blocked_but_event_callbacks_are_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let root = node(&host, "root", Some("a")).await;
    let a = node(&host, "a", Some("b")).await;
    let b = node(&host, "b", Some("a")).await;
    let draft = preview(&host, &root).await;
    assert_eq!(draft["ready"], false);
    assert_eq!(draft["steps"][0]["status"], "cycle");
    assert_eq!(draft["steps"][1]["status"], "cycle");
    assert_eq!(draft["steps"][2]["status"], "blocked");
    assert!(apply(&host, &root, &draft).await.is_err());
    let saved = choose(&host, &a, Capability, &b).await;
    let link = row(&host, &b, Capability).await;
    assert!(matches!(
        host.select_exchange(change(&link, Some(&a))).await,
        Err(PluginError::Denied(_))
    ));
    assert_eq!(row(&host, &a, Capability).await, saved);
    assert_eq!(row(&host, &b, Capability).await, link);

    // 同一对插件可以在依赖服务的同时订阅回调。事件边不等同于同步调用。
    let keys = ["require:remote.service", "publish:updated"];
    let provider = install(
        &host,
        &declarations(
            "sender",
            &keys,
            &[],
            json!({
                "requires":[{"id":"remote.service","version":"^1","name":"接收"}],
                "publishes":[{"id":"updated","version":"1.1.0","name":"通知"}]
            }),
        ),
        &keys,
    )
    .await;
    let keys = ["provide:remote.service", "subscribe:updated"];
    let receiver = install(
        &host,
        &declarations(
            "receiver",
            &keys,
            &[],
            json!({
                "provides":[{"id":"remote.service","version":"1.0.0","name":"接收","op":2}],
                "subscribes":[{"id":"updated","version":"^1","name":"通知","op":3}]
            }),
        ),
        &keys,
    )
    .await;
    let event = preview(&host, &receiver).await;
    assert_eq!(event["ready"], true);
    apply(&host, &receiver, &event).await.unwrap();
    let snap = host.exchange_snapshot().await.unwrap();
    let peers = snap
        .subscribers("sender", &provider.revision, "updated")
        .unwrap();
    assert_eq!(peers[0].target.id, receiver.manifest.id);
    assert_eq!(
        snap.available("sender", &provider.revision).unwrap(),
        ["remote.service"]
    );
}

#[tokio::test]
async fn interrupted_writes_and_competing_windows_cannot_leave_half_of_a_plan_applied() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let other = PluginManager::new(dir.path());
    let root = node(&host, "report", Some("render")).await;
    let relay = node(&host, "render", Some("convert")).await;
    node(&host, "convert", None).await;
    let draft = preview(&host, &root).await;
    assert!(matches!(
        apply(&host, &relay, &draft).await,
        Err(PluginError::Conflict)
    ));
    let mut forged = draft.clone();
    forged["fingerprint"] = json!("changed");
    assert!(matches!(
        apply(&host, &root, &forged).await,
        Err(PluginError::Conflict)
    ));
    host.registry
        .with_db(|db| {
            db.execute_batch(
                "CREATE TEMP TRIGGER reject_last BEFORE INSERT ON plugin_exchange_bindings
          WHEN NEW.consumer_id='report' BEGIN SELECT RAISE(ABORT,'simulated write failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        apply(&host, &root, &draft).await,
        Err(PluginError::Storage)
    ));
    assert_eq!(preview(&other, &root).await, draft);
    host.registry
        .with_db(|db| {
            db.execute_batch("DROP TRIGGER reject_last")?;
            Ok(())
        })
        .unwrap();
    let result = tokio::join!(apply(&host, &root, &draft), apply(&other, &root, &draft));
    assert!(matches!(
        result,
        (Ok(_), Err(PluginError::Conflict)) | (Err(PluginError::Conflict), Ok(_))
    ));
    assert!(host
        .exchange_bindings()
        .await
        .unwrap()
        .iter()
        .all(|r| r.revision.is_some()));
}

#[tokio::test]
async fn approval_must_match_provider_revision_and_current_consumer() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let root = node(&host, "caller", Some("worker")).await;
    let worker = node(&host, "worker", None).await;
    let draft = preview(&host, &root).await;
    host.configure(
        worker.manifest.id,
        worker.revision,
        ServiceChange::ClearData,
        request(),
    )
    .await
    .unwrap();
    assert!(matches!(
        apply(&host, &root, &draft).await,
        Err(PluginError::Conflict)
    ));
    assert!(row(&host, &root, Capability).await.selection.is_empty());
    let draft = preview(&host, &root).await;
    node(&host, "caller", Some("worker")).await;
    assert!(matches!(
        apply(&host, &root, &draft).await,
        Err(PluginError::Conflict)
    ));
    assert!(host
        .dependency_plan(root.manifest.id, root.revision)
        .await
        .is_err());
}

#[tokio::test]
async fn confirmed_dependency_runs_through_the_unified_step_and_stops_after_revocation() {
    use crate::plugins::{package, tests::archive_with};
    let dir = tempfile::tempdir().unwrap();
    let mut host = PluginManager::new(dir.path());
    host.execution = crate::plugins::execution::Execution::with_slots(2);
    let archive = |id: &str, script: &str, grant: &str, services: Value| {
        archive_with(
            json!({
                "formatVersion":1,"api":"^2.8","version":"1.0.0","name":id,"id":id,
                "runtime":"javascript","bufferBytes":4096,"moduleSha256":package::digest(script.as_bytes()),
                "platforms":[std::env::consts::OS],
                "permissions":{"required":[grant],"optional":[]},
                "services":services,"actions":[{"id":"execute","op":1,"name":"运行"}]
            }),
            script.as_bytes().to_vec(),
        )
    };
    let caller = install(
        &host,
        &archive(
            "client",
            r#"
        export async function run(op,input,host) {
            const value=JSON.parse(input);
            if(value.available[0]!=="echo") throw Error();
            const out=await host.step({service:{capability:{id:'echo',input:{text:value.input}}}});
            return {result:out.response.result.text};
        }"#,
            "require:echo",
            json!({"requires":[{"id":"echo","version":"^1","name":"回传"}]}),
        ),
        &["require:echo"],
    )
    .await;
    let source = install(
        &host,
        &archive(
            "server",
            r#"
        export function run(op,input) {
            return {result:{text:JSON.parse(input).input.arguments.text.toUpperCase()}};
        }"#,
            "provide:echo",
            json!({"provides":[{"id":"echo","version":"1.2.3","name":"回传","op":2}]}),
        ),
        &["provide:echo"],
    )
    .await;
    let invoke = || {
        host.run(
            "client".into(),
            caller.revision.clone(),
            "execute".into(),
            "test".into(),
            request(),
        )
    };
    let draft = preview(&host, &caller).await;
    assert!(invoke().await.is_err());
    apply(&host, &caller, &draft).await.unwrap();
    assert_eq!(invoke().await.unwrap().output, "TEST");
    host.change(
        source.manifest.id,
        source.revision,
        Change::Disable,
        vec![],
        request(),
    )
    .await
    .unwrap();
    assert!(invoke().await.is_err());
}
