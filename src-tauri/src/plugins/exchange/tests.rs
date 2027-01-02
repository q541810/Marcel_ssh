use super::*;
use crate::plugins::execution::Target;
use crate::plugins::tests::{bundle_with, ECHO};
use crate::plugins::{Change, ServiceChange};
use serde_json::{json, Value};
use ExchangeKind::{Capability, Event};

#[path = "component_tests.rs"]
mod component_tests;
#[path = "module_tests.rs"]
mod module_tests;
#[path = "plan_tests.rs"]
mod plan_tests;

const EXPORTS: &[&str] = &["provide:demo.transform", "publish:demo.transformed"];
const IMPORTS: &[&str] = &["require:demo.transform", "subscribe:demo.transformed"];

fn request() -> String {
    Uuid::new_v4().to_string()
}

fn declarations(id: &str, required: &[&str], optional: &[&str], services: Value) -> Vec<u8> {
    bundle_with(id, "9.8.7", ECHO, |manifest| {
        manifest["api"] = json!("^2.5");
        manifest["name"] = json!(format!("插件 {id}"));
        manifest["permissions"] = json!({"required": required, "optional": optional});
        manifest["services"] = services;
    })
}

fn exporter(id: &str, version: &str) -> Vec<u8> {
    declarations(
        id,
        &[],
        EXPORTS,
        json!({
            "provides":[{"id":"demo.transform","name":"格式化","version":version,"op":2}],
            "publishes":[{"id":"demo.transformed","name":"格式化完成","version":"1.1.0"}]
        }),
    )
}

fn importer(id: &str, required: bool) -> Vec<u8> {
    let (required, optional) = if required {
        (IMPORTS, &[][..])
    } else {
        (&[][..], IMPORTS)
    };
    declarations(
        id,
        required,
        optional,
        json!({
            "requires":[{"id":"demo.transform","name":"格式化","version":"^1.2"}],
            "subscribes":[{"id":"demo.transformed","name":"格式化完成","version":"^1","op":2}]
        }),
    )
}

async fn install(manager: &PluginManager, bundle: &[u8], grants: &[&str]) -> Installed {
    let preview = manager
        .inspect(async { Ok(bundle.to_vec()) }, request())
        .await
        .unwrap();
    manager
        .install(
            async { Ok(bundle.to_vec()) },
            preview.digest,
            preview.current.map(|item| item.revision),
            grants.iter().map(|s| s.to_string()).collect(),
            request(),
        )
        .await
        .unwrap()
}

async fn row(manager: &PluginManager, item: &Installed, kind: ExchangeKind) -> ExchangeBinding {
    manager
        .exchange_bindings()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.kind == kind && r.consumer_id == item.manifest.id)
        .unwrap()
}

fn change(row: &ExchangeBinding, target: Option<&Installed>) -> ExchangeChange {
    ExchangeChange {
        consumer_id: row.consumer_id.clone(),
        consumer_revision: row.consumer_revision.clone(),
        kind: row.kind,
        id: row.id.clone(),
        selection: row.selection.clone(),
        plugin_id: target.map(|p| p.manifest.id.clone()),
        revision: target.map(|p| p.revision.clone()),
    }
}

async fn choose(
    manager: &PluginManager,
    item: &Installed,
    kind: ExchangeKind,
    target: &Installed,
) -> ExchangeBinding {
    let prior = row(manager, item, kind).await;
    let rows = manager
        .select_exchange(change(&prior, Some(target)))
        .await
        .unwrap();
    rows.into_iter()
        .find(|r| r.kind == kind && r.consumer_id == item.manifest.id)
        .unwrap()
}

fn verify(manager: &PluginManager, route: &ExchangeRoute) -> Result<()> {
    manager.registry.with_db(|db| route.check(db))
}

fn graph(manager: &PluginManager) -> Impact {
    manager.registry.with_db(|db| impact(db)).unwrap()
}

