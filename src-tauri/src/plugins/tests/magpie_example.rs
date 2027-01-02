//! 只替换 HTTP 出口和存储介质。示例源码、权限、UI 动作、目录和模型均走正式入口。
use super::*;
use crate::llm::{
    plugin::PluginProvider,
    provider::{LlmConfig, LlmMessage, LlmProvider, ProviderType},
};
use serde_json::{json, Value};
use std::{
    future::Future,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::time::timeout;

const ID: &str = "example.magpie";
const WAIT: Duration = Duration::from_secs(10);
const MODULE: &[u8] = include_bytes!("../../../../examples/plugins/magpie-js/main.js");
const MANIFEST: &str = include_str!("../../../../examples/plugins/magpie-js/manifest.json");
const REPLACEMENT: &str = r#"export default async () => ({
    config(c) { c.provider = { other: { api: 'https://other.example/v1', models: {
        current: {id: 'custom'}, old: {status: 'deprecated'}
    } } }; },
    auth: {provider: 'other', methods: [{type:'api'}], async loader(getAuth) {
        return {apiKey:(await getAuth()).key, headers:{'x-source':'other'}};
    }}
})"#;

async fn install_example(host: &PluginManager) -> Installed {
    let mut manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    manifest["moduleSha256"] = json!(package::digest(MODULE));
    let grants = serde_json::from_value(manifest["permissions"]["required"].clone()).unwrap();
    install_with_grants(host, &archive_with(manifest, MODULE.to_vec()), grants)
        .await
        .unwrap()
}

async fn action(host: &PluginManager, item: &Installed, name: &str, input: &str) -> String {
    host.run_ui(
        ID.into(),
        item.revision.clone(),
        "manage".into(),
        name.into(),
        input.into(),
        request(),
    )
    .await
    .unwrap()
    .output
}

fn form(values: Value) -> String {
    json!({"context":{},"values":values}).to_string()
}

async fn accept(host: &PluginManager, item: &Installed) -> Installed {
    let preview = host
        .catalog_pending_preview(ID.into(), item.revision.clone(), request())
        .await
        .unwrap();
    let mut grants = preview.grants;
    grants.extend(preview.dynamic_permissions);
    host.catalog_apply(
        ID.into(),
        item.revision.clone(),
        preview.token,
        grants,
        request(),
    )
    .await
    .unwrap()
}

async fn login(
    host: &PluginManager,
    item: &Installed,
    meta: &Value,
    key: &str,
) -> (Installed, String) {
    let revision = meta["revision"].as_str().unwrap();
    let input = form(json!({"account":"acme", "revision":revision, "key":key}));
    let reply = action(host, item, "login", &input).await;
    assert!(reply.contains("确认更新") && !reply.contains(key));
    let channel = format!("marcel-model-v26-{}-{ID}-mp.acme.{revision}", ID.len());
    assert!(host.start_model(&channel, None).await.is_err());
    let installed = accept(host, item).await;
    assert_eq!(installed.manifest.id, ID);
    assert_eq!(host.list().await.unwrap().len(), 1);
    (installed, channel)
}

// 未走到审批就结束时直接报错，而非等后台审批超时。
async fn approve<T>(
    host: &PluginManager,
    method: &str,
    decision: &str,
    task: impl Future<Output = T>,
) -> T {
    timeout(WAIT, async {
        tokio::pin!(task);
        let pending = loop {
            if let Some(req) = host.resource_requests().pop() {
                break req;
            }
            tokio::select! {
                _ = &mut task => panic!("{method} 未发起网络审批"),
                _ = tokio::task::yield_now() => (),
            }
        };
        assert_eq!(pending.plugin_id, ID);
        assert_eq!(pending.origin, "https://api.acme.example");
        assert_eq!(pending.method, method);
        host.resource_reply(&pending.ticket, decision)
            .await
            .unwrap();
        task.await
    })
    .await
    .unwrap()
}

fn chat() -> String {
    json!({"model":"acme-large", "stream":true, "messages":[{"role":"user","content":"offline"}]})
        .to_string()
}

