//! 使用真实的手动、协作、工具和模型入口。网络一律拒绝，账号仅在测试库中模拟。
use super::*;
use crate::plugins::{catalog, dispatch::Dispatch, execution::Target, extensions::Authority};
use serde_json::value::RawValue;

fn offline(dir: &tempfile::TempDir) -> PluginManager {
    let mut host = PluginManager::new(dir.path());
    Arc::get_mut(&mut host.registry).unwrap().simulation =
        Some(Arc::new(|_| panic!("提交或预览目录不得发出网络请求")));
    host
}

// 预览若错误地执行 catalog.op（2）就会失败。工具（3）可以申请撤回自己，
// 但仍按本次被授予的修订完成调用。
const PUBLISH: &str = r#"
    export async function run(op, raw, host) {
        const submit = async catalog => {
            const reply = await host.step({catalog});
            if (JSON.stringify(reply) !== '{"catalog":{"pending":true}}') throw null;
        };
        if (op === 3) {
            await submit({});
            return {result:{text:'仍在运行'}};
        }
        if (op !== 1) throw null;
        for (const group of JSON.parse(JSON.parse(raw).input)) await submit(group);
        return {result:'continued'};
    }
"#;

fn live_bundle(source: &str, configure: impl FnOnce(&mut Value)) -> Vec<u8> {
    javascript_bundle(ID, "1.0.0", source, |m| {
        m["api"] = json!(package::API_VERSION);
        m["actions"] = json!([{"id":"execute","name":"运行","op":1}]);
        m["services"] = json!({"catalog":{"op":2,"live":true}});
        m["permissions"]["optional"] = json!([CATALOG_PUBLISH]);
        configure(m);
    })
}

async fn submit(host: &PluginManager, item: &Installed, groups: Value) {
    assert_eq!(
        run(host, item, &groups.to_string()).await.unwrap(),
        "continued"
    );
}

async fn pending(host: &PluginManager, item: &Installed) -> Result<CatalogPreview> {
    host.catalog_pending_preview(ID.into(), item.revision.clone(), request())
        .await
}

#[tokio::test]
async fn javascript_proposals_are_inert_until_review_and_tool_can_request_its_own_removal() {
    let dir = tempfile::tempdir().unwrap();
    let host = offline(&dir);
    let bytes = live_bundle(PUBLISH, |_| {});
    let item = install_with_grants(&host, &bytes, vec![CATALOG_PUBLISH.into()])
        .await
        .unwrap();
    let mut changes = host.subscribe_catalog();
    assert!(host.catalog_requests().await.unwrap().is_empty());
    submit(&host, &item, json!([{}, entries()])).await;
    assert!(changes.has_changed().unwrap());
    assert!(!*changes.borrow_and_update());
    assert_eq!(
        host.catalog_requests().await.unwrap(),
        [(ID.into(), item.revision.clone())]
    );
    let old = host.list().await.unwrap().remove(0);
    assert_eq!(old.revision, item.revision);
    assert!(!old.has_catalog);
    assert!(host.ui_list().await.unwrap().is_empty());
    let preview = pending(&host, &item).await.unwrap();
    assert_eq!(preview.dynamic_permissions, [TOOL, PROVIDE, UI]);
    assert_eq!(preview.grants, [CATALOG_PUBLISH]);
    assert_eq!(pending(&host, &item).await.unwrap().token, preview.token);
    assert!(!changes.has_changed().unwrap());
    let approved = apply(&host, &item, &preview, &[CATALOG_PUBLISH, TOOL, UI])
        .await
        .unwrap();
    assert!(changes.has_changed().unwrap());
    assert!(host.catalog_requests().await.unwrap().is_empty());
    assert!(apply(&host, &item, &preview, &[CATALOG_PUBLISH])
        .await
        .is_err());
    assert_eq!(
        lookup(&host, &approved, Default::default())
            .await
            .unwrap()
            .result,
        json!({"text":"仍在运行"})
    );
    assert_eq!(host.ui_list().await.unwrap().len(), 1);
    let removal = pending(&host, &approved).await.unwrap();
    assert_eq!(removal.manifest, item.manifest);
    assert!(removal.dynamic_permissions.is_empty());
    assert_eq!(removal.grants, [CATALOG_PUBLISH]);
    let cleared = apply(&host, &approved, &removal, &[CATALOG_PUBLISH])
        .await
        .unwrap();
    assert!(!cleared.has_catalog);
    assert!(host.ui_list().await.unwrap().is_empty());
}