#[tokio::test]
async fn dependency_selections_track_consumer_choices_and_transitive_required_routes_only() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let keys = [
        "require:demo.transform",
        "subscribe:demo.transformed",
        "publish:demo.transformed",
    ];
    let relay = install(
        &host,
        &declarations(
            "relay",
            &keys[..1],
            &keys[1..],
            json!({
                "requires":[{"id":"demo.transform","name":"转换","version":"^1"}],
                "subscribes":[{"id":"demo.transformed","name":"通知","version":"^1","op":2}],
                "publishes":[{"id":"demo.transformed","name":"转发","version":"1.0.0"}]
            }),
        ),
        &keys,
    )
    .await;
    let leaf = install(&host, &exporter("leaf", "1.2.0"), EXPORTS).await;
    let entry = install(&host, &importer("entry", true), IMPORTS).await;
    let optional = install(&host, &importer("optional", false), IMPORTS).await;
    let denied = install(&host, &importer("denied", false), &[]).await;
    let empty = host.exchange_snapshot().await.unwrap();
    assert!(empty
        .dependency_selections("entry", &entry.revision)
        .is_err());
    assert!(empty
        .dependency_selections("denied", &denied.revision)
        .unwrap()
        .is_empty());
    let nested = choose(&host, &relay, Capability, &leaf).await;
    let extra = choose(&host, &relay, Event, &leaf).await;
    let direct = choose(&host, &entry, Capability, &leaf).await;
    let subscription = choose(&host, &entry, Event, &relay).await;
    let call = choose(&host, &optional, Capability, &leaf).await;
    let event = choose(&host, &optional, Event, &leaf).await;
    let snapshot = host.exchange_snapshot().await.unwrap();
    let selected = |item: &Installed| {
        snapshot
            .dependency_selections(&item.manifest.id, &item.revision)
            .unwrap()
    };
    let sorted = |mut keys: Vec<String>| {
        keys.sort_unstable();
        keys
    };
    assert_eq!(
        selected(&entry),
        sorted(vec![
            direct.selection,
            subscription.selection,
            nested.selection.clone()
        ])
    );
    assert_eq!(
        selected(&relay),
        sorted(vec![nested.selection, extra.selection])
    );
    assert_eq!(
        selected(&optional),
        sorted(vec![call.selection.clone(), event.selection.clone()])
    );
    assert!(selected(&leaf).is_empty());
    assert!(snapshot.dependency_selections("entry", "old").is_err());
    host.select_exchange(change(&event, None)).await.unwrap();
    let next = host.exchange_snapshot().await.unwrap();
    assert_eq!(
        next.dependency_selections("optional", &optional.revision)
            .unwrap(),
        [call.selection]
    );
}

#[tokio::test]
async fn downstream_accounts_follow_actual_calls_and_subscriptions_within_each_profile() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let entry = install(&manager, &importer("entry", false), &IMPORTS[..1]).await;
    let server = install(&manager, &exporter("server", "1.4.0"), EXPORTS).await;
    let listener = install(&manager, &importer("listener", true), IMPORTS).await;
    let worker = install(&manager, &exporter("worker", "1.4.0"), EXPORTS).await;
    assert!(graph(&manager).reach("entry", None).is_empty());
    choose(&manager, &entry, Capability, &server).await;
    let subscription = choose(&manager, &listener, Event, &server).await;
    // 订阅者还缺必需能力，不应收到上游数据。
    let direct = Reach::from([(
        "entry".into(),
        "capability:demo.transform".into(),
        "server".into(),
        None,
    )]);
    assert_eq!(graph(&manager).reach("entry", None), direct);
    choose(&manager, &listener, Capability, &worker).await;
    let full = graph(&manager);
    let mut all = direct.clone();
    all.insert((
        "server".into(),
        "event:demo.transformed".into(),
        "listener".into(),
        None,
    ));
    all.insert((
        "listener".into(),
        "capability:demo.transform".into(),
        "worker".into(),
        None,
    ));
    assert_eq!(full.reach("entry", None), all);
    assert!(full.reach("worker", None).is_empty());
    let subset = |ids: &[&str]| {
        ids.iter()
            .map(|v| v.to_string())
            .collect::<std::collections::HashSet<_>>()
    };
    for allowed in [
        subset(&["entry", "server", "listener"]), // 缺少订阅者的必需调用
        subset(&["entry", "server", "worker"]),   // 没选订阅者
    ] {
        assert_eq!(full.reach("entry", Some(&allowed)), direct);
    }
    let no_source = subset(&["entry", "listener", "worker"]);
    assert!(full.reach("entry", Some(&no_source)).is_empty());
    assert!(full.reach("listener", Some(&no_source)).is_empty());

    // 重选相同目标不改变接收方，撤销和切换则改变。
    choose(&manager, &listener, Capability, &worker).await;
    assert_eq!(graph(&manager).reach("entry", None), all);
    manager
        .select_exchange(change(&subscription, None))
        .await
        .unwrap();
    assert_eq!(graph(&manager).reach("entry", None), direct);
    choose(&manager, &entry, Capability, &worker).await;
    assert_ne!(graph(&manager).reach("entry", None), direct);
    assert_eq!(full.reach("entry", None), all);
}

