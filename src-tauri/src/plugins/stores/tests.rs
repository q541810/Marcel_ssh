use super::*;
use crate::plugins::{
    execution::Execution,
    package::{ACCOUNT_USE, RUNTIME_JS},
    tests::{archive_with, install_with_grants},
    Change, ExchangeChange, ExchangeKind, ServiceChange,
};
use serde_json::json;
use uuid::Uuid;
use zeroize::Zeroizing;

#[test]
fn steps_reject_ambiguous_fields_and_keep_json_null() {
    fn parse(body: &str) -> Result<Request> {
        Request::parse(serde_json::from_str(body).unwrap())
    }
    for bad in [
        r#"{"op":"get","key":"bad key"}"#,
        r#"{"op":"get","key":"one","expected":"x"}"#,
        r#"{"op":"get","key":"one","key":"two"}"#,
        r#"{"op":"get","key":"one","from":"user"}"#,
        r#"{"op":"delete","key":"one","value":null}"#,
        r#"{"op":"set","key":"one"}"#,
        r#"{"op":"set","key":"one","value":{"x":1,"x":2}}"#,
        r#"{"op":"set","key":"one","value":1,"expected":null}"#,
        r#"["get","one"]"#,
    ] {
        assert!(parse(bad).is_err(), "{bad}");
    }
    let step = parse(r#"{"op":"set","key":"one","value":null}"#).unwrap();
    assert_eq!(step.value, Some(json!(null)));
}

const LOCAL: &[&str] = &["store:temp", "store:status", STORAGE_LOCAL, "ui:panel"];
const SHARED: &[&str] = &[
    "store:status",
    "store:temp",
    STORAGE_LOCAL,
    "provide:status",
    "store.share:status",
    "ui:panel",
];
const IMPORT: &[&str] = &["require:status", "store.read:status", "ui:panel"];

fn grants(keys: &[&str]) -> Vec<String> {
    keys.iter().map(|s| s.to_string()).collect()
}

fn request() -> String {
    Uuid::new_v4().to_string()
}

// 直接驱动真实宿主工作流。op=2 永远失败，借此确保共享状态不会运行提供方的服务。
fn bundle(id: &str, version: &str, keys: &[&str], accounts: bool) -> Vec<u8> {
    bundle_with(id, version, keys, accounts, |_| {})
}

fn bundle_with(
    id: &str,
    version: &str,
    keys: &[&str],
    accounts: bool,
    configure: impl FnOnce(&mut Value),
) -> Vec<u8> {
    let source = br#"
        export async function run(op, wire, host) {
            if (op !== 1) throw new Error("provider must not run");
            const payload = JSON.parse(JSON.parse(wire).input);
            const reply = await host.step(payload);
            return {result:JSON.stringify(reply)};
        }
    "#;
    let mut services = if keys == IMPORT {
        json!({"storeImports":["status"], "requires":[{"id":"status","name":"进度","version":"^1"}]})
    } else if keys == SHARED {
        json!({
            "stores":[{"id":"status","name":"进度","persist":true,"share":true},{"id":"temp","name":"临时"}],
            "provides":[{"id":"status","name":"进度","version":"1.1.0","op":2}]
        })
    } else {
        json!({"stores":[{"id":"temp","name":"临时"},{"id":"status","name":"持久","persist":true}]})
    };
    let required = if accounts {
        services["accounts"] = json!({});
        services["routes"] = json!([{
            "id":"account","name":"测试","endpoint":"https://offline.example.invalid/never",
            "method":"GET","useAccount":true
        }]);
        vec![ACCOUNT_USE, "network:account"]
    } else {
        vec![]
    };
    let mut m = json!({
        "formatVersion":1, "id":id, "name":"插件状态", "version":version, "api":"^2.11",
        "platforms":[std::env::consts::OS],"runtime":RUNTIME_JS,
        "actions":[{"id":"execute","name":"操作","op":1}],
        "permissions":{"required":required,"optional":keys},
        "services":services,
        "ui":[{"id":"panel","slot":"app.workspace","label":"进度",
            "view":{"kind":"store","key":"status","label":"进度"}}],
        "bufferBytes":8192, "moduleSha256":package::digest(source)
    });
    configure(&mut m);
    archive_with(m, source.to_vec())
}

async fn install(host: &PluginManager, id: &str, permissions: &[&str]) -> Installed {
    install_with_grants(
        host,
        &bundle(id, "1.0.0", permissions, false),
        grants(permissions),
    )
    .await
    .unwrap()
}

async fn run(host: &PluginManager, item: &Installed, payload: Value) -> Result<Value> {
    let result = host
        .run(
            item.manifest.id.clone(),
            item.revision.clone(),
            "execute".into(),
            payload.to_string(),
            request(),
        )
        .await?;
    Ok(serde_json::from_str(&result.output).unwrap())
}

async fn store(host: &PluginManager, item: &Installed, step: Value) -> Result<Value> {
    Ok(run(host, item, json!({"store":step})).await?["store"].take())
}

async fn get(host: &PluginManager, item: &Installed, key: &str) -> Result<Value> {
    store(host, item, json!({"op":"get","key":key})).await
}

async fn set(host: &PluginManager, item: &Installed, key: &str, value: Value) -> Result<Value> {
    store(host, item, json!({"op":"set","key":key,"value":value})).await
}

async fn ui(host: &PluginManager, item: &Installed, entry: &str, key: &str) -> Result<StoreValue> {
    host.ui_store(
        item.manifest.id.clone(),
        item.revision.clone(),
        entry.into(),
        key.into(),
    )
    .await
}

async fn configure(host: &PluginManager, item: &Installed, change: ServiceChange) -> Installed {
    host.configure(
        item.manifest.id.clone(),
        item.revision.clone(),
        change,
        request(),
    )
    .await
    .unwrap()
}

async fn change(
    host: &PluginManager,
    item: &Installed,
    op: Change,
    permissions: &[&str],
) -> Option<Installed> {
    host.change(
        item.manifest.id.clone(),
        item.revision.clone(),
        op,
        grants(permissions),
        request(),
    )
    .await
    .unwrap()
}

async fn connect(host: &PluginManager, consumer: &Installed, provider: &Installed) -> Result<()> {
    let row = host
        .exchange_bindings()
        .await?
        .into_iter()
        .find(|r| r.consumer_id == consumer.manifest.id && r.id == "status")
        .unwrap();
    host.select_exchange(ExchangeChange {
        consumer_id: row.consumer_id,
        consumer_revision: row.consumer_revision,
        kind: ExchangeKind::Capability,
        id: row.id,
        selection: row.selection,
        plugin_id: Some(provider.manifest.id.clone()),
        revision: Some(provider.revision.clone()),
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn absent_null_and_deleted_are_distinct_and_failed_versions_do_not_notify() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let item = install(&host, "sample.local", LOCAL).await;
    let mut changes = host.subscribe_stores();
    for key in ["status", "temp"] {
        let empty = get(&host, &item, key).await.unwrap();
        assert_eq!(empty["exists"], false);
        assert_eq!(empty["value"], Value::Null);
        assert!(!changes.has_changed().unwrap());
        let current = store(
            &host,
            &item,
            json!({"op":"set","key":key,"value":null,"expected":empty["version"]}),
        )
        .await
        .unwrap();
        assert!(changes.has_changed().unwrap());
        changes.borrow_and_update();
        assert_eq!(current["exists"], true);
        assert_eq!(current["value"], Value::Null);
        assert_ne!(empty["version"], current["version"]);
        assert_eq!(get(&host, &item, key).await.unwrap(), current);
        let deleted = store(
            &host,
            &item,
            json!({"op":"delete","key":key,"expected":current["version"]}),
        )
        .await
        .unwrap();
        assert_eq!(deleted["exists"], false);
        assert_ne!(empty["version"], deleted["version"]);
        changes.borrow_and_update();
        for prior in [empty, current] {
            assert!(store(
                &host,
                &item,
                json!({"op":"set","key":key,"value":33,"expected":prior["version"]})
            )
            .await
            .is_err());
        }
        assert_eq!(get(&host, &item, key).await.unwrap(), deleted);
        assert!(!changes.has_changed().unwrap());
    }
}

#[tokio::test]
async fn memory_values_never_reach_persistent_tables_and_restart_preserves_typed_values() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let item = install(&host, "sample.local", LOCAL).await;
    let value = json!({"rows":[{"label":"正常🈵","size":17},null,true]});
    let record = set(&host, &item, "status", value.clone()).await.unwrap();
    set(&host, &item, "temp", json!("session")).await.unwrap();
    assert_eq!(
        ui(&host, &item, "panel", "status").await.unwrap().value,
        value
    );
    assert!(ui(&host, &item, "panel", "temp").await.is_err());
    assert!(ui(&host, &item, "other", "status").await.is_err());
    let raw = run(&host, &item, json!({"storage":{"op":"get","key":"status"}}))
        .await
        .unwrap();
    assert!(raw["storage"]["value"].is_null());
    run(
        &host,
        &item,
        json!({"storage":{"op":"set","key":"status","value":"uncoupled"}}),
    )
    .await
    .unwrap();
    assert_eq!(get(&host, &item, "status").await.unwrap(), record);
    host.registry
        .with_db(|db| {
            assert_eq!(
                db.pragma_query_value(None, "temp_store", |r| r.get::<_, i64>(0))?,
                2
            );
            let rows: i64 = db.query_row(
                "SELECT count(*) FROM main.sqlite_master WHERE name='plugin_live_stores'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(rows, 0);
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM plugin_kv WHERE typeof(name)='blob'",
                    [],
                    |r| r.get::<_, usize>(0)
                )?,
                1
            );
            Ok(())
        })
        .unwrap();
    drop(host);
    let host = PluginManager::new(dir.path());
    assert_eq!(get(&host, &item, "temp").await.unwrap()["exists"], false);
    assert_eq!(get(&host, &item, "status").await.unwrap(), record);
    let reset = configure(&host, &item, ServiceChange::ClearData).await;
    assert!(!reset.services.as_ref().unwrap().has_data);
    assert_eq!(get(&host, &reset, "status").await.unwrap()["exists"], false);
    assert!(ui(&host, &item, "panel", "status").await.is_err());
}

#[tokio::test]
async fn one_conditional_write_wins_across_two_local_clients() {
    let dir = tempfile::tempdir().unwrap();
    let first = PluginManager::new(dir.path());
    let second = PluginManager::new(dir.path());
    let item = install(&first, "sample.local", LOCAL).await;
    let before = get(&first, &item, "status").await.unwrap();
    let edit =
        |value| json!({"op":"set","key":"status","value":value,"expected":before["version"]});
    let (a, b) = tokio::join!(
        store(&first, &item, edit("甲")),
        store(&second, &item, edit("乙"))
    );
    assert_ne!(a.is_ok(), b.is_ok());
    assert_eq!(
        get(&first, &item, "status").await.unwrap(),
        a.or(b).unwrap()
    );
}

#[tokio::test]
async fn package_rollback_restores_only_that_digest_and_invalidates_old_write_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let original = install(&host, "sample.local", LOCAL).await;
    let old = set(&host, &original, "status", json!("first"))
        .await
        .unwrap();
    set(&host, &original, "temp", json!(42)).await.unwrap();
    let replacement = install_with_grants(
        &host,
        &bundle("sample.local", "2.0.0", LOCAL, false),
        grants(LOCAL),
    )
    .await
    .unwrap();
    assert_eq!(
        get(&host, &replacement, "status").await.unwrap()["exists"],
        false
    );
    set(&host, &replacement, "status", json!("second"))
        .await
        .unwrap();
    let restored = change(&host, &replacement, Change::Rollback, LOCAL)
        .await
        .unwrap();
    assert_eq!(
        get(&host, &restored, "status").await.unwrap()["value"],
        "first"
    );
    assert_eq!(
        get(&host, &restored, "temp").await.unwrap()["exists"],
        false
    );
    assert!(store(
        &host,
        &restored,
        json!({"op":"delete","key":"status","expected":old["version"]})
    )
    .await
    .is_err());
    assert!(get(&host, &original, "status").await.is_err());
    assert!(change(&host, &restored, Change::Remove, &[])
        .await
        .is_none());
    let again = install(&host, "sample.local", LOCAL).await;
    assert_eq!(get(&host, &again, "status").await.unwrap()["exists"], false);
}

