//! 从安装、逐项授权、选择实现到多步 WASM 运行。用两个名额模拟 Android，
//! 不能只断言解析清单或解析业务对象成功。
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::{sync::mpsc, time::timeout};

use super::*;

#[path = "around_sessions.rs"]
mod around_sessions;
#[path = "automation_slots.rs"]
mod automation_slots;
#[path = "exchange_boundaries.rs"]
mod boundaries;
#[path = "job_sessions.rs"]
mod job_sessions;
#[path = "platform_sessions.rs"]
mod platform_sessions;
#[path = "point_sessions.rs"]
mod point_sessions;

const CALL: &str = r#"{"call":{"id":"echo","input":{"v":4}}}"#;
const RESUME: &str = r#"{"call":{"id":"echo","input":{"v":4},"resume":{"stage":"accept"}}}"#;
const ACK: &str = r#"{"response":{"id":"echo","result":{"v":8}}}"#;
const RETURN: &str = r#"{"result":{"v":8}}"#;
const DONE: &str = r#"{"result":"done"}"#;
const WAIT: &str = r#"{"wait":{"milliseconds":30000}}"#;
const TIMEOUT: Duration = Duration::from_secs(10);

fn phone(dir: &std::path::Path) -> PluginManager {
    let mut host = PluginManager::new(dir);
    host.execution = execution::Execution::with_slots(2);
    host
}

fn expected(text: &str) -> String {
    let mut code = format!(
        "local.get 1 i32.const {} i32.ne if unreachable end ",
        text.len()
    );
    for (index, byte) in text.bytes().enumerate() {
        write!(
            code,
            "i32.const {index} i32.load8_u i32.const {byte} i32.ne if unreachable end "
        )
        .unwrap();
    }
    code
}

/// 每次校验宿主真正发给插件的内容，防止响应混入账号、权限和上一次的请求。
fn script(op: u32, steps: &[(Option<&str>, &str)]) -> String {
    let mut data = String::new();
    let mut body = format!("local.get 0 i32.const {op} i32.ne if unreachable end ");
    let mut offset = 8192;
    for (index, (check, result)) in steps.iter().enumerate() {
        let quoted = serde_json::to_string(result).unwrap();
        let len = result.len();
        writeln!(data, "(data (i32.const {offset}) {quoted})").unwrap();
        writeln!(body, "global.get $i i32.const {index} i32.eq if").unwrap();
        if let Some(text) = check {
            body.push_str(&expected(text));
        }
        writeln!(
            body,
            "i32.const {} global.set $i
            i32.const 0 i32.const {offset} i32.const {len} memory.copy
            i32.const {len} return end",
            index + 1
        )
        .unwrap();
        offset += len;
    }
    format!(
        r#"{data}
        (global $i (mut i32) (i32.const 0))
        (func (export "run") (param i32 i32) (result i32) {body} unreachable)"#
    )
}

fn resumable() -> String {
    resume_to(DONE)
}

fn resume_to(result: &str) -> String {
    let first = serde_json::to_string(RESUME).unwrap();
    let last = serde_json::to_string(result).unwrap();
    let response =
        expected(r#"{"response":{"id":"echo","result":{"v":8}},"resume":{"stage":"accept"}}"#);
    // input 与 response 由第三字节区分。若宿主没有销毁上次实例，第二次调用陷阱。
    format!(
        r#"
        (data (i32.const 8192) {first})
        (data (i32.const 9216) {last})
        (func (export "run") (param i32 i32) (result i32)
         global.get $count i32.const 48 i32.ne if unreachable end
         i32.const 49 global.set $count
         i32.const 2 i32.load8_u i32.const 114 i32.eq if
            {response}
            i32.const 0 i32.const 9216 i32.const {last_len} memory.copy i32.const {last_len} return
         end
         i32.const 0 i32.const 8192 i32.const {first_len} memory.copy i32.const {first_len})"#,
        first_len = RESUME.len(),
        last_len = result.len()
    )
}

async fn package(
    host: &PluginManager,
    id: &str,
    code: &str,
    services: Value,
    required: &[&str],
    optional: &[&str],
) -> Installed {
    let bytes = bundle_with(id, "1.0.0", code, |m| {
        m["api"] = json!("^2.5");
        m["services"] = services;
        m["permissions"] = json!({"required": required, "optional":optional});
        if required.contains(&MODEL_PROVIDER) {
            m["modelProvider"] = json!({"auth":"none","endpoint":"https://example.invalid/model",
                "modelsOp":5,"requestOp":6,"eventOp":7});
        }
    });
    let grants = required
        .iter()
        .chain(optional)
        .map(|g| g.to_string())
        .collect();
    install_with_grants(host, &bytes, grants).await.unwrap()
}

async fn select(
    host: &PluginManager,
    consumer: &Installed,
    capability: &str,
    provider: &Installed,
) {
    let row = host
        .exchange_bindings()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.consumer_id == consumer.manifest.id && r.id == capability)
        .unwrap();
    host.select_exchange(ExchangeChange {
        consumer_id: row.consumer_id,
        consumer_revision: row.consumer_revision,
        kind: row.kind,
        id: row.id,
        selection: row.selection,
        plugin_id: Some(provider.manifest.id.clone()),
        revision: Some(provider.revision.clone()),
    })
    .await
    .unwrap();
}

