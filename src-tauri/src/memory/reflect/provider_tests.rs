//! 使用生产定时器、插件包、SQLite 和无窗口宿主。模型只连接本机测试回环。
#![cfg(target_os = "windows")]

use super::*;
use crate::agent::agent_loop::isolated_test_state;
use crate::commands::memory::{memory_conversation_injected, memory_overview, InjectedMemories};
use crate::plugins::{test_plugin_bundle, Change, Installed, PluginManager, ProviderKind};
use axum::{routing::post, Json, Router};
use serde_json::Value;
use std::sync::Arc;
use tauri::Manager;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{advance, timeout};

#[tokio::test(start_paused = true)]
async fn pending_end_is_taken_once_outside_lock_and_discarded_when_superseded() {
    let dir = tempfile::tempdir().unwrap();
    let state = isolated_test_state(dir.path());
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

/// 模型先交出收到的正文，测试明确放行后才返回一条写入操作。
async fn model(
    state: &AppState,
) -> (
    tokio::task::JoinHandle<()>,
    mpsc::UnboundedReceiver<(Value, oneshot::Sender<()>)>,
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
            let _ = wait.await;
            let text = json!({"ops":[{"op":"add","scope":"user","kind":"fact",
                "title":"新复盘","content":"内置回复"}]})
            .to_string();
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

#[test]
fn switching_memory_stops_reflection_hides_old_preview_and_preserves_sync_progress() {
    let dir = tempfile::tempdir().unwrap();
    let app = crate::test_app_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(exercise_switch(&app, dir.path()));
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

    host.select_provider(ProviderKind::Memory, broken.selection, None)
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
    release.send(()).unwrap();
    timeout(limit, running).await.unwrap().unwrap();
    assert_eq!(progress().as_deref(), Some(fresh.id.as_str()));
    assert_eq!(store.list_all().unwrap().len(), 2);
    assert_eq!(store.notes_for_conversation(&cid).unwrap().len(), 1);
    server.abort();
    let _ = server.await;
    host.shutdown();
}
