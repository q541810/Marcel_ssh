//! 使用生产定时器、插件包、SQLite 和无窗口宿主。模型只连接本机测试回环。
#![cfg(target_os = "windows")]

use super::*;
use crate::agent::agent_loop::isolated_test_state;
use crate::commands::memory::{memory_conversation_injected, memory_overview, InjectedMemories};
use crate::memory::model::BatchContext;
use crate::plugins::{test_plugin_bundle, Change, Installed, PluginManager, ProviderKind};
use axum::{routing::post, Json, Router};
use serde_json::Value;
use std::sync::Arc;
use tauri::Manager;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{advance, timeout};

async fn save_connection(state: &AppState, id: &str, group: Option<&str>) {
    let connection = serde_json::from_value(json!({
        "id":id,"name":"web","host":"test","port":22,
        "username":"tester","authMethod":"password","group":group
    }))
    .unwrap();
    state
        .connection_store
        .mutate_transient(|s| s.replace_keeping_order(connection))
        .await;
}

#[tokio::test(start_paused = true)]
async fn pending_end_is_taken_once_outside_lock_and_discarded_when_superseded() {
    let dir = tempfile::tempdir().unwrap();
    let state = isolated_test_state(dir.path());
    save_connection(&state, "one", None).await;
    save_connection(&state, "two", None).await;
    let r = &state.memory.reflector;
    let (send, mut events) = mpsc::unbounded_channel();
    let finish = |cid: &str, host: &str, session: &str, label: &'static str| {
        let send = send.clone();
        let memory = Arc::downgrade(&state.memory);
        r.on_turn_finished_with_callback(
            &state,
            cid,
            host,
            session,
            Some(Box::new(move || {
                assert!(memory.upgrade().unwrap().reflector.inner.try_lock().is_ok());
                send.send(label).unwrap();
            })),
        );
    };

    finish("a", "one", "ssh-a", "continued");
    finish("b", "one", "ssh-b", "switched");
    finish("c", "two", "ssh-c", "closed");
    r.on_turn_started(&state, "a", Some("one"));
    r.on_user_accepted("a");
    assert_eq!(events.try_recv().unwrap(), "switched");
    r.on_session_closed(&state, "ssh-b");
    r.on_session_closed(&state, "ssh-a");
    assert!(events.try_recv().is_err());
    r.on_session_closed(&state, "ssh-c");
    r.on_session_closed(&state, "ssh-c");
    assert_eq!(events.try_recv().unwrap(), "closed");
    assert!(events.try_recv().is_err());

    // 静默唤醒、撤回或拒绝的新输入都没有新的用户回合，不能吃掉结束通知。
    finish("wake", "one", "ssh-a", "remembered");
    r.on_turn_started(&state, "wake", Some("one"));
    tokio::task::yield_now().await;
    advance(IDLE_DELAY + Duration::from_secs(1)).await;
    assert!(events.try_recv().is_err());
    r.on_turn_finished(&state, "wake", "one", "ssh-a");
    r.on_turn_started(&state, "wake", Some("one"));
    r.on_turn_finished(&state, "wake", "one", "ssh-a");
    r.on_session_closed(&state, "ssh-a");
    assert_eq!(events.try_recv().unwrap(), "remembered");
    finish("blocked", "one", "ssh-a", "while checking");
    r.on_turn_started(&state, "blocked", Some("one"));
    r.on_session_closed(&state, "ssh-a");
    r.on_turn_finished(&state, "blocked", "one", "ssh-a");
    r.on_session_closed(&state, "ssh-a");
    assert_eq!(events.try_recv().unwrap(), "while checking");
    assert!(events.try_recv().is_err());

    finish("deleted", "one", "ssh-a", "deleted");
    r.forget("deleted");
    finish("kept-archive", "two", "ssh-c", "deleted server");
    finish("closing", "two", "ssh-race", "closed during deletion");
    finish("other", "one", "ssh-other", "still active");
    state
        .connection_store
        .mutate_transient(|s| {
            assert!(s.remove("two"));
            r.on_session_closed(&state, "ssh-race");
            r.on_session_closed(&state, "ssh-other");
        })
        .await;
    r.forget_connection("two");
    finish("finishing", "two", "ssh-c", "late task");
    assert!(r.lock().pending.is_empty());
    r.on_session_closed(&state, "ssh-c");
    assert_eq!(
        timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap(),
        Some("still active")
    );
    tokio::task::yield_now().await;
    assert!(events.try_recv().is_err());
    finish("legacy", "one", "ssh-a", "old legacy");
    r.on_turn_finished(&state, "legacy", "one", "ssh-a");
    let cid = state
        .conversation_db
        .create_conversation("one", "test")
        .unwrap()
        .id;
    finish(&cid, "one", "ssh-a", "old");
    tokio::task::yield_now().await;
    advance(Duration::from_secs(1)).await;
    finish(&cid, "one", "ssh-a", "latest");
    on_compacted(&state, &cid);
    reflect(state.clone(), cid.clone(), Trigger::CatchUp).await;
    tokio::task::yield_now().await;
    advance(IDLE_DELAY - Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert!(events.try_recv().is_err());
    assert_eq!(
        timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap(),
        Some("latest")
    );
    r.on_session_closed(&state, "ssh-a");
    assert!(events.try_recv().is_err());
    assert!(r.lock().pending.is_empty());
}