#[tokio::test]
async fn a_phone_reads_only_the_chosen_provider_without_invoking_it_or_escaping_the_profile() {
    use crate::plugins::{ProfileChange, ProviderKind};
    let dir = tempfile::tempdir().unwrap();
    let mut host = PluginManager::new(dir.path());
    host.execution = Execution::with_slots(2);
    let viewer = install(&host, "sample.viewer", IMPORT).await;
    let first = install(&host, "sample.first", SHARED).await;
    let second = install(&host, "sample.second", SHARED).await;
    set(&host, &first, "status", json!({"done":1}))
        .await
        .unwrap();
    set(&host, &second, "status", json!({"done":2}))
        .await
        .unwrap();
    assert!(get(&host, &viewer, "status").await.is_err());
    assert!(ui(&host, &viewer, "panel", "status").await.is_err());
    connect(&host, &viewer, &first).await.unwrap();
    let old = host.with_exchange_snapshot().await.unwrap();
    let read = get(&old, &viewer, "status").await.unwrap();
    assert_eq!(read["value"], json!({"done":1}));
    assert_eq!(
        ui(&old, &viewer, "panel", "status").await.unwrap().version,
        read["version"]
    );
    assert!(set(&host, &viewer, "status", json!(42)).await.is_err());
    assert!(store(&host, &viewer, json!({"op":"delete","key":"status"}))
        .await
        .is_err());
    let mut notifications = host.subscribe_stores();
    connect(&host, &viewer, &second).await.unwrap();
    assert!(notifications.has_changed().unwrap());
    notifications.borrow_and_update();
    assert!(get(&old, &viewer, "status").await.is_err());
    assert!(ui(&old, &viewer, "panel", "status").await.is_err());
    assert_eq!(
        get(&host, &viewer, "status").await.unwrap()["value"],
        json!({"done":2})
    );
    connect(&host, &viewer, &first).await.unwrap();
    assert!(get(&old, &viewer, "status").await.is_err());
    assert_eq!(
        get(&host, &viewer, "status").await.unwrap()["value"],
        json!({"done":1})
    );

    // 服务是可选依赖。只加入调用方的组合可以保存，但不能访问组合之外的状态。
    let draft = serde_json::from_value(json!({"op":"save","profile":{
        "name":"只读本插件","plugins":[{"id":viewer.manifest.id,"revision":viewer.revision}],
        "providers":ProviderKind::ALL.map(|kind|json!({"kind":kind,"pluginId":null}))
    }}))
    .unwrap();
    let saved =
        serde_json::to_value(host.change_profile("demo".into(), draft).await.unwrap()).unwrap();
    let profile = &saved["profiles"][0];
    let select: ProfileChange = serde_json::from_value(json!({
        "op":"select", "id":profile["id"], "revision":profile["revision"],
        "selection":saved["selection"]
    }))
    .unwrap();
    host.change_profile("demo".into(), select).await.unwrap();
    let (scoped, _, _) = host.scoped_extensions("demo").await.unwrap();
    assert!(get(&scoped, &viewer, "status").await.is_err());
    assert!(ui(&scoped, &viewer, "panel", "status").await.is_err());
    assert!(ui(&scoped, &first, "panel", "status").await.is_err());
}

