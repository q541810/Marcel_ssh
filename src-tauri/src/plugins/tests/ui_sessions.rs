//! 从 ZIP 安装到界面快照和实际 WASM 调用。试运行和界面按钮共用公开动作，
//! 但后者还必须持有对应入口的授权。
use super::*;
use serde_json::json;

fn sample(code: &str, services: bool) -> Vec<u8> {
    bundle_with("demo.ui", "1.0.0", code, |manifest| {
        manifest["api"] = json!("^2.4");
        manifest["permissions"]["optional"] = json!(["ui:panel", "ui:page"]);
        manifest["actions"] = json!([
            {"id":"execute","name":"运行","op":1},
            {"id":"other","name":"另一项","op":2}
        ]);
        manifest["ui"] = json!([
            {
                "id":"panel","slot":"agent.input.left","label":"操作",
                "inline":{"kind":"row","children":[
                    {"kind":"button","label":"运行","action":"execute"}
                ]}
            },
            {
                "id":"page","slot":"app.workspace","label":"自定义页面",
                "web":{"html":"<button data-action=\"other\">页面操作</button>","actions":["other"]}
            }
        ]);
        if services {
            manifest["services"] = json!({
                "settings":[{"id":"mode","label":"模式","kind":"text","default":"账号偏好"}]
            });
        }
    })
}

#[tokio::test]
async fn catalog_summary_requires_current_revision_and_publish_grant_without_ui() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let bytes = bundle_with("catalog.summary", "1.0.0", ECHO, |manifest| {
        manifest["api"] = json!("^2.7");
        manifest["permissions"]["optional"] = json!([CATALOG_PUBLISH]);
        manifest["services"] = json!({"catalog":{"op":2}});
    });
    let item = install_with_grants(&manager, &bytes, vec![CATALOG_PUBLISH.into()])
        .await
        .unwrap();
    let state = |revision| manager.ui_service_state(item.manifest.id.clone(), revision);
    assert!(state(item.revision.clone()).await.is_ok());
    let revoked = change(&manager, &item, Change::Permissions)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        state(item.revision).await,
        Err(PluginError::Conflict)
    ));
    assert!(matches!(
        state(revoked.revision).await,
        Err(PluginError::Conflict)
    ));
}

#[tokio::test]
async fn ui_settings_see_first_write_even_if_later_step_fails_and_reject_stale_revision() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let write = r#"{"storage":{"op":"set","key":"note","value":"saved"}}"#;
    let code = format!(
        r#"(data (i32.const 8192) {write:?})
           (global $written (mut i32) (i32.const 0))
           (func (export "run") (param i32 i32) (result i32)
             global.get $written if i32.const -1 return end
             i32.const 1 global.set $written
             i32.const 0 i32.const 8192 i32.const {n} memory.copy i32.const {n})"#,
        n = write.len()
    );
    let bytes = bundle_with("ui.notes", "1.0.0", &code, |manifest| {
        manifest["api"] = json!("^2.4");
        manifest["permissions"]["required"] = json!(["ui:notes", STORAGE_LOCAL]);
        manifest["services"] = json!({});
        manifest["ui"] = json!([{
            "id":"notes","slot":"settings.page","label":"便签",
            "view":{"kind":"button","label":"保存","action":"execute"}
        }]);
    });
    let item = install_with_grants(
        &manager,
        &bytes,
        vec!["ui:notes".into(), STORAGE_LOCAL.into()],
    )
    .await
    .unwrap();
    let state = || manager.ui_service_state(item.manifest.id.clone(), item.revision.clone());
    assert!(!state().await.unwrap().has_data);
    assert!(click(&manager, &item, "notes", "execute").await.is_err());
    assert!(state().await.unwrap().has_data);
    change(&manager, &item, Change::Disable).await.unwrap();
    assert!(matches!(state().await, Err(PluginError::Conflict)));
}

async fn click(
    manager: &PluginManager,
    item: &Installed,
    entry: &str,
    action: &str,
) -> Result<String> {
    Ok(manager
        .run_ui(
            item.manifest.id.clone(),
            item.revision.clone(),
            entry.into(),
            action.into(),
            "输入 🌏".into(),
            request(),
        )
        .await?
        .output)
}

