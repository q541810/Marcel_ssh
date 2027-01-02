//! 从普通 JS 包一侧验收装配：只用安装、授权、协作选择和实际调用，不写选择表。
use super::*;
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::time::timeout;

const NATIVE: &str = "native:marcel";
const SAVE: &str = "marcel.editor.save";
const MODEL: &str = "marcel.conversation.model";
const ORDER: &str = "marcel.files.order";
const HEADING: &str = "notebook.heading";
const DEADLINE: Duration = Duration::from_secs(10);

fn devices() -> impl Iterator<Item = usize> {
    // 桌面测试也要跑手机的双席预算，手机构建则不能反过来扩容。
    [2, 4].into_iter().filter(|n| *n <= execution::SLOTS)
}

fn offline(dir: &tempfile::TempDir, slots: usize) -> PluginManager {
    let mut host = PluginManager::new(dir.path());
    host.execution = execution::Execution::with_slots(slots);
    Arc::get_mut(&mut host.registry).unwrap().simulation =
        Some(Arc::new(|_| panic!("装配和本地列模型不得发送网络请求")));
    host
}

async fn plugin(
    host: &PluginManager,
    id: &str,
    source: &str,
    required: &[&str],
    describe: impl FnOnce(&mut Value),
) -> Result<Installed> {
    let bytes = javascript_bundle(id, "1.0.0", source, |m| {
        m["api"] = json!("^2.15");
        m["permissions"]["required"] = json!(required);
        describe(m);
    });
    install_with_grants(
        host,
        &bytes,
        required.iter().map(|p| p.to_string()).collect(),
    )
    .await
}

async fn binding(host: &PluginManager, consumer: &str, id: &str) -> ExchangeBinding {
    let row = host
        .exchange_bindings()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.consumer_id == consumer && r.id == id && r.kind == ExchangeKind::Capability)
        .unwrap_or_else(|| panic!("没有 {consumer} 对 {id} 的协作设置"));
    if consumer == NATIVE {
        assert_eq!(row.consumer_revision, "1.0.0");
    }
    row
}

async fn choose(host: &PluginManager, consumer: &str, id: &str, provider: Option<&str>) {
    let row = binding(host, consumer, id).await;
    let revision = provider.map(|target| {
        let candidate = row
            .candidates
            .iter()
            .find(|c| c.plugin_id == target)
            .unwrap_or_else(|| panic!("{id} 未列出 {target}"));
        assert!(candidate.problem.is_none(), "{candidate:?}");
        if target == NATIVE {
            assert_eq!(candidate.revision, "1.0.0");
            assert_eq!(candidate.version, "1.0.0");
        }
        candidate.revision.clone()
    });
    host.select_exchange(ExchangeChange {
        consumer_id: row.consumer_id,
        consumer_revision: row.consumer_revision,
        kind: row.kind,
        id: row.id,
        selection: row.selection,
        plugin_id: provider.map(str::to_owned),
        revision,
    })
    .await
    .unwrap();
}

async fn call(host: &PluginManager, id: &str, arguments: Value) -> Result<Value> {
    timeout(
        DEADLINE,
        host.call_native_module(id.into(), arguments, request()),
    )
    .await
    .expect("调用不能因等待其他运行名额而挂起")
}

async fn wrap(host: &PluginManager, name: &str, id: &str, source: &str) {
    let required = [format!("provide:{id}"), format!("require:{id}")];
    plugin(
        host,
        name,
        source,
        &required.each_ref().map(String::as_str),
        |m| {
            m["services"] = json!({
                "provides":[{"id":id,"name":"自定义策略","version":"1.0.0","op":1}],
                "requires":[{"id":id,"name":"原策略","version":"^1"}]
            });
        },
    )
    .await
    .unwrap();
    choose(host, name, id, Some(NATIVE)).await;
    choose(host, NATIVE, id, Some(name)).await;
}

fn mtimes(remote: Option<u64>) -> Value {
    json!({"remoteMtime":remote,"loadedMtime":10})
}

