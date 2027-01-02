use std::sync::Arc;

use serde_json::json;
use uuid::Uuid;

use super::*;
use crate::plugins::registry::Update;
use crate::plugins::storage::Storage;
use crate::plugins::tests::{bundle_with, install_with_grants, javascript_bundle, ECHO};
use crate::plugins::{Change, ImportTarget, PluginManager, ServiceChange};

const ID: &str = "test.migrate";
const ORIGINAL: &str = "1.2.3+original";
const DESTINATION: &str = "2.0.0";

fn request() -> String {
    Uuid::new_v4().to_string()
}

fn grants() -> Vec<String> {
    vec![STORAGE_LOCAL.into()]
}

fn isolated() -> (tempfile::TempDir, PluginManager) {
    let dir = tempfile::tempdir().unwrap();
    let mut manager = PluginManager::new(dir.path());
    Arc::get_mut(&mut manager.registry).unwrap().simulation =
        Some(Arc::new(|_| panic!("离线迁移不得访问网络")));
    (dir, manager)
}

fn original() -> Vec<u8> {
    bundle_with(ID, ORIGINAL, ECHO, |m| {
        m["api"] = json!("^2.2");
        m["permissions"]["optional"] = json!([STORAGE_LOCAL, "host.info"]);
        m["services"] = json!({"settings":[
            {"id":"title","label":"名称","kind":"text","default":"默认"},
            {"id":"other","label":"其他","kind":"text","default":"未选择的设置"}
        ]});
    })
}

fn destination(m: &mut Value) {
    m["api"] = json!("^2.15");
    m["actions"] = json!([{"id":"execute","name":"运行","op":1}]);
    m["permissions"] = json!({"required":[STORAGE_LOCAL],"optional":["host.info"]});
    m["services"] = json!({
        "migration":{"op":7,"from":">=1.0, <3.0","keys":["first","account","internal","missing"],"settings":["title","absent"]},
        "settings":[
            {"id":"caption","label":"标题","kind":"text","default":"空白"},
            {"id":"detail","label":"详情","kind":"toggle","default":true}
        ]
    });
}

fn javascript(body: &str) -> Vec<u8> {
    let source = format!("let calls=0; export function run(op,raw,host){{ {body} }}");
    javascript_bundle(ID, DESTINATION, &source, destination)
}

fn target(item: &Installed) -> Target {
    Target {
        id: ID.into(),
        revision: item.revision.clone(),
    }
}

fn get(manager: &PluginManager, item: &Installed, key: &str) -> Value {
    let output = manager
        .registry
        .storage(
            &target(item),
            None,
            Storage::Get { key: key.into() },
            None,
            &|| false,
        )
        .unwrap();
    serde_json::from_str::<Value>(&output).unwrap()["storage"]["value"].clone()
}

fn put(manager: &PluginManager, item: &Installed, key: &str, value: &str) {
    manager
        .registry
        .storage(
            &target(item),
            None,
            Storage::Set {
                key: key.into(),
                value: value.into(),
            },
            None,
            &|| false,
        )
        .unwrap();
}

async fn migrate(
    manager: &PluginManager,
    item: &Installed,
    bytes: &[u8],
    grants: Vec<String>,
) -> Result<Installed> {
    manager
        .install_selected(
            async { Ok(bytes.to_vec()) },
            package::digest(bytes),
            Some(item.revision.clone()),
            grants,
            request(),
            None,
            true,
        )
        .await
}

async fn rollback(manager: &PluginManager, item: &Installed) -> Installed {
    manager
        .change(
            ID.into(),
            item.revision.clone(),
            Change::Rollback,
            grants(),
            request(),
        )
        .await
        .unwrap()
        .unwrap()
}

#[test]
fn migration_requires_a_named_declaration_explicit_fields_and_a_distinct_op() {
    let parse = |spec: &Value| {
        package::parse(&bundle_with(ID, DESTINATION, ECHO, |m| {
            destination(m);
            m["services"]["migration"] = spec.clone();
        }))
    };
    for spec in [
        Value::Null,
        json!(["^1", 7, ["k"], []]),
        json!({"from":"^1","op":7,"keys":["k"],"all":true}),
        json!({"op":7,"keys":["k"]}),
        json!({"from":"^1","keys":["k"]}),
        json!({"from":"bad","op":7,"keys":["k"]}),
        json!({"from":"^1","op":0,"keys":["k"]}),
        json!({"from":"^1","op":1,"keys":["k"]}),
        json!({"from":"^1","op":7}),
        json!({"from":"^1","op":7,"keys":null,"settings":["title"]}),
        json!({"from":"^1","op":7,"keys":["k","k"]}),
        json!({"from":"^1","op":7,"keys":[" "]}),
        json!({"from":"^1","op":7,"keys":["界".repeat(43)]}),
        json!({"from":"^1","op":7,"settings":["title","title"]}),
        json!({"from":"^1","op":7,"settings":["bad name"]}),
    ] {
        assert!(
            matches!(parse(&spec), Err(PluginError::Invalid(_))),
            "{spec}"
        );
    }
    parse(&json!({"from":"^1","op":7,"keys":["界".repeat(42)+"ab"]})).unwrap();
    parse(&json!({"from":"^1","op":7,"settings":["title"]})).unwrap();
}

