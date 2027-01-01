//! 临时库与进程内脚本模型。两条渠道均指向同一个回环夹具，不使用外部服务。
use super::*;
use crate::plugins::{ExtensionTarget, ProviderKind};

const KIND: ProviderKind = ProviderKind::ModelRouting;
const OTHER: &str = "other-model-id";
const NAME: &str = "alternate-scripted-model";

async fn router(plugins: &PluginManager, id: &str, retry: bool) -> Installed {
    // 一份固定应答，另一份只在收到重试阶段时申请改用候选 1。
    let first = if retry {
        json!({})
    } else {
        json!({"candidate":1})
    };
    let first = json!({"result":first}).to_string();
    let next = json!({"result":{"candidate":1}}).to_string();
    let wat = format!(
        r#"(data (i32.const 8192) {first:?})
        (data (i32.const 12288) {next:?})
        (func (export "run") (param i32) (param $len i32) (result i32) (local $i i32)
            loop $scan
                local.get $i i64.load align=1 i64.const {test} i64.eq if
                    i32.const 0 i32.const 12288 i32.const {b} memory.copy i32.const {b} return
                end
                local.get $i i32.const 1 i32.add local.tee $i
                i32.const 8 i32.add local.get $len i32.le_u br_if $scan
            end
            i32.const 0 i32.const 8192 i32.const {a} memory.copy i32.const {a})"#,
        test = i64::from_le_bytes(*b":\"retry\""),
        a = first.len(),
        b = next.len(),
    );
    let grants = ["provider:modelRouting"];
    let bytes = test_plugin_bundle(id, "1.0.0", &wat, |manifest| {
        manifest["api"] = json!("^2.7");
        manifest["actions"] = json!([]);
        manifest["permissions"] = json!({"required":grants,"optional":[]});
        manifest["services"] = json!({"providers":[{"kind":"modelRouting","op":10}]});
    });
    install(plugins, bytes, &grants).await
}

fn step(name: &'static str, error_status: Option<u16>) -> ModelStep {
    ModelStep {
        label: "model routing",
        frames: text_frames(FINAL_TEXT),
        error_status,
        abort_stream: false,
        check: Box::new(move |request| {
            require(request["model"] == name, "请求送到了错误模型")?;
            require(
                request["messages"].to_string().contains(PROMPT),
                "缺失本轮上下文",
            )?;
            if name == NAME {
                require(
                    request["reasoning_effort"] == "high",
                    "未使用切换目标自己的思考档位",
                )?;
                require(request["top_k"] == 4, "未使用切换目标自己的模型参数")?;
            } else {
                require(request.get("top_k").is_none(), "目标模型参数污染原模型")?;
            }
            Ok(())
        }),
    }
}

#[test]
fn scripted_production_loop_model_routing() {
    let mut partial = step(MODEL_NAME, None);
    partial.abort_stream = true;
    partial.frames = vec![json!({"choices":[{"index":0,"delta":{"content":"已经产生输出"}}]})];
    let mut empty = step(MODEL_NAME, None);
    empty.frames = reasoning_only_frames();
    with_plugins(
        vec![
            step(MODEL_NAME, None), // 未选择路由
            step(NAME, None),       // 只在组合中选择
            step(NAME, None),       // 初次选择
            step(MODEL_NAME, None), // 组合明确使用内置
            step(MODEL_NAME, None), // 后台唤醒
            step(MODEL_NAME, Some(503)),
            step(NAME, None), // 首包前故障
            partial,
            empty,
        ],
        exercise_routing,
    );
}