#[tokio::test]
async fn magpie_example_publishes_a_provider_and_sends_only_an_approved_stream() {
    for slots in [2, 4].into_iter().filter(|n| *n <= execution::SLOTS) {
        let dir = tempfile::tempdir().unwrap();
        let mut host = PluginManager::new(dir.path());
        host.execution = execution::Execution::with_slots(slots);
        let sent = Arc::new(AtomicUsize::new(0));
        let calls = sent.clone();
        Arc::get_mut(&mut host.registry).unwrap().simulation = Some(Arc::new(move |req| {
            assert_eq!(req.route, "$network");
            assert!(req.query.is_empty());
            match (calls.fetch_add(1, Ordering::SeqCst), req.method) {
                (0, "GET") => Ok(simulation::Reply::Json(
                    200,
                    json!({"data":[{"id":"acme-large"}]}),
                )),
                (1, "GET") => Ok(simulation::Reply::Json(200, json!({"percent":37}))),
                (2, "POST") => {
                    let body = req.body.unwrap();
                    assert_eq!(body["stream"], true);
                    assert_eq!(body["model"], "acme-large");
                    assert_eq!(body["messages"][0]["content"], "offline");
                    Ok(simulation::Reply::Text(200, concat!(
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: [DONE]\n\n"
                    ).into()))
                }
                _ => panic!("出现未预期的请求或重复发送"),
            }
        }));
        host.observe_resources(|| {});
        let initial = install_example(&host).await;
        let info = action(&host, &initial, "demo", "acme").await;
        let meta: Value = serde_json::from_str(&info).unwrap_or_else(|_| panic!("{info}"));
        assert_eq!(meta["base"], "https://api.acme.example/v1");
        assert_eq!(meta["enabled"], false);
        assert!(host.catalog_requests().await.unwrap().is_empty());
        let (active, channel) = login(&host, &initial, &meta, "offline-fixture").await;
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        let provider = PluginProvider::with_host(
            LlmConfig {
                provider_type: ProviderType::Plugin,
                model: "acme-large".into(),
                base_url: Some(format!("https://marcel-plugin.invalid/{channel}")),
                ..LlmConfig::default()
            },
            host.clone(),
        );
        let models = approve(&host, "GET", "once", provider.list_models())
            .await
            .unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "acme-large");
        let usage = approve(
            &host,
            "GET",
            "once",
            action(&host, &active, "usage", "acme"),
        )
        .await;
        assert!(usage.contains("37%"));
        {
            let mut session = host.start_model(&channel, None).await.unwrap();
            let desc: Value =
                serde_json::from_str(&session.request(&chat()).await.unwrap()).unwrap();
            let network = &desc["network"];
            assert_eq!(
                network["endpoint"],
                "https://api.acme.example/v1/chat/completions"
            );
            assert_eq!(network["method"], "POST");
            assert_eq!(
                network["headers"]["x-acme-client"],
                "opencode-acme-auth/0.1.0"
            );
            assert!(network["headers"]["authorization"] == "Bearer offline-fixture");
        }
        let messages = [LlmMessage::user("offline")];
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        for decision in ["deny", "session", "deny"] {
            let before = sent.load(Ordering::SeqCst);
            let (result, _) = approve(
                &host,
                "POST",
                decision,
                provider.execute_stream(&messages, &[], &tx, None, None),
            )
            .await;
            if decision == "session" {
                assert_eq!(result.unwrap().content, "ok");
                assert_eq!(sent.load(Ordering::SeqCst), before + 1);
                let grant = host
                    .resource_grants(ID, &active.revision)
                    .unwrap()
                    .pop()
                    .unwrap();
                host.resource_revoke(ID, &active.revision, &grant.token)
                    .unwrap();
            } else {
                assert!(result.is_err());
                assert_eq!(sent.load(Ordering::SeqCst), before);
            }
            assert!(host.resource_requests().is_empty());
        }
        assert_eq!(sent.load(Ordering::SeqCst), 3);
        assert_eq!(host.counts(), (0, 0));
    }
}

#[tokio::test]
async fn magpie_example_replacement_never_reuses_the_previous_login_or_channel() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = PluginManager::new(dir.path());
    Arc::get_mut(&mut host.registry).unwrap().simulation = Some(Arc::new(|_| panic!("不应发送")));
    host.observe_resources(|| panic!("不应请求联网"));
    let initial = install_example(&host).await;
    let old: Value = serde_json::from_str(&action(&host, &initial, "demo", "acme").await).unwrap();
    let (active, previous) = login(&host, &initial, &old, "offline-previous").await;
    let source = form(json!({"account":"acme", "source":REPLACEMENT}));
    let new: Value =
        serde_json::from_str(&action(&host, &active, "install", &source).await).unwrap();
    assert_ne!(new["revision"], old["revision"]);
    assert_eq!(new["enabled"], false);
    assert_eq!(new["base"], "https://other.example/v1");
    let stale = form(json!({"account":"acme","revision":old["revision"],"key":"obsolete"}));
    assert!(action(&host, &active, "login", &stale)
        .await
        .contains("模块已更新"));
    let mut session = host.start_model(&previous, None).await.unwrap();
    assert!(session.request(&chat()).await.is_err());
    drop(session);
    let (updated, channel) = login(&host, &active, &new, "offline-next").await;
    assert!(host.start_model(&previous, None).await.is_err());
    let mut listing = host.start_model(&channel, None).await.unwrap();
    let models: Value = serde_json::from_str(&listing.models().await.unwrap()).unwrap();
    assert_eq!(models, json!({"data":[{"id":"custom"}]}));
    drop(listing);
    let mut session = host.start_model(&channel, None).await.unwrap();
    let desc: Value = serde_json::from_str(&session.request(&chat()).await.unwrap()).unwrap();
    assert!(desc["network"]["headers"]["authorization"] == "Bearer offline-next");
    assert_eq!(desc["network"]["headers"]["x-source"], "other");
    drop(session);
    let target = format!("acme:{}", new["revision"].as_str().unwrap());
    assert!(action(&host, &updated, "disable", &target)
        .await
        .contains("已停用"));
    accept(&host, &updated).await;
    assert!(host.start_model(&channel, None).await.is_err());
}
