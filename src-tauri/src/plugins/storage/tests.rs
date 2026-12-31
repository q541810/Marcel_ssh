use super::*;
use crate::plugins::tests::{bundle_with, ECHO};
use crate::plugins::{Change, PluginManager, ServiceChange, ACCOUNT_USE};
use serde_json::json;
use uuid::Uuid;
use zeroize::Zeroizing;

const ID: &str = "test.storage";

fn request() -> String {
    Uuid::new_v4().to_string()
}

fn target(item: &Installed) -> Target {
    Target {
        id: item.manifest.id.clone(),
        revision: item.revision.clone(),
    }
}

fn state(item: &Installed) -> &ServiceState {
    item.services.as_ref().unwrap()
}

async fn install(manager: &PluginManager, id: &str, version: &str, accounts: bool) -> Installed {
    let bytes = bundle_with(id, version, ECHO, |m| {
        m["api"] = json!("^2.2");
        m["permissions"]["optional"] = json!([STORAGE_LOCAL]);
        m["services"] = json!({"settings":[
            {"id":"title","kind":"text","label":"名称","default":"原名"},
            {"id":"detail","kind":"toggle","label":"详情","default":true}
        ]});
        if accounts {
            m["permissions"]["required"] = json!([ACCOUNT_USE, "network:models"]);
            m["services"]["accounts"] = json!({});
            m["services"]["routes"] = json!([{
                "id":"models","name":"列表","endpoint":"https://example.invalid/models",
                "method":"GET","useAccount":true
            }]);
        }
    });
    let preview = manager
        .inspect(async { Ok(bytes.clone()) }, request())
        .await
        .unwrap();
    let mut grants = preview.manifest.permissions.required;
    grants.push(STORAGE_LOCAL.into());
    manager
        .install(
            async { Ok(bytes) },
            preview.digest,
            preview.current.map(|old| old.revision),
            grants,
            request(),
        )
        .await
        .unwrap()
}

async fn change(
    manager: &PluginManager,
    item: &Installed,
    change: Change,
    grants: Vec<String>,
) -> Option<Installed> {
    manager
        .change(
            item.manifest.id.clone(),
            item.revision.clone(),
            change,
            grants,
            request(),
        )
        .await
        .unwrap()
}

async fn configure(
    manager: &PluginManager,
    item: &Installed,
    edit: ServiceChange,
) -> Result<Installed> {
    manager
        .configure(
            item.manifest.id.clone(),
            item.revision.clone(),
            edit,
            request(),
        )
        .await
}

fn settings(values: Value) -> ServiceChange {
    ServiceChange::Settings {
        values: values.as_object().unwrap().clone(),
    }
}

fn account(label: &str) -> ServiceChange {
    ServiceChange::AddKey {
        label: label.into(),
        key: Zeroizing::new("synthetic-not-a-real-key".into()),
    }
}

fn get(key: &str) -> Storage {
    Storage::Get { key: key.into() }
}

fn set(key: &str, value: &str) -> Storage {
    Storage::Set {
        key: key.into(),
        value: value.into(),
    }
}

#[test]
fn legacy_storage_upgrade_preserves_values_usage_and_old_client_writes() {
    // 2.4 客户端写入的包状态没有 kv_revision。老客户端继续用列名写入，
    // 新客户端的版本检查也应观察到更新，连续启动不能重复迁移或重置数据。
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE plugins(id TEXT, digest TEXT, previous_digest TEXT);
         CREATE TABLE plugin_accounts(plugin_id TEXT, account_id TEXT);
         CREATE TABLE plugin_state(
             namespace INTEGER PRIMARY KEY, plugin_id TEXT NOT NULL, digest TEXT NOT NULL,
             settings TEXT NOT NULL DEFAULT '{}', UNIQUE(plugin_id, digest));
         CREATE TABLE plugin_kv(
             namespace INTEGER NOT NULL, account_id TEXT NOT NULL, name TEXT NOT NULL,
             value TEXT NOT NULL, cost INTEGER NOT NULL,
             PRIMARY KEY(namespace, account_id, name)) WITHOUT ROWID;
         CREATE TABLE plugin_usage(namespace INTEGER PRIMARY KEY, used INTEGER NOT NULL);
         INSERT INTO plugin_state VALUES(1,'demo','digest','{}');
         INSERT INTO plugin_kv VALUES(1,'','key','value',72);
         INSERT INTO plugin_usage VALUES(1,72);",
    )
    .unwrap();
    let read = || -> (String, i64, i64) {
        db.query_row(
            "SELECT value, used, kv_revision FROM plugin_kv
             JOIN plugin_state USING(namespace) JOIN plugin_usage USING(namespace)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    };
    init(&db).unwrap();
    assert_eq!(read(), ("value".into(), 72, 0));
    db.execute("UPDATE plugin_kv SET value='longer',cost=73", [])
        .unwrap();
    init(&db).unwrap();
    assert_eq!(read(), ("longer".into(), 73, 1));
}