#[tokio::test]
async fn changing_a_providers_required_dependency_invalidates_old_ui_and_workflow_reads() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let viewer = install(&host, "sample.viewer", IMPORT).await;
    let a = install(&host, "sample.one", SHARED).await;
    let b = install(&host, "sample.two", SHARED).await;
    let relay = bundle_with("sample.relay", "1.0.0", SHARED, false, |manifest| {
        manifest["permissions"]["required"] = json!(["require:status"]);
        manifest["services"]["requires"] = json!([{"id":"status","name":"下游","version":"^1"}]);
    });
    let mut permissions = grants(SHARED);
    permissions.push("require:status".into());
    let provider = install_with_grants(&host, &relay, permissions)
        .await
        .unwrap();
    connect(&host, &provider, &a).await.unwrap();
    connect(&host, &viewer, &provider).await.unwrap();
    set(&host, &provider, "status", json!(1)).await.unwrap();
    let old = host.with_exchange_snapshot().await.unwrap();
    assert_eq!(ui(&old, &viewer, "panel", "status").await.unwrap().value, 1);
    assert_eq!(get(&old, &viewer, "status").await.unwrap()["value"], 1);
    connect(&host, &provider, &b).await.unwrap();
    assert!(ui(&old, &viewer, "panel", "status").await.is_err());
    assert!(ui(&old, &provider, "panel", "status").await.is_err());
    assert!(get(&old, &viewer, "status").await.is_err());
    assert_eq!(
        ui(&host, &viewer, "panel", "status").await.unwrap().value,
        1
    );
    assert_eq!(get(&host, &viewer, "status").await.unwrap()["value"], 1);
}