#[tokio::test]
async fn ui_snapshot_is_lazy_and_enforces_entry_action_pairs_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    assert!(manager.ui_list().await.unwrap().is_empty());
    assert!(!crate::data::DataSourceId::PluginRegistry
        .path(dir.path())
        .exists());
    let bytes = sample(ECHO, false);
    let first = install(&manager, &bytes).await.unwrap();
    assert!(manager.ui_list().await.unwrap().is_empty());
    assert!(matches!(
        click(&manager, &first, "panel", "execute").await,
        Err(PluginError::Denied(_))
    ));
    // UI 可选权限未授予，不影响设置页原有的试运行入口。
    assert_eq!(run(&manager, &first, "手动").await.unwrap(), "手动");
    let active = install_with_grants(&manager, &bytes, vec!["ui:panel".into()])
        .await
        .unwrap();
    drop(manager);
    let manager = PluginManager::new(dir.path());
    let entries = manager.ui_list().await.unwrap();
    assert_eq!(manager.counts(), (0, 0));
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].contribution.id, "panel");
    assert_eq!(entries[0].revision, active.revision);
    assert_eq!(
        serde_json::to_value(&entries).unwrap(),
        json!([{
            "pluginId":active.manifest.id,"pluginName":active.manifest.name,
            "revision":active.revision,"contribution":active.manifest.ui[0]
        }])
    );
    assert!(matches!(
        click(&manager, &first, "panel", "execute").await,
        Err(PluginError::Conflict)
    ));
    for (entry, action) in [
        ("page", "other"),
        ("panel", "other"),
        ("unknown", "execute"),
    ] {
        assert!(matches!(
            click(&manager, &active, entry, action).await,
            Err(PluginError::Denied(_))
        ));
    }
    assert_eq!(
        click(&manager, &active, "panel", "execute").await.unwrap(),
        "输入 🌏"
    );
    let next = manager
        .change(
            active.manifest.id.clone(),
            active.revision.clone(),
            Change::Enable,
            vec!["ui:page".into()],
            request(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        click(&manager, &active, "panel", "execute").await,
        Err(PluginError::Conflict)
    ));
    assert!(matches!(
        click(&manager, &next, "page", "execute").await,
        Err(PluginError::Denied(_))
    ));
    assert_eq!(
        click(&manager, &next, "page", "other").await.unwrap(),
        "输入 🌏"
    );
}

#[tokio::test]
async fn service_ui_uses_manual_protocol_and_discards_broken_or_stale_settings() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let reply = r#"{"result":"来自服务"}"#;
    let code = format!(
        r#"(data (i32.const 8192) {reply:?})
           (func (export "run") (param i32 i32) (result i32)
             i32.const 0 i32.const 8192 i32.const {n} memory.copy i32.const {n})"#,
        n = reply.len()
    );
    let item = install_with_grants(&manager, &sample(&code, true), vec!["ui:panel".into()])
        .await
        .unwrap();
    assert_eq!(
        click(&manager, &item, "panel", "execute").await.unwrap(),
        "来自服务"
    );
    let values = serde_json::from_value(json!({"mode":"本机私有偏好"})).unwrap();
    let next = manager
        .configure(
            item.manifest.id.clone(),
            item.revision.clone(),
            ServiceChange::Settings { values },
            request(),
        )
        .await
        .unwrap();
    let entries = manager.ui_list().await.unwrap();
    assert_eq!(entries[0].revision, next.revision);
    assert!(!serde_json::to_string(&entries)
        .unwrap()
        .contains("本机私有偏好"));
    assert!(matches!(
        click(&manager, &item, "panel", "execute").await,
        Err(PluginError::Conflict)
    ));
    manager
        .registry
        .with_db(|db| {
            assert_eq!(
                db.execute("UPDATE plugin_state SET settings='broken'", [])?,
                1
            );
            Ok(())
        })
        .unwrap();
    assert!(manager.ui_list().await.unwrap().is_empty());
    assert!(matches!(
        click(&manager, &next, "panel", "execute").await,
        Err(PluginError::Incompatible(_))
    ));
}

