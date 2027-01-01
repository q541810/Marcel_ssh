//! 在两席运行池中真实安装、绑定并调用 JS 处理方和 WASM 服务，不直接构造分发器。
use super::*;

const RESPOND: &str = "respond:filter";
const PASS: &str = r#"
    export function run(op, raw) {
      const m = JSON.parse(raw).input;
      if (m.phase === 'before') return {result:{next:m.arguments}};
      if (m.phase !== 'after' || m.state !== null) throw Error('unexpected state');
      return {result:{result:m.result}};
    }"#;
const OUTER: &str = r#"
    let visited = false;
    export function run(op, raw) {
      const body = JSON.parse(raw), m = body.input;
      if (visited || op !== 2 || m.id !== 'filter' || body.grants.join() !== 'respond:filter')
        throw Error('unexpected context');
      visited = true;
      if (m.phase === 'before' && Object.keys(m).length === 3)
        return {result:{next:{v:m.arguments.v + 1}, state:{tag:'outer', v:m.arguments.v}}};
      if (m.phase !== 'after' || Object.keys(m).length !== 5 ||
          m.state.tag !== 'outer' || m.state.v !== m.arguments.v) throw Error('wrong frame');
      return {result:{result:{v:m.result.v + 10}}};
    }"#;

async fn js(
    host: &PluginManager,
    id: &str,
    code: &str,
    services: Value,
    required: &[&str],
    optional: &[&str],
) -> Installed {
    let bytes = javascript_bundle(id, "1.0.0", code, |manifest| {
        manifest["api"] = json!("^2.14");
        manifest["actions"] = json!([{"id":"execute","name":"运行","op":1}]);
        manifest["permissions"] = json!({"required":required,"optional":optional});
        manifest["services"] = services;
    });
    let grants = required
        .iter()
        .chain(optional)
        .map(|s| s.to_string())
        .collect();
    install_with_grants(host, &bytes, grants).await.unwrap()
}

async fn owner(host: &PluginManager) -> Installed {
    // 点接受非负数，原服务接受整数；用小数和负数分别识别两个契约的漏检。
    let schema = json!({"type":"object","properties":{"v":{"type":"number","minimum":0}},
        "required":["v"],"additionalProperties":false});
    let mut services = with_tool(needs_echo());
    services["publishes"] = json!([
        {"id":"filter","name":"加工","version":"1.0.0","dispatch":"around",
         "parameters":schema,"returns":schema},
        {"id":"plain","name":"普通点","version":"1.0.0","dispatch":"first"}
    ]);
    js(
        host,
        "wrap.owner",
        r#"
        let started = false;
        export async function run(op, raw, host) {
          const step = JSON.parse(raw);
          if (step.wrapped) {
            if (started) throw Error('instance not released');
            return {result:JSON.stringify(step)};
          }
          started = true;
          const arg = step.input;
          const v = typeof arg === 'string' && arg && Number.isFinite(+arg) ? +arg : 4;
          const wrap = {id:'filter',service:'echo',input:{v}};
          if (arg === 'resume') return {wrap:{...wrap,resume:{cursor:'owner'}}};
          if (arg === 'null') return {wrap:{...wrap,resume:null}};
          if (arg === 'emit') return {emit:{id:'filter',input:{v}}};
          if (arg === 'plain') wrap.id = 'plain';
          if (arg === 'other') wrap.service = 'other';
          if (arg === 'files') wrap.files = [];
          if (arg === 'array') wrap.input = [];
          const text = JSON.stringify(await host.step({wrap}));
          return {result:op === 3 ? {text} : text};
        }"#,
        services,
        &["point:filter", "point:plain", "tool:run"],
        &["require:echo"],
    )
    .await
}

fn subscription() -> Value {
    json!({"subscribes":[{"id":"filter","name":"加工","version":"^1","dispatch":"around","op":2}]})
}

async fn layer(host: &PluginManager, owner: &Installed, id: &str, code: &str) -> Installed {
    let item = js(host, id, code, subscription(), &[], &[RESPOND]).await;
    select(host, &item, "filter", owner).await;
    item
}

async fn calls(host: &PluginManager, item: &Installed) -> usize {
    let report = host
        .diagnostics(item.manifest.id.clone(), item.revision.clone(), false)
        .await
        .unwrap();
    serde_json::to_value(report).unwrap()["records"]
        .as_array()
        .unwrap()
        .len()
}