#[tokio::test]
async fn service_callbacks_use_the_receivers_grants_and_state_not_the_callers() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = PluginManager::new(dir.path());
    host.execution = Execution::with_slots(2);
    let source = br#"
        export async function run(op, wire, host) {
            if (op === 2) {
                const reply = await host.step({store:{op:"set",key:"status",value:"child"}});
                return {result:{ok:reply.store.exists}};
            }
            const payload = JSON.parse(JSON.parse(wire).input);
            return {result:JSON.stringify(await host.step(payload))};
        }
    "#;
    let archive = |id: &str, keys: &[&str], mut services: Value| {
        services["stores"] = json!([{"id":"status","name":"私有状态"}]);
        archive_with(
            json!({
                "formatVersion":1, "id":id, "name":"状态隔离", "version":"1.0.0", "api":"^2.11",
                "platforms":[std::env::consts::OS], "runtime":RUNTIME_JS,
                "actions":[{"id":"execute","name":"操作","op":1}],
                "permissions":{"required":[],"optional":keys}, "services":services,
                "bufferBytes":8192, "moduleSha256":package::digest(source)
            }),
            source.to_vec(),
        )
    };
    let caller = &["store:status", "require:status"];
    let receiver = &["store:status", "provide:status"];
    let parent = install_with_grants(
        &host,
        &archive(
            "sample.parent",
            caller,
            json!({"requires":[{"id":"status","name":"写入","version":"^1"}]}),
        ),
        grants(caller),
    )
    .await
    .unwrap();
    let child = install_with_grants(
        &host,
        &archive(
            "sample.child",
            receiver,
            json!({"provides":[{"id":"status","name":"写入","version":"1.1.0","op":2}]}),
        ),
        grants(receiver),
    )
    .await
    .unwrap();
    connect(&host, &parent, &child).await.unwrap();
    let initial = set(&host, &parent, "status", json!("parent"))
        .await
        .unwrap();
    let invoke = || run(&host, &parent, json!({"call":{"id":"status","input":{}}}));
    assert_eq!(invoke().await.unwrap()["response"]["result"]["ok"], true);
    assert_eq!(get(&host, &parent, "status").await.unwrap(), initial);
    assert_eq!(
        get(&host, &child, "status").await.unwrap()["value"],
        "child"
    );

    // 即便父插件被授权，也不能替未获授权的接收方写入。
    let revoked = change(&host, &child, Change::Permissions, &["provide:status"])
        .await
        .unwrap();
    connect(&host, &parent, &revoked).await.unwrap();
    assert!(invoke().await.is_err());
    assert_eq!(get(&host, &parent, "status").await.unwrap(), initial);
}

