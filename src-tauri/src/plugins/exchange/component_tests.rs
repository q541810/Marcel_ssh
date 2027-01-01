//! 只用临时插件库和清单内的演示数据，按实际安装、授权、选择、刷新路径核对。
use std::io::{Cursor, Write};

use super::*;
use zip::{write::SimpleFileOptions, ZipWriter};
use ExchangeKind::Component;

fn ui(id: &str, required: &[&str], optional: &[&str], entries: Value) -> Vec<u8> {
    let manifest = json!({
        "formatVersion":1,"id":id,"name":id,"version":"9.0.0","api":"^2.12",
        "runtime":"ui","platforms":[std::env::consts::OS],
        "permissions":{"required":required,"optional":optional},"ui":entries
    });
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    archive
        .start_file("manifest.json", SimpleFileOptions::default())
        .unwrap();
    archive.write_all(manifest.to_string().as_bytes()).unwrap();
    archive.finish().unwrap().into_inner()
}

fn consumer() -> Vec<u8> {
    ui(
        "panel",
        &["ui:main"],
        &["component.use:graph"],
        json!([
            {"id":"main","slot":"app.workspace","label":"详情","view":{
                "kind":"stack","children":[
                    {"kind":"component","id":"graph","version":"^1"},
                    {"kind":"component","id":"graph","version":"^1"}
                ]
            }}
        ]),
    )
}

fn provider(id: &str, version: &str) -> Vec<u8> {
    ui(
        id,
        &[],
        &["ui:graph", "component.share:graph"],
        json!([
            {"id":"graph","slot":"ui.component","label":"图表","version":version,
             "web":{"html":"<b>图表</b>"}}
        ]),
    )
}

const USE: &[&str] = &["ui:main", "component.use:graph"];
const SHARE: &[&str] = &["ui:graph", "component.share:graph"];

async fn snapshot(host: &PluginManager, id: &str) -> Value {
    let rows = host.ui_list().await.unwrap();
    serde_json::to_value(rows.iter().find(|r| r.plugin_id == id)).unwrap()
}

#[tokio::test]
async fn missing_required_component_is_local_to_the_referencing_entry() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let bytes = ui(
        "panel",
        USE,
        &[],
        json!([{
            "id":"main", "slot":"app.workspace", "label":"详情",
            "view":{"kind":"component","id":"graph","version":"^1"}
        }]),
    );
    let caller = install(&host, &bytes, USE).await;
    let disconnected = snapshot(&host, "panel").await;
    assert_eq!(disconnected["missingComponents"], json!(["graph"]));
    assert!(disconnected.get("components").is_none());
    let provider = install(&host, &provider("one", "1.2.0"), SHARE).await;
    choose(&host, &caller, Component, &provider).await;
    let connected = snapshot(&host, "panel").await;
    assert!(connected.get("missingComponents").is_none());
    assert_eq!(connected["components"][0]["required"], true);
}

#[tokio::test]
async fn ui_only_component_requires_both_grants_matching_version_and_explicit_selection() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let denied = install(&host, &consumer(), &USE[..1]).await;
    let first = install(&host, &provider("one", "1.2.0"), SHARE).await;
    let missing_share = install(&host, &provider("local", "1.2.0"), &SHARE[..1]).await;
    let missing_ui = install(&host, &provider("hidden", "1.2.0"), &SHARE[1..]).await;
    let wrong_version = install(&host, &provider("old", "0.9.0"), SHARE).await;
    let original = row(&host, &denied, Component).await;
    assert!(!original.granted && !original.required);
    assert!(host
        .select_exchange(change(&original, Some(&first)))
        .await
        .is_err());
    assert!(snapshot(&host, "hidden").await.is_null());
    assert_eq!(
        snapshot(&host, "local").await["contribution"]["slot"],
        "ui.component"
    );
    let caller = install(&host, &consumer(), USE).await;
    let options = row(&host, &caller, Component).await;
    assert!(options.granted && options.plugin_id.is_none());
    assert_eq!(options.version, "^1");
    assert_eq!(
        options
            .candidates
            .iter()
            .filter(|c| c.problem.is_none())
            .count(),
        1
    );
    assert_eq!(host.exchange_bindings().await.unwrap().len(), 1);
    for bad in [&missing_share, &missing_ui, &wrong_version] {
        assert!(host
            .select_exchange(change(&options, Some(bad)))
            .await
            .is_err());
    }
    assert!(snapshot(&host, "panel").await.get("components").is_none());
    let selected = choose(&host, &caller, Component, &first).await;
    assert_eq!(
        snapshot(&host, "panel").await["components"],
        json!([{
            "id":"graph","pluginId":"one","revision":first.revision,
            "selection":selected.selection,"required":false
        }])
    );
    let restart = PluginManager::new(dir.path());
    let next = choose(&restart, &caller, Component, &first).await;
    assert_ne!(next.selection, selected.selection);
    assert_eq!(
        snapshot(&host, "panel").await["components"][0]["selection"],
        next.selection
    );
    assert!(host.select_exchange(change(&selected, None)).await.is_err());
    host.select_exchange(change(&next, None)).await.unwrap();
    assert!(snapshot(&host, "panel").await.get("components").is_none());
}