#[tokio::test]
async fn superseded_discarded_manual_and_closed_previews_are_not_requests() {
    let dir = tempfile::tempdir().unwrap();
    let host = offline(&dir);
    let item = install_with_grants(
        &host,
        &live_bundle(PUBLISH, |_| {}),
        vec![CATALOG_PUBLISH.into()],
    )
    .await
    .unwrap();
    let manual = review(&host, &item, true).await.unwrap();
    assert!(host.catalog_requests().await.unwrap().is_empty());
    assert!(pending(&host, &item).await.is_err());
    submit(&host, &item, json!([entries()])).await;
    let old = pending(&host, &item).await.unwrap();
    submit(&host, &item, json!([{}])).await;
    let current = pending(&host, &item).await.unwrap();
    assert_ne!(old.token, current.token);
    host.catalog_discard(&old.token);
    assert!(apply(&host, &item, &old, &[CATALOG_PUBLISH]).await.is_err());
    assert!(apply(&host, &item, &manual, &[CATALOG_PUBLISH])
        .await
        .is_err());
    assert_eq!(pending(&host, &item).await.unwrap().token, current.token);
    let mut changes = host.subscribe_catalog();
    host.catalog_discard(&current.token);
    assert!(changes.has_changed().unwrap());
    assert!(host.catalog_requests().await.unwrap().is_empty());
    assert!(apply(&host, &item, &current, &[CATALOG_PUBLISH])
        .await
        .is_err());
    submit(&host, &item, json!([entries()])).await;
    let last = pending(&host, &item).await.unwrap();
    assert!(!*changes.borrow_and_update());
    let mut waiting = Box::pin(host.next_catalog_change(&mut changes));
    assert!(futures::poll!(&mut waiting).is_pending());
    host.shutdown();
    assert!(!waiting.await);
    assert!(*changes.borrow_and_update());
    assert!(host.catalog_requests().await.unwrap().is_empty());
    assert!(apply(&host, &item, &last, &[CATALOG_PUBLISH])
        .await
        .is_err());
}

#[tokio::test]
async fn live_expiry_wakes_the_listener_without_another_request_or_manual_timer() {
    use tokio::time::{advance, pause, timeout, Duration};

    let dir = tempfile::tempdir().unwrap();
    let host = offline(&dir);
    let item = install_with_grants(
        &host,
        &live_bundle(PUBLISH, |_| {}),
        vec![CATALOG_PUBLISH.into()],
    )
    .await
    .unwrap();
    let mut changes = host.subscribe_catalog();
    submit(&host, &item, json!([entries()])).await;
    let preview = pending(&host, &item).await.unwrap();
    assert!(changes.has_changed().unwrap());
    assert!(host.next_catalog_change(&mut changes).await);

    pause();
    let mut expiry = Box::pin(host.next_catalog_change(&mut changes));
    assert!(futures::poll!(&mut expiry).is_pending());
    advance(Duration::from_secs(14 * 60)).await;
    assert!(futures::poll!(&mut expiry).is_pending());
    advance(Duration::from_secs(61)).await;
    assert!(timeout(Duration::from_secs(1), expiry).await.unwrap());
    assert!(host.catalog_requests().await.unwrap().is_empty());
    assert!(apply(&host, &item, &preview, &[CATALOG_PUBLISH])
        .await
        .is_err());

    review(&host, &item, true).await.unwrap();
    let mut idle = Box::pin(host.next_catalog_change(&mut changes));
    assert!(futures::poll!(&mut idle).is_pending());
    advance(Duration::from_secs(16 * 60)).await;
    assert!(futures::poll!(&mut idle).is_pending());
    host.shutdown();
    assert!(!idle.await);
}