#[tokio::test]
async fn a_matching_service_does_not_imply_permission_to_share_or_read_its_state() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let provider = install_with_grants(
        &host,
        &bundle("sample.owner", "1.0.0", SHARED, false),
        grants(&["store:status", STORAGE_LOCAL, "provide:status", "ui:panel"]),
    )
    .await
    .unwrap();
    let viewer = install(&host, "sample.viewer", IMPORT).await;
    set(&host, &provider, "status", json!("private"))
        .await
        .unwrap();
    connect(&host, &viewer, &provider).await.unwrap();
    assert!(get(&host, &viewer, "status").await.is_err());
    assert!(ui(&host, &viewer, "panel", "status").await.is_err());
    let owner = change(&host, &provider, Change::Permissions, SHARED)
        .await
        .unwrap();
    connect(&host, &viewer, &owner).await.unwrap();
    assert_eq!(
        get(&host, &viewer, "status").await.unwrap()["value"],
        "private"
    );
    let restricted = change(
        &host,
        &viewer,
        Change::Permissions,
        &["require:status", "ui:panel"],
    )
    .await
    .unwrap();
    connect(&host, &restricted, &owner).await.unwrap();
    assert!(get(&host, &restricted, "status").await.is_err());
    assert!(ui(&host, &restricted, "panel", "status").await.is_err());
    let no_ui = change(
        &host,
        &owner,
        Change::Permissions,
        &["store:status", STORAGE_LOCAL],
    )
    .await
    .unwrap();
    assert!(ui(&host, &no_ui, "panel", "status").await.is_err());
    assert_eq!(
        get(&host, &no_ui, "status").await.unwrap()["value"],
        "private"
    );
}

