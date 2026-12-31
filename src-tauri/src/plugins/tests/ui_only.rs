//! 纯界面包没有 WASM。用本机临时库覆盖检查、安装、授权切换和跨运行时回退。
use super::*;
use serde_json::{json, Value};

fn manifest() -> Value {
    json!({
        "formatVersion":1,"id":"test.clock","name":"时钟","version":"1.0.0",
        "api":"^2.4","runtime":"ui","platforms":[std::env::consts::OS],
        "permissions":{"required":["ui:clock"],"optional":["ui:badge"]},
        "ui":[
            {
                "id":"clock","label":"时钟","slot":"app.workspace",
                "web":{"html":"<p>时钟</p>","script":"function render(){ return '<p>时钟</p>'; }"}
            },
            {
                "id":"badge","label":"状态","slot":"app.status",
                "inline":{"kind":"badge","text":"本机"}
            }
        ]
    })
}

fn zip_ui(value: &Value) -> Vec<u8> {
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    archive
        .start_file("manifest.json", SimpleFileOptions::default())
        .unwrap();
    archive.write_all(value.to_string().as_bytes()).unwrap();
    archive.finish().unwrap().into_inner()
}

async fn activate(
    manager: &PluginManager,
    installed: &Installed,
    op: Change,
    grants: &[&str],
) -> Installed {
    manager
        .change(
            installed.manifest.id.clone(),
            installed.revision.clone(),
            op,
            grants.iter().map(|&key| key.to_owned()).collect(),
            request(),
        )
        .await
        .unwrap()
        .unwrap()
}

async fn check_no_actions(manager: &PluginManager, installed: &Installed) {
    assert!(installed.manifest.is_ui_only());
    assert!(installed.manifest.actions.is_empty());
    assert!(matches!(
        run(manager, installed, "试运行").await,
        Err(PluginError::Denied(_))
    ));
    let attempt = manager
        .run_ui(
            installed.manifest.id.clone(),
            installed.revision.clone(),
            "clock".into(),
            "execute".into(),
            "尝试调用".into(),
            request(),
        )
        .await;
    assert!(matches!(attempt, Err(PluginError::Denied(_))));
    assert_eq!(manager.counts(), (0, 0));
}

#[tokio::test]
async fn manifest_only_package_survives_restart_regrant_disable_and_removal() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let bytes = zip_ui(&manifest());
    let preview = manager
        .inspect(async { Ok(bytes.clone()) }, request())
        .await
        .unwrap();
    assert!(preview.manifest.is_ui_only());
    assert_eq!(preview.digest, package::digest(&bytes));
    assert!(manager.ui_list().await.unwrap().is_empty());
    for grants in [vec![], vec!["ui:clock".into(), "host.info".into()]] {
        assert!(matches!(
            install_with_grants(&manager, &bytes, grants).await,
            Err(PluginError::Denied(_))
        ));
    }
    assert!(manager.list().await.unwrap().is_empty());
    let first = install_with_grants(&manager, &bytes, vec!["ui:clock".into(), "ui:badge".into()])
        .await
        .unwrap();
    check_no_actions(&manager, &first).await;
    assert_eq!(manager.ui_list().await.unwrap().len(), 2);
    let only_page = activate(&manager, &first, Change::Enable, &["ui:clock"]).await;
    assert_ne!(only_page.revision, first.revision);
    drop(manager);

    let manager = PluginManager::new(dir.path());
    let entries = manager.ui_list().await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].revision, only_page.revision);
    assert_eq!(entries[0].contribution, only_page.manifest.ui[0]);
    check_no_actions(&manager, &only_page).await;
    let disabled = change(&manager, &only_page, Change::Disable)
        .await
        .unwrap()
        .unwrap();
    assert!(manager.ui_list().await.unwrap().is_empty());
    let restored = activate(&manager, &disabled, Change::Enable, &["ui:clock"]).await;
    assert_eq!(
        manager.ui_list().await.unwrap()[0].revision,
        restored.revision
    );
    assert!(change(&manager, &restored, Change::Remove)
        .await
        .unwrap()
        .is_none());
    assert!(manager.ui_list().await.unwrap().is_empty());
}