#[tokio::test]
async fn required_connections_are_never_inferred_and_versions_are_per_contract() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let consumer = install(&manager, &importer("demo.client", true), IMPORTS).await;
    let provider = install(&manager, &exporter("demo.server", "1.5.3"), EXPORTS).await;
    let initial = row(&manager, &consumer, Capability).await;
    assert!(initial.required && initial.granted && initial.plugin_id.is_none());
    assert!(initial.selection.is_empty() && initial.problem.is_some());
    assert_eq!(initial.candidates.len(), 1);
    assert_eq!(initial.candidates[0].version, "1.5.3");
    assert_eq!(initial.version, "^1.2");

    let consumer_id = &consumer.manifest.id;
    let provider_id = &provider.manifest.id;
    let first = manager.exchange_snapshot().await.unwrap();
    assert!(matches!(
        first.check_required(consumer_id, &consumer.revision),
        Err(PluginError::Denied(_))
    ));
    choose(&manager, &consumer, Capability, &provider).await;
    let second = manager.exchange_snapshot().await.unwrap();
    assert!(second
        .check_required(consumer_id, &consumer.revision)
        .is_err());
    choose(&manager, &consumer, Event, &provider).await;
    let restored = PluginManager::new(dir.path());
    assert_eq!(
        restored.exchange_bindings().await.unwrap(),
        manager.exchange_bindings().await.unwrap()
    );
    let snap = restored.exchange_snapshot().await.unwrap();
    snap.check_required(consumer_id, &consumer.revision)
        .unwrap();
    assert!(snap.check_required(consumer_id, "old").is_err());
    assert!(first
        .check_required(consumer_id, &consumer.revision)
        .is_err());
    assert_eq!(
        snap.available(consumer_id, &consumer.revision).unwrap(),
        ["demo.transform"]
    );
    let routes = snap
        .required_routes(consumer_id, &consumer.revision)
        .unwrap();
    assert_eq!(routes.len(), 2);
    for link in &routes {
        verify(&restored, link).unwrap();
    }
    let call = snap
        .call(consumer_id, &consumer.revision, "demo.transform")
        .unwrap()
        .unwrap();
    assert_eq!(call.version, "1.5.3");
    assert_eq!(&call.target.id, provider_id);
    assert_eq!(&call.source().id, consumer_id);
    let subscribers = snap
        .subscribers(provider_id, &provider.revision, "demo.transformed")
        .unwrap();
    assert_eq!(subscribers.len(), 1);
    let callback = &subscribers[0];
    assert_eq!(callback.version, "1.1.0");
    assert_eq!(&callback.target.id, consumer_id);
    assert_eq!(&callback.source().id, provider_id);
    assert_eq!(
        snap.targets(provider_id, &provider.revision).unwrap()[0].id,
        *consumer_id
    );
    assert_ne!(call.scope(), callback.scope());
    assert!(snap
        .call(consumer_id, &consumer.revision, "undeclared")
        .is_err());
    assert!(snap
        .subscribers(consumer_id, &consumer.revision, "demo.transformed")
        .is_err());
    assert!(snap
        .subscribers(provider_id, &provider.revision, "undeclared")
        .is_err());
}

