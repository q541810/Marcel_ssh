//! 只使用临时插件库、合成账号以及插件测试共用的内存密钥链。
use super::*;
use crate::config::keychain::SecretSlot;
use crate::plugins::{
    credentials::vault,
    tests::{bundle_with, install_with_grants, javascript_bundle, ECHO},
    Change, Installed, PluginManager, ServiceChange,
};
use serde_json::{json, Value};
use uuid::Uuid;

const ID: &str = "test.local-credentials";
const GET: &str = r#"{"op":"get","key":"token"}"#;
const SET: &str = r#"{"op":"set","key":"token","value":"test-only-secret"}"#;
const REMOVE: &str = r#"{"op":"remove","key":"token"}"#;
const FOUND: &str = r#"{"credential":{"found":true}}"#;
const MISSING: &str = r#"{"credential":{"found":false}}"#;
const SAVED: &str = r#"{"credential":{"found":true,"value":"test-only-secret"}}"#;

fn request() -> String {
    Uuid::new_v4().to_string()
}

fn declare(m: &mut Value) {
    m["api"] = json!("^2.16");
    m["permissions"] = json!({"required":[],"optional":[PERMISSION]});
    m["services"] = json!({"resources":["credentials"]});
}

async fn install(host: &PluginManager, id: &str, version: &str, grant: bool) -> Installed {
    let bytes = bundle_with(id, version, ECHO, declare);
    let grants = if grant {
        vec![PERMISSION.into()]
    } else {
        vec![]
    };
    install_with_grants(host, &bytes, grants).await.unwrap()
}

fn auth(host: &PluginManager, item: &Installed) -> Authority {
    Authority {
        registry: host.registry.clone(),
        target: item.into(),
        kind: None,
        chain: None,
        memory: None,
        job_attempt: None,
    }
}

async fn step(
    host: &PluginManager,
    root: &Installed,
    item: &Installed,
    raw: &str,
    capacity: usize,
) -> Result<String> {
    let (_guard, cancel) = watch::channel(false);
    let target = Target {
        id: item.manifest.id.clone(),
        revision: item.revision.clone(),
    };
    execute(
        host.registry.clone(),
        target,
        auth(host, root),
        raw,
        capacity,
        cancel,
    )
    .await
    .map(|(reply, _)| reply)
}

async fn call(host: &PluginManager, item: &Installed, raw: &str) -> Result<String> {
    step(host, item, item, raw, item.manifest.buffer_bytes as usize).await
}

async fn change(host: &PluginManager, item: &Installed, op: Change) -> Option<Installed> {
    host.change(
        item.manifest.id.clone(),
        item.revision.clone(),
        op,
        vec![],
        request(),
    )
    .await
    .unwrap()
}

fn live(host: &PluginManager, account: bool) -> Uuid {
    let slot: String = host
        .registry
        .with_db(|db| {
            Ok(db.query_row(
            "SELECT slot FROM plugin_local_credential_slots WHERE live=1 AND (account_id<>'')=?1",
            [account],
            |row| row.get(0),
        )?)
        })
        .unwrap();
    Uuid::parse_str(&slot).unwrap()
}