#[tokio::test]
async fn failed_update_does_not_displace_ui_and_rollback_checks_the_target_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let first = install_with_grants(&manager, &zip_ui(&manifest()), vec!["ui:clock".into()])
        .await
        .unwrap();
    let mut invalid = manifest();
    invalid["actions"] = json!([{"id":"execute","name":"运行","op":1}]);
    let bytes = zip_ui(&invalid);
    let failed = manager
        .install(
            async { Ok(bytes.clone()) },
            package::digest(&bytes),
            Some(first.revision.clone()),
            vec!["ui:clock".into()],
            request(),
        )
        .await;
    assert!(matches!(failed, Err(PluginError::Invalid(_))));
    assert_eq!(manager.ui_list().await.unwrap()[0].revision, first.revision);

    let wasm = install(&manager, &bundle("test.clock", "2.0.0", ECHO))
        .await
        .unwrap();
    assert!(manager.ui_list().await.unwrap().is_empty());
    assert_eq!(run(&manager, &wasm, "可用").await.unwrap(), "可用");
    assert!(matches!(
        change(&manager, &wasm, Change::Rollback).await,
        Err(PluginError::Denied(_))
    ));
    let ui = activate(&manager, &wasm, Change::Rollback, &["ui:clock"]).await;
    assert_eq!(ui.digest, first.digest);
    assert_ne!(ui.revision, first.revision);
    assert_eq!(manager.ui_list().await.unwrap()[0].revision, ui.revision);
    check_no_actions(&manager, &ui).await;
    assert!(matches!(
        run(&manager, &wasm, "").await,
        Err(PluginError::Conflict)
    ));
    let restored = activate(&manager, &ui, Change::Rollback, &[]).await;
    assert_eq!(run(&manager, &restored, "恢复").await.unwrap(), "恢复");
    assert!(manager.ui_list().await.unwrap().is_empty());
}

#[tokio::test]
async fn ui_snapshot_excludes_mismatched_manifests_and_corrupt_archives_independently() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let original = zip_ui(&manifest());
    let first = install_with_grants(&manager, &original, vec!["ui:clock".into()])
        .await
        .unwrap();
    let other = bundle_with("test.other", "1.0.0", ECHO, |m| {
        m["api"] = json!("^2.4");
        m["permissions"]["optional"] = json!(["ui:badge"]);
        m["ui"] = json!([manifest()["ui"][1]]);
    });
    install_with_grants(&manager, &other, vec!["ui:badge".into()])
        .await
        .unwrap();
    assert_eq!(manager.ui_list().await.unwrap().len(), 2);
    let saved = serde_json::to_string(&first.manifest).unwrap();
    let mut altered = serde_json::to_value(&first.manifest).unwrap();
    altered["ui"][0]["web"]["script"] = json!("function render(){ return '已修改'; }");
    // 即使脚本仍然能通过声明校验，和归档包不一致就不能进入宿主视图。
    serde_json::from_value::<Manifest>(altered.clone())
        .unwrap()
        .check()
        .unwrap();
    for (metadata, digest, archive) in [
        (altered.to_string(), first.digest.clone(), original.clone()),
        (saved.clone(), "0".repeat(64), original),
        (saved, package::digest(b"broken"), b"broken".to_vec()),
    ] {
        manager
            .registry
            .with_db(|db| {
                db.execute(
                    "UPDATE plugins SET manifest=?1,digest=?2,archive=?3 WHERE id='test.clock'",
                    rusqlite::params![metadata, digest, archive],
                )?;
                Ok(())
            })
            .unwrap();
        let entries = manager.ui_list().await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].plugin_id, "test.other");
    }
}

#[cfg(any(target_os = "windows", target_os = "android"))]
#[tokio::test]
#[ignore = "请先执行 python examples/plugins/build.py timestamp-ui --test"]
async fn real_timestamp_ui_example_through_host() {
    use std::path::PathBuf;
    let root = std::env::var_os("MARCEL_P5_PLUGIN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/v2-p5/packages")
        });
    let bytes = std::fs::read(root.join("timestamp-ui.marcel-plugin")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let item = install_with_grants(&manager, &bytes, vec!["ui:clock".into()])
        .await
        .unwrap();
    drop(manager);
    let manager = PluginManager::new(dir.path());
    let entries = manager.ui_list().await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].plugin_id, "example.timestamp-ui");
    assert_eq!(entries[0].contribution.id, "clock");
    assert_eq!(entries[0].contribution.slot, "app.workspace");
    check_no_actions(&manager, &item).await;
}
