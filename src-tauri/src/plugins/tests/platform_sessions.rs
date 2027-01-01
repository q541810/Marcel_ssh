//! 用普通 JavaScript 包管理自己的脚本。宿主只知道外层插件和已选择的协作者。
use super::*;
use crate::plugins::simulation::Reply;
use std::sync::atomic::{AtomicUsize, Ordering};

fn offline_phone(dir: &tempfile::TempDir) -> PluginManager {
    let mut host = phone(dir.path());
    Arc::get_mut(&mut host.registry).unwrap().simulation =
        Some(Arc::new(|_| panic!("离线插件不应发出网络请求")));
    host
}

fn external_bundle(source: &str, services: Value, required: &[&str], optional: &[&str]) -> Vec<u8> {
    javascript_bundle("example.workspace", "1.0.0", source, |m| {
        m["api"] = json!("^2.14");
        m["runtimeFeatures"] = json!(["js.external"]);
        m["actions"] = json!([{"id":"execute","name":"运行","op":1}]);
        m["permissions"] = json!({"required":required,"optional":optional});
        m["services"] = services;
    })
}

async fn output(host: &PluginManager, plugin: &Installed, input: &str) -> Value {
    let text = timeout(TIMEOUT, run(host, plugin, input))
        .await
        .unwrap()
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn one_package_manages_source_selection_replacement_and_isolated_callbacks_on_mobile() {
    let dir = tempfile::tempdir().unwrap();
    let host = offline_phone(&dir);
    // 源码是安装后才交给插件的普通数据；选择和停用由插件自己的存储决定。
    let workspace = r#"
        export async function run(op, raw, host) {
            const cmd = JSON.parse(JSON.parse(raw).input);
            const read = async key => (await host.step({storage:{op:'get',key}})).storage.value;
            const save = (key,value) => host.step({storage:{op:'set',key,value}});
            if (cmd.save) await save('format.' + cmd.save, cmd.source);
            if ('select' in cmd) await save('active', cmd.select);
            const name = await read('active');
            if (!name) return {result:'null'};
            const source = await read('format.' + name);
            const {modules} = await host.step({modules:{}});
            const context = {card:{title:cmd.title, tags:['工作','周报']}, modules};
            globalThis.parentHost = host;
            const api = {caption: async ({text}) => ({label:name + '：' + text})};
            return {result:JSON.stringify(await host.module(source, context, api))};
        }
    "#;
    let bytes = external_bundle(workspace, json!({}), &["code.execute", STORAGE_LOCAL], &[]);
    assert!(matches!(
        install_with_grants(&host, &bytes, vec![STORAGE_LOCAL.into()]).await,
        Err(PluginError::Denied(_))
    ));
    let item = install_with_grants(
        &host,
        &bytes,
        vec!["code.execute".into(), STORAGE_LOCAL.into()],
    )
    .await
    .unwrap();
    let details = r#"export default async function(context, api) {
        const label = await api.caption({text:context.card.title});
        return {context, label, functions:Object.keys(api),
            isolated:[typeof host,typeof parentHost,typeof api.step,typeof api.storage,
                      typeof fetch,typeof require,typeof __TAURI__]};
    }"#;
    let summary = r#"export default async function(context, api) {
        return (await api.caption({text:context.card.tags.join('/')})).label;
    }"#;
    let load = |name: &str, source: &str| {
        json!({"save":name, "source":source, "select":name, "title":"进展"}).to_string()
    };
    let expected = json!({
        "context":{"card":{"title":"进展","tags":["工作","周报"]},"modules":{"services":{},"events":{}}},
        "label":{"label":"full：进展"},"functions":["caption"],"isolated":vec!["undefined";7]
    });
    assert_eq!(output(&host, &item, &load("full", details)).await, expected);
    assert_eq!(
        output(&host, &item, &load("short", summary)).await,
        "short：工作/周报"
    );
    assert_eq!(output(&host, &item, r#"{"select":""}"#).await, Value::Null);
    assert_eq!(output(&host, &item, "{}").await, Value::Null);
    assert_eq!(
        output(&host, &item, r#"{"select":"full","title":"进展"}"#).await,
        expected
    );
    // 不重新选择就能换掉当前源码，且不生成宿主安装记录或新的授权修订。
    let replace = json!({"save":"full", "source":summary}).to_string();
    assert_eq!(output(&host, &item, &replace).await, "full：工作/周报");
    let installed = host.list().await.unwrap();
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0].revision, item.revision);
    assert_eq!(installed[0].grants, item.grants);
    assert_eq!(host.counts(), (0, 0));
}