#[tokio::test]
async fn optional_grants_and_versions_are_checked_on_selection_and_when_loading_a_task() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let consumer = install(&manager, &importer("demo.consumer", false), &IMPORTS[..1]).await;
    let provider = install(&manager, &exporter("demo.usable", "1.2.0"), EXPORTS).await;
    let blocked = [
        install(
            &manager,
            &exporter("demo.not-granted", "1.3.0"),
            &EXPORTS[1..],
        )
        .await,
        install(&manager, &exporter("demo.too-old", "1.1.9"), EXPORTS).await,
        install(&manager, &exporter("demo.too-new", "2.0.0"), EXPORTS).await,
        install(&manager, &exporter("demo.preview", "1.4.0-alpha"), EXPORTS).await,
    ];
    let current = row(&manager, &consumer, Capability).await;
    assert!(!current.required && current.granted && current.problem.is_none());
    let ready: Vec<_> = current
        .candidates
        .iter()
        .filter(|c| c.problem.is_none())
        .collect();
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].plugin_id, provider.manifest.id);
    for item in &blocked {
        assert!(matches!(
            manager.select_exchange(change(&current, Some(item))).await,
            Err(PluginError::Denied(_))
        ));
    }
    let event = row(&manager, &consumer, Event).await;
    assert!(!event.granted);
    assert!(matches!(
        manager
            .select_exchange(change(&event, Some(&provider)))
            .await,
        Err(PluginError::Denied(_))
    ));
    let mut stale = change(&current, Some(&provider));
    stale.revision = None;
    assert!(manager.select_exchange(stale).await.is_err());
    let mut stale = change(&current, Some(&provider));
    stale.consumer_revision = "old".into();
    assert!(manager.select_exchange(stale).await.is_err());
    let mut forged = change(&current, Some(&provider));
    forged.id = "unknown".into();
    assert!(manager.select_exchange(forged).await.is_err());
    let early = manager.exchange_snapshot().await.unwrap();
    assert!(early
        .call(&consumer.manifest.id, &consumer.revision, "demo.transform")
        .unwrap()
        .is_none());
    assert!(early
        .available(&consumer.manifest.id, &consumer.revision)
        .unwrap()
        .is_empty());
    choose(&manager, &consumer, Capability, &provider).await;
    // 本轮只允许一个插件。全局存在有效绑定，也不能绕过当前会话的可用范围。
    let restricted = manager
        .registry
        .with_db(|db| snapshot(db, Some(std::slice::from_ref(&consumer))))
        .unwrap();
    assert!(restricted
        .call(&consumer.manifest.id, &consumer.revision, "demo.transform")
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn event_dispatch_requires_an_explicit_source_and_stable_subscriber_order() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let publisher = install(&manager, &exporter("demo.verified", "1.5.0"), EXPORTS).await;
    let other = install(&manager, &exporter("demo.other", "1.5.0"), EXPORTS).await;
    for id in ["demo.z", "demo.a"] {
        let item = install(&manager, &importer(id, false), IMPORTS).await;
        choose(&manager, &item, Event, &publisher).await;
    }
    let unready = install(&manager, &importer("demo.needs", true), IMPORTS).await;
    choose(&manager, &unready, Event, &publisher).await;
    let snap = manager.exchange_snapshot().await.unwrap();
    assert!(snap
        .subscribers(&other.manifest.id, &other.revision, "demo.transformed")
        .unwrap()
        .is_empty());
    let subscribers = snap
        .subscribers(
            &publisher.manifest.id,
            &publisher.revision,
            "demo.transformed",
        )
        .unwrap();
    let ids: Vec<_> = subscribers.iter().map(|r| r.target.id.as_str()).collect();
    assert_eq!(ids, ["demo.a", "demo.z"]);
    let first = &subscribers[0];
    let binding = manager
        .exchange_bindings()
        .await
        .unwrap()
        .into_iter()
        .find(|b| b.kind == Event && b.consumer_id == first.target.id)
        .unwrap();
    manager
        .select_exchange(change(&binding, Some(&other)))
        .await
        .unwrap();
    assert!(verify(&manager, first).is_err());
    verify(&manager, &subscribers[1]).unwrap();
    let next = manager.exchange_snapshot().await.unwrap();
    let redirected = next
        .subscribers(&other.manifest.id, &other.revision, "demo.transformed")
        .unwrap();
    assert_eq!(redirected.len(), 1);
    assert_eq!(redirected[0].target.id, "demo.a");
}

