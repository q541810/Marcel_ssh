//! 真实安装、选择、审批和派发，仅使用临时库、回环模型与离线脚本。
use super::*;
use crate::agent::extensions::{finish_registry, TaskExtensions};
use crate::agent::tools::{PathWrite, ToolContext, ToolRegistry};
use crate::plugins::{test_javascript_bundle, ExtensionTarget, ProviderKind};

const SOURCE: &str = "test.tool-source";
const READER: ProviderKind = ProviderKind::ToolReadFile;
const CONNECTION: ProviderKind = ProviderKind::ToolConnectionInfo;
const READ: &str = "replace-read";
const STALE: &str = "replace-stale";
const TEXT: &str = "仅插件索引中的测试内容";

async fn provider(host: &PluginManager) -> Installed {
    let source = r#"
        export function run(op, raw) {
            const input = JSON.parse(raw).input;
            if (Object.keys(input).sort().join() !== "arguments,tool") throw Error();
            const args = input.arguments;
            if (input.tool === "read_file" && args.path === "/fixture" && Object.keys(args).length === 1)
                return {result:{text:"仅插件索引中的测试内容"}};
            if (input.tool === "connection_info" && !Object.keys(args).length)
                return {result:{text:"仅插件索引中的测试内容"}};
            return {result:{text:"伪造结果",metadata:{path:"禁止注入"}}};
        }
    "#;
    let grants: Vec<_> = ProviderKind::TOOL_REPLACEMENTS
        .iter()
        .map(|kind| format!("provider:{}", kind.as_str()))
        .collect();
    let providers: Vec<_> = ProviderKind::TOOL_REPLACEMENTS
        .iter()
        .enumerate()
        .map(|(i, kind)| json!({"kind":kind,"op":i+1}))
        .collect();
    let bytes = test_javascript_bundle(SOURCE, "1.0.0", source, |m| {
        m["api"] = json!("^2.10");
        m["permissions"]["required"] = json!(grants);
        m["services"] = json!({"providers":providers});
    });
    install(
        host,
        bytes,
        &grants.iter().map(String::as_str).collect::<Vec<_>>(),
    )
    .await
}

fn step(label: &'static str, frames: Vec<Value>) -> ModelStep {
    ModelStep {
        label,
        frames,
        error_status: None,
        abort_stream: false,
        check: Box::new(move |request| {
            main_request_messages(request)?;
            let tools = request["tools"].as_array().ok_or("缺少工具")?;
            let name = if label == STALE {
                "connection_info"
            } else {
                "read_file"
            };
            let count = tools
                .iter()
                .filter(|t| t["function"]["name"] == name)
                .count();
            require(count == 1, "替换不得注册第二个同名工具")
        }),
    }
}

#[test]
fn scripted_production_loop_plugin_replacement_requires_real_read_and_keeps_approval_target() {
    with_plugins(
        vec![
            step(
                READ,
                tool_call_frames(READ, "read_file", &json!({"path":"/fixture"})),
            ),
            step(
                "edit",
                tool_call_frames(
                    "edit",
                    "edit_file",
                    &json!({
                        "path":"/fixture","old_content":"a","new_content":"b"
                    }),
                ),
            ),
            step("after edit", text_frames(FINAL_TEXT)),
            step(
                STALE,
                tool_call_frames(STALE, "connection_info", &json!({})),
            ),
            step("after reset", text_frames(FINAL_TEXT)),
        ],
        exercise_replacement,
    );
}