async fn pending_resource(host: &PluginManager, item: &Installed, method: &str) -> String {
    loop {
        let mut requests = host.resource_requests();
        if let Some(request) = requests.pop() {
            assert!(requests.is_empty());
            assert_eq!(request.plugin_id, item.manifest.id);
            assert_eq!(request.plugin_name, item.manifest.name);
            assert_eq!(request.revision, item.revision);
            assert_eq!(request.origin, "https://module.invalid");
            assert_eq!(request.method, method);
            return request.ticket;
        }
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn ordinary_package_downloads_a_script_and_exposes_only_its_own_approved_callback() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = phone(dir.path());
    let sent = Arc::new(AtomicUsize::new(0));
    let calls = sent.clone();
    Arc::get_mut(&mut host.registry).unwrap().simulation = Some(Arc::new(move |request| {
        assert_eq!(request.route, "$network");
        calls.fetch_add(1, Ordering::SeqCst);
        match request.method {
            "GET" => Ok(Reply::Text(
                200,
                r#"export default async function(ctx, api) {
                if (typeof host !== 'undefined' || typeof fetch !== 'undefined') throw null;
                return await api.format(ctx.label);
            }"#
                .into(),
            )),
            "POST" => {
                assert_eq!(request.text.as_deref(), Some("插件自定协议"));
                Ok(Reply::Text(201, "完成".into()))
            }
            _ => panic!("未声明的模拟请求"),
        }
    }));
    host.observe_resources(|| {});
    let bytes = external_bundle(
        r#"
        let active = false;
        export async function run(op, raw, host) {
            const msg = JSON.parse(raw);
            if (active) throw null;
            active = true;
            if (!msg.resume) return {network:{endpoint:'https://MODULE.invalid:443/plugin.mjs',
                method:'GET',resume:{label:msg.input}}};
            const value = await host.module(msg.network.text, msg.resume, {
                format: async text => {
                    const {network} = await host.step({network:{
                        endpoint:'https://module.invalid/format',method:'POST',text}});
                    return network.status + ':' + network.text;
                }
            });
            return {result:value};
        }
    "#,
        json!({"resources":["network"]}),
        &["code.execute", "network.request"],
        &[],
    );
    let item = install_with_grants(
        &host,
        &bytes,
        vec!["code.execute".into(), "network.request".into()],
    )
    .await
    .unwrap();
    let run_script = || run(&host, &item, "插件自定协议");
    let (denied, ()) = timeout(TIMEOUT, async {
        tokio::join!(run_script(), async {
            let ticket = pending_resource(&host, &item, "GET").await;
            // 确认时两个手机名额都能交给其他工作，恢复后用新实例执行。
            let slots = host.execution.reserve_group(None, false, 2).await.unwrap();
            host.resource_reply(&ticket, "deny").await.unwrap();
            drop(slots);
        })
    })
    .await
    .unwrap();
    assert!(matches!(denied, Err(PluginError::Denied(_))));
    assert_eq!(sent.load(Ordering::SeqCst), 0);
    for attempt in 0..2 {
        let (result, ()) = timeout(TIMEOUT, async {
            tokio::join!(run_script(), async {
                if attempt == 0 {
                    let ticket = pending_resource(&host, &item, "GET").await;
                    host.resource_reply(&ticket, "session").await.unwrap();
                }
                let ticket = pending_resource(&host, &item, "POST").await;
                assert_eq!(sent.load(Ordering::SeqCst), 2 * attempt + 1);
                host.resource_reply(&ticket, "once").await.unwrap();
            })
        })
        .await
        .unwrap();
        assert_eq!(result.unwrap(), "201:完成");
    }
    let grants = host
        .resource_grants(&item.manifest.id, &item.revision)
        .unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].method, "GET");
    host.resource_revoke(&item.manifest.id, &item.revision, &grants[0].token)
        .unwrap();
    let (result, ()) = timeout(TIMEOUT, async {
        tokio::join!(run_script(), async {
            let ticket = pending_resource(&host, &item, "GET").await;
            host.resource_reply(&ticket, "deny").await.unwrap();
        })
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(PluginError::Denied(_))));
    assert_eq!(sent.load(Ordering::SeqCst), 4);
    assert!(host.resource_requests().is_empty());
    assert_eq!(host.counts(), (0, 0));
}