fn registered(host: &PluginManager) -> usize {
    host.registry
        .with_db(|db| {
            Ok(db.query_row(
                "SELECT count(*) FROM plugin_local_credential_slots",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap()
}

#[tokio::test]
async fn real_workflow_round_trips_unicode_and_nul_across_restart_without_sqlite_plaintext() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let bytes = javascript_bundle(
        ID,
        "1.0.0",
        r#"
        export async function run(op, raw, host) {
            const credential = JSON.parse(JSON.parse(raw).input);
            const reply = await host.step({credential});
            return {result:JSON.stringify(reply)};
        }
    "#,
        |m| {
            declare(m);
            m["actions"] = json!([{"id":"execute","name":"运行","op":1}]);
        },
    );
    let item = install_with_grants(&host, &bytes, vec![PERMISSION.into()])
        .await
        .unwrap();
    let marker = "synthetic-only-credential-never-persist";
    let value = format!("{}🌏\n\0\"{marker}", "a".repeat(1022));
    let input = json!({"op":"set","key":"token","value":value});
    let output = host
        .run(
            ID.into(),
            item.revision.clone(),
            "execute".into(),
            input.to_string(),
            request(),
        )
        .await
        .unwrap()
        .output;
    assert_eq!(output, FOUND);
    let id = live(&host, false);
    assert!(vault::has(&SecretSlot::PluginLocalCredential(id, 1)).unwrap());
    drop(host);
    let file = crate::data::DataSourceId::PluginRegistry.path(dir.path());
    assert!(!std::fs::read(file)
        .unwrap()
        .windows(marker.len())
        .any(|w| w == marker.as_bytes()));
    let host = PluginManager::new(dir.path());
    let current = host.list().await.unwrap().remove(0);
    let reply = call(&host, &current, GET).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&reply).unwrap(),
        json!({"credential":{"found":true,"value":value}})
    );
    assert_eq!(call(&host, &current, SET).await.unwrap(), FOUND);
    for part in 0..2 {
        assert!(!vault::has(&SecretSlot::PluginLocalCredential(id, part)).unwrap());
    }
    assert_eq!(call(&host, &current, GET).await.unwrap(), SAVED);
    assert_eq!(call(&host, &current, REMOVE).await.unwrap(), FOUND);
    assert_eq!(call(&host, &current, REMOVE).await.unwrap(), MISSING);
    assert_eq!(registered(&host), 0);
}

#[tokio::test]
async fn only_granted_child_owns_the_secret_and_neither_stale_party_can_read_or_mutate_it() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let root = install(&host, "test.caller", "1.0.0", false).await;
    let child = install(&host, ID, "1.0.0", true).await;
    let other = install(&host, "test.other", "1.0.0", true).await;
    assert!(matches!(
        call(&host, &root, SET).await,
        Err(PluginError::Denied(_))
    ));
    assert_eq!(step(&host, &root, &child, SET, 4096).await.unwrap(), FOUND);
    assert_eq!(step(&host, &root, &child, GET, 4096).await.unwrap(), SAVED);
    assert_eq!(call(&host, &other, GET).await.unwrap(), MISSING);
    assert_eq!(call(&host, &other, REMOVE).await.unwrap(), MISSING);
    let slot = SecretSlot::PluginLocalCredential(live(&host, false), 0);
    change(&host, &root, Change::Disable).await;
    vault::fail_next_read(slot);
    for raw in [GET, SET, REMOVE] {
        assert!(matches!(
            step(&host, &root, &child, raw, 4096).await,
            Err(PluginError::Conflict)
        ));
    }
    // 失效调用没有预读密钥链，第一次获准读取才命中模拟的系统错误。
    let err = call(&host, &child, GET).await.unwrap_err();
    assert!(!err.to_string().contains("test-only-secret"));
    assert_eq!(call(&host, &child, GET).await.unwrap(), SAVED);
    let revoked = change(&host, &child, Change::Permissions).await.unwrap();
    for raw in [GET, SET, REMOVE] {
        assert!(matches!(
            step(&host, &other, &child, raw, 4096).await,
            Err(PluginError::Conflict)
        ));
        assert!(matches!(
            step(&host, &other, &revoked, raw, 4096).await,
            Err(PluginError::Denied(_))
        ));
    }
    change(&host, &revoked, Change::Remove).await;
    assert_eq!(registered(&host), 0);
}

#[tokio::test]
async fn queued_delivery_rechecks_slot_and_both_revisions() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let other = PluginManager::new(dir.path());
    let root = install(&host, "test.caller", "1.0.0", false).await;
    let child = install(&host, ID, "1.0.0", true).await;
    call(&host, &child, SET).await.unwrap();
    let (_sender, cancel) = watch::channel(false);
    let prepare = |root: &Installed| {
        execute(
            host.registry.clone(),
            Target::from(&auth(&host, &child).target),
            auth(&host, root),
            GET,
            4096,
            cancel.clone(),
        )
    };
    let (_, replaced) = prepare(&root).await.unwrap();
    replaced.verify().unwrap();
    call(&other, &child, SET).await.unwrap();
    assert!(matches!(replaced.verify(), Err(PluginError::Conflict)));
    let second_root = install(&host, "test.second", "1.0.0", false).await;
    let (_, stale_root) = prepare(&root).await.unwrap();
    let (_, stale_child) = prepare(&second_root).await.unwrap();
    change(&other, &root, Change::Disable).await;
    assert!(matches!(stale_root.verify(), Err(PluginError::Conflict)));
    stale_child.verify().unwrap();
    let revoked = change(&other, &child, Change::Permissions).await.unwrap();
    active(&cancel).unwrap();
    assert!(matches!(stale_child.verify(), Err(PluginError::Conflict)));
    change(&other, &revoked, Change::Remove).await;
}