fn needs_echo() -> Value {
    json!({"requires":[{"id":"echo","name":"应答","version":"^1"}]})
}

fn offers_echo() -> Value {
    let rule = json!({"type":"object","properties":{"v":{"type":"integer"}},
        "required":["v"],"additionalProperties":false});
    json!({"provides":[{"id":"echo","name":"应答","version":"1.0.1","op":2,
        "parameters":rule,"returns":rule}]})
}

fn with_tool(mut services: Value) -> Value {
    services["tools"] = json!([{"id":"run","name":"测试","op":3,"description":"测试互调",
        "parameters":{"type":"object","properties":{},"additionalProperties":false}}]);
    services
}

async fn echo(host: &PluginManager) -> Installed {
    let input = r#"{"input":{"id":"echo","arguments":{"v":4}},"settings":{},"accountId":null,"grants":["provide:echo"]}"#;
    package(
        host,
        "example.responder",
        &script(2, &[(Some(input), RETURN)]),
        offers_echo(),
        &["provide:echo"],
        &[],
    )
    .await
}

async fn caller(host: &PluginManager, id: &str, code: &str) -> Installed {
    package(host, id, code, needs_echo(), &["require:echo"], &[]).await
}

#[tokio::test]
async fn optional_and_required_activation_are_distinct_and_an_old_turn_cannot_follow_reselection() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let optional = r#"{"input":"hello","settings":{},"accountId":null,"grants":["require:echo"],"available":[]}"#;
    let available = r#"{"input":"hello","settings":{},"accountId":null,"grants":["require:echo"],"available":["echo"]}"#;
    let consumer = package(
        &host,
        "example.optional",
        &script(1, &[(Some(optional), DONE)]),
        needs_echo(),
        &[],
        &["require:echo"],
    )
    .await;
    assert_eq!(run(&host, &consumer, "hello").await.unwrap(), "done");
    let code = script(1, &[(Some(available), CALL), (Some(ACK), DONE)]);
    let c = caller(&host, "example.consumer", &code).await;
    assert!(matches!(
        run(&host, &c, "hello").await,
        Err(PluginError::Denied(_))
    ));
    let provider = echo(&host).await;
    select(&host, &c, "echo", &provider).await;
    let (turn, _, _) = host.task_extensions().await.unwrap();
    assert_eq!(run(&turn, &c, "hello").await.unwrap(), "done");
    // 两份记录分别归属调用者和接收者，任务快照与管理页共享本机记录。
    for (item, kind) in [(&c, "手动操作"), (&provider, "插件间调用")] {
        let report = host
            .diagnostics(item.manifest.id.clone(), item.revision.clone(), false)
            .await
            .unwrap();
        let report = serde_json::to_value(report).unwrap();
        assert_eq!(report["records"][0]["kind"], kind);
        assert_eq!(report["records"][0]["outcome"], "成功");
        assert_eq!(report["records"][0]["peakBytes"], 65536);
    }
    select(&host, &c, "echo", &provider).await;
    assert!(matches!(
        run(&turn, &c, "hello").await,
        Err(PluginError::Conflict)
    ));
    assert_eq!(run(&host, &c, "hello").await.unwrap(), "done");
    change(&host, &provider, Change::Disable).await.unwrap();
    assert!(matches!(
        run(&host, &c, "hello").await,
        Err(PluginError::Denied(_))
    ));
    assert_eq!(host.counts(), (0, 0));
}