#[test]
fn migration_needs_api_215_even_when_the_declared_version_range_is_wider() {
    let mut manifest = package::parse(&bundle_with(ID, DESTINATION, ECHO, destination))
        .unwrap()
        .manifest;
    manifest.api = "^2.2".into();
    manifest.platforms = vec!["windows".into(), "android".into()];
    let mut legacy = manifest.clone();
    legacy.services.as_mut().unwrap().migration = None;
    assert!(serde_json::to_value(&legacy).unwrap()["services"]
        .get("migration")
        .is_none());
    for platform in ["windows", "android"] {
        let select = |api, manifest: &package::Manifest| {
            package::Device {
                platform,
                api,
                ..package::Device::CURRENT
            }
            .select_compatible(
                ID,
                &[package::Release {
                    manifest,
                    withdrawn: false,
                }],
                None,
            )
        };
        assert_eq!(select("2.14.99", &legacy), Some(0));
        assert_eq!(select("2.14.99", &manifest), None);
        assert_eq!(select("2.15.0", &manifest), Some(0));
    }
}

#[test]
fn migration_needs_a_native_package_with_required_storage_and_a_separate_entry() {
    let mut manifest = package::parse(&bundle_with(ID, DESTINATION, ECHO, destination))
        .unwrap()
        .manifest;
    let mut no_entry = manifest.clone();
    no_entry.actions.clear();
    assert!(matches!(no_entry.check(), Err(PluginError::Invalid(_))));
    let mut unprivileged = manifest.clone();
    unprivileged.permissions.required.clear();
    assert!(matches!(unprivileged.check(), Err(PluginError::Invalid(_))));
    unprivileged.permissions.optional.push(STORAGE_LOCAL.into());
    assert!(matches!(unprivileged.check(), Err(PluginError::Invalid(_))));
    assert!(matches!(
        manifest.check_grants(&[]),
        Err(PluginError::Denied(_))
    ));
    let origin = package::Imported {
        adapter_id: "test.adapter".into(),
        adapter_name: "转换器".into(),
        adapter_version: "1.0.0".into(),
        format: "demo".into(),
        source_id: "source".into(),
        source_digest: package::digest(b"source"),
    };
    manifest.id = origin.id();
    manifest.imported = Some(origin);
    assert!(matches!(manifest.check(), Err(PluginError::Invalid(_))));
    manifest.services.as_mut().unwrap().migration = None;
    manifest.check().unwrap();
}

