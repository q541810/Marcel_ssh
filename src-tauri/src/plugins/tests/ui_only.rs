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

fn host_ui() -> Value {
    let mut m = manifest();
    m["api"] = json!("^2.5");
    m["permissions"]["optional"] = json!([
        "ui:badge",
        "host:draft.read",
        "host:draft.replace",
        "host:ui.notify"
    ]);
    m["ui"][0] = json!({
        "id":"clock","label":"草稿","slot":"agent.input.right",
        "view":{"kind":"stack","children":[
            {"kind":"input","id":"editor","label":"文字"},
            {"kind":"host","operation":"draft.read","label":"获取","field":"editor"},
            {"kind":"host","operation":"draft.replace","label":"替换","input":"{{values.editor}}"}
        ]}
    });
    m["ui"][1]["inline"] = json!({"kind":"host","operation":"ui.notify","label":"通知"});
    m
}

async fn installed_host_ui(manager: &PluginManager) -> Installed {
    install_with_grants(
        manager,
        &zip_ui(&host_ui()),
        vec![
            "ui:clock".into(),
            "host:draft.read".into(),
            "host:ui.notify".into(),
        ],
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn temporary_consent_is_bound_to_revision_entry_operation_scope_and_one_execution() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let first = installed_host_ui(&manager).await;
    let entries = manager.ui_list().await.unwrap();
    assert_eq!(entries[0].requestable_operations, ["draft.replace"]);
    let id = first.manifest.id.clone();
    let rev = first.revision.clone();
    let grant = |entry: &str, op: &str| {
        manager.grant_ui_once(
            id.clone(),
            rev.clone(),
            entry.into(),
            op.into(),
            "one".into(),
        )
    };
    for (entry, op) in [
        ("clock", "host.info"),
        ("clock", "terminal.execute"),
        ("badge", "ui.notify"),
    ] {
        assert!(grant(entry, op).await.is_err());
    }
    let permit = grant("clock", "draft.replace").await.unwrap();
    assert!(manager.for_ui(Some(&permit), "two").is_err());
    let host = manager.for_ui(Some(&permit), "one").unwrap();
    let check = |op: &str| host.check_ui_host(id.clone(), rev.clone(), "clock".into(), op.into());
    check("draft.replace").await.unwrap();
    assert!(check("draft.read").await.is_err());
    assert!(manager
        .check_ui_host(
            id.clone(),
            rev.clone(),
            "clock".into(),
            "draft.replace".into()
        )
        .await
        .is_err());
    let run = || {
        host.ui_host_request(
            id.clone(),
            rev.clone(),
            "clock".into(),
            "draft.replace".into(),
            request(),
        )
    };
    let pending = run().await.unwrap();
    assert!(run().await.is_err());
    manager.release_ui_permit(&permit);
    assert!(pending.finish().await.is_err());
    assert!(check("draft.replace").await.is_err());
    assert!(manager.for_ui(Some(&permit), "one").is_err());
    let old = grant("clock", "draft.replace").await.unwrap();
    let stale = manager.for_ui(Some(&old), "one").unwrap();
    let next = activate(&manager, &first, Change::Permissions, &["ui:clock"]).await;
    for revision in [rev, next.revision] {
        assert!(stale
            .check_ui_host(id.clone(), revision, "clock".into(), "draft.replace".into())
            .await
            .is_err());
    }
}

#[tokio::test]
async fn workspace_cannot_borrow_draft_access_from_another_authorized_entry() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let mut m = host_ui();
    m["ui"][1] = json!({
        "id":"badge", "label":"工作台", "slot":"app.workspace",
        "view":{"kind":"stack","children":[
            {"kind":"host","operation":"draft.read","label":"取草稿"},
            {"kind":"host","operation":"ui.notify","label":"通知"}
        ]}
    });
    let item = install_with_grants(
        &manager,
        &zip_ui(&m),
        ["ui:clock", "ui:badge", "host:draft.read", "host:ui.notify"]
            .into_iter()
            .map(String::from)
            .collect(),
    )
    .await
    .unwrap();
    let entries = manager.ui_list().await.unwrap();
    assert_eq!(entries[0].host_operations, ["draft.read"]);
    assert_eq!(entries[1].host_operations, ["ui.notify"]);
    assert!(matches!(
        manager
            .check_ui_host(
                item.manifest.id,
                item.revision,
                "badge".into(),
                "draft.read".into()
            )
            .await,
        Err(PluginError::Denied(_))
    ));
}