async fn install_memory_plugin(host: &PluginManager) -> Installed {
    let wasm = r#"(func (export "run") (param i32 i32) (result i32) unreachable)"#;
    let bytes = test_plugin_bundle("demo.memory", "1.0.0", wasm, |manifest| {
        manifest["api"] = json!("^2.3");
        manifest["permissions"]["optional"] = json!(["provider:memory"]);
        manifest["services"] = json!({"providers":[{"kind":"memory","op":2}]});
    });
    let preview = host
        .inspect(async { Ok(bytes.clone()) }, "preview".into())
        .await
        .unwrap();
    host.install(
        async { Ok(bytes) },
        preview.digest,
        None,
        vec!["provider:memory".into()],
        "install".into(),
    )
    .await
    .unwrap()
}

fn add_memory() -> Value {
    json!({"op":"add","scope":"user","kind":"fact","title":"新复盘","content":"内置回复"})
}

/// 模型先交出收到的正文，测试明确放行后才返回指定的写入操作。
async fn model(
    state: &AppState,
) -> (
    tokio::task::JoinHandle<()>,
    mpsc::UnboundedReceiver<(Value, oneshot::Sender<Value>)>,
) {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let mut settings = state.settings.read().await.clone();
    settings.memory_settings.auto_reflect = true;
    settings.llm_registry.channels[0].base_url =
        format!("http://{}/v1", listener.local_addr().unwrap());
    settings.llm_registry.net_policy.first_byte_timeout_secs = 30;
    state.settings.replace(settings).await.unwrap();
    let (send, requests) = mpsc::unbounded_channel();
    let route = post(move |Json(request): Json<Value>| {
        let (release, wait) = oneshot::channel();
        send.send((request, release)).unwrap();
        async move {
            let op = wait.await.unwrap_or_default();
            let text = json!({"ops":[op]}).to_string();
            let start =
                json!({"choices":[{"index":0,"delta":{"role":"assistant","content":text}}]});
            let stop = json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]});
            (
                [("content-type", "text/event-stream")],
                format!("data: {start}\n\ndata: {stop}\n\ndata: [DONE]\n\n"),
            )
        }
    });
    let router = Router::new().route("/v1/chat/completions", route);
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (server, requests)
}