#[tokio::test]
async fn selected_account_is_not_a_fallback_to_plugin_or_another_account() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let bytes = bundle_with(ID, "1.0.0", ECHO, |m| {
        declare(m);
        m["permissions"] =
            json!({"required":[ACCOUNT_USE,PERMISSION],"optional":["network:offline"]});
        m["services"]["accounts"] = json!({});
        m["services"]["routes"] = json!([{
            "id":"offline","name":"未授权","useAccount":true,"method":"GET",
            "endpoint":"https://example.invalid/offline"
        }]);
    });
    let item = install_with_grants(&host, &bytes, vec![ACCOUNT_USE.into(), PERMISSION.into()])
        .await
        .unwrap();
    let get = r#"{"op":"get","scope":"account","key":"token"}"#;
    let set = r#"{"op":"set","scope":"account","key":"token","value":"one"}"#;
    assert_eq!(call(&host, &item, SET).await.unwrap(), FOUND);
    assert!(matches!(
        call(&host, &item, set).await,
        Err(PluginError::Denied(_))
    ));
    let add = |name: &str| ServiceChange::AddKey {
        label: name.into(),
        key: Zeroizing::new("synthetic-account-credential".to_string()),
    };
    let one = host
        .configure(ID.into(), item.revision, add("甲"), request())
        .await
        .unwrap();
    let first = one
        .services
        .as_ref()
        .unwrap()
        .active_account
        .clone()
        .unwrap();
    assert_eq!(call(&host, &one, get).await.unwrap(), MISSING);
    assert_eq!(call(&host, &one, set).await.unwrap(), FOUND);
    let slot = SecretSlot::PluginLocalCredential(live(&host, true), 0);
    let two = host
        .configure(ID.into(), one.revision.clone(), add("乙"), request())
        .await
        .unwrap();
    assert!(matches!(
        call(&host, &one, get).await,
        Err(PluginError::Conflict)
    ));
    assert_eq!(call(&host, &two, get).await.unwrap(), MISSING);
    assert_eq!(call(&host, &two, GET).await.unwrap(), SAVED);
    let selected = host
        .configure(
            ID.into(),
            two.revision,
            ServiceChange::SelectAccount {
                account_id: first.clone(),
            },
            request(),
        )
        .await
        .unwrap();
    assert_eq!(
        call(&host, &selected, get).await.unwrap(),
        r#"{"credential":{"found":true,"value":"one"}}"#
    );
    let removed = host
        .configure(
            ID.into(),
            selected.revision,
            ServiceChange::RemoveAccount { account_id: first },
            request(),
        )
        .await
        .unwrap();
    assert!(!vault::has(&slot).unwrap());
    assert!(matches!(
        call(&host, &removed, get).await,
        Err(PluginError::Denied(_))
    ));
    assert_eq!(call(&host, &removed, GET).await.unwrap(), SAVED);
    change(&host, &removed, Change::Remove).await;
}

#[tokio::test]
async fn replacement_and_uninstall_retire_slots_even_if_physical_cleanup_initially_fails() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let old = install(&host, ID, "1.0.0", true).await;
    call(&host, &old, SET).await.unwrap();
    let id = live(&host, false);
    let slot = SecretSlot::PluginLocalCredential(id, 0);
    let separate = [
        SecretSlot::PluginAccountKey(id, 0),
        SecretSlot::PluginModelKey(id),
    ];
    for other in &separate {
        vault::set(other, "synthetic-other-namespace").unwrap();
    }
    let next = install(&host, ID, "1.0.1", true).await;
    assert_ne!(old.digest, next.digest);
    assert_eq!(call(&host, &next, GET).await.unwrap(), MISSING);
    assert!(!vault::has(&slot).unwrap());
    for other in &separate {
        assert_eq!(
            vault::get(other).unwrap().as_deref(),
            Some("synthetic-other-namespace")
        );
        vault::delete(other).unwrap();
    }
    call(&host, &next, SET).await.unwrap();
    let slot = SecretSlot::PluginLocalCredential(live(&host, false), 0);
    vault::fail_next_delete(slot.clone());
    assert_eq!(call(&host, &next, REMOVE).await.unwrap(), FOUND);
    assert_eq!(call(&host, &next, GET).await.unwrap(), MISSING);
    assert!(vault::has(&slot).unwrap());
    assert_eq!(registered(&host), 1);
    host.list().await.unwrap();
    assert!(!vault::has(&slot).unwrap());
    call(&host, &next, SET).await.unwrap();
    let slot = SecretSlot::PluginLocalCredential(live(&host, false), 0);
    vault::fail_next_delete(slot.clone());
    change(&host, &next, Change::Remove).await;
    assert!(vault::has(&slot).unwrap());
    drop(host);
    let host = PluginManager::new(dir.path());
    assert!(host.list().await.unwrap().is_empty());
    assert!(!vault::has(&slot).unwrap());
    assert_eq!(registered(&host), 0);
    let fresh = install(&host, ID, "1.0.1", true).await;
    assert_eq!(call(&host, &fresh, GET).await.unwrap(), MISSING);
}

