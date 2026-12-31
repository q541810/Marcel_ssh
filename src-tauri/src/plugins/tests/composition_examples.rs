//! 用真实示例走正式包校验、界面授权、绑定、WASM 调用和持久化。
#![cfg(any(target_os = "windows", target_os = "android"))]

use super::*;
use std::path::PathBuf;

async fn sample(host: &PluginManager, name: &str) -> Installed {
    let path = std::env::var_os("MARCEL_P6_PLUGIN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/v2-p6/packages")
        });
    let bytes = std::fs::read(path.join(format!("{name}.marcel-plugin"))).unwrap();
    let preview = host
        .inspect(async { Ok(bytes.clone()) }, request())
        .await
        .unwrap();
    let mut grants = preview.manifest.permissions.required;
    grants.extend(preview.manifest.permissions.optional);
    install_with_grants(host, &bytes, grants).await.unwrap()
}

async fn connect(host: &PluginManager, who: &Installed, id: &str, other: &Installed) {
    let row = host
        .exchange_bindings()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.consumer_id == who.manifest.id && r.id == id)
        .unwrap();
    host.select_exchange(ExchangeChange {
        consumer_id: who.manifest.id.clone(),
        consumer_revision: who.revision.clone(),
        kind: row.kind,
        id: id.into(),
        selection: row.selection,
        plugin_id: Some(other.manifest.id.clone()),
        revision: Some(other.revision.clone()),
    })
    .await
    .unwrap();
}

async fn manual(host: &PluginManager, item: &Installed, action: &str) -> String {
    host.run(
        item.manifest.id.clone(),
        item.revision.clone(),
        action.into(),
        String::new(),
        request(),
    )
    .await
    .unwrap()
    .output
}

async fn format(host: &PluginManager, item: &Installed) -> Result<String> {
    Ok(host
        .run_ui(
            item.manifest.id.clone(),
            item.revision.clone(),
            "checklist".into(),
            "format".into(),
            "  苹果  \n\n苹果\n梨 🍐".into(),
            request(),
        )
        .await?
        .output)
}

#[tokio::test]
#[ignore = "先构建 checklist-rust、lines-rust、unique-go、tally-rust 示例"]
async fn checklist_through_authorized_ui_uses_versioned_dependencies_and_events() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let app = sample(&host, "checklist-rust").await;
    let lines = sample(&host, "lines-rust").await;
    let unique = sample(&host, "unique-go").await;
    let tally = sample(&host, "tally-rust").await;
    assert!(format(&host, &app).await.is_err());
    connect(&host, &app, "text.lines", &lines).await;
    assert_eq!(
        format(&host, &app).await.unwrap(),
        "- [ ] 苹果\n- [ ] 苹果\n- [ ] 梨 🍐"
    );
    assert_eq!(manual(&host, &tally, "show").await, "已整理 0 次，共 0 项");
    connect(&host, &lines, "text.unique", &unique).await;
    connect(&host, &tally, "text.checklist", &app).await;
    assert_eq!(
        format(&host, &app).await.unwrap(),
        "- [ ] 苹果\n- [ ] 梨 🍐"
    );
    assert_eq!(manual(&host, &tally, "show").await, "已整理 1 次，共 2 项");
    let restored = PluginManager::new(dir.path());
    assert_eq!(
        format(&restored, &app).await.unwrap(),
        "- [ ] 苹果\n- [ ] 梨 🍐"
    );
    assert_eq!(
        manual(&restored, &tally, "show").await,
        "已整理 2 次，共 4 项"
    );
    connect(&restored, &app, "text.lines", &unique).await;
    let result = format(&host, &app).await.unwrap();
    assert!(result.contains("苹果") && result.contains("梨 🍐"));
    change(&host, &unique, Change::Disable).await.unwrap();
    assert!(
        format(&host, &app).await.is_err(),
        "必须手动重选，不能自动转投另一个提供方"
    );
}

#[tokio::test]
#[ignore = "先构建 file-audit-rust、line-endings-go 示例"]
async fn plugin_files_pass_across_two_languages_without_paths() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let app = sample(&host, "file-audit-rust").await;
    let service = sample(&host, "line-endings-go").await;
    connect(&host, &app, "text.line-endings", &service).await;
    assert_eq!(
        manual(&host, &app, "sample").await,
        "换行混用 · LF 1 · CRLF 1 · CR 1"
    );
}

#[test]
fn quick_note_is_compatible_with_both_devices_from_api_2_5() {
    let manifest: Manifest = serde_json::from_str(include_str!(
        "../../../../examples/plugins/quick-note-ui/manifest.json"
    ))
    .unwrap();
    let releases = [Release {
        manifest: &manifest,
        withdrawn: false,
    }];
    for platform in ["windows", "android"] {
        let device = Device {
            platform,
            api: "2.5.0",
            ..Device::CURRENT
        };
        assert_eq!(
            device.select_compatible(&manifest.id, &releases, None),
            Some(0)
        );
        assert!(manifest.ui[0].supports(platform));
        let old = Device {
            api: "2.4.0",
            ..device
        };
        assert_eq!(old.select_compatible(&manifest.id, &releases, None), None);
    }
}

#[tokio::test]
#[ignore = "先运行 python examples/plugins/build.py quick-note-ui --test"]
async fn quick_note_checks_real_entry_and_grants_without_starting_wasm() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let app = sample(&host, "quick-note-ui").await;
    assert!(app.manifest.is_ui_only());
    let entries = host.ui_list().await.unwrap();
    assert_eq!(entries.len(), 1);
    let note = &entries[0];
    assert_eq!(note.contribution.id, "note");
    assert_eq!(note.contribution.slot, "agent.message.after");
    let check = |item: &Installed, op: &str| {
        host.check_ui_host(
            item.manifest.id.clone(),
            item.revision.clone(),
            "note".into(),
            op.into(),
        )
    };
    for op in ["chat.read", "memory.add", "draft.insert", "chat.quote"] {
        check(&app, op).await.unwrap();
    }
    for op in ["chat.send", "model.ask", "draft.replace", "memory.search"] {
        assert!(matches!(check(&app, op).await, Err(PluginError::Denied(_))));
    }

    // 只保留手写笔记授权。已打开的旧页面不能继续读消息，新页面仍能添加记忆。
    let limited = host
        .change(
            app.manifest.id.clone(),
            app.revision.clone(),
            Change::Enable,
            vec!["ui:note".into(), "host:memory.add".into()],
            request(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        check(&app, "chat.read").await,
        Err(PluginError::Conflict)
    ));
    assert_eq!(
        host.ui_list().await.unwrap()[0].host_operations,
        ["memory.add"]
    );
    check(&limited, "memory.add").await.unwrap();
    for op in ["chat.read", "draft.insert", "chat.quote"] {
        assert!(matches!(
            check(&limited, op).await,
            Err(PluginError::Denied(_))
        ));
    }
    assert_eq!(host.counts(), (0, 0));
}
