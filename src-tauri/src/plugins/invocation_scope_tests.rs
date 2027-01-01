//! 真实工具发起申请后，在宿主处理前修改临时库。测试只到服务选择和协作复核，
//! 不访问网络、SSH、系统密钥链或真实对话。
use super::*;
use crate::plugins::{
    tests::{bundle_with, install_with_grants, ECHO},
    Change, ExchangeChange, ExtensionCall, ExtensionContext, ProfileChange,
};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::{sync::Notify, task::JoinHandle, time::timeout};

const CHAT: &str = "thread";

async fn install(
    host: &PluginManager,
    id: &str,
    code: &str,
    permissions: &[&str],
    services: Value,
) -> Installed {
    let bytes = bundle_with(id, "1.0.0", code, |manifest| {
        manifest["api"] = json!("^2.8");
        manifest["permissions"] = json!({"required": [], "optional": permissions});
        manifest["services"] = services;
    });
    let grants = permissions.iter().map(|p| (*p).to_owned()).collect();
    install_with_grants(host, &bytes, grants).await.unwrap()
}

async fn caller(host: &PluginManager, operation: &str) -> Installed {
    let input = if operation == "web.fetch" {
        "https://example.invalid/"
    } else {
        "test"
    };
    let step = json!({"host":{"operation":operation,"input":input}}).to_string();
    let size = step.len();
    let data = serde_json::to_string(&step).unwrap();
    let code = format!(
        r#"(data (i32.const 8192) {data})
           (func (export "run") (param i32 i32) (result i32)
            i32.const 0 i32.const 8192 i32.const {size} memory.copy i32.const {size})"#
    );
    install(
        host,
        "test.caller",
        &code,
        &["tool:query", &format!("invoke:{operation}")],
        json!({
            "hostOperations":[operation],
            "tools":[{"id":"query","name":"查询","description":"申请测试服务","op":2,
                "parameters":{"type":"object"}}]
        }),
    )
    .await
}

struct Request {
    entry: String,
    ticket: String,
    task: JoinHandle<()>,
}

impl Request {
    async fn begin(host: &PluginManager, caller: &Installed, tool: bool) -> Self {
        let ready = Arc::new(Notify::new());
        let signal = ready.clone();
        host.observe_invocations(move || signal.notify_one());
        let target = ExtensionTarget::from(caller);
        let source = if tool && host.invocation_conversation.is_none() {
            host.scoped_extensions(CHAT).await.unwrap().0
        } else {
            host.clone()
        };
        let task = tokio::spawn(async move {
            let result = if tool {
                source
                    .invoke_extension(
                        &target,
                        ExtensionCall::Tool("query"),
                        json!({"arguments":{}}),
                        ExtensionContext::default(),
                    )
                    .await
                    .map(|_| ())
            } else {
                source
                    .run(
                        target.id,
                        target.revision,
                        "execute".into(),
                        String::new(),
                        "manual".into(),
                    )
                    .await
                    .map(|_| ())
            };
            assert!(matches!(result, Err(PluginError::Cancelled)));
        });
        timeout(Duration::from_secs(8), ready.notified())
            .await
            .unwrap();
        let request = host.service_requests().pop().unwrap();
        let ticket = request.ticket.clone();
        host.service_permit(ticket.clone(), CHAT.into())
            .await
            .unwrap();
        Self {
            entry: format!("{ENTRY_PREFIX}{ticket}"),
            ticket,
            task,
        }
    }

    async fn finish(self, host: &PluginManager) {
        host.service_reply(&self.ticket, None).unwrap();
        self.task.await.unwrap();
    }
}

#[tokio::test]
async fn tool_cannot_follow_replaced_or_reselected_builtin_but_manual_actions_can_choose() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let kind = ProviderKind::Memory;
    let tool = caller(&host, "memory.search").await;
    let memory = install(
        &host,
        "test.memory",
        ECHO,
        &["provider:memory"],
        json!({"providers":[{"kind":"memory","op":2}]}),
    )
    .await;
    let pending = Request::begin(&host, &tool, true).await;
    let original = host
        .invocation_extensions(&pending.entry, CHAT, kind)
        .await
        .unwrap()
        .2;
    assert!(original.plugin_id.is_none());
    assert!(host
        .invocation_extensions(&pending.entry, "other", kind)
        .await
        .is_err());
    host.select_provider(kind, String::new(), Some((&memory).into()))
        .await
        .unwrap();
    assert!(host
        .invocation_extensions(&pending.entry, CHAT, kind)
        .await
        .is_err());
    let selection = host.provider_binding(kind).await.unwrap().selection;
    host.select_provider(kind, selection, None).await.unwrap();
    assert!(host
        .invocation_extensions(&pending.entry, CHAT, kind)
        .await
        .is_err());
    pending.finish(&host).await;

    let manual = Request::begin(&host, &tool, false).await;
    let selection = host.provider_binding(kind).await.unwrap().selection;
    host.select_provider(kind, selection, Some((&memory).into()))
        .await
        .unwrap();
    let binding = host
        .invocation_extensions(&manual.entry, CHAT, kind)
        .await
        .unwrap()
        .2;
    assert_eq!(binding.plugin_id.as_deref(), Some("test.memory"));
    manual.finish(&host).await;
}