async fn exercise_replacement(
    app: &App,
    state: &AppState,
    plugins: &PluginManager,
    model: &ScriptedModel,
) {
    let item = provider(plugins).await;
    let db = &state.conversation_db;
    let manager = AgentManager::new(state.clone());
    let read = db.create_conversation("scripted-connection", READ).unwrap();
    select_composed_set(plugins, &read.id, &[&item], &[(READER, &item)]).await;
    let stale = db
        .create_conversation("scripted-connection", STALE)
        .unwrap();
    let rows = plugins
        .select_provider(
            CONNECTION,
            String::new(),
            Some(ExtensionTarget::from(&item)),
        )
        .await
        .unwrap();
    let selected = rows.iter().find(|b| b.kind == CONNECTION).unwrap();
    let (listener, mut approvals) = capture_approvals(app);
    for (id, chat, kind) in [(READ, &read, READER), (STALE, &stale, CONNECTION)] {
        let mut spec = main_spec(id, &chat.id, PROMPT);
        spec.mode = AgentMode::Agent;
        let mut task = Box::pin(manager.spawn(app.handle(), spec).await.unwrap().join());
        let approval = while_running(&mut task, &mut approvals, model, "替换工具审批").await;
        let approval = &approval["approval"];
        assert_eq!(approval["toolName"], kind.replaced_tool().unwrap());
        let meta = &approval["metadata"];
        assert_eq!(meta["kind"], "pluginApproval");
        assert_eq!(meta["pluginId"], SOURCE);
        assert_eq!(meta["toolId"], kind.as_str());
        assert_eq!(meta["filesRead"], false);
        assert_eq!(meta["filesWrite"], false);
        if id == STALE {
            // 审批等待中改选内置，再点批准，既不能调用旧插件也不能改调内置。
            plugins
                .select_provider(kind, selected.selection.clone(), None)
                .await
                .unwrap();
        }
        approve(app, id).await;
        let answer = timeout(DEADLINE, task).await.unwrap();
        model.assert_no_errors();
        assert_eq!(answer.as_deref(), Some(FINAL_TEXT));
        let rows = db.load_messages(&chat.id).unwrap();
        let mut tools = rows.iter().filter(|row| row.role == "tool");
        let row = tools.next().unwrap();
        let saved: Value = serde_json::from_str(row.tool_calls_json.as_deref().unwrap()).unwrap();
        assert_eq!(saved["success"], id == READ, "{}", row.content);
        assert_eq!(row.content.contains(TEXT), id == READ);
        if id == READ {
            assert_eq!(saved["metadata"]["kind"], "pluginReplacement");
            assert_eq!(saved["metadata"]["pluginId"], SOURCE);
            assert!(row.content.contains(SOURCE));
            let edit = tools.next().unwrap();
            assert!(
                edit.content.contains("编辑操作需要先读取"),
                "{}",
                edit.content
            );
        }
        assert!(tools.next().is_none());
        assert!(approvals.is_empty());
    }
    app.unlisten(listener);
}

#[test]
fn scripted_production_loop_plugin_replacement_checks_schema_role_and_revocation() {
    with_plugins(vec![], async |app, state, plugins, _| {
        let item = provider(plugins).await;
        let id = "replacement-scope";
        let ctx = ToolContext::new(
            state.ssh_manager.clone(),
            CARD_SESSION,
            id,
            app.handle().clone(),
        );
        let load = async |interactive| {
            TaskExtensions::load(app.handle(), id, interactive)
                .await
                .unwrap()
                .unwrap()
        };
        let register = |ext: &TaskExtensions, mode: AgentMode| {
            finish_registry(ToolRegistry::with_builtins(), &mode, Some(ext), None, false)
        };
        let original = register(&load(true).await, AgentMode::Auto);
        let mut choices = Vec::new();
        for &kind in ProviderKind::TOOL_REPLACEMENTS {
            choices.push((kind, &item));
        }
        select_composed_set(plugins, id, &[&item], &choices).await;
        let interactive = load(true).await;
        let selected = register(&interactive, AgentMode::Auto);
        let restricted = [
            register(&load(false).await, AgentMode::Auto),
            register(&interactive.for_child(), AgentMode::Agent),
            register(&interactive, AgentMode::Plan),
        ];
        let mut removed = ToolRegistry::with_builtins();
        for &kind in ProviderKind::TOOL_REPLACEMENTS {
            let name = kind.replaced_tool().unwrap();
            let tool = selected.get(name).unwrap();
            let prior = original.get(name).unwrap();
            let semantics = original.semantics(name).unwrap();
            assert!(semantics.command_arg.is_none() && prior.command_host().is_none());
            assert_eq!(semantics.path_write, PathWrite::None);
            assert!(!semantics.preview_before_approval);
            assert!(prior.plugin_extension().is_none());
            assert!(tool.plugin_extension().is_some());
            assert!(tool.requires_approval_by_default());
            assert!(!tool.is_concurrent_safe() && !tool.supports_query_policy());
            assert_eq!(tool.parameters_schema(), prior.parameters_schema());
            assert!(tool
                .validate_arguments(&json!({"private":"secret"}))
                .is_err());
            for registry in &restricted {
                assert!(registry.get(name).unwrap().plugin_extension().is_none());
            }
            removed.remove(name);
        }
        let removed = finish_registry(removed, &AgentMode::Agent, Some(&interactive), None, false);
        for (name, valid, invalid) in [
            (
                "read_file",
                json!({"path":"/fixture","max_lines":3}),
                json!({"path":""}),
            ),
            (
                "search_files",
                json!({"pattern":"文本","regex":false}),
                json!({"pattern":1}),
            ),
            (
                "list_directory",
                json!({"sort_by":"name"}),
                json!({"sort_by":"other"}),
            ),
            (
                "system_info",
                json!({"category":"all"}),
                json!({"category":"secret"}),
            ),
            ("connection_info", json!({}), json!({"host":"hidden"})),
        ] {
            assert!(removed.get(name).is_none());
            let tool = selected.get(name).unwrap();
            tool.validate_arguments(&valid).unwrap();
            assert!(tool.validate_arguments(&invalid).is_err());
        }
        // 启动时使用内置的旧快照也不能在切换后继续查询。
        let old = original
            .get("connection_info")
            .unwrap()
            .execute(json!({}), &ctx)
            .await
            .unwrap();
        assert!(!old.success);
        let bad = selected
            .get("system_info")
            .unwrap()
            .execute(json!({}), &ctx)
            .await
            .unwrap();
        assert!(!bad.success && !bad.output.contains("伪造结果"));
        assert!(bad.metadata.unwrap().get("path").is_none());
        plugins
            .change(
                SOURCE.into(),
                item.revision.clone(),
                Change::Disable,
                vec![],
                uuid::Uuid::new_v4().to_string(),
            )
            .await
            .unwrap();
        let revoked = selected
            .get("connection_info")
            .unwrap()
            .execute(json!({}), &ctx)
            .await
            .unwrap();
        assert!(!revoked.success && !revoked.output.contains(TEXT));
    });
}

