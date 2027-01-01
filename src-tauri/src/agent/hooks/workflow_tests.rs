use super::*;

#[test]
fn only_one_explicit_and_visible_action_is_accepted() {
    let parse = |value| Action::parse(value, &AgentMode::Agent, true);
    assert!(matches!(parse(json!({})), Ok(None)));
    assert!(matches!(
        parse(json!({"pause":"先核对本轮结果"})),
        Ok(Some(Action::Pause(_)))
    ));
    let Ok(Some(Action::Finish(text))) = parse(json!({"finish":"<think>隐藏</think>已完成"}))
    else {
        panic!("有效的结束动作应被接受");
    };
    assert_eq!(text.trim(), "已完成");
    for invalid in [
        json!(null),
        json!("pause"),
        json!({"continue":true}),
        json!({"finish":"已完成","pause":"等一下"}),
        json!({"finish":"<think>隐藏</think>"}),
        json!({"pause":" \t\n"}),
        json!({"pause":"\u{202e}方向控制"}),
        json!({"retry":false}),
    ] {
        assert!(parse(invalid).is_err());
    }
}

#[test]
fn delegation_stays_on_current_host_and_cannot_raise_mode() {
    let request = json!({"subtask":{"description":"只读检查","prompt":"检查\n状态"}});
    let agent = json!({"subtask":{"description":"执行","prompt":"修正","mode":"agent"}});
    let Ok(Some(Action::Subtask(plan))) = Action::parse(request.clone(), &AgentMode::Plan, true)
    else {
        panic!("未指定子任务模式时应使用 Plan");
    };
    assert_eq!(
        json!(plan),
        json!({"description":"只读检查","prompt":"检查\n状态","mode":"plan"})
    );
    assert!(Action::parse(agent.clone(), &AgentMode::Plan, true).is_err());
    assert!(Action::parse(agent, &AgentMode::Agent, true).is_ok());
    assert!(Action::parse(request.clone(), &AgentMode::Auto, false).is_err());
    for (key, value) in [
        ("mode", json!("auto")),
        ("sessionId", json!("new-host")),
        ("role", json!("other")),
        ("model", json!("other")),
        ("prompt", json!(" \n ")),
        ("description", json!("伪造\n来源")),
    ] {
        let mut invalid = request.clone();
        invalid["subtask"][key] = value;
        assert!(Action::parse(invalid, &AgentMode::Auto, true).is_err());
    }
}

#[test]
fn round_discloses_only_status_and_respects_tool_and_round_budget() {
    let hooks = PluginHooks::default();
    let tools = [ToolDefinition {
        name: "subagent".into(),
        description: "不应出现在事件中".into(),
        parameters: json!({"private":true}),
    }];
    let blocked = [ToolStatus {
        tool: "bash".into(),
        success: false,
        blocked: true,
        timed_out: false,
    }];
    let mut round = WorkflowRound {
        hooks: &hooks,
        round: 2,
        max_rounds: 3,
        previous: &blocked,
    };
    assert!(!round.can_delegate(&tools));
    assert_eq!(
        round.input(&AgentMode::Plan, false),
        json!({
            "event":"workflow","phase":"round","mode":"plan","round":2,"maxRounds":3,
            "canDelegate":false,"previousTools":[{"tool":"bash","success":false,"blocked":true,"timedOut":false}]
        })
    );
    round.previous = &[];
    assert!(!round.can_delegate(&[]));
    assert!(round.can_delegate(&tools));
    round.round = round.max_rounds;
    assert!(!round.can_delegate(&tools));
    assert!(round.retry_policy().is_none());
}

#[test]
fn retry_directives_can_only_delay_or_veto_an_eligible_retry() {
    for (cause, name) in [
        (RetryCause::Empty, "empty"),
        (RetryCause::Stream, "stream"),
        (RetryCause::Request, "request"),
    ] {
        let pending = PendingRetry {
            cause,
            attempt: 2,
            max_retries: 3,
            delay: Duration::from_millis(500),
        };
        assert_eq!(
            retry_input(pending, 4),
            json!({
                "event":"workflow", "phase":"retry", "cause":name, "attempt":2, "maxRetries":3, "delayMs":500,"round":4
            })
        );
    }
    assert_eq!(retry_delay(json!({})).unwrap(), Duration::ZERO);
    assert_eq!(
        retry_delay(json!({"retryAfterMs":2000})).unwrap(),
        Duration::from_secs(2)
    );
    assert!(retry_delay(json!({"retry":false}))
        .unwrap_err()
        .to_string()
        .contains("已停止"));
    for invalid in [
        json!({"retry":true}),
        json!({"retryAfterMs":0.01}),
        json!({"retryAfterMs":-1}),
        json!({"retryAfterMs":4294967296u64}),
        json!({"retryAfterMs":0,"retry":true}),
        json!({"finish":"完成"}),
        json!(null),
    ] {
        assert!(retry_delay(invalid).is_err());
    }
}