#[tokio::test]
async fn builtin_does_not_restore_deleted_server_memories_or_skip_normal_archives() {
    use crate::config::ConnectionStore;
    use crate::data::JsonStore;
    use crate::memory::ScopeRef;

    let dir = tempfile::tempdir().unwrap();
    let mut state = isolated_test_state(dir.path());
    state.connection_store = JsonStore::new(
        dir.path(),
        ConnectionStore::new(),
        Some(state.data_changes.clone()),
    );
    let (server, mut requests) = model(&state).await;
    let db = &state.conversation_db;
    let store = &state.memory.store;
    let limit = Duration::from_secs(5);
    let create = |id: &str| {
        let cid = db.create_conversation(id, "test").unwrap().id;
        db.save_message(
            &cid,
            "user",
            &"一段待复盘的对话".repeat(60),
            "0",
            None,
            None,
        )
        .unwrap();
        cid
    };
    // 有通知时立即取消。即使漏掉通知，模型返回时也不能复活用户已经清空的记忆。
    for (id, notify) in [("removed", true), ("silent", false)] {
        save_connection(&state, id, None).await;
        let cid = create(id);
        let add = serde_json::from_value(json!({"op":"add","scope":"host","scopeKey":id,
            "kind":"fact","title":"已保存","content":"删除这条"}))
        .unwrap();
        store
            .apply(&BatchContext::new(Source::User, None), &[add])
            .unwrap();
        let work = tokio::spawn(reflect(state.clone(), cid.clone(), Trigger::Idle));
        let (_, release) = timeout(limit, requests.recv()).await.unwrap().unwrap();
        if notify {
            state
                .connection_store
                .mutate(|s| {
                    assert!(s.remove(id));
                    Ok(())
                })
                .await
                .unwrap();
        } else {
            state
                .connection_store
                .mutate_transient(|s| assert!(s.remove(id)))
                .await;
        }
        state.memory.reflector.forget_connection(id);
        assert_eq!(db.mark_connection_deleted(id, None, None).unwrap(), 1);
        assert_eq!(store.delete_scope(&ScopeRef::host(id)).unwrap().1, 1);
        if !notify {
            release
                .send(json!({"op":"add","scope":"host","title":"迟到","content":"不能复活"}))
                .unwrap();
        }
        timeout(limit, work).await.unwrap().unwrap();
        // 关标签和启动补跑都不能再次发送保留对话。删除记录没有改掉原连接编号。
        for trigger in [Trigger::SameHostActivity, Trigger::CatchUp] {
            timeout(limit, reflect(state.clone(), cid.clone(), trigger))
                .await
                .unwrap();
        }
        assert!(requests.try_recv().is_err());
        assert!(store.progress(&cid).unwrap().is_none());
        assert!(store.list_all().unwrap().is_empty());
    }

    // 普通归档与本来就不在连接列表里的会话都保留原来的复盘行为。
    save_connection(&state, "kept", None).await;
    for id in ["kept", "debug:sample", "mcp-temp-123", "linux:env"] {
        let cid = create(id);
        assert!(db.archive_conversation(&cid).unwrap());
        let work = tokio::spawn(reflect(state.clone(), cid.clone(), Trigger::Idle));
        let (_, release) = timeout(limit, requests.recv()).await.unwrap().unwrap();
        release
            .send(json!({"op":"add","scope":"host","title":"保留","content":"仍可复盘"}))
            .unwrap();
        timeout(limit, work).await.unwrap().unwrap();
        assert!(store.progress(&cid).unwrap().is_some());
        assert_eq!(store.list_scopes(&[ScopeRef::host(id)]).unwrap().len(), 1);
    }
    server.abort();
    let _ = server.await;
}

#[test]
fn switching_memory_stops_reflection_hides_old_preview_and_preserves_sync_progress() {
    with_app(exercise_switch);
}

fn with_app(test: impl AsyncFnOnce(&tauri::App<tauri::Wry>, &std::path::Path)) {
    let dir = tempfile::tempdir().unwrap();
    let app = crate::test_app_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(test(&app, dir.path()));
    drop(runtime);
    #[allow(deprecated)]
    drop(app.unmanage::<PluginManager>());
    #[allow(deprecated)]
    drop(app.unmanage::<AppState>());
    drop(app);
    dir.close().unwrap();
}