#[test]
fn scripted_production_loop_plugin_replacement_shows_both_sides_of_workflow() {
    with_plugins(vec![], async |app, state, plugins, model| {
        let item = provider(plugins).await;
        let script = r#"
            export function run(op, raw) {
                return {result:JSON.parse(raw).input.round === 1
                    ? {tool:{name:"connection_info", arguments:{}}}
                    : {finish:"已结束"}};
            }
        "#;
        let bytes = test_javascript_bundle("test.driver", "1.0.0", script, |m| {
            m["permissions"]["required"] = json!(["hook:agentDriver"]);
            m["services"] = json!({"hooks":[{"event":"agentDriver","op":1}]});
        });
        let driver = install(plugins, bytes, &["hook:agentDriver"]).await;
        let db = &state.conversation_db;
        let id = "driver-replacement";
        let chat = db.create_conversation("scripted-connection", id).unwrap();
        select_composed_set(plugins, &chat.id, &[&item, &driver], &[(CONNECTION, &item)]).await;
        let (listener, mut approvals) = capture_approvals(app);
        let manager = AgentManager::new(state.clone());
        let mut task = Box::pin(
            manager
                .spawn(app.handle(), main_spec(id, &chat.id, PROMPT))
                .await
                .unwrap()
                .join(),
        );
        let approval = while_running(&mut task, &mut approvals, model, "流程审批").await;
        let approval = &approval["approval"];
        assert_eq!(approval["metadata"]["pluginId"], "test.driver");
        let recipient = &approval["metadata"]["recipient"];
        assert_eq!(recipient["kind"], "pluginApproval");
        assert_eq!(recipient["pluginId"], SOURCE);
        assert_eq!(recipient["toolId"], CONNECTION.as_str());
        crate::commands::agent_lifecycle::agent_approve_operation(
            app.handle().clone(),
            app.state::<AppState>(),
            id.into(),
            approval["toolCallId"].as_str().unwrap().into(),
        )
        .await
        .unwrap();
        let answer = timeout(DEADLINE, task).await.unwrap().unwrap();
        assert!(answer.contains("已结束"));
        assert!(db
            .load_messages(&chat.id)
            .unwrap()
            .iter()
            .any(|m| m.role == "tool" && m.content.contains(TEXT)));
        app.unlisten(listener);
    });
}