#[tokio::test]
async fn an_explicit_upgrade_only_exposes_selected_text_and_settings_and_preserves_rollback() {
    let (_dir, manager) = isolated();
    let old = install_with_grants(
        &manager,
        &original(),
        vec![STORAGE_LOCAL.into(), "host.info".into()],
    )
    .await
    .unwrap();
    let old = manager
        .configure(
            ID.into(),
            old.revision,
            ServiceChange::Settings {
                values: Map::from_iter([("title".into(), json!("旧名"))]),
            },
            request(),
        )
        .await
        .unwrap();
    put(&manager, &old, "first", "普通\0值");
    put(&manager, &old, "undeclared", "不可见");
    manager
        .registry
        .with_db(|db| {
            let tx = db.transaction()?;
            storage::put(&tx, &old, "account-a", "account", "账号桶")?;
            storage::put(&tx, &old, "account-a", "first", "账号同名")?;
            storage::put(&tx, &old, "", b"internal".as_slice(), "内部状态")?;
            storage::put(&tx, &old, "", b"first".as_slice(), "同名内部状态")?;
            tx.commit()?;
            Ok(())
        })
        .unwrap();
    let active = manager
        .execution
        .start(request(), Some(target(&old)))
        .unwrap();
    let bytes = javascript(
        r#"
        const data=JSON.parse(raw);
        if (++calls !== 1 || op !== 7 || host.info !== null || 'step' in host || typeof fetch !== 'undefined' ||
            Object.keys(data).sort().join() !== 'from,settings,to,values' ||
            data.from !== '1.2.3+original' || data.to !== '2.0.0' ||
            Object.keys(data.values).join() !== 'first' || data.values.first !== '普通\0值' ||
            Object.keys(data.settings).join() !== 'title' || data.settings.title !== '旧名') throw null;
        return {values:{renamed:data.values.first+'!'},settings:{caption:data.settings.title+'!'}};
    "#,
    );
    let preview = manager
        .inspect(async { Ok(bytes.clone()) }, request())
        .await
        .unwrap();
    assert_eq!(preview.current.unwrap().revision, old.revision);
    assert!(!active.cancelled());
    let new = migrate(&manager, &old, &bytes, grants()).await.unwrap();
    assert!(active.cancelled());
    assert_ne!(old.revision, new.revision);
    assert_eq!(new.grants, grants());
    assert_eq!(new.services.as_ref().unwrap().settings["caption"], "旧名!");
    assert_eq!(new.services.as_ref().unwrap().settings["detail"], true);
    assert_eq!(get(&manager, &new, "renamed"), "普通\0值!");
    assert!(get(&manager, &new, "first").is_null());
    let restored = rollback(&manager, &new).await;
    assert_eq!(restored.digest, old.digest);
    assert_eq!(get(&manager, &restored, "first"), "普通\0值");
    assert_eq!(get(&manager, &restored, "undeclared"), "不可见");
    assert_eq!(
        restored.services.as_ref().unwrap().settings["title"],
        "旧名"
    );
    assert!(matches!(
        migrate(&manager, &restored, &bytes, grants()).await,
        Err(PluginError::Denied(_))
    ));
    let again = rollback(&manager, &restored).await;
    assert_eq!(get(&manager, &again, "renamed"), "普通\0值!");
}

#[tokio::test]
async fn a_previous_digest_is_reusable_only_after_every_bucket_and_setting_is_empty() {
    let (_dir, manager) = isolated();
    let bytes = javascript(
        "const d=JSON.parse(raw);return {values:{renamed:d.values.first},settings:{caption:d.settings.title}}",
    );
    let previous = install_with_grants(&manager, &bytes, grants())
        .await
        .unwrap();
    put(&manager, &previous, "original", "");
    let mut old = install_with_grants(&manager, &original(), grants())
        .await
        .unwrap();
    // 三类键都必须单独阻止覆盖，清空后仍有对应的 plugin_state 行。
    for kind in ["text", "account", "store"] {
        if kind != "text" {
            manager
                .registry
                .with_db(|db| {
                    let tx = db.transaction()?;
                    if kind == "account" {
                        storage::put(&tx, &previous, "account-a", "private", "")?;
                    } else {
                        storage::put(&tx, &previous, "", b"internal".as_slice(), "")?;
                    }
                    tx.commit()?;
                    Ok(())
                })
                .unwrap();
        }
        assert!(
            matches!(
                migrate(&manager, &old, &bytes, grants()).await,
                Err(PluginError::Denied(_))
            ),
            "{kind}"
        );
        old = manager
            .configure(ID.into(), old.revision, ServiceChange::ClearData, request())
            .await
            .unwrap();
    }
    put(&manager, &old, "first", "新数据");
    let new = migrate(&manager, &old, &bytes, grants()).await.unwrap();
    assert_eq!(new.digest, previous.digest);
    assert_eq!(get(&manager, &new, "renamed"), "新数据");
    assert!(get(&manager, &new, "original").is_null());
    assert_eq!(new.services.as_ref().unwrap().settings["caption"], "默认");
    let restored = rollback(&manager, &new).await;
    assert_eq!(get(&manager, &restored, "first"), "新数据");
    // 清空不删除已保存的设置，不能再把该目标判为空。
    let cleared = manager
        .configure(
            ID.into(),
            restored.revision,
            ServiceChange::ClearData,
            request(),
        )
        .await
        .unwrap();
    assert!(matches!(
        migrate(&manager, &cleared, &bytes, grants()).await,
        Err(PluginError::Denied(_))
    ));
    let kept = rollback(&manager, &cleared).await;
    assert!(get(&manager, &kept, "renamed").is_null());
    assert_eq!(kept.services.as_ref().unwrap().settings["caption"], "默认");
}