#[tokio::test]
async fn selecting_another_profile_rejects_the_old_request_even_with_the_same_builtin() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let tool = caller(&host, "web.fetch").await;
    let save: ProfileChange = serde_json::from_value(json!({
        "op":"save","profile":{
            "name":"另一组合",
            "plugins":[{"id":tool.manifest.id,"revision":tool.revision}],
            "providers":[{"kind":"webSearch"},{"kind":"webFetch"},{"kind":"memory"},{"kind":"imageGeneration"}]
        }
    })).unwrap();
    let saved =
        serde_json::to_value(host.change_profile(CHAT.into(), save).await.unwrap()).unwrap();
    let pending = Request::begin(&host, &tool, true).await;
    let profile = &saved["profiles"][0];
    let select = serde_json::from_value(json!({
        "op":"select", "id":profile["id"], "revision":profile["revision"], "selection":saved["selection"]
    })).unwrap();
    host.change_profile(CHAT.into(), select).await.unwrap();
    let kind = ProviderKind::WebFetch;
    assert!(host
        .conversation_binding(CHAT, kind)
        .await
        .unwrap()
        .plugin_id
        .is_none());
    assert!(host
        .invocation_extensions(&pending.entry, CHAT, kind)
        .await
        .is_err());
    pending.finish(&host).await;
}

#[tokio::test]
async fn an_unavailable_provider_cannot_be_replaced_while_the_request_is_pending() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let kind = ProviderKind::WebSearch;
    let tool = caller(&host, "web.search").await;
    let web = install(
        &host,
        "test.web",
        ECHO,
        &["provider:webSearch"],
        json!({"providers":[{"kind":"webSearch","op":2}]}),
    )
    .await;
    host.select_provider(kind, String::new(), Some((&web).into()))
        .await
        .unwrap();
    let pending = Request::begin(&host, &tool, true).await;
    host.invocation_extensions(&pending.entry, CHAT, kind)
        .await
        .unwrap();
    host.change(
        web.manifest.id,
        web.revision,
        Change::Disable,
        vec![],
        "disable".into(),
    )
    .await
    .unwrap();
    assert!(host
        .invocation_extensions(&pending.entry, CHAT, kind)
        .await
        .is_err());
    let selection = host.provider_binding(kind).await.unwrap().selection;
    host.select_provider(kind, selection, None).await.unwrap();
    assert!(host
        .invocation_extensions(&pending.entry, CHAT, kind)
        .await
        .is_err());
    pending.finish(&host).await;
}

async fn connect(host: &PluginManager, target: &Installed) {
    let row = host.exchange_bindings().await.unwrap().pop().unwrap();
    host.select_exchange(ExchangeChange {
        consumer_id: row.consumer_id,
        consumer_revision: row.consumer_revision,
        kind: row.kind,
        id: row.id,
        selection: row.selection,
        plugin_id: Some(target.manifest.id.clone()),
        revision: Some(target.revision.clone()),
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn service_cannot_discover_a_collaborator_connected_after_the_task_started() {
    check_frozen_collaborator("web.search").await;
    check_frozen_collaborator("model.ask").await;
}

async fn check_frozen_collaborator(operation: &str) {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let kind = ProviderKind::WebSearch;
    let tool = caller(&host, operation).await;
    let web = install(
        &host,
        "test.web",
        ECHO,
        &["provider:webSearch", "require:demo.format"],
        json!({"providers":[{"kind":"webSearch","op":2}],
               "requires":[{"id":"demo.format","name":"格式化","version":"^1"}]}),
    )
    .await;
    let description =
        json!({"provides":[{"id":"demo.format","name":"格式化","version":"1.0.0","op":2}]});
    let before = install(
        &host,
        "test.before",
        ECHO,
        &["provide:demo.format"],
        description.clone(),
    )
    .await;
    let after = install(
        &host,
        "test.after",
        ECHO,
        &["provide:demo.format"],
        description,
    )
    .await;
    host.select_provider(kind, String::new(), Some((&web).into()))
        .await
        .unwrap();
    connect(&host, &before).await;
    // 换绑甚至发生在首次调用工具前。工具获准时也不能再次取一份新图。
    let task = host.scoped_extensions(CHAT).await.unwrap().0;
    let target = ExtensionTarget::from(&web);
    // 不能从另一工具的调用边进入一次新的协作，再借该协作回到原插件。
    assert!(task
        .check_tool_path(&before.manifest.id, &target)
        .await
        .is_err());
    assert!(task
        .check_tool_path(&after.manifest.id, &target)
        .await
        .is_ok());
    connect(&host, &after).await;
    assert!(task
        .check_tool_path(&before.manifest.id, &target)
        .await
        .is_err());
    let pending = Request::begin(&task, &tool, true).await;
    let pinned = if operation == "model.ask" {
        host.invocation_model(&pending.entry, CHAT).unwrap()
    } else {
        host.invocation_extensions(&pending.entry, CHAT, kind)
            .await
            .unwrap()
            .0
    };
    let route = |graph: ExchangeSnapshot| {
        graph
            .call(&web.manifest.id, &web.revision, "demo.format")
            .unwrap()
            .unwrap()
    };
    let live = route(host.exchange_for_call().await.unwrap());
    assert_eq!(live.target.id, after.manifest.id);
    let old = route(pinned.exchange_for_call().await.unwrap());
    assert_eq!(old.target.id, before.manifest.id);
    assert!(host.registry.with_db(|db| old.check(db)).is_err());
    assert!(host.registry.with_db(|db| live.check(db)).is_ok());
    pending.finish(&host).await;
}