async fn response(host: &PluginManager, owner: &Installed, input: &str) -> Value {
    let output = timeout(TIMEOUT, run(host, owner, input))
        .await
        .unwrap()
        .unwrap();
    serde_json::from_str(&output).unwrap()
}

fn wrapped(v: u32) -> Value {
    json!({"wrapped":{"id":"filter","result":{"v":v}}})
}

#[tokio::test]
async fn arguments_flow_in_order_and_each_fresh_instance_unwinds_its_own_frame() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = owner(&host).await;
    let service = echo(&host).await;
    select(&host, &owner, "echo", &service).await;
    assert_eq!(response(&host, &owner, "").await, wrapped(8));
    let inner = layer(
        &host,
        &owner,
        "zzz",
        r#"
        export function run(op, raw) {
          const m = JSON.parse(raw).input;
          if (m.arguments.v !== 2) throw Error('wrong arguments');
          if (m.phase === 'before' && Object.keys(m).length === 3)
            return {result:{next:{v:4},state:{tag:'inner'}}};
          if (m.phase !== 'after' || m.state.tag !== 'inner' || m.result.v !== 8)
            throw Error('wrong result');
          return {result:{result:{v:m.result.v * 2}}};
        }"#,
    )
    .await;
    let outer = layer(&host, &owner, "aaa", OUTER).await;
    // 原服务校验完整 WASM 输入，只接受 v=4；处理方按标识排序而非安装顺序。
    assert_eq!(response(&host, &owner, "1").await, wrapped(26));
    for item in [&outer, &inner, &service] {
        assert_eq!(calls(&host, item).await, 2);
    }
    assert_eq!(host.counts().0, 0);
}

#[tokio::test]
async fn short_circuit_requires_a_live_service_but_only_unwinds_previous_layers() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = owner(&host).await;
    let service = echo(&host).await;
    let outer = layer(&host, &owner, "aaa", OUTER).await;
    let stop = layer(
        &host,
        &owner,
        "bbb",
        r#"
        export function run(op, raw) {
          const m = JSON.parse(raw).input;
          if (m.phase !== 'before' || m.arguments.v !== 5) throw Error('not reached');
          return {result:{result:{v:9}}};
        }"#,
    )
    .await;
    let later = layer(&host, &owner, "zzz", PASS).await;
    // 可选服务没有选择时，入口本身可用，但不能靠处理方的短路越过选择。
    assert!(matches!(
        run(&host, &owner, "").await,
        Err(PluginError::Denied(_))
    ));
    assert_eq!(calls(&host, &outer).await, 0);
    select(&host, &owner, "echo", &service).await;
    let (old, _, _) = host.task_extensions().await.unwrap();
    select(&host, &owner, "echo", &service).await;
    assert!(matches!(
        run(&old, &owner, "").await,
        Err(PluginError::Conflict)
    ));
    assert_eq!(response(&host, &owner, "").await, wrapped(19));
    assert_eq!(calls(&host, &outer).await, 2);
    assert_eq!(calls(&host, &stop).await, 1);
    assert_eq!(calls(&host, &later).await, 0);
    assert_eq!(calls(&host, &service).await, 0);
}