fn call(manager: &PluginManager, item: &Installed, step: Storage) -> Result<Value> {
    let selected = item
        .services
        .as_ref()
        .and_then(|s| s.active_account.as_deref());
    let body = manager
        .registry
        .storage(&target(item), selected, step, None, &|| false)?;
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert!(parsed["storage"].get("value").is_some());
    Ok(parsed["storage"]["value"].clone())
}

#[test]
fn steps_require_exactly_the_fields_for_each_operation() {
    for bad in [
        r#"{"op":"get","key":"x","value":null}"#,
        r#"{"op":"delete","key":"x","value":"123"}"#,
        r#"{"op":"set","key":"x"}"#,
        r#"{"op":"set","key":"x","value":null}"#,
        r#"{"op":"get","op":"set","key":"x","value":""}"#,
        r#"{"op":"get","key":"x","key":"y"}"#,
        r#"{"op":"set","key":"x","value":"x","value":"y"}"#,
        r#"{"op":"get","key":"x","accountId":"other"}"#,
    ] {
        assert!(serde_json::from_str::<Storage>(bad).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn ordinary_settings_are_shared_and_persistent_but_steps_stay_private() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let old = install(&manager, ID, "1.0.0", false).await;
    assert_eq!(state(&old).settings["title"], "原名");
    assert!(!state(&old).has_data);
    let pending = manager
        .execution
        .start(request(), Some(target(&old)))
        .unwrap();
    let key = "中文\0🌏";
    let value = "非公开的本地状态\n🌏";
    assert_eq!(call(&manager, &old, set(key, value)).unwrap(), value);
    let updated = configure(&manager, &old, settings(json!({"title":"新名"})))
        .await
        .unwrap();
    assert!(pending.cancelled());
    assert_ne!(old.revision, updated.revision);
    assert!(matches!(
        call(&manager, &old, set(key, "过期")),
        Err(PluginError::Conflict)
    ));
    assert!(matches!(
        configure(&manager, &old, ServiceChange::ClearData).await,
        Err(PluginError::Conflict)
    ));
    assert!(state(&updated).has_data);
    assert_eq!(state(&updated).settings["detail"], true);
    drop(pending);
    drop(manager);

    let manager = PluginManager::new(dir.path());
    let reopened = manager.list().await.unwrap().remove(0);
    assert_eq!(reopened.revision, updated.revision);
    assert_eq!(state(&reopened).settings["title"], "新名");
    assert!(!serde_json::to_string(&reopened)
        .unwrap()
        .contains("非公开的本地状态"));
    assert_eq!(call(&manager, &reopened, get(key)).unwrap(), value);
    let disabled = change(&manager, &reopened, Change::Disable, vec![])
        .await
        .unwrap();
    assert!(disabled.services.is_none());
    assert!(matches!(
        call(&manager, &disabled, get(key)),
        Err(PluginError::Denied(_))
    ));
    let restricted = change(&manager, &disabled, Change::Enable, vec![])
        .await
        .unwrap();
    assert!(state(&restricted).has_data);
    assert!(matches!(
        call(&manager, &restricted, get(key)),
        Err(PluginError::Denied(_))
    ));
    let cleared = configure(&manager, &restricted, ServiceChange::ClearData)
        .await
        .unwrap();
    assert!(!state(&cleared).has_data);
    assert_eq!(state(&cleared).settings["title"], "新名");
}

#[tokio::test]
async fn only_active_and_rollback_digests_survive_and_clear_covers_both() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let other = install(&manager, "test.other", "1.0.0", false).await;
    call(&manager, &other, set("x", "other")).unwrap();
    let a = install(&manager, ID, "1.0.0", false).await;
    call(&manager, &a, set("x", "v1")).unwrap();
    let b = install(&manager, ID, "2.0.0", false).await;
    assert_eq!(call(&manager, &b, get("x")).unwrap(), Value::Null);
    let b = configure(&manager, &b, settings(json!({"title":"v2"})))
        .await
        .unwrap();
    call(&manager, &b, set("x", "v2")).unwrap();
    let c = install(&manager, ID, "3.0.0", false).await;
    assert_eq!(state(&c).settings["title"], "原名");
    call(&manager, &c, set("x", "v3")).unwrap();
    let stored = |digest: &str| {
        manager
            .registry
            .with_db(|db| {
                Ok(db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM plugin_state WHERE plugin_id=?1 AND digest=?2)",
                    [ID, digest],
                    |r| r.get::<_, bool>(0),
                )?)
            })
            .unwrap()
    };
    assert!(!stored(&a.digest));
    assert!(stored(&b.digest) && stored(&c.digest));
    let back = change(&manager, &c, Change::Rollback, c.grants.clone())
        .await
        .unwrap();
    assert_eq!(back.digest, b.digest);
    assert_eq!(state(&back).settings["title"], "v2");
    assert_eq!(call(&manager, &back, get("x")).unwrap(), "v2");
    let cleared = configure(&manager, &back, ServiceChange::ClearData)
        .await
        .unwrap();
    assert_eq!(call(&manager, &cleared, get("x")).unwrap(), Value::Null);
    let next = change(&manager, &cleared, Change::Rollback, c.grants.clone())
        .await
        .unwrap();
    assert_eq!(call(&manager, &next, get("x")).unwrap(), Value::Null);
    call(&manager, &next, set("x", "v3")).unwrap();
    assert!(change(&manager, &next, Change::Remove, vec![])
        .await
        .is_none());
    assert!(!stored(&b.digest) && !stored(&c.digest));
    manager
        .registry
        .with_db(|db| {
            let remaining: i64 =
                db.query_row("SELECT COUNT(*) FROM plugin_usage", [], |r| r.get(0))?;
            assert_eq!(remaining, 1, "只剩另一插件的用量记录");
            Ok(())
        })
        .unwrap();
    let fresh = install(&manager, ID, "2.0.0", false).await;
    assert_eq!(state(&fresh).settings["title"], "原名");
    assert!(!state(&fresh).has_data);
    assert_eq!(call(&manager, &other, get("x")).unwrap(), "other");
}