async fn exercise_switch(app: &tauri::App<tauri::Wry>, dir: &std::path::Path) {
    let state = isolated_test_state(dir);
    save_connection(&state, "one", None).await;
    let store = &state.memory.store;
    let db = &state.conversation_db;
    let cid = db.create_conversation("one", "test").unwrap().id;
    let memories =
        || memory_conversation_injected(app.state::<AppState>(), Some(cid.clone()), None);
    let progress = || store.progress(&cid).unwrap().map(|p| p.anchor_message_id);
    let save = |s: &str| db.save_message(&cid, "user", s, "0", None, None).unwrap();
    let reflect_now = || reflect(state.clone(), cid.clone(), Trigger::CatchUp);
    let add = serde_json::from_value(json!({"op":"add","scope":"user","kind":"fact",
        "title":"已有记忆","content":"已有正文"}))
    .unwrap();
    store
        .apply(&BatchContext::new(Source::User, None), &[add])
        .unwrap();
    let scope = ScopeContext::global_only();
    assert!(
        crate::memory::inject::section_for_main(&state, &cid, &scope)
            .await
            .contains("已有正文")
    );
    let first = save("建档");
    state.memory.attach_app(app.handle().clone());
    app.manage(state.clone());
    // 读不到本机选择时不能假定允许内置。
    let hidden = memories().await.unwrap();
    assert!(hidden.provider_unavailable && hidden.items.is_empty());
    reflect_now().await;
    assert!(progress().is_none());
    let mut settings = state.settings.read().await.clone();
    settings.memory_settings.enabled = false;
    state.settings.replace(settings.clone()).await.unwrap();
    let off = memories().await.unwrap();
    assert!(!off.enabled && !off.provider_unavailable && off.items.is_empty());
    settings.memory_settings.enabled = true;
    state.settings.replace(settings).await.unwrap();

    let host = PluginManager::new(dir);
    app.manage(host.clone());
    let item = install_memory_plugin(&host).await;
    let initial = memories().await.unwrap();
    assert!(initial.enabled && initial.frozen && initial.provider.is_none());
    assert_eq!(initial.items.len(), 1);
    reflect_now().await;
    assert_eq!(progress().as_deref(), Some(first.id.as_str()));
    let (server, mut requests) = model(&state).await;
    save(&"切换前的内置任务".repeat(50));
    let running = tokio::spawn(reflect_now());
    let limit = Duration::from_secs(5);
    let (request, blocked) = timeout(limit, requests.recv()).await.unwrap().unwrap();
    assert!(request.to_string().contains("切换前的内置任务"));
    host.select_provider(ProviderKind::Memory, String::new(), Some((&item).into()))
        .await
        .unwrap();
    // 切换立即中止模型；不靠模型返回或网络超时才能释放复盘闸门。
    timeout(limit, running).await.unwrap().unwrap();
    drop(blocked);
    assert_eq!(store.list_all().unwrap().len(), 1);
    assert!(store.notes_for_conversation(&cid).unwrap().is_empty());
    assert_eq!(progress().as_deref(), Some(first.id.as_str()));

    let check_hidden = |view: InjectedMemories| {
        assert!(view.enabled && view.items.is_empty() && !view.frozen);
        assert!(view.carried.is_empty() && view.section_chars == 0);
        assert!(!view.provider_unavailable);
        let binding = view.provider.unwrap();
        assert_eq!(binding.plugin_id.as_deref(), Some("demo.memory"));
        binding
    };
    assert!(check_hidden(memories().await.unwrap()).revision.is_some());
    let mut settings = state.settings.read().await.clone();
    settings.memory_settings.auto_reflect = false;
    state.settings.replace(settings.clone()).await.unwrap();
    save(&"插件期间的正文".repeat(50));
    reflect_now().await;
    assert_eq!(progress().as_deref(), Some(first.id.as_str()));
    host.change(
        item.manifest.id,
        item.revision,
        Change::Disable,
        vec![],
        "off".into(),
    )
    .await
    .unwrap();
    let broken = check_hidden(memories().await.unwrap());
    assert!(broken.revision.is_none());
    reflect_now().await;
    assert_eq!(progress().as_deref(), Some(first.id.as_str()));
    let overview = memory_overview(app.state::<AppState>(), None)
        .await
        .unwrap();
    assert_eq!(overview.items.unwrap().len(), 1, "内置管理页仍能直接查看");
    settings.memory_settings.enabled = false;
    state.settings.replace(settings.clone()).await.unwrap();
    let disabled = memories().await.unwrap();
    assert!(!disabled.enabled && disabled.provider.is_none() && disabled.items.is_empty());
    settings.memory_settings.enabled = true;
    settings.memory_settings.auto_reflect = true;
    state.settings.replace(settings).await.unwrap();

    // 会话的预览令牌不能用来改全局选择，即便当前跟随全局。
    let global = host.provider_binding(ProviderKind::Memory).await.unwrap();
    host.select_provider(ProviderKind::Memory, global.selection, None)
        .await
        .unwrap();
    let returned = host.provider_binding(ProviderKind::Memory).await.unwrap();
    assert!(memories().await.unwrap().frozen);
    timeout(limit, reflect_now()).await.unwrap();
    assert_eq!(progress().as_deref(), Some(first.id.as_str()));
    assert!(requests.try_recv().is_err());

    // 插件期的答复和工具跨越切换时刻才写入。用同刻但更早的 rowid 确认
    // 它们不因本段出现了一条新的用户消息而混入内置模型请求。
    let mut messages = db.load_messages(&cid).unwrap();
    let at = chrono::DateTime::from_timestamp_millis(returned.changed_at + 1).unwrap();
    for (role, content) in [
        ("assistant", "旧轮迟到的回复"),
        ("tool", "旧轮迟到的工具结果"),
    ] {
        let mut late = db
            .save_message(&cid, role, content, "0", None, None)
            .unwrap();
        late.created_at = at;
        messages.push(late);
    }
    let mut fresh = save(&"重新使用内置".repeat(50));
    fresh.created_at = at;
    messages.push(fresh.clone());
    db.replace_messages(&cid, &messages).unwrap();
    let running = tokio::spawn(reflect_now());
    let (request, release) = timeout(limit, requests.recv()).await.unwrap().unwrap();
    let body = request.to_string();
    assert!(body.contains("重新使用内置"));
    assert!(!body.contains("插件期间的正文") && !body.contains("切换前的内置任务"));
    assert!(!body.contains("旧轮迟到"));
    release.send(add_memory()).unwrap();
    timeout(limit, running).await.unwrap().unwrap();
    assert_eq!(progress().as_deref(), Some(fresh.id.as_str()));
    assert_eq!(store.list_all().unwrap().len(), 2);
    assert_eq!(store.notes_for_conversation(&cid).unwrap().len(), 1);
    server.abort();
    let _ = server.await;
    host.shutdown();
}

