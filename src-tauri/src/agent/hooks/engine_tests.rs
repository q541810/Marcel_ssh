use super::*;

fn parse(value: Value) -> Result<Step, ()> {
    Step::parse(value, &AgentMode::Plan, false, &["job_list"])
}

#[test]
fn engine_text_budget_is_the_serialized_input_and_redaction_precedes_clipping() {
    let base = json!({"event":"agentEngine","state":{"value":"中文\n🙂"}});
    let source = "答\"\t\\\u{0001}🌻".repeat(10);
    let mut expected = base.clone();
    expected["replyText"] = json!(source);
    let full_size = expected.to_string().len();
    let mut whole = base.clone();
    add_text(&mut whole, "replyText", &source, full_size).unwrap();
    assert_eq!(whole, expected);
    let mut tiny = base.clone();
    assert!(add_text(&mut tiny, "replyText", &source, 3).is_err());
    for budget in 120..full_size {
        let mut input = base.clone();
        add_text(&mut input, "replyText", &source, budget).unwrap();
        assert_eq!(input["truncated"], true);
        assert!(input.to_string().len() <= budget);
        let prefix = input["replyText"].as_str().unwrap();
        assert!(source.starts_with(prefix));
        let next = source[prefix.len()..].chars().next().unwrap();
        input["replyText"] = json!(format!("{prefix}{next}"));
        assert!(input.to_string().len() > budget);
    }
    for suffix in [
        "\npassword=test-only",
        "\n===== 文件名: old =====\n旧版内联附件",
    ] {
        let mut input = base.clone();
        add_text(&mut input, "userText", &format!("{source}{suffix}"), 120).unwrap();
        assert_eq!(input["userText"], "[已隐藏]");
        assert!(input.get("truncated").is_none());
    }
}

#[test]
fn tool_result_and_user_share_the_wire_budget_with_independent_truncation_flags() {
    let base = json!({"event":"agentEngine","independent":true});
    let public = "统计🌻\n\"".repeat(100);
    let user = "问题🌻\n\"".repeat(100);
    for capacity in 256..290 {
        let mut input = base.clone();
        add_bodies(
            &mut input,
            "userText",
            &user,
            Some(("job_list", &public)),
            capacity,
        )
        .unwrap();
        assert!(input.to_string().len() <= capacity);
        assert_eq!(input["truncated"], true);
        assert_eq!(input["toolResults"][0]["truncated"], true);
        let prefix = input["userText"].as_str().unwrap();
        assert!(!prefix.is_empty() && user.starts_with(prefix));
        let prefix = input["toolResults"][0]["text"].as_str().unwrap();
        assert!(!prefix.is_empty() && public.starts_with(prefix));
    }
    let mut input = base.clone();
    add_bodies(&mut input, "userText", "", Some(("job_list", "统计")), 256).unwrap();
    assert!(input.get("userText").is_none() && input.get("truncated").is_none());
    assert_eq!(
        input["toolResults"],
        json!([{"tool":"job_list","text":"统计","truncated":false}])
    );
    let mut input = base;
    assert!(add_bodies(&mut input, "userText", "", Some(("job_list", &public)), 8).is_err());
}

#[test]
fn engine_must_give_one_authorized_step_and_only_model_can_receive_context() {
    for invalid in [
        json!({}),
        json!({"next":{}}),
        json!({"next":{"model": false}}),
        json!({"next":{"model":true, "finish":"同时结束"}}),
        json!({"next":{"model":true},"state":null}),
        json!({"next":{"model":true},"state":[1]}),
        json!({"next":{"model":true},"context":" "}),
        json!({"next":{"model":true},"context":null}),
        json!({"next":{"model":true},"tools":["bash"]}),
        json!({"next":{"finish":"<think>不显示</think>"}}),
        json!({"next":{"finish":"完成"},"context":"隐式提示"}),
        json!({"next":{"tool":{"name":"bash","arguments":{}}}}),
        json!({"next":{"tool":{"name":"job_list","arguments":{}}},"context":"无模型"}),
        json!({"next":{"subtask":{"description":"工作","prompt":"执行"}}}),
        json!({"next":{"pause":"等一下"},"context":"无效"}),
        json!({"next":{"pause":"等一下"},"continue":"同时执行"}),
    ] {
        assert!(parse(invalid.clone()).is_err(), "{invalid}");
    }
    assert!(parse(json!({"next":{"tool":{"name":"job_list","arguments":{}}}})).is_ok());
    assert!(parse(json!({"next":{"pause":"等一下"}})).is_ok());
    assert!(parse(json!({"next":{"finish":"任务完成"}})).is_ok());
    assert!(Step::parse(
        json!({"next":{"subtask":{"description":"检查","prompt":"检查","mode":"agent"}}}),
        &AgentMode::Plan,
        true,
        &[]
    )
    .is_err());
}