#[tokio::test]
async fn save_wrapper_calls_original_and_a_broken_dependency_is_not_a_reset() {
    let source = r#"
        export async function run(op, raw, host) {
            const {input, available} = JSON.parse(raw);
            if (op !== 1 || input.id !== 'marcel.editor.save' || !available.includes(input.id)) throw Error();
            if (Object.keys(input).sort().join() !== 'arguments,id' ||
                Object.keys(input.arguments).sort().join() !== 'loadedMtime,remoteMtime') throw Error();
            const {response} = await host.step({call:{id:input.id, input:input.arguments}});
            if (response.id !== input.id) throw Error();
            const {action} = response.result;
            return {result:{action:action === 'conflict' ? 'cancel' : action}};
        }
    "#;
    for slots in devices() {
        let dir = tempfile::tempdir().unwrap();
        let host = offline(&dir, slots);
        for (remote, action) in [
            (None, "save"),
            (Some(10), "save"),
            (Some(0), "conflict"),
            (Some(11), "conflict"),
        ] {
            assert_eq!(
                call(&host, SAVE, mtimes(remote)).await.unwrap(),
                json!({"action":action})
            );
        }
        wrap(&host, "editor.guard", SAVE, source).await;
        for (remote, action) in [(None, "save"), (Some(10), "save"), (Some(11), "cancel")] {
            assert_eq!(
                call(&host, SAVE, mtimes(remote)).await.unwrap(),
                json!({"action":action})
            );
        }

        choose(&host, "editor.guard", SAVE, None).await;
        let broken = binding(&host, NATIVE, SAVE).await;
        assert_eq!(broken.plugin_id.as_deref(), Some("editor.guard"));
        assert!(broken.waiting_for_dependencies && broken.revision.is_none());
        assert!(call(&host, SAVE, mtimes(Some(11))).await.is_err());
        choose(&host, "editor.guard", SAVE, Some(NATIVE)).await;
        assert_eq!(
            call(&host, SAVE, mtimes(Some(11))).await.unwrap(),
            json!({"action":"cancel"})
        );
        choose(&host, NATIVE, SAVE, None).await;
        assert_eq!(
            call(&host, SAVE, mtimes(Some(11))).await.unwrap(),
            json!({"action":"conflict"})
        );
    }
}

#[tokio::test]
async fn reselecting_or_disabling_a_running_save_provider_cancels_the_old_decision() {
    let dir = tempfile::tempdir().unwrap();
    let host = offline(&dir, 2);
    let source = r#"
        export async function run(op, raw, host) {
            const {remoteMtime} = JSON.parse(raw).input.arguments;
            if (remoteMtime !== null) {
                await host.step({store:{op:'set',key:'entered',value:remoteMtime}});
                await host.step({wait:{milliseconds:30000}});
            }
            return {result:{action:'cancel'}};
        }
    "#;
    let item = plugin(
        &host,
        "editor.slow",
        source,
        &["provide:marcel.editor.save", "store:entered"],
        |m| {
            m["services"] = json!({
                "provides":[{"id":SAVE,"name":"延迟决定","version":"1.0.0","op":1}],
                "stores":[{"id":"entered","name":"已开始处理"}]
            });
        },
    )
    .await
    .unwrap();
    let id = item.manifest.id.as_str();
    choose(&host, NATIVE, SAVE, Some(id)).await;
    for (remote, disable) in [(10, false), (11, false), (12, true)] {
        let ipc_id = request();
        // 以插件自己提交的状态为屏障，不能在它尚未收到请求时就改选。
        let mut entered = host.subscribe_stores();
        let revoke = async {
            entered.changed().await.unwrap();
            if remote == 10 {
                assert!(host.cancel(&ipc_id));
            } else if disable {
                change(&host, &item, Change::Disable).await.unwrap();
            } else {
                choose(&host, NATIVE, SAVE, Some(id)).await;
            }
        };
        let (old, ()) = timeout(DEADLINE, async {
            tokio::join!(
                host.call_native_module(SAVE.into(), mtimes(Some(remote)), ipc_id.clone()),
                revoke
            )
        })
        .await
        .expect("旧决定必须在插件等待结束前取消");
        assert!(
            matches!(old, Err(PluginError::Cancelled | PluginError::Conflict)),
            "{old:?}"
        );
        if !disable {
            assert_eq!(
                call(&host, SAVE, mtimes(None)).await.unwrap(),
                json!({"action":"cancel"})
            );
        }
    }
    let stale = binding(&host, NATIVE, SAVE).await;
    assert_eq!(stale.plugin_id.as_deref(), Some(id));
    assert!(stale.problem.is_some() && stale.revision.is_none());
    assert!(call(&host, SAVE, mtimes(None)).await.is_err());
    choose(&host, NATIVE, SAVE, None).await;
    assert_eq!(
        call(&host, SAVE, mtimes(None)).await.unwrap(),
        json!({"action":"save"})
    );
}

