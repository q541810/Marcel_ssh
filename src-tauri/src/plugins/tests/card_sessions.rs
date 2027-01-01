//! 经过真实的安装、权限、WASM 工具入口和 UI 注册表，无需启动外部服务。
use super::*;

const SHARE: &str = "output.share";
const UI: &str = "ui:report";
const IMAGE: &str = "provider:imageGeneration";

async fn tool_with_result(host: &PluginManager, steps: &[&str], grants: &[&str]) -> Installed {
    let bytes = bundle_with("test.cards", "1.0.0", &script(steps), |m| {
        m["api"] = json!("^2.8");
        m["permissions"] =
            json!({"required":[TOOL],"optional":[SHARE,UI,FILES_WRITE,FILES_READ,IMAGE]});
        m["services"] = json!({
            "shareOutput":true,
            "providers":[{"kind":"imageGeneration","op":3}],
            "tools":[{"id":"lookup","name":"查询","description":"查状态","op":2,
                "parameters":{"type":"object","properties":{"query":{"type":"string"}}}}]
        });
        m["ui"] = json!([{
            "id":"report","slot":"agent.card","key":"report","mode":"replace","label":"报告",
            "inline":{"kind":"source","path":"/fields/load","format":"badge"}
        }]);
    });
    install_with_grants(host, &bytes, grants.iter().map(|s| s.to_string()).collect())
        .await
        .unwrap()
}

#[tokio::test]
async fn cards_and_public_text_each_require_a_live_grant() {
    let tmp = tempfile::tempdir().unwrap();
    let host = PluginManager::new(tmp.path());
    let step = r#"{"result":{"text":"正文","publicText":"公开信息","card":{"type":"report","title":"报告","text":"正常","fields":{"load":42}}}}"#;
    let active = tool_with_result(&host, &[step], &[TOOL, UI, SHARE]).await;
    let output = lookup(&host, &active, Default::default()).await.unwrap();
    assert_eq!(output.result["card"]["fields"]["load"], 42);
    assert_eq!(output.result["publicText"], "公开信息");
    let target = ExtensionTarget::from(&active);
    let old = target.card_renderer("report");
    let registration = host.ui_list().await.unwrap().remove(0);
    assert_eq!(registration.contribution.key.as_deref(), Some("report"));
    assert_eq!(registration.card_renderer.as_deref(), Some(old.as_str()));
    assert_ne!(old, target.card_renderer("other"));
    let mut last = active;
    for grants in [vec![TOOL, UI], vec![TOOL, SHARE]] {
        let current = host
            .change(
                last.manifest.id.clone(),
                last.revision,
                Change::Permissions,
                grants.into_iter().map(str::to_owned).collect(),
                request(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_ne!(old, ExtensionTarget::from(&current).card_renderer("report"));
        assert!(matches!(
            lookup(&host, &current, Default::default()).await,
            Err(PluginError::Denied(_))
        ));
        last = current;
    }
    assert!(host.ui_list().await.unwrap().is_empty());
}

#[tokio::test]
async fn shared_text_excludes_selected_files_and_a_mixed_plugins_image_service() {
    let tmp = tempfile::tempdir().unwrap();
    let host = PluginManager::new(tmp.path());
    let reply = r#"{"result":{"text":"正文","publicText":"共享文字"}}"#;
    let item = tool_with_result(
        &host,
        &[reply],
        &[TOOL, SHARE, IMAGE, FILES_READ, FILES_WRITE],
    )
    .await;
    let plain = lookup(&host, &item, Default::default()).await.unwrap();
    assert_eq!(plain.result["publicText"], "共享文字");
    let context = ExtensionContext {
        files: vec![file(&host)],
        ..Default::default()
    };
    assert!(matches!(
        lookup(&host, &item, context).await,
        Err(PluginError::Denied(_))
    ));
    let kind = ProviderKind::ImageGeneration;
    let original = host.provider_binding(kind).await.unwrap().selection;
    let target = host
        .select_provider(kind, original, Some((&item).into()))
        .await
        .unwrap()
        .into_iter()
        .find(|binding| binding.kind == kind)
        .unwrap()
        .target()
        .unwrap();
    assert!(matches!(
        host.invoke_extension(
            &target,
            ExtensionCall::Provider(kind),
            json!({"prompt":"静态测试"}),
            Default::default()
        )
        .await,
        Err(PluginError::Runtime(_))
    ));
}

#[tokio::test]
async fn card_types_cannot_be_invented_and_work_files_cannot_be_shared_as_public_text() {
    for steps in [
        vec![
            r#"{"result":{"text":"正文","card":{"type":"unknown","title":"报告","text":"正常"}}}"#,
        ],
        vec![
            CREATE,
            r#"{"result":{"text":"正文","publicText":"文件中的文字"}}"#,
        ],
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let host = PluginManager::new(tmp.path());
        let item = tool_with_result(&host, &steps, &[TOOL, UI, SHARE, FILES_WRITE]).await;
        assert!(matches!(
            lookup(&host, &item, Default::default()).await,
            Err(PluginError::Denied(_))
        ));
    }
}