#[tokio::test]
async fn workflow_needs_explicit_live_and_publish_and_rejects_invalid_or_ambiguous_updates() {
    let dir = tempfile::tempdir().unwrap();
    let host = offline(&dir);
    for (live, grants) in [(false, vec![CATALOG_PUBLISH.into()]), (true, vec![])] {
        let bytes = live_bundle(PUBLISH, |m| {
            if !live {
                m["services"]["catalog"] = json!({"op":2});
            }
        });
        let item = install_with_grants(&host, &bytes, grants).await.unwrap();
        assert!(run(&host, &item, "[{}]").await.is_err());
        assert!(host.catalog_requests().await.unwrap().is_empty());
    }
    let wasm = bundle_with(
        ID,
        "1.0.0",
        &script(&[
            r#"{"catalog":{"tools":[],"tools":[]}}"#,
            r#"{"result":"unexpected"}"#,
        ]),
        |m| {
            m["api"] = json!(package::API_VERSION);
            m["services"] = json!({"catalog":{"op":2,"live":true}});
            m["permissions"]["optional"] = json!([CATALOG_PUBLISH]);
        },
    );
    let item = install_with_grants(&host, &wasm, vec![CATALOG_PUBLISH.into()])
        .await
        .unwrap();
    assert!(run(&host, &item, "").await.is_err());
    assert!(host.catalog_requests().await.unwrap().is_empty());
    let item = install_with_grants(
        &host,
        &live_bundle(PUBLISH, |_| {}),
        vec![CATALOG_PUBLISH.into()],
    )
    .await
    .unwrap();
    submit(&host, &item, json!([entries()])).await;
    let first = pending(&host, &item).await.unwrap();
    let mut duplicate = entries();
    duplicate["tools"][0]["op"] = json!(1);
    for invalid in [
        json!({"id":"other"}),
        json!({"routes":[]}),
        json!({"permissions":{}}),
        json!([]),
        Value::Null,
        duplicate,
    ] {
        assert!(run(&host, &item, &json!([invalid]).to_string())
            .await
            .is_err());
    }
    assert_eq!(pending(&host, &item).await.unwrap().token, first.token);
}

#[tokio::test]
async fn named_model_proposal_from_model_listing_still_needs_the_original_route_grant() {
    let dir = tempfile::tempdir().unwrap();
    let host = offline(&dir);
    let bytes = live_bundle(
        r#"
        export async function run(op, input, host) {
            if (op !== 5) throw null;
            const {catalog} = await host.step({catalog:{modelProviders:[{
                id:'one',name:'候选',route:'models',modelsOp:8,requestOp:9,eventOp:10
            }]}});
            if (!catalog.pending) throw null;
            return {result:{data:[]}};
        }
    "#,
        |m| {
            m["services"]["catalog"]["models"] = json!(true);
            m["services"]["routes"] = json!([{"id":"models","method":"POST","name":"测试","endpoint":"https://example.invalid/model"}]);
            m["modelProvider"] = json!({"auth":"none","endpoint":"https://example.invalid/fixed","modelsOp":5,"requestOp":6,"eventOp":7});
            m["permissions"] =
                json!({"required":[MODEL_PROVIDER,CATALOG_PUBLISH],"optional":["network:models"]});
        },
    );
    let original = install_with_grants(
        &host,
        &bytes,
        vec![MODEL_PROVIDER.into(), CATALOG_PUBLISH.into()],
    )
    .await
    .unwrap();
    assert!(host
        .start_model(ID, None)
        .await
        .unwrap()
        .models()
        .await
        .is_err());
    assert!(host.catalog_requests().await.unwrap().is_empty());
    let grants = [MODEL_PROVIDER, CATALOG_PUBLISH, "network:models"];
    let item = host
        .change(
            ID.into(),
            original.revision,
            Change::Permissions,
            grants.map(str::to_owned).into(),
            request(),
        )
        .await
        .unwrap()
        .unwrap();
    let result = host
        .start_model(ID, None)
        .await
        .unwrap()
        .models()
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&result).unwrap(),
        json!({"data":[]})
    );
    let preview = pending(&host, &item).await.unwrap();
    assert!(!host.list().await.unwrap()[0].has_catalog);
    let active = apply(&host, &item, &preview, &grants).await.unwrap();
    assert_eq!(
        active.manifest.services.unwrap().model_providers[0].id,
        "one"
    );
}