#[tokio::test]
async fn model_wrapper_can_choose_a_vision_candidate_but_not_one_past_the_end() {
    let source = r#"
        export async function run(op, raw, host) {
            const {input} = JSON.parse(raw);
            if (input.id !== 'marcel.conversation.model') throw Error();
            const {candidates} = input.arguments;
            if (candidates.some(c => Object.keys(c).join() !== 'vision')) throw Error();
            const {response} = await host.step({call:{id:input.id, input:input.arguments}});
            if (response.id !== input.id || response.result.candidate !== 0) throw Error();
            const index = candidates.findIndex(c => c.vision);
            return {result:{candidate:index < 0 ? candidates.length : index}};
        }
    "#;
    for slots in devices() {
        let dir = tempfile::tempdir().unwrap();
        let host = offline(&dir, slots);
        let options = json!({"candidates":[{"vision":false},{"vision":true}]});
        assert_eq!(
            call(&host, MODEL, options.clone()).await.unwrap(),
            json!({"candidate":0})
        );
        wrap(&host, "chat.vision", MODEL, source).await;
        assert_eq!(
            call(&host, MODEL, options.clone()).await.unwrap(),
            json!({"candidate":1})
        );
        let no_vision = json!({"candidates":[{"vision":false},{"vision":false}]});
        assert!(call(&host, MODEL, no_vision).await.is_err());
        choose(&host, NATIVE, MODEL, None).await;
        assert_eq!(
            call(&host, MODEL, options).await.unwrap(),
            json!({"candidate":0})
        );
    }
}

#[tokio::test]
async fn file_order_wrapper_gets_only_display_metadata_and_can_extend_the_original() {
    let source = r#"
        export async function run(op, raw, host) {
            const {input, available} = JSON.parse(raw);
            if (op !== 1 || input.id !== 'marcel.files.order' || !available.includes(input.id)) throw Error();
            if (Object.keys(input).sort().join() !== 'arguments,id' ||
                Object.keys(input.arguments).sort().join() !== 'count,showHidden') throw Error();
            const {showHidden, count} = input.arguments;
            const {response} = await host.step({call:{id:input.id, input:input.arguments}});
            if (response.id !== input.id) throw Error();
            return {result:{keys:[{field:'modified',descending:showHidden},
                ...response.result.keys, {field:count === 0 ? 'name' : 'size',descending:false}]}};
        }
    "#;
    for slots in devices() {
        let dir = tempfile::tempdir().unwrap();
        let host = offline(&dir, slots);
        let input = json!({"showHidden":true,"count":7});
        let original = json!({"keys":[
            {"field":"directory","descending":true},
            {"field":"name","descending":false}
        ]});
        assert_eq!(call(&host, ORDER, input.clone()).await.unwrap(), original);
        // 普通协作早已允许自定义 ID；旧接口范围的包也须经双向授权和选择。
        wrap(&host, "files.wrapper", ORDER, source).await;
        assert_eq!(
            call(&host, ORDER, input.clone()).await.unwrap(),
            json!({"keys":[
                {"field":"modified","descending":true},
                {"field":"directory","descending":true},
                {"field":"name","descending":false},
                {"field":"size","descending":false}
            ]})
        );
        let empty = json!({"showHidden":false,"count":0});
        assert!(matches!(
            call(&host, ORDER, empty).await,
            Err(PluginError::Invalid(_))
        ));
        choose(&host, "files.wrapper", ORDER, None).await;
        assert!(binding(&host, NATIVE, ORDER).await.waiting_for_dependencies);
        assert!(call(&host, ORDER, input.clone()).await.is_err());
        choose(&host, NATIVE, ORDER, None).await;
        assert_eq!(call(&host, ORDER, input).await.unwrap(), original);
    }
}