async fn network_echo(
    dir: &tempfile::TempDir,
) -> (PluginManager, Installed, Installed, Arc<AtomicUsize>) {
    let mut host = phone(dir.path());
    let sent = Arc::new(AtomicUsize::new(0));
    let calls = sent.clone();
    Arc::get_mut(&mut host.registry).unwrap().simulation = Some(Arc::new(move |request| {
        assert_eq!(request.route, "$network");
        assert_eq!(request.method, "POST");
        assert_eq!(request.body, Some(json!({"v":4})));
        assert_eq!(calls.fetch_add(1, Ordering::SeqCst), 0);
        Ok(Reply::Text(201, "4".into()))
    }));
    host.observe_resources(|| {});
    // 调用者保留实例，服务恢复时只能借回原调用链的名额，不能向全局另排队。
    let consumer = package(
        &host,
        "example.consumer",
        &script(1, &[(None, CALL), (Some(ACK), DONE)]),
        needs_echo(),
        &[],
        &["require:echo"],
    )
    .await;
    let bytes = javascript_bundle(
        "example.network",
        "1.0.0",
        r#"
        let entered = false;
        export function run(op, raw) {
            if (op !== 2 || entered) throw Error('expected fresh service instance');
            entered = true;
            const {input, grants, network, resume} = JSON.parse(raw);
            if (!resume) {
                if (input.id !== 'echo' || !grants.includes('network.request')) throw null;
                return {network:{endpoint:'https://module.invalid/echo',method:'POST',
                    body:input.arguments,resume:{v:input.arguments.v}}};
            }
            if (network.status !== 201) throw null;
            return {result:{v:resume.v + Number(network.text)}};
        }"#,
        |m| {
            m["name"] = json!("联网应答");
            m["api"] = json!("^2.14");
            m["services"] = offers_echo();
            m["services"]["resources"] = json!(["network"]);
            m["permissions"]["optional"] = json!(["provide:echo", "network.request"]);
        },
    );
    let provider = install_with_grants(
        &host,
        &bytes,
        vec!["provide:echo".into(), "network.request".into()],
    )
    .await
    .unwrap();
    select(&host, &consumer, "echo", &provider).await;
    (host, consumer, provider, sent)
}

