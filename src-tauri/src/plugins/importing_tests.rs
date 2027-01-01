use super::*;
use crate::plugins::{
    tests::{install_with_grants, javascript_bundle},
    Change, PluginManager, Preview,
};
use serde_json::json;
use uuid::Uuid;

const CONVERTER: &str = r#"
    export function run(op, raw, host) {
        if (op !== 1 || host.info !== null || host.step) throw new Error('must be offline');
        return JSON.parse(JSON.parse(raw).files.source.text)
    }
"#;

fn request() -> String {
    Uuid::new_v4().to_string()
}

async fn adapter(manager: &PluginManager, id: &str, authorize: bool) -> Installed {
    let bytes = javascript_bundle(id, "1.0.0", CONVERTER, |m| {
        m["services"] = json!({"importers":[
            {"id":"offline","name":"转换本地数据","op":1,"extensions":["test"]},
            {"id":"other","name":"另一种格式","op":2,"extensions":["test"]}
        ]});
        m["permissions"] =
            json!({"required":["host.info"],"optional":["importer:offline","importer:other"]});
    });
    let mut grants = vec!["host.info".into()];
    if authorize {
        grants.push("importer:offline".into());
    }
    install_with_grants(manager, &bytes, grants).await.unwrap()
}

fn target(item: &Installed) -> ImportTarget {
    ImportTarget {
        id: item.manifest.id.clone(),
        revision: item.revision.clone(),
        format: "offline".into(),
    }
}

fn source(id: &str, version: &str) -> Value {
    json!({
        "manifest":{
            "formatVersion":1, "id":id, "name":"临时转换测试",
            "version":version, "api":"^2.0", "runtime":"javascript",
            "actions":[{"id":"print","name":"展示","op":1}],
            "platforms":[std::env::consts::OS],
            "permissions":{"required":[],"optional":["host.info"]},
            "bufferBytes":4096
        },
        "files":{"plugin.js":{"text":format!(
            "export function run(op, input, host){{return host.info ? 'allowed' : '{version}'}}"
        )}}
    })
}

fn data(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}

async fn preview(m: &PluginManager, adapter: &Installed, value: &Value) -> Result<Preview> {
    m.inspect_with(async { Ok(data(value)) }, request(), Some(target(adapter)))
        .await
}

async fn confirm(m: &PluginManager, a: &Installed, v: &Value, p: &Preview) -> Result<Installed> {
    m.install_with(
        async { Ok(data(v)) },
        p.digest.clone(),
        p.current.as_ref().map(|c| c.revision.clone()),
        vec![],
        request(),
        Some(target(a)),
    )
    .await
}

async fn run(m: &PluginManager, item: &Installed) -> Result<String> {
    Ok(m.run(
        item.manifest.id.clone(),
        item.revision.clone(),
        "print".into(),
        "".into(),
        request(),
    )
    .await?
    .output)
}