#[tokio::test]
async fn disabling_cancels_current_and_queued_ui_requests_and_unpublishes_entries() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let item = install_with_grants(&manager, &sample(LOOP, false), vec!["ui:panel".into()])
        .await
        .unwrap();
    let disable = async {
        until_running(&manager, 2).await;
        change(&manager, &item, Change::Disable).await.unwrap();
    };
    let (first, second, ()) = tokio::join!(
        click(&manager, &item, "panel", "execute"),
        click(&manager, &item, "panel", "execute"),
        disable
    );
    assert!(matches!(first, Err(PluginError::Cancelled)), "{first:?}");
    assert!(matches!(second, Err(PluginError::Cancelled)), "{second:?}");
    assert_eq!(manager.counts(), (0, 0));
    assert!(manager.ui_list().await.unwrap().is_empty());
}

/// 直接安装作者构建出的包，从宿主公布的入口调用；不使用发布目录或用户配置。
#[cfg(any(target_os = "windows", target_os = "android"))]
#[tokio::test]
#[ignore = "请先用 examples/plugins/build.py 构建 transfer-rust、mode-rust、text-meter-go"]
async fn real_ui_examples_through_host() {
    use std::path::PathBuf;
    let root = std::env::var_os("MARCEL_P5_PLUGIN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/v2-p5/packages")
        });
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let platform = std::env::consts::OS;
    for (name, grants) in [
        ("transfer-rust", vec!["ui:estimate", "ui:zip"]),
        (
            "mode-rust",
            vec![
                "ui:matrix",
                "ui:tools",
                if cfg!(windows) {
                    "ui:windows"
                } else {
                    "ui:android"
                },
            ],
        ),
        ("text-meter-go", vec!["ui:meter", "ui:model"]),
    ] {
        let bytes = std::fs::read(root.join(format!("{name}.marcel-plugin")))
            .unwrap_or_else(|e| panic!("请先构建 {name}，或指定 MARCEL_P5_PLUGIN_DIR。{e}"));
        let item = install_with_grants(
            &manager,
            &bytes,
            grants.into_iter().map(str::to_owned).collect(),
        )
        .await
        .unwrap();
        assert_eq!(item.manifest.id, format!("example.{name}"));
    }
    drop(manager);
    let manager = PluginManager::new(dir.path());
    let entries = manager.ui_list().await.unwrap();
    assert_eq!(entries.len(), 7);
    assert_eq!(manager.counts(), (0, 0));
    let mode = "744 · rwxr--r--\n所有者可读、可写、可执行\n用户组只读\n其他人只读";
    for (name, id, action, input, expected) in [
        (
            "transfer-rust",
            "estimate",
            "duration",
            "100 MiB 20 Mbps",
            "约 42 秒",
        ),
        (
            "transfer-rust",
            "zip",
            "duration",
            "104857600 B 20 Mbps",
            "约 42 秒",
        ),
        ("mode-rust", "matrix", "explain", "744", mode),
        ("mode-rust", "tools", "explain", "744", mode),
        ("mode-rust", platform, "explain", "744", mode),
        (
            "text-meter-go",
            "meter",
            "count",
            "你好 🌏",
            "4 个字符 · 3 个非空白字符\n11 字节 · 1 行",
        ),
    ] {
        let entry = entries
            .iter()
            .find(|entry| {
                entry.plugin_id == format!("example.{name}") && entry.contribution.id == id
            })
            .unwrap();
        let output = manager
            .run_ui(
                entry.plugin_id.clone(),
                entry.revision.clone(),
                entry.contribution.id.clone(),
                action.into(),
                input.into(),
                request(),
            )
            .await
            .unwrap();
        assert_eq!(output.output, expected, "{name}/{id}");
    }
    let model = entries
        .iter()
        .find(|e| e.contribution.id == "model")
        .unwrap();
    assert!(matches!(
        manager
            .run_ui(
                model.plugin_id.clone(),
                model.revision.clone(),
                model.contribution.id.clone(),
                "count".into(),
                String::new(),
                request()
            )
            .await,
        Err(PluginError::Denied(_))
    ));
}
