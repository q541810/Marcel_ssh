//! 只留一个运行名额：同名覆盖如果回到插件、占用子实例或加载内置包，调用都会失败。
use super::*;
use crate::plugins::{
    exchange::module_route,
    execution::Execution,
    tests::{install_with_grants, javascript_bundle},
    ExchangeChange,
};
use serde_json::json;

const ID: &str = "marcel.editor.save";
const PROVIDER: &str = "test.bridge";
const SCRIPT: &str = r#"
export async function run(op, raw, host) {
    const step = JSON.parse(raw), id = 'marcel.editor.save';
    if (op !== 2) throw Error('unexpected op');
    if (step.wrapped) {
        if (step.wrapped.id !== 'guard' || step.wrapped.result.action !== 'save' || step.resume.via !== 'wrap')
            throw Error('wrong wrap');
        return {result:{action:'cancel'}};
    }
    if (step.response) {
        if (step.response.id !== id || step.response.result.action !== 'save' || step.resume.via !== 'service')
            throw Error('wrong response');
        return {wrap:{id:'guard',service:id,input:step.resume.input,resume:{via:'wrap'}}};
    }
    if (step.available.join() !== id || step.input.id !== id || Object.keys(step.input).length !== 2)
        throw Error('wrong service envelope');
    const input = step.input.arguments;
    if (input.remoteMtime === 1) return {result:{action:123}};
    if (input.remoteMtime === 2) return {result:{action:'save',files:[]}};
    if (input.remoteMtime === 3) return {call:{id,input,files:['attachment']}};
    const {response} = await host.step({call:{id,input}});
    if (response.id !== id || response.result.action !== 'save' || response.files)
        throw Error('wrong original');
    return {service:{capability:{id,input,resume:{via:'service',input}}}};
}"#;

async fn select(host: &PluginManager, consumer: &str, provider: &str, revision: &str) {
    let row = host
        .exchange_bindings()
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.consumer_id == consumer && row.id == ID)
        .unwrap();
    host.select_exchange(ExchangeChange {
        consumer_id: row.consumer_id,
        consumer_revision: row.consumer_revision,
        kind: row.kind,
        id: row.id,
        selection: row.selection,
        plugin_id: Some(provider.into()),
        revision: Some(revision.into()),
    })
    .await
    .unwrap();
}

async fn bridge(dir: &std::path::Path) -> (PluginManager, Installed, ExchangeRoute) {
    let mut host = PluginManager::new(dir);
    host.execution = Execution::with_slots(1);
    let grants = vec![
        format!("provide:{ID}"),
        format!("require:{ID}"),
        "point:guard".into(),
    ];
    let bytes = javascript_bundle(PROVIDER, "1.0.0", SCRIPT, |m| {
        let args = json!({"type":"object","properties":{"remoteMtime":{"type":"integer"},
            "loadedMtime":{"type":"integer"}},"required":["remoteMtime","loadedMtime"]});
        let result = json!({"type":"object","properties":{"action":{"type":"string"}},"required":["action"]});
        m["api"] = json!("^2.14");
        m["permissions"]["required"] = json!(grants);
        m["services"] = json!({
            "provides":[{"id":ID,"name":"覆盖","version":"1.1.0","op":2,"parameters":args,"returns":result}],
            "requires":[{"id":ID,"name":"原实现","version":"^1"}],
            "publishes":[{"id":"guard","name":"加工","version":"1.0.0","dispatch":"around",
                "parameters":args,"returns":result}]
        });
    });
    let item = install_with_grants(&host, &bytes, grants).await.unwrap();
    select(&host, PROVIDER, native::ID, native::REVISION).await;
    select(&host, native::ID, PROVIDER, &item.revision).await;
    let route = host
        .registry
        .with_db(|db| module_route(db, ID))
        .unwrap()
        .unwrap();
    (host, item, route)
}

async fn invoke(host: &PluginManager, route: &ExchangeRoute, args: Value) -> Result<Value> {
    let ticket = host.execution.start("test.module".into(), None)?;
    host.invoke_module(route, args, ticket).await
}

#[tokio::test]
async fn binding_the_provider_keeps_the_ipc_cancellation_signal() {
    let dir = tempfile::tempdir().unwrap();
    let (host, _, route) = bridge(dir.path()).await;
    let mut ticket = host.execution.start("pending".into(), None).unwrap();
    let worker = ticket.cancel_probe();
    ticket.bind(Target::from(&route.target)).unwrap();
    assert!(!worker());
    assert!(ticket.bind(Target::from(&route.target)).is_err());
    assert!(host.cancel("pending"));
    assert!(worker());
    assert!(matches!(ticket.check(), Err(PluginError::Cancelled)));
    let early = host.execution.start("early".into(), None).unwrap();
    assert!(host.cancel("early"));
    assert!(matches!(
        host.invoke_module(&route, args(10), early).await,
        Err(PluginError::Cancelled)
    ));
    assert_eq!(
        invoke(&host, &route, args(10)).await.unwrap(),
        json!({"action":"cancel"})
    );
}

fn args(value: i32) -> Value {
    json!({"remoteMtime":value,"loadedMtime":value})
}

#[tokio::test]
async fn a_single_slot_supports_call_service_wrap_and_resume_without_recursing() {
    let dir = tempfile::tempdir().unwrap();
    let (host, _, route) = bridge(dir.path()).await;
    let result = tokio::time::timeout(Duration::from_secs(10), invoke(&host, &route, args(10)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result, json!({"action":"cancel"}));
    assert_eq!(host.counts().0, 0);
}

#[tokio::test]
async fn schemas_files_and_both_selections_are_checked_without_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let (host, item, route) = bridge(dir.path()).await;
    assert!(matches!(
        invoke(&host, &route, json!({})).await,
        Err(PluginError::Invalid(_))
    ));
    assert!(matches!(
        invoke(&host, &route, args(1)).await,
        Err(PluginError::Invalid(_))
    ));
    assert!(invoke(&host, &route, args(2)).await.is_err());
    assert!(matches!(
        invoke(&host, &route, args(3)).await,
        Err(PluginError::Denied(_))
    ));

    let (old, _, _) = host.task_extensions().await.unwrap();
    select(&host, PROVIDER, native::ID, native::REVISION).await;
    assert!(matches!(
        invoke(&old, &route, args(10)).await,
        Err(PluginError::Conflict)
    ));
    assert_eq!(
        invoke(&host, &route, args(10)).await.unwrap(),
        json!({"action":"cancel"})
    );
    select(&host, native::ID, PROVIDER, &item.revision).await;
    assert!(matches!(
        invoke(&host, &route, args(10)).await,
        Err(PluginError::Conflict)
    ));
    assert_eq!(host.counts().0, 0);
}