#[tokio::test]
async fn file_order_replacement_needs_authorization_and_revocation_is_not_a_reset() {
    let source = r#"
        export function run(op, raw) {
            const {showHidden} = JSON.parse(raw).input.arguments;
            return {result:{keys:[{field:showHidden ? 'path' : 'size',descending:true}]}};
        }
    "#;
    for slots in devices() {
        let dir = tempfile::tempdir().unwrap();
        let host = offline(&dir, slots);
        let item = plugin(&host, "files.replace", source, &[], |m| {
            m["api"] = json!("^2.17");
            m["permissions"]["optional"] = json!(["provide:marcel.files.order"]);
            m["services"] = json!({"provides":[
                {"id":ORDER,"name":"按大小排序","version":"1.0.0","op":1}
            ]});
        })
        .await
        .unwrap();
        let row = binding(&host, NATIVE, ORDER).await;
        assert!(matches!(
            host.select_exchange(ExchangeChange {
                consumer_id: row.consumer_id,
                consumer_revision: row.consumer_revision,
                kind: row.kind,
                id: row.id,
                selection: row.selection,
                plugin_id: Some(item.manifest.id.clone()),
                revision: Some(item.revision.clone()),
            })
            .await,
            Err(PluginError::Denied(_))
        ));
        let authorized = host
            .change(
                item.manifest.id,
                item.revision,
                Change::Permissions,
                vec!["provide:marcel.files.order".into()],
                request(),
            )
            .await
            .unwrap()
            .unwrap();
        let input = json!({"showHidden":false,"count":3});
        let original = call(&host, ORDER, input.clone()).await.unwrap();
        choose(&host, NATIVE, ORDER, Some("files.replace")).await;
        assert_eq!(
            call(&host, ORDER, input.clone()).await.unwrap(),
            json!({"keys":[{"field":"size","descending":true}]})
        );
        for invalid in [
            json!({"showHidden":false,"count":3,"path":"private"}),
            json!({"showHidden":true,"count":3}),
        ] {
            assert!(matches!(
                call(&host, ORDER, invalid).await,
                Err(PluginError::Invalid(_))
            ));
        }
        change(&host, &authorized, Change::Permissions)
            .await
            .unwrap();
        let stale = binding(&host, NATIVE, ORDER).await;
        assert_eq!(stale.plugin_id.as_deref(), Some("files.replace"));
        assert!(stale.problem.is_some() && stale.revision.is_none());
        assert!(call(&host, ORDER, input.clone()).await.is_err());
        choose(&host, NATIVE, ORDER, None).await;
        assert_eq!(call(&host, ORDER, input).await.unwrap(), original);
    }
}

#[tokio::test]
async fn native_result_contracts_do_not_depend_on_a_plugin_declaring_returns() {
    let dir = tempfile::tempdir().unwrap();
    let host = offline(&dir, execution::SLOTS);
    let candidates = json!({"candidates":[{"vision":true}]});
    for (id, arguments, result) in [
        (SAVE, mtimes(None), json!({"action":"overwrite"})),
        (MODEL, candidates.clone(), json!({"candidate":-1})),
        (MODEL, candidates, json!({"candidate":0.5})),
    ] {
        let source = format!("export function run() {{ return {{result:{result}}}; }}");
        plugin(
            &host,
            "custom.policy",
            &source,
            &[&format!("provide:{id}")],
            |m| {
                m["services"] =
                    json!({"provides":[{"id":id,"name":"策略","version":"1.0.0","op":1}]});
            },
        )
        .await
        .unwrap();
        choose(&host, NATIVE, id, Some("custom.policy")).await;
        assert!(call(&host, id, arguments).await.is_err(), "{result}");
    }
}