#[tokio::test]
async fn account_switch_and_removal_isolate_values_and_downgrading_cannot_revive_them() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let base = install(&manager, ID, "1.0.0", true).await;
    let a = configure(&manager, &base, account("甲")).await.unwrap();
    let a_id = state(&a).active_account.clone().unwrap();
    call(&manager, &a, set("x", "甲的值")).unwrap();
    let updated = configure(&manager, &a, settings(json!({"title":"共用"})))
        .await
        .unwrap();
    assert_eq!(state(&updated).active_account.as_ref(), Some(&a_id));
    let b = configure(&manager, &updated, account("乙")).await.unwrap();
    let b_id = state(&b).active_account.clone().unwrap();
    assert_eq!(state(&b).settings["title"], "共用");
    assert_eq!(call(&manager, &b, get("x")).unwrap(), Value::Null);
    assert!(matches!(
        manager
            .registry
            .storage(&target(&b), Some(&a_id), get("x"), None, &|| false),
        Err(PluginError::Conflict)
    ));
    call(&manager, &b, set("x", "乙的值")).unwrap();
    let back = configure(
        &manager,
        &b,
        ServiceChange::SelectAccount {
            account_id: a_id.clone(),
        },
    )
    .await
    .unwrap();
    assert_eq!(call(&manager, &back, get("x")).unwrap(), "甲的值");
    let removed = configure(
        &manager,
        &back,
        ServiceChange::RemoveAccount { account_id: b_id },
    )
    .await
    .unwrap();
    assert_eq!(call(&manager, &removed, get("x")).unwrap(), "甲的值");
    manager
        .registry
        .with_db(|db| {
            let used: usize = db.query_row("SELECT used FROM plugin_usage", [], |r| r.get(0))?;
            assert_eq!(used, ROW_COST + "x".len() + "甲的值".len());
            Ok(())
        })
        .unwrap();
    // 模拟只认识 plugins 表的旧版客户端，绕开新版卸载入口直接换修订。
    manager
        .registry
        .with_db(|db| {
            db.execute(
                "UPDATE plugins SET revision='legacy', enabled=0 WHERE id=?1",
                [ID],
            )?;
            let rows: i64 = db.query_row("SELECT COUNT(*) FROM plugin_kv", [], |r| r.get(0))?;
            assert_eq!(rows, 0);
            let used: usize = db.query_row("SELECT used FROM plugin_usage", [], |r| r.get(0))?;
            assert_eq!(used, 0);
            Ok(())
        })
        .unwrap();
    let disabled = manager.list().await.unwrap().remove(0);
    let enabled = change(&manager, &disabled, Change::Enable, base.grants)
        .await
        .unwrap();
    assert!(state(&enabled).accounts.is_empty());
    assert!(!state(&enabled).has_data);
    assert_eq!(state(&enabled).settings["title"], "共用");
}