#[tokio::test]
async fn selection_is_atomic_and_reselection_cancels_only_the_old_edge() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let other = PluginManager::new(dir.path());
    let consumer = install(&manager, &importer("demo.consumer", false), IMPORTS).await;
    let provider = install(&manager, &exporter("demo.provider", "1.2.0"), EXPORTS).await;
    let initial = row(&manager, &consumer, Capability).await;
    let command = change(&initial, Some(&provider));
    let (a, b) = tokio::join!(
        manager.select_exchange(command.clone()),
        other.select_exchange(command)
    );
    assert!(matches!(
        (a, b),
        (Ok(_), Err(PluginError::Conflict)) | (Err(PluginError::Conflict), Ok(_))
    ));
    choose(&manager, &consumer, Event, &provider).await;
    let snap = manager.exchange_snapshot().await.unwrap();
    let call = snap
        .call(&consumer.manifest.id, &consumer.revision, "demo.transform")
        .unwrap()
        .unwrap();
    let event = snap
        .subscribers(
            &provider.manifest.id,
            &provider.revision,
            "demo.transformed",
        )
        .unwrap()
        .remove(0);
    let monitor = |route: &ExchangeRoute| {
        manager
            .execution
            .start(
                request(),
                Some(Target {
                    id: route.scope(),
                    revision: route.selection.clone(),
                }),
            )
            .unwrap()
    };
    let service_ticket = monitor(&call);
    let event_ticket = monitor(&event);
    let renewed = choose(&manager, &consumer, Capability, &provider).await;
    assert_ne!(renewed.selection, call.selection);
    assert!(service_ticket.cancelled() && !event_ticket.cancelled());
    assert!(verify(&other, &call).is_err());
    verify(&other, &event).unwrap();
    let new_call = other
        .exchange_snapshot()
        .await
        .unwrap()
        .call(&consumer.manifest.id, &consumer.revision, "demo.transform")
        .unwrap()
        .unwrap();
    manager
        .select_exchange(change(&renewed, None))
        .await
        .unwrap();
    assert!(verify(&other, &new_call).is_err());
    assert!(other
        .select_exchange(change(&initial, Some(&provider)))
        .await
        .is_err());
    let empty = row(&other, &consumer, Capability).await;
    assert!(empty.plugin_id.is_none() && !empty.selection.is_empty());
}

#[tokio::test]
async fn advancing_service_state_preserves_selection_but_reinstall_and_regrant_do_not() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let mut consumer = install(&manager, &importer("demo.client", true), IMPORTS).await;
    let bytes = exporter("demo.service", "1.3.0");
    let mut provider = install(&manager, &bytes, EXPORTS).await;
    let original = choose(&manager, &consumer, Capability, &provider).await;
    choose(&manager, &consumer, Event, &provider).await;
    for side in [&mut consumer, &mut provider] {
        let fresh = manager.exchange_snapshot().await.unwrap();
        let old_routes = fresh
            .required_routes(
                &original.consumer_id,
                &manager.exchange_bindings().await.unwrap()[0].consumer_revision,
            )
            .unwrap();
        *side = manager
            .configure(
                side.manifest.id.clone(),
                side.revision.clone(),
                ServiceChange::ClearData,
                request(),
            )
            .await
            .unwrap();
        for route in old_routes {
            assert!(verify(&manager, &route).is_err());
        }
    }
    let migrated = row(&manager, &consumer, Capability).await;
    assert_eq!(migrated.selection, original.selection);
    assert_eq!(migrated.consumer_revision, consumer.revision);
    assert_eq!(migrated.revision.as_ref(), Some(&provider.revision));
    let restored = install(&manager, &bytes, EXPORTS).await;
    assert!(manager
        .select_exchange(change(&migrated, Some(&provider)))
        .await
        .is_err());
    let stale = row(&manager, &consumer, Capability).await;
    assert_eq!(stale.plugin_id.as_ref(), Some(&provider.manifest.id));
    assert_eq!(stale.provider_name.as_ref(), Some(&provider.manifest.name));
    assert!(stale.revision.is_none() && stale.problem.is_some());
    choose(&manager, &consumer, Capability, &restored).await;
    let regranted = manager
        .change(
            consumer.manifest.id,
            consumer.revision,
            Change::Enable,
            IMPORTS.iter().map(|k| k.to_string()).collect(),
            request(),
        )
        .await
        .unwrap()
        .unwrap();
    let current = row(&manager, &regranted, Capability).await;
    assert!(current.plugin_id.is_none() && current.revision.is_none());
    choose(&manager, &regranted, Capability, &restored).await;
    manager
        .change(
            restored.manifest.id,
            restored.revision,
            Change::Remove,
            vec![],
            request(),
        )
        .await
        .unwrap();
    install(&manager, &bytes, EXPORTS).await;
    assert!(row(&manager, &regranted, Capability)
        .await
        .revision
        .is_none());
}