#[tokio::test]
async fn batch_failure_and_cleanup_resume() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let item = install(&host, ID, "1.0.0", true).await;
    call(&host, &item, SET).await.unwrap();
    let raw = json!({"op":"set","key":"token","value":"a".repeat(3000)}).to_string();
    // 中断首次扩批并保留回收记录，确认只登记了已经写过的第一片。
    host.registry.with_db(|db| {
        db.execute_batch(
            "CREATE TEMP TRIGGER reject_batch BEFORE UPDATE OF parts ON plugin_local_credential_slots
             WHEN NEW.parts>OLD.parts BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;
             CREATE TEMP TRIGGER retain_slot BEFORE DELETE ON plugin_local_credential_slots
             BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;",
        )?;
        Ok(())
    }).unwrap();
    assert!(call(&host, &item, &raw).await.is_err());
    assert_eq!(call(&host, &item, GET).await.unwrap(), SAVED);
    host.registry
        .with_db(|db| {
            let pending: usize = db.query_row(
                "SELECT parts FROM plugin_local_credential_slots WHERE live=0",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(pending, 1);
            db.execute_batch("DROP TRIGGER reject_batch; DROP TRIGGER retain_slot;")?;
            Ok(())
        })
        .unwrap();
    assert_eq!(call(&host, &item, &raw).await.unwrap(), FOUND);
    let id = live(&host, false);
    let first = SecretSlot::PluginLocalCredential(id, 0);
    let second = SecretSlot::PluginLocalCredential(id, 1);
    vault::fail_next_delete(first.clone());
    assert_eq!(call(&host, &item, REMOVE).await.unwrap(), FOUND);
    assert!(vault::has(&first).unwrap());
    assert!(!vault::has(&second).unwrap());
    vault::fail_next_delete(second.clone());
    host.list().await.unwrap();
    assert_eq!(registered(&host), 0);
    assert!(!vault::has(&first).unwrap());
    assert!(vault::delete(&second).is_err());
}

#[tokio::test]
async fn malformed_cancelled_oversize_and_failed_writes_never_displace_a_live_slot() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let item = install(&host, ID, "1.0.0", true).await;
    call(&host, &item, SET).await.unwrap();
    for raw in [
        r#"{"op":"get","key":""}"#,
        r#"{"op":{"remove":null},"key":"token"}"#,
        r#"{"op":"remove","scope":{"plugin":null},"key":"token"}"#,
        r#"{"op":"remove","scope":null,"key":"token"}"#,
        r#"{"op":"set","key":"token"}"#,
        r#"{"op":"get","key":"token","value":null}"#,
        r#"{"op":"remove","key":"token","value":"test-only-secret"}"#,
        r#"{"op":"get","key":"token","accountId":"another"}"#,
        r#"{"op":"get","key":"token","scope":"other"}"#,
        r#"{"op":"set","key":"token","key":"other","value":"test-only-secret"}"#,
    ] {
        assert!(!call(&host, &item, raw)
            .await
            .unwrap_err()
            .to_string()
            .contains("test-only-secret"));
    }
    let authority = auth(&host, &item);
    let (_sender, cancelled) = watch::channel(true);
    assert!(matches!(
        execute(
            host.registry.clone(),
            Target::from(&authority.target),
            authority,
            REMOVE,
            4096,
            cancelled
        )
        .await,
        Err(PluginError::Cancelled)
    ));
    assert!(matches!(
        step(&host, &item, &item, GET, SAVED.len() - 1).await,
        Err(PluginError::Limit(_))
    ));
    let small = r#"{"op":"set","key":"x","value":""}"#;
    assert!(matches!(
        step(&host, &item, &item, small, small.len()).await,
        Err(PluginError::Limit(_))
    ));
    assert_eq!(registered(&host), 1);
    host.registry.with_db(|db| {
        db.execute_batch("CREATE TEMP TRIGGER reject_publish BEFORE UPDATE OF live ON plugin_local_credential_slots
            WHEN NEW.live=1 BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;")?;
        Ok(())
    }).unwrap();
    assert!(call(
        &host,
        &item,
        r#"{"op":"set","key":"token","value":"replacement"}"#
    )
    .await
    .is_err());
    assert_eq!(registered(&host), 1);
    assert_eq!(call(&host, &item, GET).await.unwrap(), SAVED);
    call(&host, &item, REMOVE).await.unwrap();
}
