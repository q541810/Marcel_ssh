//! 无窗口 Win32 Tauri、真实 WASM 包与本机回环模型，检查整理助手命令到提交的边界。
use super::*;
use crate::agent::agent_loop::isolated_test_state;
use crate::commands::memory::{memory_assistant_cancel, memory_assistant_run};
use crate::memory::scope::management_scopes;
use crate::plugins::{
    test_plugin_bundle, Change, Installed, PluginManager, ProviderBinding, ProviderKind,
};
use axum::{routing::post, Json, Router};
use std::time::Duration;
use tauri::Manager;
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

const KIND: ProviderKind = ProviderKind::Memory;
const WAIT: Duration = Duration::from_secs(10);
const LOCAL: &str = "只在默认库中的提醒";
const HISTORY: &str = "只有本机历史和整理模型能看到的原文";
const PLUGIN: &str = "外部记忆库的条目";
const NOTE: &str = "经用户要求补记的结论";

/// 第一次请求把收到的完整信封交给本机探针，第二次原样交还 JSON 应答。
fn probe() -> String {
    let request = r#"{"http":{"route":"probe","body":"#;
    let reply = r#"{"response":{"route":"probe","status":200,"body":"#;
    format!(
        r#"(data (i32.const 8192) {request:?})
        (data (i32.const 8448) "}}}}")
        (global $sent (mut i32) (i32.const 0))
        (func (export "run") (param i32) (param $len i32) (result i32)
            global.get $sent i32.eqz if
                i32.const 1 global.set $sent
                i32.const {n} i32.const 0 local.get $len memory.copy
                i32.const 0 i32.const 8192 i32.const {n} memory.copy
                local.get $len i32.const {n} i32.add i32.const 8448 i32.const 2 memory.copy
                local.get $len i32.const {overhead} i32.add return
            end
            i32.const 0 i32.const {p} local.get $len i32.const {remove} i32.sub memory.copy
            local.get $len i32.const {remove} i32.sub
        )"#,
        n = request.len(),
        overhead = request.len() + 2,
        p = reply.len(),
        remove = reply.len() + 2,
    )
}

async fn install(host: &PluginManager, base: &str) -> Installed {
    let grants = ["network:probe", "provider:memory", "memory.manage"];
    let bytes = test_plugin_bundle("test.memory-manager", "1.0.0", &probe(), |m| {
        m["api"] = json!("^2.5");
        m["actions"] = json!([]);
        m["permissions"] = json!({"required":&grants[..2],"optional":["memory.manage"]});
        m["services"] = json!({
            "routes":[{"id":"probe","name":"记忆测试","method":"POST","endpoint":format!("{base}/probe")}],
            "providers":[{"kind":"memory","op":20}]
        });
    });
    let preview = host
        .inspect(async { Ok(bytes.clone()) }, "preview".into())
        .await
        .unwrap();
    host.install(
        async { Ok(bytes) },
        preview.digest,
        None,
        grants.into_iter().map(String::from).collect(),
        "install".into(),
    )
    .await
    .unwrap()
}

#[derive(Debug)]
struct Request {
    body: Value,
    reply: oneshot::Sender<String>,
}

impl Request {
    fn model(self, delta: Value, finish: &str) {
        let data = json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]});
        let end = json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}]});
        self.reply
            .send(format!("data: {data}\n\ndata: {end}\n\ndata: [DONE]\n\n"))
            .unwrap();
    }

    fn tool(self, name: &str, args: Value) {
        self.model(json!({
            "role":"assistant","tool_calls":[{"index":0,"type":"function","id":format!("id_{name}"),
            "function":{"name":name,"arguments":args.to_string()}}]
        }), "tool_calls");
    }

    fn done(self) {
        self.model(json!({"role":"assistant","content":"整理好了"}), "stop");
    }

    fn service(self, result: Value) {
        self.reply
            .send(json!({"result":result}).to_string())
            .unwrap();
    }
}