async fn approve_echo(
    host: &PluginManager,
    consumer: &Installed,
    provider: &Installed,
    sent: &AtomicUsize,
    decision: &str,
) {
    let (result, ()) = timeout(TIMEOUT, async {
        tokio::join!(run(host, consumer, ""), async {
            let ticket = pending_resource(host, provider, "POST").await;
            assert_eq!(sent.load(Ordering::SeqCst), 0);
            host.resource_reply(&ticket, decision).await.unwrap();
        })
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap(), "done");
    assert_eq!(sent.load(Ordering::SeqCst), 1);
    assert!(host.resource_requests().is_empty());
    assert_eq!(host.counts(), (0, 0));
}

#[tokio::test]
async fn selected_service_resumes_on_mobile_with_its_own_network_approval() {
    let dir = tempfile::tempdir().unwrap();
    let (host, consumer, provider, sent) = network_echo(&dir).await;
    approve_echo(&host, &consumer, &provider, &sent, "session").await;
    let grants = host
        .resource_grants(&provider.manifest.id, &provider.revision)
        .unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].origin, "https://module.invalid");
    assert_eq!(grants[0].method, "POST");
    assert!(matches!(
        host.resource_grants(&consumer.manifest.id, &consumer.revision),
        Err(PluginError::Denied(_))
    ));
    assert!(matches!(
        host.resource_revoke(&consumer.manifest.id, &consumer.revision, &grants[0].token),
        Err(PluginError::Conflict)
    ));
    host.resource_revoke(&provider.manifest.id, &provider.revision, &grants[0].token)
        .unwrap();
    timeout(TIMEOUT, host.execution.reserve_group(None, false, 2))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn revoking_either_plugin_or_disconnecting_invalidates_pending_service_approval() {
    enum Revoke {
        Consumer,
        Provider,
        Binding,
    }
    for revoke in [Revoke::Consumer, Revoke::Provider, Revoke::Binding] {
        let dir = tempfile::tempdir().unwrap();
        let (host, consumer, provider, sent) = network_echo(&dir).await;
        approve_echo(&host, &consumer, &provider, &sent, "once").await;
        let (result, ()) = timeout(TIMEOUT, async {
            tokio::join!(run(&host, &consumer, ""), async {
                let ticket = pending_resource(&host, &provider, "POST").await;
                match revoke {
                    Revoke::Consumer => {
                        change(&host, &consumer, Change::Permissions).await.unwrap();
                    }
                    Revoke::Provider => {
                        change(&host, &provider, Change::Permissions).await.unwrap();
                    }
                    Revoke::Binding => {
                        let row = host.exchange_bindings().await.unwrap().pop().unwrap();
                        host.select_exchange(ExchangeChange {
                            consumer_id: row.consumer_id,
                            consumer_revision: row.consumer_revision,
                            kind: row.kind,
                            id: row.id,
                            selection: row.selection,
                            plugin_id: None,
                            revision: None,
                        })
                        .await
                        .unwrap();
                    }
                }
                assert!(host.resource_requests().is_empty());
                assert!(matches!(
                    host.resource_reply(&ticket, "session").await,
                    Err(PluginError::Cancelled)
                ));
            })
        })
        .await
        .unwrap();
        assert!(matches!(
            result,
            Err(PluginError::Cancelled | PluginError::Conflict)
        ));
        assert_eq!(sent.load(Ordering::SeqCst), 1);
        assert_eq!(host.counts(), (0, 0));
    }
}