#[test]
fn plugin_reflection_is_opt_in_scoped_and_cancelled_before_write() {
    with_app(exercise_plugin);
}

// 观察真正交给 WASM 的输入。第一步发给本机测试服务，第二步根据它返回的
// list/apply 标记给出合法结果，不绕过安装、授权、选择和宿主调用链。
fn probe_module() -> String {
    let prefix = r#"{"http":{"route":"probe","body":"#;
    let list = json!({"result":{"items":[{
        "id":"one","scope":{"scope":"user","key":""},
        "kind":"fact","title":"插件记忆","content":"插件独有的正文",
        "inject":"full","pinned":false,"version":1
    }],"more":false}})
    .to_string();
    let apply = json!({"result":{"ids":["two"]}}).to_string();
    format!(
        r#"
        (data (i32.const 8192) {prefix:?})
        (data (i32.const 8448) "}}}}")
        (data (i32.const 8704) {list:?})
        (data (i32.const 12288) {apply:?})
        (global $sent (mut i32) (i32.const 0))
        (func (export "run") (param i32) (param $len i32) (result i32) (local $i i32)
            global.get $sent i32.eqz if
                i32.const 1 global.set $sent
                i32.const {n} i32.const 0 local.get $len memory.copy
                i32.const 0 i32.const 8192 i32.const {n} memory.copy
                local.get $len i32.const {n} i32.add i32.const 8448 i32.const 2 memory.copy
                local.get $len i32.const {overhead} i32.add return
            end
            loop $scan
                local.get $i i32.load i32.const 0x7473696c i32.eq if
                    i32.const 0 i32.const 8704 i32.const {list_len} memory.copy
                    i32.const {list_len} return
                end
                local.get $i i32.const 1 i32.add local.tee $i local.get $len i32.lt_u
                br_if $scan
            end
            i32.const 0 i32.const 12288 i32.const {apply_len} memory.copy
            i32.const {apply_len})"#,
        n = prefix.len(),
        overhead = prefix.len() + 2,
        list_len = list.len(),
        apply_len = apply.len(),
    )
}

