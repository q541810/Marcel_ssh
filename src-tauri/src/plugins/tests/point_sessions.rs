//! 从本机安装到真实调度。用同一份扩展点清单验证 JS 发起、WASM/JS 回调、快照与撤权。
use super::*;

const OPEN: &str = "point:lookup";
const ANSWER: &str = "respond:lookup";

async fn js(
    host: &PluginManager,
    id: &str,
    code: &str,
    services: Value,
    grants: &[&str],
    capacity: usize,
) -> Installed {
    let manifest = json!({
        "formatVersion":1, "id":id, "version":"1.0.0", "name":"扩展点离线测试",
        "platforms":[std::env::consts::OS], "runtime":"javascript", "api":"^2.9",
        "actions":[{"id":"execute","name":"调用","op":1}],
        "permissions":{"required":grants,"optional":[]}, "services":services,
        "bufferBytes":capacity, "moduleSha256":crate::plugins::package::digest(code.as_bytes())
    });
    let bytes = archive_with(manifest, code.as_bytes().to_vec());
    install_with_grants(host, &bytes, grants.iter().map(|s| s.to_string()).collect())
        .await
        .unwrap()
}

fn publication(mode: &str) -> Value {
    let schema = json!({"type":"object","properties":{"v":{"type":"integer"}},
        "required":["v"],"additionalProperties":false});
    json!({"publishes":[{"id":"lookup","name":"查找","version":"1.0.1",
        "dispatch":mode,"parameters":schema,"returns":schema}]})
}

fn subscription(mode: &str) -> Value {
    json!({"subscribes":[{"id":"lookup","name":"查找","version":"^1",
        "op":2,"dispatch":mode}]})
}

async fn publisher(host: &PluginManager, mode: &str) -> Installed {
    let mut services = with_tool(publication(mode));
    services["automations"] = json!([{"id":"test","name":"连接","event":"connected","op":4}]);
    js(
        host,
        "test.owner",
        r#"
        export async function run(op, raw, host) {
          const step = JSON.parse(raw);
          const emit = {id:"lookup", input:{v:4}};
          if (op === 4) {
            if (step.resume) return {result:step};
            return {emit:{...emit, resume:{stage:"read"}}};
          }
          if (step.input === "invalid") emit.input = {v:"private-input"};
          const text = JSON.stringify(await host.step({emit}));
          return {result:op === 1 ? text : {text}};
        }"#,
        services,
        &[OPEN, "tool:run", "automation:test"],
        4096,
    )
    .await
}

async fn listener(host: &PluginManager, id: &str, mode: &str, result: &str) -> Installed {
    // 接收方只能拿到此次的参数和自己的授权，不能看到别的订阅者返回值和发布方的状态。
    let expected = r#"{"input":{"id":"lookup","arguments":{"v":4}},"settings":{},"accountId":null,"grants":["respond:lookup"]}"#;
    package(
        host,
        id,
        &script(2, &[(Some(expected), result)]),
        subscription(mode),
        &[ANSWER],
        &[],
    )
    .await
}

async fn response(host: &PluginManager, owner: &Installed) -> Value {
    serde_json::from_str(&run(host, owner, "").await.unwrap()).unwrap()
}

async fn records(host: &PluginManager, plugin: &Installed) -> Value {
    let report = host
        .diagnostics(plugin.manifest.id.clone(), plugin.revision.clone(), false)
        .await
        .unwrap();
    serde_json::to_value(report).unwrap()["records"].take()
}