#[tokio::test]
async fn two_concurrent_callers_on_mobile_do_not_each_keep_the_last_slot() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let provider = echo(&host).await;
    let code = script(1, &[(None, CALL), (Some(ACK), DONE)]);
    let a = caller(&host, "example.a", &code).await;
    let b = caller(&host, "example.b", &code).await;
    select(&host, &a, "echo", &provider).await;
    select(&host, &b, "echo", &provider).await;
    let (a, b) = timeout(TIMEOUT, async {
        tokio::join!(run(&host, &a, ""), run(&host, &b, ""))
    })
    .await
    .unwrap();
    assert_eq!(a.unwrap(), "done");
    assert_eq!(b.unwrap(), "done");
    assert_eq!(host.counts(), (0, 0));
}

#[tokio::test]
async fn mobile_explicit_resume_suspends_the_original_instance_for_a_third_plugin() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let third = package(
        &host,
        "example.third",
        &script(2, &[(None, RETURN)]),
        json!({"provides":[{"id":"second","name":"末端","op":2,"version":"1.3.0"}]}),
        &["provide:second"],
        &[],
    )
    .await;
    let mut services = offers_echo();
    services["requires"] = json!([{"id":"second","name":"末端","version":"^1"}]);
    let middle = package(
        &host,
        "example.responder",
        &script(
            2,
            &[
                (None, r#"{"call":{"id":"second","input":{}}}"#),
                (
                    Some(r#"{"response":{"id":"second","result":{"v":8}}}"#),
                    RETURN,
                ),
            ],
        ),
        services,
        &["provide:echo", "require:second"],
        &[],
    )
    .await;
    select(&host, &middle, "second", &third).await;
    let a = caller(
        &host,
        "example.kept",
        &script(1, &[(None, CALL), (Some(ACK), DONE)]),
    )
    .await;
    let b = caller(&host, "example.yield", &resumable()).await;
    select(&host, &a, "echo", &middle).await;
    select(&host, &b, "echo", &middle).await;
    let result = timeout(TIMEOUT, run(&host, &a, "")).await.unwrap();
    assert!(matches!(result,Err(PluginError::Limit(ref s)) if s.contains("resume")));
    assert_eq!(
        timeout(TIMEOUT, run(&host, &b, "")).await.unwrap().unwrap(),
        "done"
    );
    assert_eq!(host.counts(), (0, 0));
}

#[tokio::test]
async fn mobile_can_resume_a_chain_through_the_shared_step_budget() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let mut next = echo(&host).await;
    let mut services = offers_echo();
    services["requires"] = needs_echo()["requires"].clone();
    let code = resume_to(RETURN);
    for level in 1..workflow::MAX_OPERATIONS {
        let item = package(
            &host,
            &format!("example.layer{level}"),
            &code,
            services.clone(),
            &["provide:echo", "require:echo"],
            &[],
        )
        .await;
        select(&host, &item, "echo", &next).await;
        next = item;
    }
    let start = caller(&host, "example.starter", &resumable()).await;
    select(&host, &start, "echo", &next).await;
    let output = timeout(Duration::from_secs(60), run(&host, &start, ""))
        .await
        .unwrap();
    assert_eq!(output.unwrap(), "done");
    assert_eq!(host.counts(), (0, 0));
}

#[tokio::test]
async fn malformed_or_wrongly_typed_messages_never_cross_packages() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let provider = echo(&host).await;
    for (i, step) in [
        r#"{"call":{"id":"echo","input":{"v":4,"v":5}}}"#,
        r#"{"call":{"id":"echo","input":{"v":"four"}}}"#,
        r#"{"call":{"id":"echo","input":{"v":4},"resume":null}}"#,
        r#"{"call":{"id":"echo","input":{"v":4},"resume":{"x":1,"x":2}}}"#,
        r#"{"call":{"id":"echo","input":{"v":4},"provider":"example.responder"}}"#,
        r#"{"call":{"id":"other","input":{"v":4}}}"#,
        r#"{"emit":{"id":"echo","input":{"v":4}}}"#,
    ]
    .iter()
    .enumerate()
    {
        let c = caller(
            &host,
            &format!("caller.bad{i}"),
            &script(1, &[(None, step), (None, DONE)]),
        )
        .await;
        select(&host, &c, "echo", &provider).await;
        assert!(run(&host, &c, "").await.is_err(), "{step}");
        assert_eq!(host.execution.idle_programs(), 0, "不应运行接收方 {step}");
    }
    let invalid = package(
        &host,
        "example.wrong",
        &script(2, &[(None, r#"{"result":{"v":false}}"#)]),
        offers_echo(),
        &["provide:echo"],
        &[],
    )
    .await;
    let consumer = caller(
        &host,
        "example.call",
        &script(1, &[(None, CALL), (None, DONE)]),
    )
    .await;
    select(&host, &consumer, "echo", &invalid).await;
    assert!(matches!(
        run(&host, &consumer, "").await,
        Err(PluginError::Invalid(_))
    ));
}

fn monitor() -> (ExtensionContext, mpsc::UnboundedReceiver<String>) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        ExtensionContext {
            progress: Some(Arc::new(move |p| tx.send(p.message).unwrap())),
            ..Default::default()
        },
        rx,
    )
}