#[tokio::test]
async fn host_buttons_check_the_current_entry_grant_and_archive_at_click() {
    let dir = tempfile::tempdir().unwrap();
    let first = installed_host_ui(&PluginManager::new(dir.path())).await;
    let manager = PluginManager::new(dir.path());
    let entries = manager.ui_list().await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        serde_json::to_value(&entries[0]).unwrap()["hostOperations"],
        json!(["draft.read"])
    );
    let check = |p: &Installed, entry: &str, op: &str| {
        manager.check_ui_host(
            p.manifest.id.clone(),
            p.revision.clone(),
            entry.into(),
            op.into(),
        )
    };
    check(&first, "clock", "draft.read").await.unwrap();
    for (entry, op) in [
        ("clock", "draft.replace"),
        ("clock", "ui.notify"),
        ("badge", "ui.notify"),
        ("clock", "host:draft.read"),
        ("missing", "draft.read"),
    ] {
        assert!(matches!(
            check(&first, entry, op).await,
            Err(PluginError::Denied(_))
        ));
    }
    let next = activate(
        &manager,
        &first,
        Change::Enable,
        &["ui:clock", "ui:badge", "host:ui.notify"],
    )
    .await;
    assert!(matches!(
        check(&first, "clock", "draft.read").await,
        Err(PluginError::Conflict)
    ));
    assert!(matches!(
        check(&next, "clock", "draft.read").await,
        Err(PluginError::Denied(_))
    ));
    check(&next, "badge", "ui.notify").await.unwrap();
    let entries = manager.ui_list().await.unwrap();
    assert_eq!(entries.len(), 2);
    assert!(serde_json::to_value(&entries[0])
        .unwrap()
        .get("hostOperations")
        .is_none());
    assert_eq!(entries[1].host_operations, ["ui.notify"]);
    // 只改库内按钮说明仍能通过清单静态检查，但不再等同于用户安装的包。
    let mut altered = host_ui();
    altered["ui"][1]["inline"]["label"] = json!("已更改");
    manager
        .registry
        .with_db(|db| {
            db.execute("UPDATE plugins SET manifest=?1", [altered.to_string()])?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        check(&next, "badge", "ui.notify").await,
        Err(PluginError::Conflict)
    ));
    assert_eq!(manager.counts(), (0, 0));
}

#[tokio::test]
async fn host_requests_stop_at_revocation_and_recheck_before_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let first = installed_host_ui(&manager).await;
    let start = |request_id: String| {
        manager.ui_host_request(
            first.manifest.id.clone(),
            first.revision.clone(),
            "clock".into(),
            "draft.read".into(),
            request_id,
        )
    };
    let denied: Result<()> = manager
        .with_ui_host(
            first.manifest.id.clone(),
            first.revision.clone(),
            "clock".into(),
            "draft.replace".into(),
            request(),
            async {
                panic!("授权失败时不得进入操作");
            },
        )
        .await;
    assert!(matches!(denied, Err(PluginError::Denied(_))));
    let request_id = request();
    let active = start(request_id.clone()).await.unwrap();
    let cancelled = active.cancel_receiver();
    assert!(!*cancelled.borrow());
    assert!(manager.cancel(&request_id));
    assert!(*cancelled.borrow());
    assert!(matches!(active.finish().await, Err(PluginError::Cancelled)));
    assert_eq!(manager.counts(), (0, 0));
    let active = start(request()).await.unwrap();
    let other = PluginManager::new(dir.path());
    let next = activate(
        &other,
        &first,
        Change::Enable,
        &["ui:clock", "host:draft.read"],
    )
    .await;
    assert!(matches!(active.finish().await, Err(PluginError::Conflict)));
    let outcome = manager
        .with_ui_host(
            next.manifest.id.clone(),
            next.revision.clone(),
            "clock".into(),
            "draft.read".into(),
            request(),
            async { Ok("本次结果") },
        )
        .await
        .unwrap();
    assert_eq!(outcome, "本次结果");
    let active = manager
        .ui_host_request(
            next.manifest.id.clone(),
            next.revision.clone(),
            "clock".into(),
            "draft.read".into(),
            request(),
        )
        .await
        .unwrap();
    let cancelled = active.cancel_receiver();
    change(&manager, &next, Change::Disable).await.unwrap();
    assert!(*cancelled.borrow());
    assert!(matches!(active.finish().await, Err(PluginError::Cancelled)));
    assert_eq!(manager.counts(), (0, 0));
}

#[tokio::test]
async fn wasm_host_button_is_not_a_manual_action_and_stops_on_user_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let bytes = bundle_with("test.wasm-host", "1.0.0", ECHO, |m| {
        m["api"] = json!("^2.5");
        m["permissions"]["required"] = json!(["ui:clock", "host:draft.read", "host:draft.replace"]);
        m["ui"] = json!([host_ui()["ui"][0]]);
    });
    let item = install_with_grants(
        &manager,
        &bytes,
        vec![
            "ui:clock".into(),
            "host:draft.read".into(),
            "host:draft.replace".into(),
        ],
    )
    .await
    .unwrap();
    // 包里有可手动运行的 execute，表单仅有宿主按钮，不能从这个入口触发它。
    assert!(matches!(
        manager
            .run_ui(
                item.manifest.id.clone(),
                item.revision.clone(),
                "clock".into(),
                "execute".into(),
                "文本".into(),
                request(),
            )
            .await,
        Err(PluginError::Denied(_))
    ));
    let request_id = request();
    let (entered, running) = tokio::sync::oneshot::channel();
    let operation = manager.with_ui_host(
        item.manifest.id,
        item.revision,
        "clock".into(),
        "draft.read".into(),
        request_id.clone(),
        async move {
            entered.send(()).unwrap();
            std::future::pending::<Result<()>>().await
        },
    );
    let cancel = async {
        running.await.unwrap();
        assert!(manager.cancel(&request_id));
    };
    let (outcome, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(operation, cancel)
    })
    .await
    .unwrap();
    assert!(matches!(outcome, Err(PluginError::Cancelled)));
    assert!(!manager.cancel(&request_id));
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