#[tokio::test]
async fn collect_is_ordered_isolated_and_supports_automatic_resume_with_one_mobile_slot() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = publisher(&host, "collect").await;
    let last = listener(&host, "zzz", "collect", RETURN).await;
    let first = listener(&host, "aaa", "collect", r#"{"result":{"v":1}}"#).await;
    let none = json!({"emitted":{"id":"lookup","delivered":0,"results":[]}});
    assert_eq!(response(&host, &owner).await, none);
    let (old, _, _) = host.task_extensions().await.unwrap();
    for plugin in [&last, &first] {
        select(&host, plugin, "lookup", &owner).await;
    }
    assert_eq!(response(&old, &owner).await, none);
    let expected = json!({"emitted":{"id":"lookup","delivered":2,"results":[{"v":1},{"v":8}]}});
    assert_eq!(response(&host, &owner).await, expected);
    let report = records(&host, &last).await;
    assert_eq!(report[0]["kind"], "插件扩展点");
    assert_eq!(report[0]["outcome"], "成功");
    assert!(!report.to_string().contains("lookup"));
    // 另一名额给前台使用。resume 必须在每次回调前释放发起方，并只交回它自己的状态。
    let foreground = host.execution.reserve(None).await.unwrap();
    let value = timeout(
        TIMEOUT,
        host.invoke_extension(
            &ExtensionTarget::from(&owner),
            ExtensionCall::Automation("test"),
            json!({"event":"connected"}),
            Default::default(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        value.result,
        json!({"emitted":expected["emitted"], "resume":{"stage":"read"}})
    );
    drop(foreground);
    assert_eq!(host.counts().0, 0);
    let restarted = phone(dir.path());
    assert_eq!(response(&restarted, &owner).await, expected);
}

#[tokio::test]
async fn first_stops_after_the_first_matching_reply_and_never_falls_through_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let owner = publisher(&host, "first").await;
    let skip = listener(&host, "aaa", "first", r#"{"result":{}}"#).await;
    select(&host, &skip, "lookup", &owner).await;
    assert_eq!(
        response(&host, &owner).await,
        json!({"emitted":{"id":"lookup","delivered":1,"results":[]}})
    );
    let hit = listener(&host, "ccc", "first", RETURN).await;
    let unused = listener(&host, "zzz", "first", r#"{"result":{"no":1}}"#).await;
    select(&host, &unused, "lookup", &owner).await;
    select(&host, &hit, "lookup", &owner).await;
    assert_eq!(
        response(&host, &owner).await,
        json!({"emitted":{"id":"lookup","delivered":2,"results":[{"v":8}]}})
    );
    assert_eq!(records(&host, &unused).await, json!([]));
    let bad = listener(
        &host,
        "bbb",
        "first",
        r#"{"result":{"v":"private-output"}}"#,
    )
    .await;
    select(&host, &bad, "lookup", &owner).await;
    for input in ["invalid", ""] {
        let result = run(&host, &owner, input).await;
        assert!(matches!(result, Err(PluginError::Invalid(ref msg)) if !msg.contains("private-")));
    }
    assert_eq!(records(&host, &hit).await.as_array().unwrap().len(), 1);
    let failures = records(&host, &bad).await;
    assert_eq!(failures.as_array().unwrap().len(), 1);
    assert_eq!(failures[0]["outcome"], "数据无效");
    assert!(!failures.to_string().contains("private-output"));
    assert_eq!(host.counts().0, 0);
}

#[tokio::test]
async fn no_binding_or_dependency_preview_can_upgrade_an_ordinary_event_or_change_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let first = publisher(&host, "first").await;
    let single = package(
        &host,
        "single",
        ECHO,
        json!({"publishes":[
            {"id":"lookup","name":"查找","version":"1.0.0"}
        ]}),
        &["publish:lookup"],
        &[],
    )
    .await;
    let receiver = listener(&host, "receiver", "collect", RETURN).await;
    let draft = host
        .dependency_plan(receiver.manifest.id.clone(), receiver.revision.clone())
        .await
        .unwrap();
    let draft = serde_json::to_value(draft).unwrap();
    assert_eq!(draft["ready"], false);
    assert_eq!(draft["steps"][0]["status"], "incompatible");
    assert_eq!(draft["steps"][0]["binding"]["dispatch"], "collect");
    let row = host.exchange_bindings().await.unwrap().pop().unwrap();
    assert_eq!(row.candidates.len(), 2);
    for other in [&first, &single] {
        assert!(matches!(
            host.select_exchange(ExchangeChange {
                consumer_id: row.consumer_id.clone(),
                consumer_revision: row.consumer_revision.clone(),
                kind: row.kind,
                id: row.id.clone(),
                selection: row.selection.clone(),
                plugin_id: Some(other.manifest.id.clone()),
                revision: Some(other.revision.clone())
            })
            .await,
            Err(PluginError::Denied(_))
        ));
    }
    let ordinary = package(
        &host,
        "ordinary",
        ECHO,
        json!({"subscribes":[
            {"id":"lookup","name":"查找","version":"^1","op":2}
        ]}),
        &["subscribe:lookup"],
        &[],
    )
    .await;
    let plan = host
        .dependency_plan(ordinary.manifest.id.clone(), ordinary.revision.clone())
        .await
        .unwrap();
    let plan = serde_json::to_value(plan).unwrap();
    assert_eq!(plan["ready"], true);
    assert_eq!(plan["steps"][0]["target"]["pluginId"], "single");
    assert!(plan["steps"][0]["binding"].get("dispatch").is_none());
}

#[tokio::test]
async fn replacing_a_binding_cancels_the_reply_and_any_later_writes_or_fallbacks() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = publisher(&host, "first").await;
    let active = js(
        &host,
        "aaa",
        r#"
        export async function run(op, raw, host) {
          if (op === 1) {
            const {storage} = await host.step({storage:{op:"get",key:"phase"}});
            return {result:storage.value};
          }
          await host.step({storage:{op:"set",key:"phase",value:"started"}});
          await host.step({progress:{message:"entered"}});
          await host.step({wait:{milliseconds:30000}});
          await host.step({storage:{op:"set",key:"phase",value:"completed"}});
          return {result:{v:99}};
        }"#,
        subscription("first"),
        &[ANSWER, STORAGE_LOCAL],
        4096,
    )
    .await;
    let later = listener(&host, "zzz", "first", RETURN).await;
    for plugin in [&active, &later] {
        select(&host, plugin, "lookup", &owner).await;
    }
    let (frozen, _, _) = host.task_extensions().await.unwrap();
    let (context, mut progress) = monitor();
    let switch = async {
        assert_eq!(progress.recv().await.as_deref(), Some("entered"));
        select(&host, &active, "lookup", &owner).await;
    };
    let (outcome, ()) = timeout(TIMEOUT, async {
        tokio::join!(tool(&frozen, &owner, context), switch)
    })
    .await
    .unwrap();
    assert!(matches!(
        outcome,
        Err(PluginError::Cancelled | PluginError::Conflict)
    ));
    assert_eq!(host.counts().0, 0);
    assert_eq!(run(&host, &active, "").await.unwrap(), "started");
    assert!(matches!(
        run(&frozen, &owner, "").await,
        Err(PluginError::Conflict)
    ));
    assert_eq!(records(&host, &later).await, json!([]));
}

#[tokio::test]
async fn scoped_tools_only_receive_replies_from_handlers_in_their_profile() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = publisher(&host, "collect").await;
    let guest = listener(&host, "outside", "collect", RETURN).await;
    select(&host, &guest, "lookup", &owner).await;
    let providers = ProviderKind::ALL.map(|kind| json!({"kind":kind,"pluginId":null}));
    let save = serde_json::from_value(json!({"op":"save","profile":{
        "name":"单独运行","plugins":[{"id":owner.manifest.id,"revision":owner.revision}],
        "providers":providers
    }}))
    .unwrap();
    let saved =
        serde_json::to_value(host.change_profile("private".into(), save).await.unwrap()).unwrap();
    let profile = &saved["profiles"][0];
    let activate = serde_json::from_value(json!({"op":"select","id":profile["id"],
        "revision":profile["revision"],"selection":saved["selection"]}))
    .unwrap();
    host.change_profile("private".into(), activate)
        .await
        .unwrap();
    for (id, results) in [("private", json!([])), ("normal", json!([{"v":8}]))] {
        let (scope, _, _) = host.scoped_extensions(id).await.unwrap();
        let output = tool(&scope, &owner, Default::default()).await.unwrap();
        let decoded: Value = serde_json::from_str(output.result["text"].as_str().unwrap()).unwrap();
        assert_eq!(decoded["emitted"]["results"], results);
    }
    assert_eq!(records(&host, &guest).await.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn collecting_respects_the_callers_buffer_before_running_more_handlers() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = small_owner(&host, "collect").await;
    for id in ["aaa", "bbb", "ccc"] {
        let body = json!({"result":{"v":"x".repeat(180)}}).to_string();
        let plugin = listener(&host, id, "collect", &body).await;
        select(&host, &plugin, "lookup", &owner).await;
        if id == "ccc" {
            assert!(matches!(
                run(&host, &owner, "").await,
                Err(PluginError::Limit(_))
            ));
            assert_eq!(records(&host, &plugin).await, json!([]));
        }
    }
    assert_eq!(host.counts().0, 0);
}

async fn small_owner(host: &PluginManager, mode: &str) -> Installed {
    js(
        host,
        "small",
        r#"
        export async function run(op, raw, host) {
          const step = JSON.parse(raw);
          if (step.emitted) return {result:String(step.emitted.delivered)};
          const emit = {id:"lookup",input:{v:4}};
          if (step.input === "resume") return {emit:{...emit,resume:{cursor:"文\n"}}};
          if (step.input === "large") return {emit:{...emit,resume:{cursor:"x".repeat(180)}}};
          if (step.input === "null") return {emit:{...emit,resume:null}};
          const {emitted} = await host.step({emit});
          return {result:String(emitted.delivered)};
        }"#,
        json!({"publishes":[{"id":"lookup","name":"查找","version":"1.0.0","dispatch":mode}]}),
        &[OPEN],
        256,
    )
    .await
}

#[tokio::test]
async fn collection_stops_before_a_later_handler_if_the_complete_reply_would_not_fit() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = small_owner(&host, "collect").await;
    let later = listener(&host, "zzz", "collect", r#"{"result":{}}"#).await;
    select(&host, &later, "lookup", &owner).await;
    // 200 时单个对象只有 208 字节，单项回包已达 262。192 时第一项还能放下，
    // 但加逗号和第二项最小的 {} 已达 257。带恢复状态时还要计入中文和转义。
    for (len, input) in [(200, ""), (192, ""), (164, "resume")] {
        let body = json!({"result":{"v":"x".repeat(len)}}).to_string();
        let first = listener(&host, "aaa", "collect", &body).await;
        select(&host, &first, "lookup", &owner).await;
        assert!(matches!(
            run(&host, &owner, input).await,
            Err(PluginError::Limit(_))
        ));
        assert_eq!(records(&host, &first).await.as_array().unwrap().len(), 1);
        assert_eq!(records(&host, &later).await, json!([]));
    }
    for (len, input) in [(191, ""), (163, "resume")] {
        let body = json!({"result":{"v":"x".repeat(len)}}).to_string();
        let first = listener(&host, "aaa", "collect", &body).await;
        select(&host, &first, "lookup", &owner).await;
        assert_eq!(run(&host, &owner, input).await.unwrap(), "2");
    }
    assert_eq!(host.counts().0, 0);
}

#[tokio::test]
async fn an_impossible_resume_envelope_is_rejected_before_any_reply_or_side_effect() {
    for mode in ["collect", "first"] {
        let dir = tempfile::tempdir().unwrap();
        let host = phone(dir.path());
        let owner = small_owner(&host, mode).await;
        let receiver = listener(&host, "aaa", mode, RETURN).await;
        select(&host, &receiver, "lookup", &owner).await;
        assert!(matches!(
            run(&host, &owner, "large").await,
            Err(PluginError::Limit(_))
        ));
        assert!(matches!(
            run(&host, &owner, "null").await,
            Err(PluginError::Runtime(_))
        ));
        assert_eq!(records(&host, &receiver).await, json!([]));
        assert_eq!(host.counts().0, 0);
    }
}

#[tokio::test]
async fn first_reserves_no_reply_for_skipped_handlers_and_null_never_means_declined() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = small_owner(&host, "first").await;
    let later = listener(&host, "zzz", "first", RETURN).await;
    select(&host, &later, "lookup", &owner).await;
    // 两个回包都恰好 256 字节。第二个处理者不会被调用，也不占返回空间。
    for (len, input) in [(194, ""), (166, "resume")] {
        let body = json!({"result":{"v":"x".repeat(len)}}).to_string();
        let first = listener(&host, "aaa", "first", &body).await;
        select(&host, &first, "lookup", &owner).await;
        assert_eq!(run(&host, &owner, input).await.unwrap(), "1");
    }
    let malformed = listener(&host, "aaa", "first", r#"{"result":null}"#).await;
    select(&host, &malformed, "lookup", &owner).await;
    assert!(matches!(
        run(&host, &owner, "").await,
        Err(PluginError::Runtime(_))
    ));
    assert_eq!(records(&host, &later).await, json!([]));
}

#[tokio::test]
async fn first_charges_only_attempted_handlers_and_counts_declines() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = publisher(&host, "first").await;
    let queued = listener(&host, "zzz", "first", RETURN).await;
    select(&host, &queued, "lookup", &owner).await;
    for (answer, handled) in [(RETURN, true), (r#"{"result":{}}"#, false)] {
        // 一次 emit 加 31 次进度正好耗尽 32 步，未触达的后续订阅者不应占用预算。
        let mut steps = vec![(None, r#"{"progress":{"message":"ok"}}"#); 31];
        steps.push((None, answer));
        let receiver = package(
            &host,
            "aaa",
            &script(2, &steps),
            subscription("first"),
            &[ANSWER],
            &[],
        )
        .await;
        select(&host, &receiver, "lookup", &owner).await;
        let result = run(&host, &owner, "").await;
        if handled {
            assert!(result.is_ok());
        } else {
            assert!(matches!(result, Err(PluginError::Limit(_))));
        }
    }
    assert_eq!(records(&host, &queued).await, json!([]));
}

#[tokio::test]
async fn revoking_an_optional_response_only_disables_its_authorized_edge() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = publisher(&host, "collect").await;
    let optional = package(
        &host,
        "aaa",
        &script(2, &[(None, RETURN)]),
        subscription("collect"),
        &[],
        &[ANSWER],
    )
    .await;
    let unchanged = listener(&host, "bbb", "collect", RETURN).await;
    for plugin in [&optional, &unchanged] {
        select(&host, plugin, "lookup", &owner).await;
    }
    let (prior, _, _) = host.task_extensions().await.unwrap();
    assert_eq!(response(&host, &owner).await["emitted"]["delivered"], 2);
    change(&host, &optional, Change::Permissions).await.unwrap();
    assert!(matches!(
        run(&prior, &owner, "").await,
        Err(PluginError::Conflict)
    ));
    assert_eq!(
        response(&host, &owner).await,
        json!({"emitted":{"id":"lookup","delivered":1,"results":[{"v":8}]}})
    );
}

#[tokio::test]
async fn extension_point_replies_cannot_send_attachments_or_escalate_to_a_host_request() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = publisher(&host, "collect").await;
    let file = js(
        &host,
        "files",
        r#"
        export async function run(op, raw, host) {
          const {file} = await host.step({file:{op:"create",name:"message.txt",base64:"b2s="}});
          await host.step({progress:{message:"created"}});
          return {result:{v:4,files:[file.id]}};
        }"#,
        subscription("collect"),
        &[ANSWER, FILES_WRITE],
        4096,
    )
    .await;
    select(&host, &file, "lookup", &owner).await;
    let (context, mut progress) = monitor();
    assert!(matches!(
        tool(&host, &owner, context).await,
        Err(PluginError::Runtime(_))
    ));
    assert_eq!(progress.try_recv().unwrap(), "created");
    change(&host, &file, Change::Disable).await.unwrap();
    let mut services = subscription("collect");
    services["hostOperations"] = json!(["model.list"]);
    let receiver = package(
        &host,
        "invoke",
        &script(2, &[(None, r#"{"host":{"operation":"model.list"}}"#)]),
        services,
        &[ANSWER, "invoke:model.list"],
        &[],
    )
    .await;
    select(&host, &receiver, "lookup", &owner).await;
    let result = timeout(TIMEOUT, tool(&host, &owner, Default::default()))
        .await
        .unwrap();
    assert!(matches!(result, Err(PluginError::Denied(_))));
    assert_eq!(host.counts().0, 0);
}