#[tokio::test]
async fn failed_or_cancelled_writes_do_not_revoke_or_change_the_previous_state() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let item = install(&manager, ID, "1.0.0", false).await;
    let running = manager
        .execution
        .start(request(), Some(target(&item)))
        .unwrap();
    for invalid in [
        json!({"detail":1}),
        json!({"privateKey":"not-a-setting"}),
        json!({"title":"\n".repeat(3000)}),
    ] {
        assert!(configure(&manager, &item, settings(invalid)).await.is_err());
    }
    call(&manager, &item, set("x", "original")).unwrap();
    let checked = std::cell::Cell::new(false);
    assert!(matches!(
        manager
            .registry
            .storage(&target(&item), None, set("x", "cancelled"), None, &|| {
                checked.replace(true)
            }),
        Err(PluginError::Cancelled)
    ));
    let id = request();
    let ticket = manager
        .execution
        .start(id.clone(), Some(target(&item)))
        .unwrap();
    let result = manager
        .registry
        .mutate_services(ID, &item.revision, ticket, |db, _| {
            db.execute("DELETE FROM plugin_kv", [])?;
            assert!(manager.cancel(&id));
            Ok(())
        });
    assert!(matches!(result, Err(PluginError::Cancelled)));
    manager
        .registry
        .with_db(|db| {
            db.execute_batch(
                "CREATE TRIGGER reject_change BEFORE UPDATE ON plugins
             BEGIN SELECT RAISE(ABORT, 'no update'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        configure(&manager, &item, ServiceChange::ClearData).await,
        Err(PluginError::Storage)
    ));
    assert!(!running.cancelled());
    let restored = manager.registry.inspect_current(ID).unwrap().unwrap();
    assert_eq!(restored.revision, item.revision);
    assert_eq!(state(&restored).settings["title"], "原名");
    assert_eq!(call(&manager, &item, get("x")).unwrap(), "original");
}

#[tokio::test]
async fn quota_counts_utf8_and_embedded_nul_and_preserves_the_previous_value() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let item = install(&manager, ID, "1.0.0", false).await;
    assert!(matches!(
        call(&manager, &item, set("", "bad")),
        Err(PluginError::Invalid(_))
    ));
    assert!(matches!(
        call(&manager, &item, set("x", &"\n".repeat(2048))),
        Err(PluginError::Limit(_))
    ));
    assert_eq!(call(&manager, &item, get("x")).unwrap(), Value::Null);
    let key = "键";
    let value = "\0🦀";
    let fill = "fill";
    let size = QUOTA - 2 * ROW_COST - fill.len() - key.len() - value.len();
    // 一次预填至限额附近，避免让测试用小缓冲区反复写入上千次。
    manager
        .registry
        .with_db(|db| {
            let tx = db.transaction()?;
            put(&tx, &item, "", fill, &" ".repeat(size))?;
            tx.commit()?;
            Ok(())
        })
        .unwrap();
    assert_eq!(call(&manager, &item, set(key, value)).unwrap(), value);
    assert!(matches!(
        call(&manager, &item, set(key, "\0🦀x")),
        Err(PluginError::Limit(_))
    ));
    assert_eq!(call(&manager, &item, get(key)).unwrap(), value);
    assert_eq!(
        call(&manager, &item, Storage::Delete { key: fill.into() }).unwrap(),
        Value::Null
    );
    call(&manager, &item, set(key, "\0🦀x")).unwrap();
}