#[tokio::test]
async fn account_switch_keeps_choices_and_fences_in_flight_calls_and_subscriptions() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let consumer = install(&manager, &importer("demo.client", true), IMPORTS).await;
    let grants = [EXPORTS[0], EXPORTS[1], "account.use", "network:local"];
    let bytes = declarations(
        "demo.account",
        &grants,
        &[],
        json!({
            "accounts": {},
            "routes":[{"id":"local","name":"账户","method":"GET","endpoint":"http://127.0.0.1/","useAccount":true}],
            "provides":[{"id":"demo.transform","name":"格式化","version":"1.5.0","op":2}],
            "publishes":[{"id":"demo.transformed","name":"格式化完成","version":"1.1.0"}]
        }),
    );
    let provider = install(&manager, &bytes, &grants).await;
    let call = choose(&manager, &consumer, Capability, &provider).await;
    let event = choose(&manager, &consumer, Event, &provider).await;
    let before = graph(&manager);
    let old = manager
        .exchange_snapshot()
        .await
        .unwrap()
        .required_routes(&consumer.manifest.id, &consumer.revision)
        .unwrap();
    let account_id = request();
    manager
        .registry
        .with_db(|db| {
            db.execute(
            "INSERT INTO plugin_accounts(plugin_id,revision,account_id,label,active,access_slot)
             VALUES (?1,?2,?3,'本机',0,?4)",
            rusqlite::params![provider.manifest.id,provider.revision,account_id,request()],
        )?;
            Ok(())
        })
        .unwrap();
    let updated = manager
        .configure(
            provider.manifest.id,
            provider.revision,
            ServiceChange::SelectAccount {
                account_id: account_id.clone(),
            },
            request(),
        )
        .await
        .unwrap();
    let after = graph(&manager);
    let receivers = after.reach("demo.client", None);
    assert_ne!(before.reach("demo.client", None), receivers);
    assert_eq!(receivers.len(), 1);
    assert_eq!(receivers.first().unwrap().3.as_ref(), Some(&account_id));
    // 订阅回调不能重入根插件，根账号由记忆服务自身处理。
    assert_eq!(
        before.reach("demo.account", None),
        after.reach("demo.account", None)
    );
    for connection in old {
        assert!(verify(&manager, &connection).is_err());
    }
    for prior in [call, event] {
        let current = row(&manager, &consumer, prior.kind).await;
        assert_eq!(current.selection, prior.selection);
        assert_eq!(current.revision.as_ref(), Some(&updated.revision));
    }
    let active = manager.exchange_snapshot().await.unwrap();
    let subscribers = active
        .subscribers(&updated.manifest.id, &updated.revision, "demo.transformed")
        .unwrap();
    assert_eq!(subscribers.len(), 1);
    verify(&manager, &subscribers[0]).unwrap();
}

#[tokio::test]
async fn legacy_database_writers_cannot_resurrect_links_even_if_the_original_revision_is_restored()
{
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let consumer = install(&manager, &importer("demo.client", false), IMPORTS).await;
    let provider = install(&manager, &exporter("demo.service", "1.3.0"), EXPORTS).await;
    let db = Connection::open(crate::data::DataSourceId::PluginRegistry.path(dir.path())).unwrap();
    for item in [&consumer, &provider] {
        choose(&manager, &consumer, Capability, &provider).await;
        let link = manager
            .exchange_snapshot()
            .await
            .unwrap()
            .call(&consumer.manifest.id, &consumer.revision, "demo.transform")
            .unwrap()
            .unwrap();
        db.execute_batch("BEGIN; UPDATE plugins SET grants='[]'; ROLLBACK;")
            .unwrap();
        verify(&manager, &link).unwrap();
        let update = "UPDATE plugins SET revision=?1 WHERE id=?2";
        db.execute(update, rusqlite::params![request(), item.manifest.id])
            .unwrap();
        db.execute(update, rusqlite::params![item.revision, item.manifest.id])
            .unwrap();
        assert!(verify(&manager, &link).is_err());
        assert!(row(&manager, &consumer, Capability)
            .await
            .revision
            .is_none());
    }
    choose(&manager, &consumer, Capability, &provider).await;
    db.execute_batch("INSERT OR REPLACE INTO plugins SELECT * FROM plugins;")
        .unwrap();
    assert!(row(&manager, &consumer, Capability)
        .await
        .revision
        .is_none());
}