async fn exercise_routing(
    app: &App,
    state: &AppState,
    plugins: &PluginManager,
    model: &ScriptedModel,
) {
    state
        .settings
        .mutate_transient(|settings| {
            let registry = &mut settings.llm_registry;
            registry.net_policy.max_retries = 1;
            registry.net_policy.retry_delay_secs = 0.0;
            registry.net_policy.retry_http_statuses = "503".into();
            registry.channels.push(ChannelConfig {
                id: "backup".into(),
                name: "备用渠道".into(),
                ..registry.channels[0].clone()
            });
            registry.models.push(ModelEntry {
                id: OTHER.into(),
                model_name: NAME.into(),
                channel_id: "backup".into(),
                reasoning_efforts: vec!["high".into()],
                extra_body: Some(json!({"top_k":4})),
                ..Default::default()
            });
            registry.routing_model_ids = vec![OTHER.into()];
        })
        .await;
    let direct = router(plugins, "route.direct", false).await;
    let backup = router(plugins, "route.backup", true).await;
    let manager = AgentManager::new(state.clone());
    let (listener, mut approvals) = capture_approvals(app);
    let mut selection = String::new();
    for case in [
        "builtin",
        "profile",
        "initial",
        "override",
        "notice",
        "removed",
        "collision",
        "reject",
        "cancel",
        "changed",
        "source",
        "revoke",
        "stale",
        "retry",
        "partial",
        "empty",
    ] {
        let id = format!("model-routing-{case}");
        let chat = state
            .conversation_db
            .create_conversation("test-connection", &id)
            .unwrap();
        state
            .session_efforts
            .write()
            .entry(chat.id.clone())
            .or_default()
            .insert(OTHER.into(), "high".into());
        let before = model.requests().len();
        if matches!(case, "initial" | "retry") {
            let item = if case == "initial" { &direct } else { &backup };
            let rows = plugins
                .select_provider(KIND, selection.clone(), Some(ExtensionTarget::from(item)))
                .await
                .unwrap();
            selection = rows
                .iter()
                .find(|binding| binding.kind == KIND)
                .unwrap()
                .selection
                .clone();
        }
        let mut spec = main_spec(&id, &chat.id, PROMPT);
        match case {
            "profile" => {
                select_composed_set(plugins, &chat.id, &[&direct], &[(KIND, &direct)]).await
            }
            "override" => select_control_set(plugins, &chat.id, &[&direct]).await,
            "removed" => spec.model_override = Some("deleted".into()),
            "collision" => spec.model_override = Some(NAME.into()),
            "notice" => spec.prompt_origin = PromptOrigin::JobNotice,
            _ => {}
        }
        let spawned = manager.spawn(app.handle(), spec).await;
        if matches!(case, "stale" | "removed" | "collision") {
            assert!(spawned.is_err(), "失效选择不能退回原模型");
            assert_eq!(before, model.requests().len());
            continue;
        }
        let mut task = Box::pin(spawned.unwrap().join());
        if !matches!(
            case,
            "builtin" | "override" | "notice" | "partial" | "empty"
        ) {
            let event = while_running(&mut task, &mut approvals, model, "切换模型确认").await;
            let entry = &event["approval"];
            assert_eq!(entry["metadata"]["action"], "routeModel");
            assert_eq!(entry["metadata"]["auto"], true);
            assert_eq!(entry["arguments"]["from"]["model"], MODEL_NAME);
            assert_eq!(entry["arguments"]["to"]["model"], NAME);
            assert_eq!(entry["arguments"]["to"]["channel"], "备用渠道");
            assert!(!entry.to_string().contains("scripted-test-token"));
            assert!(!entry.to_string().contains(PROMPT));
            assert_eq!(
                model.requests().len(),
                before + usize::from(case == "retry")
            );
            if case == "retry" {
                assert_eq!(entry["arguments"]["status"], 503);
                assert_eq!(entry["arguments"]["phase"], "retry");
            } else {
                assert_eq!(entry["arguments"]["phase"], "initial");
            }
            let call = entry["toolCallId"].as_str().unwrap();
            if case == "initial" {
                state.session_efforts.write().remove(&chat.id);
            }
            match case {
                "reject" => crate::commands::agent_lifecycle::agent_reject_operation(
                    app.handle().clone(),
                    app.state::<AppState>(),
                    id.clone(),
                    call.into(),
                    None,
                )
                .await
                .unwrap(),
                "cancel" => {
                    stop_task_cascade(app.handle(), state, &id).await;
                }
                "revoke" => {
                    plugins
                        .change(
                            direct.manifest.id.clone(),
                            direct.revision.clone(),
                            Change::Disable,
                            vec![],
                            uuid::Uuid::new_v4().to_string(),
                        )
                        .await
                        .unwrap();
                }
                _ => {
                    if case == "changed" {
                        state
                            .settings
                            .mutate_transient(|settings| {
                                settings.llm_registry.routing_model_ids.clear();
                            })
                            .await;
                    } else if case == "source" {
                        state
                            .settings
                            .mutate_transient(|settings| {
                                settings.llm_registry.channels[0].enabled = false;
                            })
                            .await;
                    }
                    crate::commands::agent_lifecycle::agent_approve_operation(
                        app.handle().clone(),
                        app.state::<AppState>(),
                        id.clone(),
                        call.into(),
                    )
                    .await
                    .unwrap();
                }
            }
        }
        let result = timeout(DEADLINE, task).await.unwrap();
        let expected = match case {
            "builtin" | "profile" | "initial" | "override" | "notice" | "partial" | "empty" => 1,
            "retry" => 2,
            _ => 0,
        };
        assert_eq!(model.requests().len() - before, expected, "{case}");
        assert_eq!(
            result.is_some(),
            matches!(
                case,
                "builtin" | "profile" | "initial" | "override" | "notice" | "retry"
            ),
            "{case}"
        );
        assert!(approvals.is_empty(), "{case} 不应额外请求批准");
        assert_eq!(
            state
                .agent_interaction
                .cancel_task_interactions(app.handle(), &id),
            0
        );
        if matches!(case, "changed" | "source") {
            state
                .settings
                .mutate_transient(|settings| {
                    settings.llm_registry.routing_model_ids = vec![OTHER.into()];
                    settings.llm_registry.channels[0].enabled = true;
                })
                .await;
        }
        assert!(state.session_models.read().get(&chat.id).is_none());
        model.assert_no_errors();
    }
    app.unlisten(listener);
}