#[tokio::test]
async fn no_preview_or_implicit_migration_and_no_reuse_of_authority() {
    let (_dir, manager) = isolated();
    let old = install_with_grants(&manager, &original(), vec![])
        .await
        .unwrap();
    let bytes = javascript("throw new Error(raw)");
    assert!(matches!(
        migrate(&manager, &old, &bytes, grants()).await,
        Err(PluginError::Denied(_))
    ));
    let old = manager
        .change(
            ID.into(),
            old.revision,
            Change::Permissions,
            grants(),
            request(),
        )
        .await
        .unwrap()
        .unwrap();
    put(&manager, &old, "first", "原版");
    assert!(migrate(&manager, &old, &bytes, vec![]).await.is_err());
    let incompatible =
        javascript_bundle(ID, DESTINATION, "export function run(){return {}}", |m| {
            destination(m);
            m["services"]["migration"]["from"] = json!("^3.0");
        });
    assert!(matches!(
        migrate(&manager, &old, &incompatible, grants()).await,
        Err(PluginError::Denied(_))
    ));
    let other = javascript_bundle(
        "other.plugin",
        DESTINATION,
        "export function run(){return {}}",
        destination,
    );
    assert!(matches!(
        migrate(&manager, &old, &other, grants()).await,
        Err(PluginError::Conflict)
    ));
    let adapter = ImportTarget {
        id: ID.into(),
        revision: old.revision.clone(),
        format: "demo".into(),
    };
    let result = manager
        .install_selected(
            async { panic!("不能读取待转换文件") },
            package::digest(&bytes),
            Some(old.revision.clone()),
            grants(),
            request(),
            Some(adapter),
            true,
        )
        .await;
    assert!(matches!(result, Err(PluginError::Denied(_))));
    let disabled = manager
        .change(ID.into(), old.revision, Change::Disable, vec![], request())
        .await
        .unwrap()
        .unwrap();
    assert!(migrate(&manager, &disabled, &bytes, grants())
        .await
        .is_err());
    let old = manager
        .change(
            ID.into(),
            disabled.revision,
            Change::Enable,
            grants(),
            request(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(get(&manager, &old, "first"), "原版");
    // 未选择时照常执行 inspect + install，不能因为清单声明 migration 而调用 run。
    let new = install_with_grants(&manager, &bytes, grants())
        .await
        .unwrap();
    assert_eq!(new.services.as_ref().unwrap().settings["caption"], "空白");
    assert!(get(&manager, &new, "first").is_null());
    assert!(matches!(
        migrate(&manager, &new, &bytes, grants()).await,
        Err(PluginError::Denied(_))
    ));
}

#[tokio::test]
async fn rejects_service_steps_bad_shapes_and_echoed_errors_without_changing_the_old_package() {
    let (_dir, manager) = isolated();
    let old = install_with_grants(&manager, &original(), grants())
        .await
        .unwrap();
    put(&manager, &old, "first", "不可回显");
    let active = manager
        .execution
        .start(request(), Some(target(&old)))
        .unwrap();
    for body in [
        "throw new Error(raw)",
        "return {result:{values:{new:'未允许'}}}",
        "return {storage:{op:'get',key:'first'}}",
        "return {settings:{unknown:raw}}",
        "return {settings:{detail:raw}}",
        "return {values:{broken:42}}",
        "return {values:{'':raw}}",
        "return {values:{['x'.repeat(1024)]:raw}}",
        "return {values:null}",
        "return {settings:[]}",
        r#"return '{"values":{"a":"1","a":"2"}}'"#,
        r#"return '{"values":{}} {}'"#,
    ] {
        let error = migrate(&manager, &old, &javascript(body), grants())
            .await
            .unwrap_err();
        assert!(!error.to_string().contains("不可回显"));
        assert!(matches!(
            error,
            PluginError::Invalid(_) | PluginError::Runtime(_)
        ));
        assert!(!active.cancelled());
        assert_eq!(get(&manager, &old, "first"), "不可回显");
    }
    let result = r#"{"values":{"renamed":"ok"}}"#;
    let wasm = bundle_with(
        ID,
        DESTINATION,
        &crate::plugins::workflow::tests::script(&[result]),
        destination,
    );
    let next = migrate(&manager, &old, &wasm, grants()).await.unwrap();
    assert_eq!(get(&manager, &next, "renamed"), "ok");
}

#[tokio::test]
async fn input_and_output_must_fit_the_new_buffer_and_storage_quota() {
    let (_dir, manager) = isolated();
    let old = install_with_grants(&manager, &original(), grants())
        .await
        .unwrap();
    for key in ["first", "missing"] {
        put(&manager, &old, key, &"x".repeat(3000));
    }
    let small = bundle_with(ID, DESTINATION, ECHO, destination);
    assert!(matches!(
        migrate(&manager, &old, &small, grants()).await,
        Err(PluginError::Limit(_))
    ));
    let small = package::parse(&small).unwrap();
    let n = small.manifest.buffer_bytes as usize;
    let oversized =
        json!({"values":{"k":"x".repeat(n - r#"{"values":{"k":""}}"#.len())}}).to_string();
    assert_eq!(oversized.len(), n);
    assert!(decode(&oversized, &small, &grants()).is_err());
    let large_settings =
        json!({"settings":{"caption":"x".repeat(n - r#"{"settings":{"caption":""}}"#.len())}})
            .to_string();
    assert_eq!(large_settings.len(), n);
    assert!(decode(&large_settings, &small, &grants()).is_err());
    let large = javascript_bundle(ID, DESTINATION, "export function run(){return {}}", |m| {
        destination(m);
        m["bufferBytes"] = json!(package::MAX_BUFFER_BYTES);
    });
    let large = package::parse(&large).unwrap();
    let many = (0..63_000)
        .map(|i| (format!("k{i}"), ""))
        .collect::<BTreeMap<_, _>>();
    let output = json!({"values":many}).to_string();
    assert!(output.len() <= package::MAX_BUFFER_BYTES);
    assert!(matches!(
        decode(&output, &large, &grants()),
        Err(PluginError::Limit(_))
    ));
}

#[tokio::test]
async fn changes_after_snapshot_cancellation_and_late_sql_failure_are_atomic() {
    let (_dir, manager) = isolated();
    let old = install_with_grants(&manager, &original(), grants())
        .await
        .unwrap();
    put(&manager, &old, "first", "之前");
    let bytes = javascript("return {values:{next:'转换后'},settings:{caption:'新值'}}");
    let pkg = package::parse(&bytes).unwrap();
    let active = manager
        .execution
        .start(request(), Some(target(&old)))
        .unwrap();
    let _slot = manager.execution.reserve(None).await.unwrap();
    for scenario in ["change", "cancel", "late", "target"] {
        let id = request();
        let ticket = manager.execution.start(id.clone(), None).unwrap();
        let prepared = prepare(&manager.registry, &old, &pkg, &grants(), &ticket).unwrap();
        match scenario {
            "change" => {
                // 值改回原样也必须识别并发写入，而非只比较迁移输入。
                put(&manager, &old, "first", "中途改写");
                put(&manager, &old, "first", "之前");
            }
            "cancel" => assert!(manager.cancel(&id)),
            "late" => manager
                .registry
                .with_db(|db| {
                    db.execute_batch(
                        "CREATE TEMP TRIGGER stop_install BEFORE UPDATE OF digest ON plugins
                    BEGIN SELECT RAISE(ABORT,'模拟切换失败'); END;",
                    )?;
                    Ok(())
                })
                .unwrap(),
            "target" => manager
                .registry
                .with_db(|db| {
                    db.execute_batch("DROP TRIGGER temp.stop_install")?;
                    db.execute(
                        "INSERT INTO plugin_state(plugin_id,digest,settings) VALUES (?1,?2,?3)",
                        params![ID, pkg.digest, r#"{"caption":"禁止覆盖"}"#],
                    )?;
                    Ok(())
                })
                .unwrap(),
            _ => unreachable!(),
        }
        let error = manager
            .registry
            .publish(
                ID,
                Some(&old.revision),
                Update::Install {
                    package: &pkg,
                    archive: &bytes,
                    importer: None,
                    migration: Some(&prepared),
                },
                &grants(),
                ticket,
            )
            .unwrap_err();
        assert!(matches!(
            (scenario, error),
            ("change", PluginError::Conflict)
                | ("cancel", PluginError::Cancelled)
                | ("late", PluginError::Storage)
                | ("target", PluginError::Denied(_))
        ));
        assert!(!active.cancelled());
        assert_eq!(get(&manager, &old, "first"), "之前");
        let saved = manager
            .registry
            .with_db(|db| {
                Ok(db
                    .query_row(
                        "SELECT settings FROM plugin_state WHERE plugin_id=?1 AND digest=?2",
                        params![ID, pkg.digest],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?)
            })
            .unwrap();
        assert_eq!(
            saved.as_deref(),
            (scenario == "target").then_some(r#"{"caption":"禁止覆盖"}"#)
        );
    }
}