#[tokio::test]
async fn wrong_channels_envelopes_and_either_schema_are_rejected_without_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = owner(&host).await;
    let service = echo(&host).await;
    select(&host, &owner, "echo", &service).await;
    let handler = layer(
        &host,
        &owner,
        "bad",
        r#"
        export function run(op, raw) {
          const m = JSON.parse(raw).input;
          if (m.phase === 'after') return {result:{next:{v:4}}};
          const invalid = [null, {}, {next:{v:4},state:null}, {next:{v:4},state:[]},
             {next:{v:4},result:{v:1}}, {result:{v:1},state:{}}, {result:{v:1},extra:1},
             {next:{v:-1}}, {next:{v:1.5}}, {result:{v:-1}}, {result:{v:1.5}},
             {next:{v:4}}];
          return {result:invalid[m.arguments.v]};
        }"#,
    )
    .await;
    for mode in ["emit", "plain", "files", "null", "array"] {
        assert!(
            matches!(run(&host, &owner, mode).await, Err(PluginError::Runtime(_))),
            "{mode}"
        );
    }
    assert!(matches!(
        run(&host, &owner, "other").await,
        Err(PluginError::Denied(_))
    ));
    for mode in ["-1", "1.5"] {
        assert!(matches!(
            run(&host, &owner, mode).await,
            Err(PluginError::Invalid(_))
        ));
    }
    assert_eq!(calls(&host, &handler).await, 0);
    for mode in ["1", "2", "3", "4", "5", "6"] {
        assert!(
            matches!(run(&host, &owner, mode).await, Err(PluginError::Runtime(_))),
            "{mode}"
        );
    }
    for mode in ["7", "8", "9", "10"] {
        assert!(
            matches!(run(&host, &owner, mode).await, Err(PluginError::Invalid(_))),
            "{mode}"
        );
    }
    assert_eq!(calls(&host, &service).await, 0);
    assert!(matches!(
        run(&host, &owner, "11").await,
        Err(PluginError::Runtime(_))
    ));
    assert_eq!(calls(&host, &service).await, 1);
    assert_eq!(host.counts().0, 0);
}

#[tokio::test]
async fn a_wrap_callback_cannot_use_files_or_turn_its_grants_into_a_host_call() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = owner(&host).await;
    let service = echo(&host).await;
    select(&host, &owner, "echo", &service).await;
    let mut services = subscription();
    services["hostOperations"] = json!(["model.list"]);
    let handler = js(
        &host,
        "guarded",
        r#"
        export function run(op, raw) {
          const m = JSON.parse(raw).input;
          if (m.arguments.v === 1) return {host:{operation:'model.list'}};
          if (m.arguments.v === 2) return {file:{op:'create',name:'message.txt',base64:'b2s='}};
          return {result:{next:{v:4},files:[]}};
        }"#,
        services,
        &[RESPOND, FILES_WRITE, "invoke:model.list"],
        &[],
    )
    .await;
    select(&host, &handler, "filter", &owner).await;
    for input in ["1", "2"] {
        assert!(matches!(
            run(&host, &owner, input).await,
            Err(PluginError::Denied(_))
        ));
    }
    assert!(matches!(
        run(&host, &owner, "3").await,
        Err(PluginError::Runtime(_))
    ));
    assert_eq!(calls(&host, &service).await, 0);
    assert_eq!(host.counts().0, 0);
}

#[tokio::test]
async fn revocation_during_service_stops_storage_and_the_pending_after_call() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = owner(&host).await;
    let handler = layer(&host, &owner, "pending", PASS).await;
    let service = js(
        &host,
        "waiting",
        r#"
        export async function run(op, raw, host) {
          if (op === 1) {
            const {storage} = await host.step({storage:{op:'get',key:'phase'}});
            return {result:storage.value};
          }
          await host.step({storage:{op:'set',key:'phase',value:'started'}});
          await host.step({progress:{message:'entered'}});
          await host.step({wait:{milliseconds:30000}});
          await host.step({storage:{op:'set',key:'phase',value:'completed'}});
          return {result:{v:7}};
        }"#,
        offers_echo(),
        &["provide:echo", STORAGE_LOCAL],
        &[],
    )
    .await;
    select(&host, &owner, "echo", &service).await;
    let (old, _, _) = host.task_extensions().await.unwrap();
    let (context, mut progress) = monitor();
    let revoke = async {
        assert_eq!(progress.recv().await.as_deref(), Some("entered"));
        change(&host, &handler, Change::Permissions).await.unwrap();
    };
    let (result, ()) = timeout(TIMEOUT, async {
        tokio::join!(tool(&old, &owner, context), revoke)
    })
    .await
    .unwrap();
    assert!(matches!(
        result,
        Err(PluginError::Cancelled | PluginError::Conflict)
    ));
    assert!(matches!(
        run(&old, &owner, "").await,
        Err(PluginError::Conflict)
    ));
    assert_eq!(run(&host, &service, "").await.unwrap(), "started");
    assert_eq!(host.counts().0, 0);
}