#[tokio::test]
async fn compatible_js_can_propose_a_network_provider_then_withdraw_from_its_own_models_call() {
    let dir = tempfile::tempdir().unwrap();
    let host = offline(&dir);
    let grants = [CATALOG_PUBLISH, MODEL_PROVIDER, package::NETWORK_REQUEST];
    let bytes = live_bundle(
        r#"
        export async function run(op, raw, host) {
            if (typeof fetch !== 'function') throw null;
            if (op === 1) {
                await host.step({catalog:{modelProviders:[{
                    id:'remote',name:'按需模型',route:'$network',modelsOp:5,requestOp:6,eventOp:7
                }]}});
                return {result:'continued'};
            }
            if (op !== 5) throw null;
            const {catalog} = await host.step({catalog:{}});
            if (!catalog.pending) throw null;
            return {result:{data:[]}};
        }
    "#,
        |m| {
            m["runtimeFeatures"] = json!([package::JS_COMPAT]);
            m["services"]["catalog"]["models"] = json!(true);
            m["services"]["resources"] = json!(["network"]);
            m["permissions"] = json!({"required":grants,"optional":[]});
        },
    );
    let item = install_with_grants(&host, &bytes, grants.map(str::to_owned).into())
        .await
        .unwrap();
    let channel = format!("marcel-model-v26-{}-{ID}-remote", ID.len());
    assert_eq!(run(&host, &item, "").await.unwrap(), "continued");
    let first = pending(&host, &item).await.unwrap();
    assert!(host.start_model(&channel, None).await.is_err());
    let active = apply(&host, &item, &first, &grants).await.unwrap();
    let result = host
        .start_model(&channel, None)
        .await
        .unwrap()
        .models()
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&result).unwrap(),
        json!({"data":[]})
    );
    let removal = pending(&host, &active).await.unwrap();
    assert_eq!(removal.manifest, item.manifest);
    apply(&host, &active, &removal, &grants).await.unwrap();
    assert!(host.start_model(&channel, None).await.is_err());
}

