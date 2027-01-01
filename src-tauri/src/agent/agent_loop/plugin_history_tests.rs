//! 隔离的桌面命令回归。只有对话组合选用两项服务，全局仍为内置。
//! 测试模型只允许主聊天的一条脚本请求，压缩时清空模型列表。
use super::*;
use crate::plugins::ProviderKind::{ConversationTitle, HistorySummary};

/// 两个处理者用与插件名相反的组合顺序。第二个 historyView 不能读到第一份摘要，
/// 但后续 contextAssembly 可以凭编号重排。以实际请求与重新载入的会话核对两份视图。
#[test]
fn scripted_production_loop_plugin_assembly() {
    let step = ModelStep {
        label: "assembled chat",
        frames: text_frames(FINAL_TEXT),
        error_status: None,
        abort_stream: false,
        check: Box::new(|request| {
            let messages = main_request_messages(request)?;
            let material = messages
                .iter()
                .filter(|m| m["role"] == "user")
                .map(|m| m["content"].as_str().unwrap_or_default())
                .collect::<Vec<_>>();
            let view = material.join("\n");
            let mut rest = view.as_str();
            for expected in ["参考 832", "概要 576", "补充 172", "第三问 388", PROMPT] {
                rest = rest
                    .split_once(expected)
                    .ok_or("主请求缺少重排后的用户上下文")?
                    .1;
            }
            let wire = request.to_string();
            require(
                !wire.contains("第一问 139")
                    && !wire.contains("第二问 527")
                    && !wire.contains("第一答 173")
                    && !wire.contains("第二答 654")
                    && wire.contains("第三答 965"),
                "旧轮必须整轮替换或保留",
            )
        }),
    };
    with_plugins(vec![step], exercise_assembly);
}

async fn exercise_assembly(
    app: &App,
    state: &AppState,
    plugins: &PluginManager,
    model: &ScriptedModel,
) {
    use crate::agent::task::TurnState;
    use crate::plugins::test_javascript_bundle;
    let owner = r#"
        export function run(op, raw) {
            const {turns, blocks} = JSON.parse(raw).input;
            if (op === 1) {
                if (turns.length !== 3 || turns[0].messages[0].text !== "第一问 139") throw Error();
                return {result:{turns:[{index:turns[2].index},{index:turns[0].index,summary:"概要 576"}]}};
            }
            if (op === 3) return {result:{context:"参考 832"}};
            if (blocks.map(b=>b.kind).join() !== "fixed,turn,summary,task,reference") throw Error();
            return {result:{blocks:[{index:0},{index:4},{index:2},{text:"补充 172"},{index:1},{index:3}]}};
        }
    "#;
    let next = r#"
        export function run(op, raw) {
            const {turns, blocks} = JSON.parse(raw).input;
            if (op === 1) {
                if (turns.length !== 1 || turns[0].index !== 2 || turns[0].messages[0].text !== "第三问 388") throw Error();
            } else if (blocks.map(b=>b.kind).join() !== "fixed,reference,summary,reference,turn,task" ||
                       blocks.some((b,i)=>b.index !== i || b.text !== undefined)) throw Error();
            return {result:{}};
        }
    "#;
    let mut items = vec![];
    for (id, source) in [("test.z-history", owner), ("test.a-history", next)] {
        let mut grants = vec!["hook:historyView", "hook:contextAssembly"];
        let mut hooks = vec![
            json!({"event":"historyView","op":1}),
            json!({"event":"contextAssembly","op":2}),
        ];
        if id == "test.z-history" {
            grants.push("hook:requestTransform");
            hooks.push(json!({"event":"requestTransform","op":3}));
        }
        let bytes = test_javascript_bundle(id, "1.0.0", source, |m| {
            m["permissions"]["required"] = json!(grants);
            m["services"] = json!({"hooks":hooks});
        });
        items.push(install(plugins, bytes, &grants).await);
    }
    let db = &state.conversation_db;
    let chat = db
        .create_conversation("test-connection", "编排历史")
        .unwrap();
    select_control_set(plugins, &chat.id, &[&items[0], &items[1]]).await;
    for (question, answer) in [
        ("第一问 139", "第一答 173"),
        ("第二问 527", "第二答 654"),
        ("第三问 388", "第三答 965"),
    ] {
        for (role, text) in [("user", question), ("assistant", answer)] {
            let row = db
                .save_message(&chat.id, role, text, "2026-01-01T00:00:00Z", None, None)
                .unwrap();
            if role == "user" {
                db.set_message_turn_state(&row.id, TurnState::Completed)
                    .unwrap();
            }
        }
    }
    let before = db.load_messages(&chat.id).unwrap();
    let mut spec = main_spec("plugin-assembly", &chat.id, PROMPT);
    spec.history = db
        .resolve_llm_history(&chat.id, &snapshot_from_rows(&before))
        .unwrap();
    let manager = AgentManager::new(state.clone());
    let task = manager.spawn(app.handle(), spec).await.unwrap();
    let reply = timeout(DEADLINE, task.join()).await.unwrap();
    model.assert_no_errors();
    assert_eq!(reply.as_deref(), Some(FINAL_TEXT));
    let after = db.load_messages(&chat.id).unwrap();
    assert_eq!(after.len(), before.len() + 2);
    for (old, restored) in before.iter().zip(&after) {
        assert_eq!(old.id, restored.id);
        assert_eq!(old.content, restored.content);
    }
    assert_eq!(after[before.len()].content, PROMPT);
    assert_eq!(after.last().unwrap().content, FINAL_TEXT);
}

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