#[tokio::test]
async fn switching_accounts_discards_volatile_data_and_filters_shared_data() {
    // 仅使用临时目录、测试专用的内存密钥链和不会发送 HTTP 步骤的 JS。
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let mut allowed = grants(SHARED);
    allowed.extend(grants(&[ACCOUNT_USE, "network:account"]));
    let installed = install_with_grants(
        &host,
        &bundle("sample.account", "1.0.0", SHARED, true),
        allowed,
    )
    .await
    .unwrap();
    let viewer = install(&host, "sample.viewer", IMPORT).await;
    let add = |label: &str| ServiceChange::AddKey {
        label: label.to_owned(),
        key: Zeroizing::new("offline-synthetic-test".to_owned()),
    };
    let a = configure(&host, &installed, add("甲")).await;
    let a_id = account(&a).unwrap().unwrap().to_owned();
    set(&host, &a, "status", json!("one")).await.unwrap();
    set(&host, &a, "temp", json!("volatile")).await.unwrap();
    connect(&host, &viewer, &a).await.unwrap();
    let old = host.with_exchange_snapshot().await.unwrap();
    assert_eq!(get(&old, &viewer, "status").await.unwrap()["value"], "one");
    let b = configure(&host, &a, add("乙")).await;
    assert!(get(&old, &viewer, "status").await.is_err());
    assert!(ui(&old, &viewer, "panel", "status").await.is_err());
    // 同包切换账号保留用户的协作选择，但新快照只能读到新账号的数据。
    assert_eq!(
        get(&host, &viewer, "status").await.unwrap()["exists"],
        false
    );
    assert!(!ui(&host, &viewer, "panel", "status").await.unwrap().exists);
    assert_eq!(get(&host, &b, "status").await.unwrap()["exists"], false);
    assert_eq!(get(&host, &b, "temp").await.unwrap()["exists"], false);
    set(&host, &b, "status", json!("two")).await.unwrap();
    assert_eq!(get(&host, &viewer, "status").await.unwrap()["value"], "two");
    let back = configure(
        &host,
        &b,
        ServiceChange::SelectAccount {
            account_id: a_id.clone(),
        },
    )
    .await;
    assert_eq!(get(&host, &back, "status").await.unwrap()["value"], "one");
    assert_eq!(get(&host, &viewer, "status").await.unwrap()["value"], "one");
    assert_eq!(get(&host, &back, "temp").await.unwrap()["exists"], false);
    configure(
        &host,
        &back,
        ServiceChange::RemoveAccount {
            account_id: a_id.clone(),
        },
    )
    .await;
    host.registry
        .with_db(|db| {
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM plugin_kv WHERE account_id=?1",
                    [a_id],
                    |r| r.get::<_, usize>(0)
                )?,
                0
            );
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn queued_store_writes_check_cancellation_account_and_memory_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let gui = PluginManager::new(dir.path());
    let mcp = PluginManager::new(dir.path());
    let item = install(&gui, "sample.local", LOCAL).await;
    let authority = Authority {
        registry: gui.registry.clone(),
        target: crate::plugins::ExtensionTarget::from(&item),
        kind: None,
        chain: None,
        memory: Some(Default::default()),
        job_attempt: None,
    };
    let target = Target::from(&authority.target);
    let edit = serde_json::from_str(r#"{"op":"set","key":"status","value":1}"#).unwrap();
    let notifications = gui.subscribe_stores();
    let (cancelled, stop) = watch::channel(true);
    assert!(matches!(
        step(&authority, &target, None, None, edit, stop).await,
        Err(PluginError::Cancelled)
    ));
    cancelled.send_replace(false);
    let active = || cancelled.subscribe();
    assert!(matches!(
        step(&authority, &target, None, Some("wrong"), edit, active()).await,
        Err(PluginError::Conflict)
    ));
    let read = serde_json::from_str(r#"{"op":"get","key":"status"}"#).unwrap();
    step(&authority, &target, None, None, read, active())
        .await
        .unwrap();
    run(
        &mcp,
        &item,
        json!({"storage":{"op":"set","key":"memory","value":"updated"}}),
    )
    .await
    .unwrap();
    assert!(matches!(
        step(&authority, &target, None, None, edit, active()).await,
        Err(PluginError::Runtime(_))
    ));
    assert_eq!(get(&gui, &item, "status").await.unwrap()["exists"], false);
    assert!(!notifications.has_changed().unwrap());
}

#[tokio::test]
async fn imported_values_must_fit_the_consumers_buffer_including_the_response_fields() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let owner = install(&host, "sample.owner", SHARED).await;
    let small = bundle_with("sample.viewer", "1.0.0", IMPORT, false, |m| {
        m["bufferBytes"] = json!(1024);
    });
    let viewer = install_with_grants(&host, &small, grants(IMPORT))
        .await
        .unwrap();
    connect(&host, &viewer, &owner).await.unwrap();
    for length in [950, 1400] {
        set(&host, &owner, "status", json!("a".repeat(length)))
            .await
            .unwrap();
        assert!(matches!(
            get(&host, &viewer, "status").await,
            Err(PluginError::Limit(_))
        ));
        assert!(matches!(
            ui(&host, &viewer, "panel", "status").await,
            Err(PluginError::Limit(_))
        ));
    }
    set(&host, &owner, "status", json!(true)).await.unwrap();
    assert_eq!(get(&host, &viewer, "status").await.unwrap()["value"], true);
}

#[tokio::test]
async fn over_quota_or_oversized_replies_are_rolled_back_and_do_not_wake_watchers() {
    use crate::plugins::storage;
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let item = install(&host, "sample.local", LOCAL).await;
    let before = set(&host, &item, "status", json!("kept")).await.unwrap();
    let notifications = host.subscribe_stores();
    let key = "ordinary";
    host.registry
        .with_db(|db| {
            let used: usize = db.query_row("SELECT used FROM plugin_usage", [], |r| r.get(0))?;
            let text = "a".repeat(storage::QUOTA - used - storage::ROW_COST - key.len());
            let tx = db.transaction()?;
            storage::put(&tx, &item, "", key, &text)?;
            tx.commit()?;
            Ok(())
        })
        .unwrap();
    let result = set(&host, &item, "status", json!("this is larger")).await;
    assert!(matches!(result, Err(PluginError::Limit(_))));
    assert_eq!(get(&host, &item, "status").await.unwrap(), before);
    host.registry
        .with_db(|db| {
            let tx = db.transaction()?;
            let step = Request {
                op: Op::Set,
                key: "temp".into(),
                expected: None,
                value: Some(json!("tiny")),
            };
            let result = local::apply(&tx, &item, own(&item, "temp")?, step, 8);
            assert!(matches!(result, Err(PluginError::Limit(_))));
            tx.commit()?;
            Ok(())
        })
        .unwrap();
    assert_eq!(get(&host, &item, "temp").await.unwrap()["exists"], false);
    assert!(!notifications.has_changed().unwrap());
}