#[test]
fn engine_continuation_is_explicit_and_bounded() {
    assert!(matches!(
        Reply::parse(json!({"complete":true}), false),
        Ok(Reply::Complete)
    ));
    let next = json!({"continue":"复核结果","state":{"nested":{"items":[3,2,1]}}});
    assert!(Reply::parse(next.clone(), true).is_ok());
    assert!(Reply::parse(next, false).is_err());
    for invalid in [
        json!({}),
        json!(null),
        json!({"complete":false}),
        json!({"complete":true,"continue":"继续"}),
        json!({"complete":true,"state":{}}),
        json!({"continue":true}),
        json!({"continue":"  "}),
        json!({"continue":"重试\u{202e}隐藏"}),
        json!({"continue":"重试","state":null}),
        json!({"continue":"重试","next":{"model":true}}),
        json!({"continue":"重试","maxRounds":100}),
    ] {
        assert!(Reply::parse(invalid.clone(), true).is_err(), "{invalid}");
    }
}

#[test]
fn engine_keeps_only_its_own_state_and_public_facts_until_interruption() {
    let hooks = PluginHooks::default();
    let engine = EngineState::default();
    let mut round = WorkflowRound {
        registry: &Default::default(),
        hooks: &hooks,
        round: 1,
        max_rounds: 3,
        previous: &[],
        team: &Default::default(),
        engine: &engine,
    };
    let first = round.engine_input(&AgentMode::Auto, true, &["job_list"]);
    assert_eq!(first["state"], json!({}));
    assert_eq!(first["from"], "start");
    let step =
        parse(json!({"next":{"model":true}, "state":{"step":"verify"},"context":"再次检查"}))
            .unwrap();
    assert!(matches!(
        engine.accept("test.engine", step),
        Action::Model(true)
    ));
    assert!(engine.awaits_reply());
    let reference = engine.request_context().unwrap();
    assert!(reference.contains("test.engine"));
    assert_eq!(engine.request_context().as_ref(), Some(&reference));
    engine.request_succeeded();
    assert!(engine.request_context().is_none());
    assert_eq!(
        round.reply_input(&AgentMode::Auto, 4),
        json!({
            "event":"agentEngine","phase":"reply","mode":"auto","round":1,"maxRounds":3,
            "canContinue":true, "characters":4, "state":{"step":"verify"}
        })
    );
    engine.resume(None);
    round.round = 2;
    let resumed = round.engine_input(&AgentMode::Auto, true, &["job_list"]);
    assert_eq!(resumed["from"], "reply");
    assert_eq!(resumed["state"], json!({"step":"verify"}));
    let step =
        parse(json!({"next":{"tool":{"name":"job_list","arguments":{}}},"state":{"step":2}}))
            .unwrap();
    assert!(matches!(
        engine.accept("test.engine", step),
        Action::Tool(_)
    ));
    assert!(!engine.resuming() && !engine.awaits_reply());
    let status = [ToolStatus {
        tool: "subagent".into(),
        success: true,
        blocked: false,
        timed_out: false,
        handed_back: true,
    }];
    round.previous = &status;
    round.round = 3;
    let last = round.engine_input(&AgentMode::Auto, false, &[]);
    assert_eq!(last["state"], json!({"step":2}));
    assert_eq!(last["from"], "tools");
    assert_eq!(
        last["previousTools"],
        json!([{"tool":"subagent","success":true,
        "blocked":false, "timedOut":false,"handedBack":true}])
    );
    assert_eq!(round.reply_input(&AgentMode::Auto, 1)["canContinue"], false);
    let interrupted = parse(json!({"next":{"model":true},"context":"插话前的旧参考"})).unwrap();
    engine.accept("test.engine", interrupted);
    engine.reset();
    assert!(engine.request_context().is_none());
    assert_eq!(
        round.engine_input(&AgentMode::Auto, false, &[])["state"],
        json!({})
    );
    assert!(!engine.resuming() && !engine.awaits_reply());
}