#[tokio::test]
async fn revoke_replace_and_invalid_package_remove_bindings_without_redirecting() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let caller = install(&host, &consumer(), USE).await;
    let bytes = provider("chosen", "1.0.0");
    let provider_one = install(&host, &bytes, SHARE).await;
    install(&host, &provider("other", "1.1.0"), SHARE).await;
    choose(&host, &caller, Component, &provider_one).await;
    let local = host
        .change(
            provider_one.manifest.id,
            provider_one.revision,
            Change::Enable,
            vec!["ui:graph".into()],
            request(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(row(&host, &caller, Component).await.revision.is_none());
    assert!(snapshot(&host, "panel").await.get("components").is_none());
    let updated = install(&host, &bytes, SHARE).await;
    let invalid = row(&host, &caller, Component).await;
    assert_eq!(invalid.plugin_id.as_deref(), Some("chosen"));
    assert!(invalid.revision.is_none());
    assert!(host
        .select_exchange(change(&invalid, Some(&local)))
        .await
        .is_err());
    choose(&host, &caller, Component, &updated).await;
    assert_eq!(
        snapshot(&host, "panel").await["components"][0]["revision"],
        updated.revision
    );
    host.registry
        .with_db(|db| {
            db.execute("UPDATE plugins SET archive=x'00' WHERE id='chosen'", [])?;
            Ok(())
        })
        .unwrap();
    assert!(snapshot(&host, "chosen").await.is_null());
    assert!(snapshot(&host, "panel").await.get("components").is_none());
    assert!(!snapshot(&host, "other").await.is_null());
}

fn relay(id: &str, other: &str) -> Vec<u8> {
    ui(
        id,
        &[
            &format!("ui:{id}"),
            "ui:inner",
            &format!("component.share:{id}"),
            &format!("component.use:{other}"),
        ],
        &[],
        json!([
            {"id":id,"slot":"ui.component","label":"容器","version":"1.0.0",
             "view":{"kind":"component","id":"inner"}},
            {"id":"inner","slot":"ui.component","label":"内容","version":"1.0.0",
             "view":{"kind":"component","id":other,"version":"^1"}}
        ]),
    )
}

#[tokio::test]
async fn nested_definition_selection_rejects_recursive_cycles_and_supports_dependency_plans() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let left = install(
        &host,
        &relay("left", "right"),
        &[
            "ui:left",
            "ui:inner",
            "component.share:left",
            "component.use:right",
        ],
    )
    .await;
    let right = install(
        &host,
        &relay("right", "left"),
        &[
            "ui:right",
            "ui:inner",
            "component.share:right",
            "component.use:left",
        ],
    )
    .await;
    let plan = host
        .dependency_plan("left".into(), left.revision.clone())
        .await
        .unwrap();
    let draft = serde_json::to_value(plan).unwrap();
    assert_eq!(draft["ready"], false);
    assert_eq!(draft["steps"][0]["status"], "cycle");
    choose(&host, &left, Component, &right).await;
    let before = row(&host, &right, Component).await;
    assert!(matches!(
        host.select_exchange(change(&before, Some(&left))).await,
        Err(PluginError::Denied(_))
    ));
    assert_eq!(row(&host, &right, Component).await, before);
    let inner = host
        .ui_list()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.plugin_id == "left" && r.contribution.id == "inner")
        .unwrap();
    assert_eq!(inner.components[0].plugin_id, "right");
    assert!(inner.components[0].required);
}

#[tokio::test]
async fn same_name_service_and_component_do_not_share_grants_routes_or_required_readiness() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let required = ["ui:main", "component.use:graph", "require:graph"];
    let bytes = bundle_with("client", "1.0.0", ECHO, |m| {
        m["permissions"] = json!({"required":required,"optional":[]});
        m["api"] = json!("^2.12");
        m["services"] = json!({"requires":[{"id":"graph","version":"^2","name":"服务"}]});
        m["ui"] = json!([{"id":"main","slot":"app.workspace","label":"页面",
            "view":{"kind":"component","id":"graph","version":"^1"}}]);
    });
    let client = install(&host, &bytes, &required).await;
    let server = install(
        &host,
        &declarations(
            "service",
            &["provide:graph"],
            &[],
            json!({
                "provides":[{"id":"graph","version":"2.0.0","name":"服务","op":2}]
            }),
        ),
        &["provide:graph"],
    )
    .await;
    let graph_ui = install(&host, &provider("ui", "1.1.0"), SHARE).await;
    let service = choose(&host, &client, Capability, &server).await;
    let before = host.exchange_snapshot().await.unwrap();
    before.check_required("client", &client.revision).unwrap();
    let route = before
        .call("client", &client.revision, "graph")
        .unwrap()
        .unwrap();
    let plan = host
        .dependency_plan("client".into(), client.revision.clone())
        .await
        .unwrap();
    let value = serde_json::to_value(plan).unwrap();
    assert_eq!(value["ready"], true);
    host.apply_dependencies(
        "client".into(),
        client.revision.clone(),
        value["fingerprint"].as_str().unwrap().into(),
    )
    .await
    .unwrap();
    let link = row(&host, &client, Component).await;
    assert_eq!(link.revision, Some(graph_ui.revision));
    assert_ne!(link.selection, service.selection);
    let after = host.exchange_snapshot().await.unwrap();
    assert_eq!(
        after
            .required_routes("client", &client.revision)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        after.targets("client", &client.revision).unwrap()[0].id,
        "service"
    );
    assert_eq!(graph(&host).reach("client", None).len(), 1);
    assert_eq!(
        after
            .dependency_selections("client", &client.revision)
            .unwrap(),
        [service.selection.clone()]
    );
    let rows = host.exchange_bindings().await.unwrap();
    assert_eq!(
        backend_selections(&rows).collect::<Vec<_>>(),
        [service.selection.as_str()]
    );
    let disconnected = host.select_exchange(change(&link, None)).await.unwrap();
    assert!(backend_selections(&rows).eq(backend_selections(&disconnected)));
    verify(&host, &route).unwrap();
    assert_eq!(row(&host, &client, Capability).await, service);
    host.exchange_snapshot()
        .await
        .unwrap()
        .check_required("client", &client.revision)
        .unwrap();
}