#[tokio::test]
async fn module_callbacks_follow_the_selected_service_and_event_without_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let host = offline_phone(&dir);
    let source = r#"
        export async function run(op, raw, host) {
            const {modules} = await host.step({modules:{}});
            const api = {
                calculate: async input => (await host.step({call:{id:'echo',input}})).response.result,
                announce: async input => (await host.step({emit:{id:'saved',input}})).emitted
            };
            const value = await host.module(JSON.parse(raw).input, {modules, count:4}, api);
            return {result:JSON.stringify(value)};
        }
    "#;
    let bytes = external_bundle(
        source,
        json!({
            "requires":[{"id":"echo","name":"应答","version":"^1"},
                        {"id":"private","name":"未授权服务","version":"^1"}],
            "publishes":[{"id":"saved","name":"保存","version":"1.0.0"},
                         {"id":"hidden","name":"未授权事件","version":"1.0.0"}]
        }),
        &["code.execute"],
        &[
            "require:echo",
            "require:private",
            "publish:saved",
            "publish:hidden",
        ],
    );
    let item = install_with_grants(
        &host,
        &bytes,
        vec![
            "code.execute".into(),
            "require:echo".into(),
            "publish:saved".into(),
        ],
    )
    .await
    .unwrap();
    let first = echo(&host).await;
    let observer = package(
        &host,
        "example.observer",
        &script(2, &[(None, r#"{"result":{}}"#)]),
        json!({"subscribes":[{"id":"saved","name":"保存","version":"^1","op":2}]}),
        &["subscribe:saved"],
        &[],
    )
    .await;
    let inspect = "export default async function(context, api) { return context.modules; }";
    let apply = r#"export default async function(context, api) {
        const result = await api.calculate({v:context.count});
        const event = await api.announce(result);
        return {result, event};
    }"#;
    let catalog = |services: Value, listeners: usize| json!({"services":services,"events":{"saved":{"listeners":listeners}}});
    let received = |v: usize| json!({"result":{"v":v},"event":{"id":"saved","delivered":1}});
    // 即使只有一个兼容实现，也必须先选。未授权的事件不能出现在零订阅列表里。
    assert_eq!(output(&host, &item, inspect).await, catalog(json!({}), 0));
    assert!(matches!(
        run(&host, &item, apply).await,
        Err(PluginError::Denied(_))
    ));
    select(&host, &item, "echo", &first).await;
    select(&host, &observer, "saved", &item).await;
    let (before, _, _) = host.task_extensions().await.unwrap();
    assert_eq!(
        output(&before, &item, inspect).await,
        catalog(json!({"echo":{"version":"1.0.1"}}), 1)
    );
    assert_eq!(output(&before, &item, apply).await, received(8));

    let mut services = offers_echo();
    services["provides"][0]["version"] = json!("1.2.0");
    let second = package(
        &host,
        "example.alternate",
        &script(2, &[(None, r#"{"result":{"v":12}}"#)]),
        services,
        &[],
        &["provide:echo"],
    )
    .await;
    assert_eq!(output(&host, &item, apply).await, received(8));
    select(&host, &item, "echo", &second).await;
    assert!(matches!(
        run(&before, &item, inspect).await,
        Err(PluginError::Conflict)
    ));
    assert_eq!(
        output(&host, &item, inspect).await,
        catalog(json!({"echo":{"version":"1.2.0"}}), 1)
    );
    assert_eq!(output(&host, &item, apply).await, received(12));
    change(&host, &second, Change::Permissions).await.unwrap();
    assert_eq!(output(&host, &item, inspect).await, catalog(json!({}), 1));
    assert!(matches!(
        run(&host, &item, apply).await,
        Err(PluginError::Denied(_))
    ));
    select(&host, &item, "echo", &first).await;
    assert_eq!(output(&host, &item, apply).await, received(8));
    assert_eq!(host.counts(), (0, 0));
}

#[tokio::test]
async fn legacy_javascript_still_calls_the_bound_service_without_an_external_loader() {
    let dir = tempfile::tempdir().unwrap();
    let host = offline_phone(&dir);
    let bytes = javascript_bundle(
        "example.legacy",
        "1.0.0",
        r#"export async function run(op, raw, host) {
            const {available} = JSON.parse(raw);
            const {response} = await host.step({call:{id:'echo',input:{v:4}}});
            return {result:JSON.stringify({available, response, loader:typeof host.module})};
        }"#,
        |m| {
            m["actions"] = json!([{"id":"execute","name":"运行","op":1}]);
            m["services"] = needs_echo();
            m["permissions"]["required"] = json!(["require:echo"]);
        },
    );
    let item = install_with_grants(&host, &bytes, vec!["require:echo".into()])
        .await
        .unwrap();
    let provider = echo(&host).await;
    select(&host, &item, "echo", &provider).await;
    assert_eq!(
        output(&host, &item, "").await,
        json!({"available":["echo"],"response":{"id":"echo","result":{"v":8}},"loader":"undefined"})
    );
}