#[tokio::test]
async fn missing_required_edges_propagate_but_cleared_and_stale_choices_cannot_form_false_cycles() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let keys = ["provide:demo.transform", "require:demo.transform"];
    let relay = |id| {
        declarations(
            id,
            &keys,
            &[],
            json!({
                "provides":[{"id":"demo.transform","name":"格式化","version":"1.5.0","op":2}],
                "requires":[{"id":"demo.transform","name":"格式化","version":"^1"}],
            }),
        )
    };
    let first = install(&manager, &relay("demo.first"), &keys).await;
    let second = install(&manager, &relay("demo.second"), &keys).await;
    let last = install(&manager, &exporter("demo.last", "1.2.3"), EXPORTS).await;
    let empty = row(&manager, &first, Capability).await;
    assert!(manager
        .select_exchange(change(&empty, Some(&first)))
        .await
        .is_err());
    let pending = choose(&manager, &first, Capability, &second).await;
    assert!(pending.revision.is_none() && pending.problem.is_some());
    assert!(pending.waiting_for_dependencies);
    let view = serde_json::to_value(&pending).unwrap();
    assert_eq!(view["waitingForDependencies"], true);
    assert_eq!(view["kind"], "capability");
    assert!(view.get("selectedVersion").is_none());
    let right = row(&manager, &second, Capability).await;
    assert!(matches!(
        manager.select_exchange(change(&right, Some(&first))).await,
        Err(PluginError::Denied(_))
    ));
    let ready = choose(&manager, &second, Capability, &last).await;
    let first_link = row(&manager, &first, Capability).await;
    assert_eq!(first_link.revision, Some(second.revision.clone()));
    assert!(!first_link.waiting_for_dependencies);
    let frozen = manager.exchange_snapshot().await.unwrap();
    frozen
        .check_required(&first.manifest.id, &first.revision)
        .unwrap();
    manager.select_exchange(change(&ready, None)).await.unwrap();
    let newer = manager.exchange_snapshot().await.unwrap();
    assert!(newer
        .check_required(&first.manifest.id, &first.revision)
        .is_err());
    let replacement = install(&manager, &relay("demo.second"), &keys).await;
    // 第一条边仍显示失效的原选择，但不能影响完全不同的新包。
    choose(&manager, &replacement, Capability, &first).await;
}

#[tokio::test]
async fn incompatible_local_provider_never_redirects_to_another_package() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let consumer = install(&manager, &importer("demo.client", false), IMPORTS).await;
    let provider = install(&manager, &exporter("demo.local", "1.5.0"), EXPORTS).await;
    let other = install(&manager, &exporter("demo.other", "1.5.0"), EXPORTS).await;
    choose(&manager, &consumer, Capability, &provider).await;
    choose(&manager, &consumer, Event, &provider).await;
    let old = manager
        .exchange_snapshot()
        .await
        .unwrap()
        .call(&consumer.manifest.id, &consumer.revision, "demo.transform")
        .unwrap()
        .unwrap();
    // 模拟读取仅适用于另一平台的安装记录。旧选择不得把内容交给名称相同的实现。
    let mut manifest = serde_json::to_value(&provider.manifest).unwrap();
    manifest["platforms"] = if cfg!(target_os = "android") {
        json!(["windows"])
    } else {
        json!(["android"])
    };
    manager
        .registry
        .with_db(|db| {
            db.execute(
                "UPDATE plugins SET manifest=?1 WHERE id=?2",
                rusqlite::params![manifest.to_string(), provider.manifest.id],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(verify(&manager, &old).is_err());
    for kind in [Capability, Event] {
        let current = row(&manager, &consumer, kind).await;
        assert_eq!(current.plugin_id.as_ref(), Some(&provider.manifest.id));
        assert!(current.problem.is_some() && current.revision.is_none());
        assert!(!current.waiting_for_dependencies);
        let valid: Vec<_> = current
            .candidates
            .iter()
            .filter(|c| c.problem.is_none())
            .collect();
        assert_eq!(valid.len(), 1);
        assert_eq!(valid[0].plugin_id, other.manifest.id);
        assert!(manager
            .select_exchange(change(&current, Some(&provider)))
            .await
            .is_err());
    }
    let snap = manager.exchange_snapshot().await.unwrap();
    assert!(snap
        .available(&consumer.manifest.id, &consumer.revision)
        .unwrap()
        .is_empty());
    assert!(snap
        .subscribers(&other.manifest.id, &other.revision, "demo.transformed")
        .unwrap()
        .is_empty());
}