async fn receive(queue: &mut mpsc::UnboundedReceiver<Request>) -> Request {
    timeout(WAIT, queue.recv()).await.unwrap().unwrap()
}

fn run_assistant(
    app: &tauri::App<tauri::Wry>,
    binding: &ProviderBinding,
) -> tokio::task::JoinHandle<Result<AssistantReply, AppError>> {
    let handle = app.handle().clone();
    let binding = binding.clone();
    tokio::spawn(async move {
        memory_assistant_run(
            handle.state::<AppState>(),
            "organize".into(),
            Vec::new(),
            "从历史里补一条".into(),
            Some(ScopeRef::user()),
            None,
            Some(binding.selection),
            binding.revision,
        )
        .await
    })
}

async fn move_saved_host(state: &AppState, group: &str) {
    let mut connections = state.connection_store.read().await.clone();
    let before = management_scopes(connections.get_all());
    let mut moved = super::tests::conn("saved", "生产机器");
    moved.group = Some(group.into());
    connections.replace_keeping_order(moved);
    assert_eq!(
        before,
        management_scopes(connections.get_all()),
        "两个分组都还有其他机器"
    );
    assert!(state.connection_store.replace(connections).await.unwrap());
}

async fn assert_stale_target(
    task: tokio::task::JoinHandle<Result<AssistantReply, AppError>>,
    model: &mut mpsc::UnboundedReceiver<Request>,
    plugin: &mut mpsc::UnboundedReceiver<Request>,
) {
    let error = tokio::select! {
        result = timeout(WAIT, task) => result.unwrap().unwrap().unwrap_err(),
        _ = model.recv() => panic!("移组后仍将旧的读取结果交给了模型"),
        _ = plugin.recv() => panic!("移组后仍向插件交付了旧的修改"),
    };
    assert!(error.to_string().contains("机器或分组已变更"), "{error}");
}

fn page(scope: Value) -> Value {
    json!({"items":[{
        "id":"p-1","version":3,"scope":scope,
        "kind":"fact","title":"提示","content":PLUGIN,"pinned":false,"inject":"full"
    }],"more":false})
}

#[test]
fn organizer_pins_the_selected_library_and_keeps_history_local() {
    let dir = tempfile::tempdir().unwrap();
    let app = crate::test_app_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(exercise(&app, dir.path()));
    drop(runtime);
    #[allow(deprecated)]
    drop(app.unmanage::<PluginManager>());
    #[allow(deprecated)]
    drop(app.unmanage::<AppState>());
    drop(app);
    dir.close().unwrap();
}