async fn notebook(host: &PluginManager) -> Installed {
    let source = r#"
        export async function run(op, raw, host) {
            const {input, available} = JSON.parse(raw);
            const id = 'notebook.heading';
            const {modules} = await host.step({modules:{}});
            if (!available.includes(id) || modules.services[id].version !== '1.0.0') throw Error();
            const {response} = await host.step({call:{id, input:{text:input}}});
            if (response.id !== id) throw Error();
            return {result:response.result.text};
        }
    "#;
    plugin(
        host,
        "notebook",
        source,
        &["require:notebook.heading"],
        |m| {
            m["actions"] = json!([{"id":"execute","name":"生成标题","op":1}]);
            m["services"] = json!({"requires":[{"id":HEADING,"name":"生成标题","version":"^1"}]});
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn three_independent_packages_define_and_switch_a_service_unknown_to_the_host() {
    let plain = r#"export function run(op, raw) {
        return {result:{text:JSON.parse(raw).input.arguments.text.trim()}};
    }"#;
    let markdown = r#"export function run(op, raw) {
        return {result:{text:'## ' + JSON.parse(raw).input.arguments.text.trim()}};
    }"#;
    for slots in devices() {
        let dir = tempfile::tempdir().unwrap();
        let host = offline(&dir, slots);
        let client = notebook(&host).await;
        for (name, source) in [("plain", plain), ("markdown", markdown)] {
            plugin(&host, name, source, &["provide:notebook.heading"], |m| {
                m["services"] =
                    json!({"provides":[{"id":HEADING,"name":"生成标题","version":"1.0.0","op":1}]});
            })
            .await
            .unwrap();
        }
        let rows = host.exchange_bindings().await.unwrap();
        assert!(!rows
            .iter()
            .any(|r| r.consumer_id == NATIVE && r.id == HEADING));
        let row = binding(&host, "notebook", HEADING).await;
        assert_eq!(row.candidates.len(), 2);
        assert!(run(&host, &client, "  周报  ").await.is_err());
        for (name, expected) in [
            ("plain", "周报"),
            ("markdown", "## 周报"),
            ("plain", "周报"),
        ] {
            choose(&host, "notebook", HEADING, Some(name)).await;
            assert_eq!(run(&host, &client, "  周报  ").await.unwrap(), expected);
        }
        choose(&host, "notebook", HEADING, None).await;
        assert!(run(&host, &client, "周报").await.is_err());
    }
}

const CATALOG: &str = r#"
    export function run(op, raw) {
        if (op === 1) return {result:{
            provides:[{id:'notebook.heading',name:'标题',version:'1.0.0',op:2}],
            tools:[{id:'heading',name:'标题',description:'生成标题',op:3,
                parameters:{type:'object',properties:{text:{type:'string'}},required:['text']}}],
            modelProviders:[{id:'demo',name:'候选',route:'$network',modelsOp:4,requestOp:5,eventOp:6}],
            ui:[{id:'help',label:'格式说明',slot:'app.workspace',view:{kind:'text',text:'标题格式'}}]
        }};
        if (op === 2 || op === 3) return {result:{text:'# ' + JSON.parse(raw).input.arguments.text}};
        if (op === 4) return {result:{data:[{id:'demo-local'}]}};
        throw Error('离线用例不得调用模型');
    }
"#;
const CHANNEL: &str = "marcel-model-v26-7-library-demo";

async fn library(host: &PluginManager, grants: &[&str], network: bool) -> Result<Installed> {
    plugin(host, "library", CATALOG, grants, |m| {
        m["services"] = json!({"catalog":{"op":1,"models":true,"live":true}});
        if network {
            m["services"]["resources"] = json!(["network"]);
        }
    })
    .await
}

async fn heading_tool(host: &PluginManager, item: &Installed) -> Result<ExtensionOutput> {
    host.invoke_extension(
        &ExtensionTarget::from(item),
        ExtensionCall::Tool("heading"),
        json!({"arguments":{"text":"周报"}}),
        ExtensionContext::default(),
    )
    .await
}

#[tokio::test]
async fn live_network_catalog_requires_the_original_permissions_and_resource() {
    let dir = tempfile::tempdir().unwrap();
    let host = offline(&dir, 2);
    assert!(library(&host, &["catalog.publish", "model.provider"], true)
        .await
        .is_err());
    assert!(
        library(&host, &["catalog.publish", "network.request"], true)
            .await
            .is_err()
    );
    assert!(library(
        &host,
        &["catalog.publish", "model.provider", "network.request"],
        false
    )
    .await
    .is_err());
    assert!(host.list().await.unwrap().is_empty());
}

#[tokio::test]
async fn manual_catalog_review_controls_service_tool_model_and_ui_as_one_revision() {
    for slots in devices() {
        let dir = tempfile::tempdir().unwrap();
        let host = offline(&dir, slots);
        let client = notebook(&host).await;
        let original = library(
            &host,
            &["catalog.publish", "model.provider", "network.request"],
            true,
        )
        .await
        .unwrap();
        let preview = host
            .catalog_preview(
                "library".into(),
                original.revision.clone(),
                false,
                request(),
            )
            .await
            .unwrap();
        assert_eq!(
            preview.dynamic_permissions,
            ["tool:heading", "provide:notebook.heading", "ui:help"]
        );
        assert_eq!(preview.grants, original.grants);
        assert!(binding(&host, "notebook", HEADING)
            .await
            .candidates
            .is_empty());
        assert!(heading_tool(&host, &original).await.is_err());
        assert!(host.start_model(CHANNEL, None).await.is_err());
        assert!(host.ui_list().await.unwrap().is_empty());

        let mut approved = preview.grants;
        approved.extend(preview.dynamic_permissions);
        let active = host
            .catalog_apply(
                "library".into(),
                original.revision,
                preview.token,
                approved,
                request(),
            )
            .await
            .unwrap();
        assert!(active.has_catalog);
        assert_eq!(active.digest, original.digest);
        choose(&host, "notebook", HEADING, Some("library")).await;
        assert_eq!(run(&host, &client, "周报").await.unwrap(), "# 周报");
        assert_eq!(
            heading_tool(&host, &active).await.unwrap().result,
            json!({"text":"# 周报"})
        );
        let models = host
            .start_model(CHANNEL, None)
            .await
            .unwrap()
            .models()
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&models).unwrap(),
            json!({"data":[{"id":"demo-local"}]})
        );
        let pages = host.ui_list().await.unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].contribution.id, "help");
        assert_eq!(pages[0].revision, active.revision);

        let reset = host
            .catalog_preview("library".into(), active.revision.clone(), true, request())
            .await
            .unwrap();
        assert_eq!(reset.manifest, original.manifest);
        assert!(reset.dynamic_permissions.is_empty());
        assert_eq!(run(&host, &client, "周报").await.unwrap(), "# 周报");
        let clean = host
            .catalog_apply(
                "library".into(),
                active.revision.clone(),
                reset.token,
                reset.grants,
                request(),
            )
            .await
            .unwrap();
        assert!(!clean.has_catalog);
        assert_eq!(clean.grants, original.grants);
        let stale = binding(&host, "notebook", HEADING).await;
        assert_eq!(stale.plugin_id.as_deref(), Some("library"));
        assert!(stale.problem.is_some() && stale.revision.is_none());
        assert!(run(&host, &client, "周报").await.is_err());
        assert!(heading_tool(&host, &active).await.is_err());
        assert!(heading_tool(&host, &clean).await.is_err());
        assert!(host.start_model(CHANNEL, None).await.is_err());
        assert!(host.ui_list().await.unwrap().is_empty());
        assert!(host.resource_requests().is_empty());
    }
}