async fn change(m: &PluginManager, item: &Installed, op: Change) -> Option<Installed> {
    m.change(
        item.manifest.id.clone(),
        item.revision.clone(),
        op,
        vec![],
        request(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn independent_children_survive_converter_removal_restart_upgrade_and_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let a = adapter(&m, "test.converter", true).await;
    let b = adapter(&m, "test.second", true).await;
    // 同名源文件不能顶替原生包，两个不同转换器也不能相互覆盖。
    let file = source("test.converter", "1.0.0");
    let p = preview(&m, &a, &file).await.unwrap();
    let origin = p.manifest.imported.as_ref().unwrap();
    assert_eq!(origin.adapter_id, a.manifest.id);
    assert_eq!(origin.source_digest, package::digest(&data(&file)));
    assert_ne!(p.manifest.id, a.manifest.id);
    let child = confirm(&m, &a, &file, &p).await.unwrap();
    assert!(child.grants.is_empty());
    assert_eq!(run(&m, &child).await.unwrap(), "1.0.0");
    let p2 = preview(&m, &b, &file).await.unwrap();
    assert_ne!(p2.manifest.id, child.manifest.id);
    let sibling = confirm(&m, &b, &file, &p2).await.unwrap();
    let updated = source("test.converter", "2.0.0");
    let upgrade = preview(&m, &a, &updated).await.unwrap();
    assert_eq!(upgrade.current.as_ref().unwrap().revision, child.revision);
    let next = confirm(&m, &a, &updated, &upgrade).await.unwrap();
    assert_eq!(next.manifest.id, child.manifest.id);
    assert!(run(&m, &child).await.is_err());
    assert_eq!(run(&m, &next).await.unwrap(), "2.0.0");
    change(&m, &a, Change::Remove).await;
    change(&m, &b, Change::Disable).await;
    m.shutdown();
    drop(m);
    let m = PluginManager::new(dir.path());
    let previous = change(&m, &next, Change::Rollback).await.unwrap();
    assert_eq!(run(&m, &previous).await.unwrap(), "1.0.0");
    change(&m, &previous, Change::Disable).await;
    assert_eq!(run(&m, &sibling).await.unwrap(), "1.0.0");
    change(&m, &sibling, Change::Remove).await;
    assert!(run(&m, &sibling).await.is_err());
}

#[tokio::test]
async fn rechecks_selected_format_source_bytes_adapter_revision_and_child_platform() {
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let denied = adapter(&m, "test.denied", false).await;
    let a = adapter(&m, "test.authorized", true).await;
    let file = source("same", "1.0.0");
    assert!(matches!(
        preview(&m, &denied, &file).await,
        Err(PluginError::Denied(_))
    ));
    let mut other = target(&a);
    other.format = "other".into();
    let result = m
        .inspect_with(async { Ok(data(&file)) }, request(), Some(other))
        .await;
    assert!(matches!(result, Err(PluginError::Denied(_))));
    let mut wrong = file.clone();
    wrong["manifest"]["platforms"] = json!([if cfg!(target_os = "android") {
        "windows"
    } else {
        "android"
    }]);
    assert!(matches!(
        preview(&m, &a, &wrong).await,
        Err(PluginError::Incompatible(_))
    ));
    let p = preview(&m, &a, &file).await.unwrap();
    // 前后两份 JSON 在转换器看来完全相同，但原字节已改变。
    let mut changed = data(&file);
    changed.push(b' ');
    let replaced = m
        .install_with(
            async { Ok(changed) },
            p.digest.clone(),
            None,
            vec![],
            request(),
            Some(target(&a)),
        )
        .await;
    assert!(matches!(replaced, Err(PluginError::Conflict)));
    let changed = m
        .change(
            a.manifest.id.clone(),
            a.revision.clone(),
            Change::Permissions,
            vec!["host.info".into()],
            request(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        confirm(&m, &a, &file, &p).await,
        Err(PluginError::Conflict)
    ));
    assert!(matches!(
        confirm(&m, &changed, &file, &p).await,
        Err(PluginError::Denied(_))
    ));
    assert!(m.registry.current(&p.manifest.id).unwrap().is_none());
}

#[tokio::test]
async fn no_new_package_executes_before_confirmation_and_plain_import_cannot_claim_origin() {
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let a = adapter(&m, "test.converter", true).await;
    let mut file = source("@fictional/item", "1.0.0");
    file["files"]["plugin.js"]["text"] = json!("throw Error('private'); export function run() {}");
    let p = preview(&m, &a, &file).await.unwrap();
    assert!(confirm(&m, &a, &file, &p).await.is_err());
    assert!(m.registry.current(&p.manifest.id).unwrap().is_none());
    let file = source("@fictional/item", "1.0.0");
    let p = preview(&m, &a, &file).await.unwrap();
    let item = confirm(&m, &a, &file, &p).await.unwrap();
    let forged = javascript_bundle(
        &item.manifest.id,
        "3.0.0",
        "export function run() {}",
        |v| {
            v["actions"] = file["manifest"]["actions"].clone();
            v["imported"] = json!(item.manifest.imported);
        },
    );
    assert!(m.inspect(async { Ok(forged) }, request()).await.is_err());
    let native = javascript_bundle(
        &item.manifest.id,
        "3.0.0",
        "export function run() {}",
        |v| {
            v["actions"] = file["manifest"]["actions"].clone();
        },
    );
    assert!(matches!(
        m.inspect(async { Ok(native) }, request()).await,
        Err(PluginError::Conflict)
    ));
    assert_eq!(run(&m, &item).await.unwrap(), "1.0.0");
}

#[tokio::test]
async fn revoking_converter_cancels_a_pending_mobile_file_read() {
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let a = adapter(&m, "test.converter", true).await;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let inspect = m.inspect_with(
        async {
            tx.send(()).unwrap();
            std::future::pending().await
        },
        request(),
        Some(target(&a)),
    );
    let revoke = async {
        rx.await.unwrap();
        change(&m, &a, Change::Disable).await
    };
    let (result, disabled) = tokio::join!(inspect, revoke);
    assert!(matches!(result, Err(PluginError::Cancelled)));
    assert!(!disabled.unwrap().enabled);
}

#[tokio::test]
async fn broken_local_metadata_can_be_repaired_only_by_the_correct_format() {
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let a = adapter(&m, "test.repair", true).await;
    let file = source("original", "1.0.0");
    let p = preview(&m, &a, &file).await.unwrap();
    let child = confirm(&m, &a, &file, &p).await.unwrap();
    m.registry
        .with_db(|db| {
            db.execute(
                "UPDATE plugins SET manifest='broken' WHERE id=?1",
                [&child.manifest.id],
            )?;
            Ok(())
        })
        .unwrap();
    let plain = javascript_bundle(
        &child.manifest.id,
        "1.0.1",
        "export function run() {}",
        |v| {
            v["actions"] = file["manifest"]["actions"].clone();
        },
    );
    assert!(matches!(
        m.inspect(async { Ok(plain) }, request()).await,
        Err(PluginError::Conflict)
    ));
    let p = preview(&m, &a, &file).await.unwrap();
    assert!(p.current.as_ref().unwrap().problem.is_some());
    let restored = confirm(&m, &a, &file, &p).await.unwrap();
    assert_eq!(run(&m, &restored).await.unwrap(), "1.0.0");
}

#[tokio::test]
async fn self_references_follow_the_converted_identity_without_rewriting_text_or_external_tools() {
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let a = adapter(&m, "test.references", true).await;
    let mut file = source("demo.echo", "1.0.0");
    let manifest = &mut file["manifest"];
    manifest["description"] = json!("plugin:demo.echo:run");
    manifest["permissions"]["optional"] = json!(["ui:tail", "ui:part", "hook:toolOutput"]);
    manifest["services"] = json!({
        "hooks":[{"event":"toolOutput","op":3}],
        "outputTools":["plugin:$self:run","plugin:external:other"]
    });
    manifest["ui"] = json!([
        {"id":"tail","label":"工具说明","slot":"agent.tool.after","key":"plugin:demo.echo:run",
         "view":{"kind":"text","text":"说明"}},
        {"id":"part","slot":"plugin:$self:details","label":"详情",
         "view":{"kind":"text","text":"工具详情"}}
    ]);
    let p = preview(&m, &a, &file).await.unwrap();
    let manifest = p.manifest;
    let tool = format!("plugin:{}:run", manifest.id);
    assert_eq!(manifest.description, "plugin:demo.echo:run");
    assert_eq!(manifest.ui[0].key.as_ref(), Some(&tool));
    assert_eq!(
        manifest.ui[1].slot,
        format!("plugin:{}:details", manifest.id)
    );
    assert_eq!(
        manifest.services.unwrap().output_tools,
        [tool, "plugin:external:other".into()]
    );
}