#[tokio::test]
async fn a_child_can_only_submit_for_itself_and_not_after_its_caller_is_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let host = offline(&dir);
    let caller = javascript_bundle(
        "catalog.caller",
        "1.0.0",
        r#"
        export async function run(op, raw, host) {
            const {response} = await host.step({call:{id:'echo',input:{}}});
            return {result:response.result.text};
        }
    "#,
        |m| {
            m["actions"] = json!([{"id":"execute","name":"运行","op":1}]);
            m["services"] = json!({"requires":[{"id":"echo","name":"应答","version":"^1"}]});
            m["permissions"]["required"] = json!(["require:echo"]);
        },
    );
    let consumer = install_with_grants(&host, &caller, vec!["require:echo".into()])
        .await
        .unwrap();
    let child = live_bundle(
        r#"
        export async function run(op, raw, host) {
            if (op !== 11) throw null;
            await host.step({catalog:{}});
            return {result:{text:'child'}};
        }
    "#,
        |m| {
            m["services"]["provides"] =
                json!([{"id":"echo","name":"应答","version":"1.0.0","op":11}]);
            m["permissions"]["optional"] = json!([CATALOG_PUBLISH, "provide:echo"]);
        },
    );
    let provider = install_with_grants(
        &host,
        &child,
        vec![CATALOG_PUBLISH.into(), "provide:echo".into()],
    )
    .await
    .unwrap();
    let row = host
        .exchange_bindings()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.consumer_id == consumer.manifest.id && r.id == "echo")
        .unwrap();
    host.select_exchange(ExchangeChange {
        consumer_id: row.consumer_id,
        consumer_revision: row.consumer_revision,
        kind: row.kind,
        id: row.id,
        selection: row.selection,
        plugin_id: Some(ID.into()),
        revision: Some(provider.revision.clone()),
    })
    .await
    .unwrap();
    assert_eq!(run(&host, &consumer, "").await.unwrap(), "child");
    assert_eq!(
        host.catalog_requests().await.unwrap(),
        [(ID.into(), provider.revision.clone())]
    );
    let current = pending(&host, &provider).await.unwrap();

    // 只让发起者失效，子调用的身份和取消信号仍有效，验证提交处核对整个调用链。
    let authority = Authority {
        registry: host.registry.clone(),
        target: ExtensionTarget::from(&consumer),
        kind: None,
        chain: None,
        memory: None,
        job_attempt: None,
    };
    let target = Target {
        id: ID.into(),
        revision: provider.revision.clone(),
    };
    let raw = RawValue::from_string("{}".into()).unwrap();
    let (_guard, cancel) = tokio::sync::watch::channel(false);

    // 在首次核验通过之后取消真实的根票据，保持子调用存活，不能替换上一份提案。
    let root = host
        .execution
        .start(request(), Some(Target::from(&authority.target)))
        .unwrap();
    let (plan, _) = Dispatch::plan(&host, &consumer, &root, false)
        .await
        .unwrap();
    let mut chained = authority.clone();
    chained.chain = Some(plan.unwrap().chain.clone());
    *host.registry.catalog_previews.before_proposal_commit.lock() =
        Some(Box::new(root.canceller()));
    let changes = host.subscribe_catalog();
    assert!(matches!(
        catalog::propose(&chained, &target, None, &raw, cancel.clone()).await,
        Err(PluginError::Cancelled)
    ));
    assert!(root.cancelled());
    assert!(!changes.has_changed().unwrap());
    assert_eq!(
        pending(&host, &provider).await.unwrap().token,
        current.token
    );
    host.catalog_discard(&current.token);

    let old = Target {
        id: ID.into(),
        revision: request(),
    };
    assert!(matches!(
        catalog::propose(&authority, &old, None, &raw, cancel.clone()).await,
        Err(PluginError::Conflict)
    ));
    let (_cancelled, stopped) = tokio::sync::watch::channel(true);
    assert!(matches!(
        catalog::propose(&authority, &target, None, &raw, stopped).await,
        Err(PluginError::Cancelled)
    ));
    change(&host, &consumer, Change::Disable).await.unwrap();
    assert!(matches!(
        catalog::propose(&authority, &target, None, &raw, cancel).await,
        Err(PluginError::Conflict)
    ));
    assert!(host.catalog_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn account_switch_rejected_login_and_same_digest_reload_invalidate_requests() {
    let dir = tempfile::tempdir().unwrap();
    let host = offline(&dir);
    let bytes = live_bundle(PUBLISH, |m| {
        m["services"]["accounts"] = json!({});
        m["services"]["routes"] = json!([{"id":"read","method":"GET","name":"目录","endpoint":"https://example.invalid/read","useAccount":true}]);
        m["permissions"] =
            json!({"required":[ACCOUNT_USE],"optional":[CATALOG_PUBLISH,"network:read"]});
    });
    let grants = [ACCOUNT_USE, CATALOG_PUBLISH];
    let item = install_with_grants(&host, &bytes, grants.map(str::to_owned).into())
        .await
        .unwrap();
    let first = add_account(&host, &item, "一").await;
    submit(&host, &first, json!([entries()])).await;
    let before_switch = pending(&host, &first).await.unwrap();
    let second = add_account(&host, &first, "二").await;
    assert!(host.catalog_requests().await.unwrap().is_empty());
    assert!(apply(&host, &first, &before_switch, &grants).await.is_err());
    submit(&host, &second, json!([entries()])).await;
    let before_reload = pending(&host, &second).await.unwrap();
    let reloaded = host
        .reload(
            async { Ok(bytes) },
            ID.into(),
            second.revision.clone(),
            second.digest.clone(),
            second.grants.clone(),
            request(),
        )
        .await
        .unwrap();
    assert_eq!(reloaded.digest, second.digest);
    assert_ne!(reloaded.revision, second.revision);
    assert!(pending(&host, &second).await.is_err());
    assert!(apply(&host, &second, &before_reload, &grants)
        .await
        .is_err());
    submit(&host, &reloaded, json!([entries()])).await;
    let stale = pending(&host, &reloaded).await.unwrap();
    let account = reloaded
        .services
        .as_ref()
        .unwrap()
        .active_account
        .as_deref()
        .unwrap();
    host.registry
        .reject_account(ID, &reloaded.revision, account, "isolated-catalog-test")
        .unwrap();
    assert!(pending(&host, &reloaded).await.is_err());
    assert!(apply(&host, &reloaded, &stale, &grants).await.is_err());
    assert!(run(&host, &reloaded, "[{}]").await.is_err());
    assert!(host.catalog_requests().await.unwrap().is_empty());
}