async fn exercise(app: &tauri::App<tauri::Wry>, dir: &std::path::Path) {
    let state = isolated_test_state(dir);
    let host = PluginManager::new(dir);
    let mut connections = state.connection_store.read().await.clone();
    connections.replace_keeping_order(super::tests::conn("saved", "生产机器"));
    connections.add(super::tests::conn("other", "同组机器"));
    let mut staging = super::tests::conn("staging", "另一组机器");
    staging.group = Some("staging".into());
    connections.add(staging);
    state.connection_store.replace(connections).await.unwrap();
    state.memory.attach_app(app.handle().clone());
    app.manage(state.clone());
    app.manage(host.clone());
    let db = &state.conversation_db;
    let cid = db.create_conversation("saved", "仅本机").unwrap().id;
    db.save_message(&cid, "user", HISTORY, "0", None, None)
        .unwrap();
    let store = &state.memory.store;
    let add = serde_json::from_value(json!({
        "op":"add","scope":"user","kind":"fact","title":"内置提醒","content":LOCAL
    }))
    .unwrap();
    store
        .apply(&BatchContext::new(Source::User, None), &[add])
        .unwrap();

    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mut settings = state.settings.read().await.clone();
    settings.llm_registry.channels[0].base_url = format!("{base}/v1");
    settings.llm_registry.net_policy.first_byte_timeout_secs = 30;
    state.settings.replace(settings).await.unwrap();
    let (models, mut model) = mpsc::unbounded_channel();
    let (probes, mut plugin) = mpsc::unbounded_channel();
    let router = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let (reply, rx) = oneshot::channel();
                models.send(Request { body, reply }).unwrap();
                async move {
                    (
                        [("content-type", "text/event-stream")],
                        rx.await.unwrap_or_default(),
                    )
                }
            }),
        )
        .route(
            "/probe",
            post(move |Json(body): Json<Value>| {
                let (reply, rx) = oneshot::channel();
                probes.send(Request { body, reply }).unwrap();
                async move {
                    (
                        [("content-type", "application/json")],
                        rx.await.unwrap_or_default(),
                    )
                }
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let selected = install(&host, &base).await;
    host.select_provider(KIND, String::new(), Some((&selected).into()))
        .await
        .unwrap();
    let binding = host.provider_binding(KIND).await.unwrap();
    let mut stale = binding.clone();
    stale.revision = None;
    assert!(matches!(
        run_assistant(app, &stale).await.unwrap(),
        Err(AppError::PluginConflict(_))
    ));
    assert!(model.try_recv().is_err());

    let running = run_assistant(app, &binding);
    let first = receive(&mut model).await;
    assert!(first.body.to_string().contains("无法撤销"));
    assert!(!first.body.to_string().contains("一键撤销"));
    first.tool("history_read", json!({"conversation_id":cid}));
    let second = receive(&mut model).await;
    assert!(second.body.to_string().contains(HISTORY));
    assert!(plugin.try_recv().is_err(), "历史读取不能经过记忆插件");
    second.tool("memory_list", json!({"scope":"user","query":"记忆库"}));
    let list = receive(&mut plugin).await;
    assert_eq!(list.body["input"]["action"], "list");
    assert_eq!(
        list.body["input"]["scopes"],
        json!([{"scope":"user","key":""}])
    );
    assert!(!list.body.to_string().contains(HISTORY));
    assert!(!list.body.to_string().contains(&cid));
    // 仅重排连接，先前看到的机器与分组仍然有效。
    let mut reordered = state.connection_store.read().await.clone();
    reordered.connections.reverse();
    assert!(state.connection_store.replace(reordered).await.unwrap());
    list.service(page(json!({"scope":"user","key":""})));
    let third = receive(&mut model).await;
    assert!(third.body.to_string().contains(PLUGIN));
    assert!(!third.body.to_string().contains(LOCAL));
    let args = json!({"ops":[{"op":"add","scope":"user","title":"结论","content":NOTE}]});
    third.tool("memory_apply", args.clone());
    let write = receive(&mut plugin).await;
    assert_eq!(write.body["input"]["action"], "apply");
    assert_eq!(write.body["input"]["source"], "assistant");
    assert_eq!(write.body["input"]["ops"][0]["content"], NOTE);
    for private in [HISTORY, LOCAL, "生产机器", "saved", "prod", &cid] {
        assert!(!write.body.to_string().contains(private));
    }
    write.service(json!({"ids":["p-2"]}));
    receive(&mut model).await.done();
    let reply = running.await.unwrap().unwrap();
    assert_eq!(reply.steps.len(), 3);
    assert_eq!(reply.steps[2].outcome, "已提交 1 条修改");
    assert!(reply.batch_id.is_none() && reply.ops.is_empty());
    assert_eq!(store.list_all().unwrap().len(), 1);

    // 慢读取返回前，机器从仍在用的 prod 移到仍在用的 staging，旧资料不能进入下一轮。
    let pending = run_assistant(app, &binding);
    receive(&mut model)
        .await
        .tool("memory_list", json!({"scope":"group","group":"prod"}));
    let list = receive(&mut plugin).await;
    assert_eq!(list.body["input"]["action"], "list");
    let group = list.body["input"]["scopes"][0].clone();
    assert_eq!(group["scope"], "group");
    move_saved_host(&state, "staging").await;
    list.service(page(group));
    assert_stale_target(pending, &mut model, &mut plugin).await;

    // 更新的预检会再读取旧版本。预检期间移回 prod 时，不能发出真正的写入。
    let pending = run_assistant(app, &binding);
    receive(&mut model).await.tool(
        "memory_apply",
        json!({"ops":[{
            "op":"update","id":"p-1","version":3,"scope":"host","host":"生产机器","content":NOTE
        }]}),
    );
    let preflight = receive(&mut plugin).await;
    assert_eq!(preflight.body["input"]["action"], "list");
    move_saved_host(&state, "prod").await;
    preflight.service(page(json!({"scope":"user","key":""})));
    assert_stale_target(pending, &mut model, &mut plugin).await;

    // 已到插件的写入不一定能回滚。拒绝回包必须结束本轮，禁止自动重发和改写内置库。
    let pending = run_assistant(app, &binding);
    receive(&mut model).await.tool("memory_apply", args.clone());
    let write = receive(&mut plugin).await;
    assert_eq!(write.body["input"]["action"], "apply");
    write.service(json!({"error":"无法确认是否保存"}));
    let failure = timeout(WAIT, pending).await.unwrap().unwrap().unwrap_err();
    assert!(failure.to_string().contains("核对"));
    assert!(model.try_recv().is_err());
    assert!(plugin.try_recv().is_err());
    assert_eq!(store.list_all().unwrap().len(), 1);

    // 插件正在等待外部服务时，停止应立即释放整理请求。
    let pending = run_assistant(app, &binding);
    receive(&mut model).await.tool("memory_list", json!({}));
    let blocked = receive(&mut plugin).await;
    assert!(
        memory_assistant_cancel(app.state::<AppState>(), "organize".into())
            .await
            .unwrap()
    );
    assert!(matches!(
        timeout(WAIT, pending).await.unwrap().unwrap(),
        Err(AppError::Cancelled(_))
    ));
    drop(blocked);

    // 切库时连模型等待也应被中止。旧 UI 请求不能交给内置库。
    let pending = run_assistant(app, &binding);
    let blocked = receive(&mut model).await;
    host.select_provider(KIND, binding.selection.clone(), None)
        .await
        .unwrap();
    assert!(matches!(
        timeout(WAIT, pending).await.unwrap().unwrap(),
        Err(AppError::PluginConflict(_))
    ));
    drop(blocked);
    assert!(matches!(
        run_assistant(app, &binding).await.unwrap(),
        Err(AppError::PluginConflict(_))
    ));
    assert!(model.try_recv().is_err());

    let builtin = host.provider_binding(KIND).await.unwrap();
    let local = run_assistant(app, &builtin);
    let first = receive(&mut model).await;
    assert!(first.body.to_string().contains("一键撤销"));
    first.tool("memory_apply", args);
    receive(&mut model).await.done();
    let reply = local.await.unwrap().unwrap();
    assert_eq!(reply.ops.len(), 1);
    assert_eq!(store.list_all().unwrap().len(), 2);
    store
        .revert_batch(reply.batch_id.as_deref().unwrap())
        .unwrap();
    assert_eq!(store.list_all().unwrap().len(), 1);
    assert!(plugin.try_recv().is_err());

    // 只授权普通 Agent 记忆用途时，即使用户选择了此插件，也不能把整理历史交给模型。
    let limited = host
        .change(
            selected.manifest.id,
            selected.revision,
            Change::Enable,
            vec!["network:probe".into(), "provider:memory".into()],
            "limited".into(),
        )
        .await
        .unwrap()
        .unwrap();
    host.select_provider(KIND, builtin.selection, Some((&limited).into()))
        .await
        .unwrap();
    let restricted = host.provider_binding(KIND).await.unwrap();
    let denied = timeout(WAIT, run_assistant(app, &restricted))
        .await
        .unwrap()
        .unwrap();
    assert!(denied.is_err());
    assert!(model.try_recv().is_err() && plugin.try_recv().is_err());
    server.abort();
    let _ = server.await;
    host.shutdown();
}