async fn exercise_plugin(app: &tauri::App<tauri::Wry>, dir: &std::path::Path) {
    use crate::data::JsonStore;
    use axum::http::StatusCode;
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut state = isolated_test_state(dir);
    save_connection(&state, "private-host-id", None).await;
    let initial = state.settings.read().await.clone();
    state.settings = JsonStore::new(dir, initial, Some(state.data_changes.clone()));
    state.memory.attach_app(app.handle().clone());
    app.manage(state.clone());
    let host = PluginManager::new(dir);
    app.manage(host.clone());
    let db = &state.conversation_db;
    let store = &state.memory.store;
    let cid = db
        .create_conversation("private-host-id", "test")
        .unwrap()
        .id;
    let before = db
        .save_message(&cid, "user", &"旧库时期".repeat(70), "0", None, None)
        .unwrap();
    let builtin = serde_json::from_value(json!({
        "op":"add","scope":"user","kind":"fact","title":"内置","content":"内置独有的正文"
    }))
    .unwrap();
    store
        .apply(&BatchContext::new(Source::User, None), &[builtin])
        .unwrap();
    let (server, mut models) = model(&state).await;
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let endpoint = format!("http://{}/probe", listener.local_addr().unwrap());
    let (tx, mut calls) = mpsc::unbounded_channel();
    let fail = Arc::new(AtomicBool::new(false));
    let blocked = fail.clone();
    let gate = Arc::new(parking_lot::Mutex::new(None::<oneshot::Receiver<()>>));
    let waiting = gate.clone();
    let hold_next = || {
        let (release, wait) = oneshot::channel();
        *gate.lock() = Some(wait);
        release
    };
    let route = post(move |Json(body): Json<Value>| {
        let input = body["input"].clone();
        let reply = input["action"].clone();
        let pause = waiting.lock().take();
        tx.send(input).unwrap();
        let status = if blocked.load(Ordering::SeqCst) {
            StatusCode::SERVICE_UNAVAILABLE
        } else {
            StatusCode::OK
        };
        async move {
            if let Some(wait) = pause {
                let _ = wait.await;
            }
            (status, Json(json!({"which":reply})))
        }
    });
    let probe = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/probe", route))
            .await
            .unwrap()
    });
    let bytes = test_plugin_bundle("demo.reflect", "1.0.0", &probe_module(), |m| {
        m["api"] = json!("^2.5");
        m["actions"] = json!([]);
        m["permissions"] = json!({
            "required":["network:probe","provider:memory"],"optional":["memory.reflect"]
        });
        m["services"] = json!({
            "routes":[{"id":"probe","name":"回环","method":"POST","endpoint":endpoint}],
            "providers":[{"kind":"memory","op":2}]
        });
    });
    let check = host
        .inspect(async { Ok(bytes.clone()) }, "check".into())
        .await
        .unwrap();
    let mut grants = vec!["network:probe".into(), "provider:memory".into()];
    let item = host
        .install(
            async { Ok(bytes) },
            check.digest,
            None,
            grants.clone(),
            "install".into(),
        )
        .await
        .unwrap();
    let kind = ProviderKind::Memory;
    host.select_provider(kind, String::new(), Some((&item).into()))
        .await
        .unwrap();
    let first = host.provider_binding(kind).await.unwrap();

    // 明确在当前授权之后落库，避免 Windows 毫秒时间粒度导致同刻写入被跳过。
    let save = |text: &str, stamp: i64| {
        let mut messages = db.load_messages(&cid).unwrap();
        let mut row = db
            .save_message(&cid, "user", &text.repeat(80), "0", None, None)
            .unwrap();
        row.created_at = chrono::DateTime::from_timestamp_millis(stamp).unwrap();
        let id = row.id.clone();
        messages.push(row);
        db.replace_messages(&cid, &messages).unwrap();
        id
    };
    let limit = Duration::from_secs(8);
    let now = || reflect(state.clone(), cid.clone(), Trigger::CatchUp);
    let progress = || {
        store
            .plugin_progress(&cid)
            .unwrap()
            .map(|p| p.anchor_message_id)
    };
    save("未授权-测试序列1", first.changed_at + 1);
    timeout(limit, now()).await.unwrap();
    assert!(progress().is_none() && calls.try_recv().is_err() && models.try_recv().is_err());
    grants.push("memory.reflect".into());
    let item = host
        .change(
            item.manifest.id,
            item.revision,
            Change::Enable,
            grants,
            "grant".into(),
        )
        .await
        .unwrap()
        .unwrap();
    host.select_provider(kind, first.selection, Some((&item).into()))
        .await
        .unwrap();
    let current = host.provider_binding(kind).await.unwrap();
    let t = current.changed_at.max(first.changed_at + 1);
    let mut settings = state.settings.read().await.clone();
    settings.memory_settings.auto_reflect = false;
    state.settings.replace(settings.clone()).await.unwrap();
    let disabled = save("复盘关闭", t + 1);
    timeout(limit, now()).await.unwrap();
    assert_eq!(progress(), Some(disabled.clone()));
    assert!(calls.try_recv().is_err() && models.try_recv().is_err());
    settings.memory_settings.auto_reflect = true;
    state.settings.replace(settings.clone()).await.unwrap();
    let accepted = save("新库的转写", t + 2);
    // 服务读取失败时不推进，后续可重试。始终不读内置库。
    fail.store(true, Ordering::SeqCst);
    timeout(limit, now()).await.unwrap();
    assert_eq!(calls.try_recv().unwrap()["action"], "list");
    assert!(models.try_recv().is_err());
    assert_eq!(progress(), Some(disabled));
    fail.store(false, Ordering::SeqCst);
    let work = tokio::spawn(now());
    let (request, release) = timeout(limit, models.recv()).await.unwrap().unwrap();
    let body = request.to_string();
    assert!(body.contains("插件独有的正文") && body.contains("新库的转写"));
    for old in ["内置独有的正文", "旧库时期", "未授权-测试序列1", "复盘关闭"]
    {
        assert!(!body.contains(old), "旧内容不应交给复盘模型");
    }
    let list = calls.try_recv().unwrap();
    assert_eq!(list["action"], "list");
    release.send(add_memory()).unwrap();
    timeout(limit, work).await.unwrap().unwrap();
    let apply = calls.try_recv().unwrap();
    assert_eq!(apply["action"], "apply");
    assert_eq!(apply["source"], "reflection");
    assert_eq!(apply["ops"][0]["title"], "新复盘");
    assert_eq!(apply["scopes"], list["scopes"]);
    for wire in [&list, &apply] {
        for local in ["private-host-id", "新库的转写", &cid, &accepted, &before.id] {
            assert!(
                !wire.to_string().contains(local),
                "复盘插件不应获取原标识或聊天正文"
            );
        }
    }
    assert_eq!(progress(), Some(accepted));
    assert!(store.progress(&cid).unwrap().is_none());
    assert!(store.notes_for_conversation(&cid).unwrap().is_empty());
    assert_eq!(store.list_all().unwrap().len(), 1);
    timeout(limit, now()).await.unwrap();
    assert!(models.try_recv().is_err() && calls.try_recv().is_err());

    // 请求已经交给记忆服务但返回失败时，不能因下一次触发而重复提交。
    let sent = save("写入不可确认", t + 3);
    let work = tokio::spawn(now());
    let (_, release) = timeout(limit, models.recv()).await.unwrap().unwrap();
    assert_eq!(calls.try_recv().unwrap()["action"], "list");
    fail.store(true, Ordering::SeqCst);
    release.send(add_memory()).unwrap();
    timeout(limit, work).await.unwrap().unwrap();
    assert_eq!(calls.try_recv().unwrap()["action"], "apply");
    assert_eq!(progress(), Some(sent.clone()));
    fail.store(false, Ordering::SeqCst);
    timeout(limit, now()).await.unwrap();
    assert!(models.try_recv().is_err() && calls.try_recv().is_err());

    // 中途关闭总开关不等模型返回，取消这次写入，保留上一次确认的进度。
    save("等待期间关闭", t + 4);
    let work = tokio::spawn(now());
    let (_, release) = timeout(limit, models.recv()).await.unwrap().unwrap();
    assert_eq!(calls.try_recv().unwrap()["action"], "list");
    settings.memory_settings.enabled = false;
    state.settings.replace(settings.clone()).await.unwrap();
    timeout(limit, work).await.unwrap().unwrap();
    drop(release);
    assert_eq!(progress(), Some(sent.clone()));
    assert!(calls.try_recv().is_err());
    settings.memory_settings.enabled = true;
    state.settings.replace(settings).await.unwrap();

    // 切换服务中止正在等待的模型，不能写到原服务或新选的内置库。
    save("等待期间换库", t + 5);
    let work = tokio::spawn(now());
    let (_, release) = timeout(limit, models.recv()).await.unwrap().unwrap();
    assert_eq!(calls.try_recv().unwrap()["action"], "list");
    host.select_provider(kind, current.selection, None)
        .await
        .unwrap();
    timeout(limit, work).await.unwrap().unwrap();
    drop(release);
    assert_eq!(progress(), Some(sent));
    assert!(calls.try_recv().is_err());
    assert!(store.progress(&cid).unwrap().is_none());
    assert_eq!(store.list_all().unwrap().len(), 1);

    // 全局已切回内置，当前对话通过独立组合使用插件。仅组合生效后的新回合可复盘。
    let choices = ProviderKind::ALL.map(|kind| {
        json!({
            "kind":kind,"pluginId":(kind == ProviderKind::Memory).then_some(&item.manifest.id)
        })
    });
    let save_profile = serde_json::from_value(json!({"op":"save","profile":{
        "name":"会话记忆","plugins":[{"id":item.manifest.id,"revision":item.revision}],
        "providers":choices
    }}))
    .unwrap();
    let profiles = serde_json::to_value(
        host.change_profile(cid.clone(), save_profile)
            .await
            .unwrap(),
    )
    .unwrap();
    let profile = &profiles["profiles"][0];
    let activate = serde_json::from_value(json!({"op":"select","selection":profiles["selection"],
        "id":profile["id"],"revision":profile["revision"]
    }))
    .unwrap();
    host.change_profile(cid.clone(), activate).await.unwrap();
    let scoped = host.conversation_binding(&cid, kind).await.unwrap();
    assert!(host
        .provider_binding(kind)
        .await
        .unwrap()
        .plugin_id
        .is_none());
    assert_eq!(scoped.plugin_id.as_ref(), Some(&item.manifest.id));
    let stamp = scoped.changed_at.max(t + 5) + 1;
    let accepted = save("会话组合的转写", stamp);
    let work = tokio::spawn(now());
    let (request, release) = timeout(limit, models.recv()).await.unwrap().unwrap();
    assert_eq!(calls.try_recv().unwrap()["action"], "list");
    let body = request.to_string();
    assert!(body.contains("会话组合的转写") && !body.contains("等待期间换库"));
    release.send(add_memory()).unwrap();
    timeout(limit, work).await.unwrap().unwrap();
    assert_eq!(calls.try_recv().unwrap()["action"], "apply");
    assert_eq!(progress(), Some(accepted.clone()));
    assert!(store.progress(&cid).unwrap().is_none());
    assert_eq!(store.list_all().unwrap().len(), 1);

    // 用户在插件读取、模型提炼、编辑前重新读取版本这三个时机调整分组。
    // 不发变更通知，验证提交前确实再读了现状，而非仅靠监听。
    let regroup = async |group: &str| save_connection(&state, "private-host-id", Some(group)).await;
    regroup("A").await;
    let pending = save("主机分组已变化", stamp + 1);
    let gate = hold_next();
    let work = tokio::spawn(now());
    assert_eq!(
        timeout(limit, calls.recv()).await.unwrap().unwrap()["action"],
        "list"
    );
    regroup("B").await;
    gate.send(()).unwrap();
    timeout(limit, work).await.unwrap().unwrap();
    assert!(models.try_recv().is_err() && calls.try_recv().is_err());
    assert_eq!(progress(), Some(accepted.clone()));

    let work = tokio::spawn(now());
    let (_, release) = timeout(limit, models.recv()).await.unwrap().unwrap();
    assert_eq!(calls.try_recv().unwrap()["action"], "list");
    regroup("C").await;
    release
        .send(json!({"op":"add","scope":"group","title":"旧分组","content":"不能写入"}))
        .unwrap();
    timeout(limit, work).await.unwrap().unwrap();
    assert!(calls.try_recv().is_err());
    assert_eq!(progress(), Some(accepted.clone()));

    for change_group in [true, false] {
        let work = tokio::spawn(now());
        let (_, release) = timeout(limit, models.recv()).await.unwrap().unwrap();
        assert_eq!(calls.try_recv().unwrap()["action"], "list");
        let gate = hold_next();
        release
            .send(json!({"op":"update","id":"one","title":"复盘更新"}))
            .unwrap();
        assert_eq!(
            timeout(limit, calls.recv()).await.unwrap().unwrap()["action"],
            "list"
        );
        if change_group {
            regroup("D").await;
        } else {
            state
                .settings
                .mutate_transient(|s| s.memory_settings.auto_reflect = false)
                .await;
        }
        gate.send(()).unwrap();
        timeout(limit, work).await.unwrap().unwrap();
        assert!(calls.try_recv().is_err());
        assert_eq!(progress(), Some(accepted.clone()));
    }
    state
        .settings
        .mutate_transient(|s| s.memory_settings.auto_reflect = true)
        .await;
    let work = tokio::spawn(now());
    let (request, release) = timeout(limit, models.recv()).await.unwrap().unwrap();
    assert!(request.to_string().contains("分组：D"));
    assert_eq!(calls.try_recv().unwrap()["action"], "list");
    release
        .send(json!({"op":"add","scope":"group","title":"新分组","content":"可以写入"}))
        .unwrap();
    timeout(limit, work).await.unwrap().unwrap();
    assert_eq!(calls.try_recv().unwrap()["action"], "apply");
    assert_eq!(progress(), Some(pending.clone()));

    // 模型等候期间删除已保存的服务器，保留的对话既不能再提交，也不应再次送入插件。
    save("服务器即将删除", stamp + 2);
    let work = tokio::spawn(now());
    let (_, release) = timeout(limit, models.recv()).await.unwrap().unwrap();
    assert_eq!(calls.try_recv().unwrap()["action"], "list");
    state
        .connection_store
        .mutate_transient(|s| assert!(s.remove("private-host-id")))
        .await;
    assert_eq!(
        db.mark_connection_deleted("private-host-id", None, None)
            .unwrap(),
        1
    );
    release.send(add_memory()).unwrap();
    timeout(limit, work).await.unwrap().unwrap();
    timeout(limit, now()).await.unwrap();
    assert!(calls.try_recv().is_err() && models.try_recv().is_err());
    assert_eq!(progress(), Some(pending));
    for task in [server, probe] {
        task.abort();
        let _ = task.await;
    }
    host.shutdown();
}