async fn tool(
    host: &PluginManager,
    item: &Installed,
    context: ExtensionContext,
) -> Result<ExtensionOutput> {
    host.invoke_extension(
        &item.into(),
        ExtensionCall::Tool("run"),
        json!({"arguments":{}}),
        context,
    )
    .await
}

#[tokio::test]
async fn broadcasts_use_selected_source_and_call_order_and_forward_child_progress() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let services = with_tool(json!({"publishes":[{"id":"saved","name":"保存","version":"1.0.0"}]}));
    let send = r#"{"emit":{"id":"saved","input":{"v":4}}}"#;
    let done = r#"{"result":{"text":"done"}}"#;
    let two = r#"{"emitted":{"id":"saved","delivered":2}}"#;
    let zero = r#"{"emitted":{"id":"saved","delivered":0}}"#;
    let a = package(
        &host,
        "example.publisher",
        &script(3, &[(None, send), (Some(two), done)]),
        services.clone(),
        &["tool:run", "publish:saved"],
        &[],
    )
    .await;
    let b = package(
        &host,
        "example.unselected",
        &script(3, &[(None, send), (Some(zero), done)]),
        services,
        &["tool:run", "publish:saved"],
        &[],
    )
    .await;
    let incoming = r#"{"input":{"id":"saved","arguments":{"v":4}},"settings":{},"accountId":null,"grants":["subscribe:saved"]}"#;
    for id in ["zzz", "aaa"] {
        let pulse = json!({"progress":{"message":id}}).to_string();
        let item = package(
            &host,
            id,
            &script(2, &[(Some(incoming), &pulse), (None, r#"{"result":{}}"#)]),
            json!({"subscribes":[{"id":"saved","name":"保存","version":"^1","op":2}]}),
            &["subscribe:saved"],
            &[],
        )
        .await;
        select(&host, &item, "saved", &a).await;
    }
    let (ctx, mut rx) = monitor();
    assert_eq!(tool(&host, &a, ctx).await.unwrap().result["text"], "done");
    assert_eq!(rx.try_recv().unwrap(), "aaa");
    assert_eq!(rx.try_recv().unwrap(), "zzz");
    let (ctx, mut rx) = monitor();
    assert_eq!(tool(&host, &b, ctx).await.unwrap().result["text"], "done");
    assert!(rx.try_recv().is_err());
    assert_eq!(host.counts(), (0, 0));
}

#[tokio::test]
async fn a_changed_selection_aborts_an_active_child_and_its_suspended_parent() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let c = package(
        &host,
        "example.parent",
        &script(3, &[(None, RESUME)]),
        with_tool(needs_echo()),
        &["tool:run", "require:echo"],
        &[],
    )
    .await;
    let responder = package(
        &host,
        "example.receiver",
        &script(
            2,
            &[
                (None, r#"{"progress":{"message":"in child"}}"#),
                (None, WAIT),
                (None, RETURN),
            ],
        ),
        offers_echo(),
        &["provide:echo"],
        &[],
    )
    .await;
    select(&host, &c, "echo", &responder).await;
    let (ctx, mut rx) = monitor();
    let replace = async {
        assert_eq!(rx.recv().await.as_deref(), Some("in child"));
        select(&host, &c, "echo", &responder).await;
    };
    let (result, ()) = timeout(TIMEOUT, async {
        tokio::join!(tool(&host, &c, ctx), replace)
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(PluginError::Cancelled)));
    assert_eq!(host.counts(), (0, 0));
    timeout(TIMEOUT, host.execution.reserve_group(None, false, 2))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn limits_follow_the_call_chain_and_bidirectional_dependencies_do_not_reenter() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let code = script(1, &[(None, CALL), (None, DONE)]);
    let mut a_services = needs_echo();
    a_services["provides"] = json!([{"id":"back","name":"回调","version":"1.0.0","op":2}]);
    let a = package(
        &host,
        "example.a",
        &code,
        a_services,
        &["provide:back"],
        &["require:echo"],
    )
    .await;
    let mut b_services = offers_echo();
    b_services["requires"] = json!([{"id":"back","name":"回调","version":"^1"}]);
    let b = package(
        &host,
        "example.b",
        &script(2, &[(None, r#"{"call":{"id":"back","input":{}}}"#)]),
        b_services,
        &["provide:echo"],
        &["require:back"],
    )
    .await;
    select(&host, &a, "echo", &b).await;
    select(&host, &b, "back", &a).await;
    let result = timeout(TIMEOUT, run(&host, &a, "")).await.unwrap();
    assert!(matches!(result,Err(PluginError::Denied(ref msg)) if msg.contains("循环")));
    for n in [31, 32] {
        let mut steps = vec![(None, r#"{"progress":{"message":"ok"}}"#); n];
        steps.push((None, RETURN));
        let item = package(
            &host,
            &format!("example.limit{n}"),
            &script(2, &steps),
            offers_echo(),
            &["provide:echo"],
            &[],
        )
        .await;
        select(&host, &a, "echo", &item).await;
        let result = run(&host, &a, "").await;
        if n == 31 {
            assert_eq!(result.unwrap(), "done");
        } else {
            assert!(matches!(result, Err(PluginError::Limit(_))));
        }
    }
}

#[tokio::test]
async fn a_model_stream_retains_only_its_own_instance_and_reacts_to_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let provider = echo(&host).await;
    let model = package(
        &host,
        "example.model",
        &script(
            6,
            &[(None, CALL), (Some(ACK), r#"{"useOriginalRequest":true}"#)],
        ),
        needs_echo(),
        &["require:echo", MODEL_PROVIDER],
        &[],
    )
    .await;
    select(&host, &model, "echo", &provider).await;
    let mut session = host.start_model(&model.manifest.id, None).await.unwrap();
    assert_eq!(session.request("{}").await.unwrap(), "{}");
    let _other = timeout(TIMEOUT, host.execution.reserve(None))
        .await
        .unwrap()
        .unwrap();
    change(&host, &provider, Change::Disable).await.unwrap();
    assert!(*session.cancel_receiver().borrow());
}

#[tokio::test]
async fn missing_dependencies_hide_ordinary_tools_but_do_not_restore_builtin_or_bypass_checks() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let mut functions = with_tool(needs_echo());
    functions["providers"] = json!([{"kind":"memory","op":4}]);
    let item = package(
        &host,
        "example.missing",
        ECHO,
        functions,
        &["require:echo", "provider:memory", "tool:run"],
        &[],
    )
    .await;
    assert!(matches!(
        host.select_provider(ProviderKind::Memory, String::new(), Some((&item).into()))
            .await,
        Err(PluginError::Denied(_))
    ));
    let provider = echo(&host).await;
    select(&host, &item, "echo", &provider).await;
    host.select_provider(ProviderKind::Memory, String::new(), Some((&item).into()))
        .await
        .unwrap();
    // 已选好才失去必需依赖，也必须保留原选择，不能回到内置服务。
    change(&host, &provider, Change::Disable).await.unwrap();
    let (_, installed, bindings) = host.task_extensions().await.unwrap();
    assert!(installed.is_empty());
    let memory = bindings
        .iter()
        .find(|p| p.kind == ProviderKind::Memory)
        .unwrap();
    assert_eq!(memory.plugin_id.as_deref(), Some(item.manifest.id.as_str()));
    assert!(memory.target().is_err());
    let mut checks = needs_echo();
    checks["hooks"] = json!([{"event":"beforeTool","op":4}]);
    package(
        &host,
        "example.required",
        ECHO,
        checks,
        &["require:echo", "hook:beforeTool"],
        &[],
    )
    .await;
    assert!(matches!(
        host.task_extensions().await,
        Err(PluginError::Denied(_))
    ));
}
