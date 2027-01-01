//! 隔离的桌面命令回归。只有对话组合选用两项服务，全局仍为内置。
//! 测试模型只允许主聊天的一条脚本请求，压缩时清空模型列表。
use super::*;
use crate::plugins::ProviderKind::{ConversationTitle, HistorySummary};

#[test]
fn scripted_production_loop_plugin_history() {
    let step = ModelStep {
        label: "chat only",
        frames: text_frames(FINAL_TEXT),
        error_status: None,
        abort_stream: false,
        check: Box::new(|request| main_request_messages(request).map(|_| ())),
    };
    with_plugins(vec![step], exercise_history);
}

async fn exercise_history(
    app: &App,
    state: &AppState,
    plugins: &PluginManager,
    model: &ScriptedModel,
) {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let endpoint = format!("http://{}/probe", listener.local_addr().unwrap());
    let (tx, mut observed) = mpsc::unbounded_channel();
    let router = Router::new().route(
        "/probe",
        post(move |Json(body): Json<Value>| {
            let _ = tx.send(body["input"].clone());
            async { Json(json!({"ok":true})) }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let code = probe_wat(&[
        (10, json!({"title":"插件命名"})),
        (11, json!({"summary":"组合中的新摘要"})),
    ]);
    let grants = [
        "network:probe",
        "provider:conversationTitle",
        "provider:historySummary",
    ];
    let bytes = test_plugin_bundle("test.history", "1.0.0", &code, |m| {
        m["api"] = json!("^2.7");
        m["actions"] = json!([]);
        m["permissions"] = json!({"required":grants, "optional":[]});
        m["services"] = json!({
            "routes":[{"id":"probe","name":"测试回环","method":"POST","endpoint":endpoint}],
            "providers":[{"kind":ConversationTitle,"op":10},{"kind":HistorySummary,"op":11}]
        });
    });
    let item = install(plugins, bytes, &grants).await;
    let db = &state.conversation_db;
    let chat = db.create_conversation("test-connection", "新会话").unwrap();
    select_composed_set(
        plugins,
        &chat.id,
        &[&item],
        &[(ConversationTitle, &item), (HistorySummary, &item)],
    )
    .await;
    let events = crate::record_test_events(app.handle());
    let manager = AgentManager::new(state.clone());
    let text = "看一下文档";
    let attached = "隐藏附件".repeat(900);
    let mut spec = main_spec(
        "plugin-history",
        &chat.id,
        &format!("{text}\n\n===== 文件名: doc =====\n{attached}"),
    );
    spec.user_input = Some(json!({
        "version":1, "text":text,
        "textAttachments":[{"id":"doc","name":"doc","content":attached}]
    }));
    let task = manager.spawn(app.handle(), spec).await.unwrap();
    let reply = timeout(DEADLINE, task.join()).await.unwrap();
    model.assert_no_errors();
    assert_eq!(reply.as_deref(), Some(FINAL_TEXT));
    assert_eq!(
        db.get_conversation(&chat.id).unwrap().unwrap().title,
        "插件命名"
    );
    let rows = db.load_messages(&chat.id).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(observed.try_recv().unwrap(), json!({"text":text}));
    assert!(events.lock().iter().any(|event| {
        let data = &event["data"];
        data["type"] == "conversationTitle"
            && data["title"] == "插件命名"
            && data["conversationId"] == chat.id
            && data["dbId"] == rows[0].id
    }));

    state
        .settings
        .mutate_transient(|settings| settings.llm_registry.models.clear())
        .await;
    let result = crate::commands::agent_compact::agent_compact_conversation(
        app.handle().clone(),
        app.state::<AppState>(),
        chat.id.clone(),
        "history-compact".into(),
        snapshot_from_rows(&rows),
    )
    .await
    .unwrap();
    assert!(result.compacted, "{:?}", result.reason);
    assert_eq!(result.summary.as_deref(), Some("组合中的新摘要"));
    assert_eq!(
        observed.try_recv().unwrap(),
        json!({"messages":[
            {"role":"user","text":text}, {"role":"assistant","text":FINAL_TEXT}
        ]})
    );
    assert!(observed.is_empty());
    assert_eq!(model.requests().len(), 1);
    assert_eq!(db.load_messages(&chat.id).unwrap().len(), 3);
    server.abort();
}