#[tokio::test]
async fn broken_saved_settings_require_reauthorization_and_do_not_block_other_plugins() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let old = install(&manager, ID, "1.0.0", false).await;
    let item = configure(&manager, &old, settings(json!({"title":"旧设置"})))
        .await
        .unwrap();
    call(&manager, &item, set("x", "keep")).unwrap();
    let other = install(&manager, "test.other", "1.0.0", false).await;
    manager
        .registry
        .with_db(|db| {
            db.execute(
                "UPDATE plugin_state SET settings=CAST(X'80' AS TEXT) WHERE plugin_id=?1",
                [ID],
            )?;
            Ok(())
        })
        .unwrap();
    let items = manager.list().await.unwrap();
    let damaged = items.iter().find(|row| row.manifest.id == ID).unwrap();
    assert!(damaged.needs_regrant && damaged.problem.is_some());
    assert!(damaged.services.is_none() && damaged.grants.is_empty());
    assert!(call(&manager, &item, get("x")).is_err());
    call(&manager, &other, set("x", "other")).unwrap();
    let repaired = change(&manager, damaged, Change::Enable, item.grants)
        .await
        .unwrap();
    assert_eq!(state(&repaired).settings["title"], "原名");
    assert_eq!(call(&manager, &repaired, get("x")).unwrap(), "keep");
}

#[tokio::test]
async fn optional_grants_must_also_fit_alongside_existing_settings() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let first = install(&manager, ID, "1.0.0", false).await;
    let item = change(&manager, &first, Change::Enable, vec![])
        .await
        .unwrap();
    let mut values = state(&item).settings.clone();
    values.insert("title".into(), json!(""));
    let base = crate::plugins::workflow::initial_input(&values, None, &[], "", None).unwrap();
    let title = "x".repeat(item.manifest.buffer_bytes as usize - base.len());
    let saved = configure(&manager, &item, settings(json!({"title":title})))
        .await
        .unwrap();
    let larger = manager
        .change(
            ID.into(),
            saved.revision.clone(),
            Change::Enable,
            first.grants,
            request(),
        )
        .await;
    assert!(matches!(larger, Err(PluginError::Limit(_))));
    let restored = manager.list().await.unwrap().remove(0);
    assert_eq!(restored.revision, saved.revision);
    assert!(restored.grants.is_empty());
    assert_eq!(state(&restored).settings["title"], title);
}

#[tokio::test]
async fn concurrent_edits_from_the_same_screen_apply_exactly_once() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let initial = install(&manager, ID, "1.0.0", false).await;
    let (left, right) = tokio::join!(
        configure(&manager, &initial, settings(json!({"title":"先"}))),
        configure(&manager, &initial, settings(json!({"title":"后"}))),
    );
    let saved = match (left, right) {
        (Ok(saved), Err(PluginError::Cancelled | PluginError::Conflict))
        | (Err(PluginError::Cancelled | PluginError::Conflict), Ok(saved)) => saved,
        _ => panic!("同一修订只应允许一次设置提交"),
    };
    let loaded = manager.registry.current(ID).unwrap().unwrap();
    assert_eq!(loaded.revision, saved.revision);
    assert_eq!(state(&loaded).settings, state(&saved).settings);
    assert_eq!(manager.counts(), (0, 0));
}