#[tokio::test]
async fn explicit_resume_frees_the_callers_mobile_slot_and_is_never_layer_state() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = owner(&host).await;
    let end = echo(&host).await;
    let mut services = offers_echo();
    services["requires"] = needs_echo()["requires"].clone();
    let middle = package(
        &host,
        "middle",
        &script(2, &[(None, CALL), (Some(ACK), RETURN)]),
        services,
        &["provide:echo", "require:echo"],
        &[],
    )
    .await;
    select(&host, &middle, "echo", &end).await;
    select(&host, &owner, "echo", &middle).await;
    layer(&host, &owner, "pass", PASS).await;
    let kept = timeout(TIMEOUT, run(&host, &owner, "")).await.unwrap();
    assert!(matches!(kept,Err(PluginError::Limit(ref msg)) if msg.contains("resume")));
    let mut expected = wrapped(8);
    expected["resume"] = json!({"cursor":"owner"});
    assert_eq!(response(&host, &owner, "resume").await, expected);
    assert_eq!(host.counts().0, 0);
}

#[tokio::test]
async fn each_phase_and_the_original_service_spend_the_shared_budget() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = owner(&host).await;
    let service = echo(&host).await;
    select(&host, &owner, "echo", &service).await;
    layer(
        &host,
        &owner,
        "budget",
        r#"
        export async function run(op, raw, host) {
          const m = JSON.parse(raw).input;
          if (m.phase === 'after') return {result:{result:m.result}};
          for (let i = 0; i < m.arguments.v; ++i) await host.step({progress:{message:'ok'}});
          return {result:m.arguments.v === 31 ? {result:{v:31}} : {next:{v:4}}};
        }"#,
    )
    .await;
    assert_eq!(response(&host, &owner, "29").await, wrapped(8));
    assert!(matches!(
        run(&host, &owner, "30").await,
        Err(PluginError::Limit(_))
    ));
    assert_eq!(response(&host, &owner, "31").await, wrapped(31));
    assert_eq!(calls(&host, &service).await, 1);
}

#[tokio::test]
async fn a_suspended_layer_is_still_an_ancestor_for_nested_calls() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = owner(&host).await;
    let mut contracts = subscription();
    contracts["provides"] = json!([{"id":"back","name":"回调","version":"1.0.0","op":4}]);
    let handler = js(
        &host,
        "ancestor",
        PASS,
        contracts,
        &[RESPOND, "provide:back"],
        &[],
    )
    .await;
    select(&host, &handler, "filter", &owner).await;
    let mut services = offers_echo();
    services["requires"] = json!([{"id":"back","name":"回调","version":"^1"}]);
    let service = package(
        &host,
        "recursive",
        &script(2, &[(None, r#"{"call":{"id":"back","input":{}}}"#)]),
        services,
        &["provide:echo"],
        &["require:back"],
    )
    .await;
    select(&host, &service, "back", &handler).await;
    select(&host, &owner, "echo", &service).await;
    let output = timeout(TIMEOUT, run(&host, &owner, "resume"))
        .await
        .unwrap();
    assert!(matches!(output,Err(PluginError::Denied(ref msg)) if msg.contains("循环")));
    assert_eq!(calls(&host, &handler).await, 1);
}

#[tokio::test]
async fn scoped_tools_only_wrap_with_handlers_in_their_own_profile() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let owner = owner(&host).await;
    let service = echo(&host).await;
    select(&host, &owner, "echo", &service).await;
    let outside = layer(
        &host,
        &owner,
        "outside",
        r#"
        export function run() { return {result:{result:{v:9}}}; }"#,
    )
    .await;
    let providers = ProviderKind::ALL.map(|kind| json!({"kind":kind,"pluginId":null}));
    let save = serde_json::from_value(json!({"op":"save","profile":{
        "name":"单独运行","plugins":[
            {"id":owner.manifest.id,"revision":owner.revision},
            {"id":service.manifest.id,"revision":service.revision}
        ], "providers":providers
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
    for (id, expected) in [("private", 8), ("normal", 9)] {
        let (scope, _, _) = host.scoped_extensions(id).await.unwrap();
        let result = tool(&scope, &owner, Default::default()).await.unwrap();
        let decoded: Value = serde_json::from_str(result.result["text"].as_str().unwrap()).unwrap();
        assert_eq!(decoded, wrapped(expected));
    }
    assert_eq!(calls(&host, &outside).await, 1);
    assert_eq!(calls(&host, &service).await, 1);
}
