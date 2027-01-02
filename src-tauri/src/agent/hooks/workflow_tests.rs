use super::*;

#[test]
fn only_one_explicit_and_visible_action_is_accepted() {
    let parse = |value| Action::parse(value, &AgentMode::Agent, true, None);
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
    let Ok(Some(Action::Subtask(plan))) =
        Action::parse(request.clone(), &AgentMode::Plan, true, None)
    else {
        panic!("未指定子任务模式时应使用 Plan");
    };
    assert_eq!(
        json!(plan),
        json!({"description":"只读检查","prompt":"检查\n状态","mode":"plan"})
    );
    assert!(Action::parse(agent.clone(), &AgentMode::Plan, true, None).is_err());
    assert!(Action::parse(agent, &AgentMode::Agent, true, None).is_ok());
    assert!(Action::parse(request.clone(), &AgentMode::Auto, false, None).is_err());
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
        assert!(Action::parse(invalid, &AgentMode::Auto, true, None).is_err());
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
        handed_back: false,
    }];
    let mut round = WorkflowRound {
        registry: &Default::default(),
        hooks: &hooks,
        round: 2,
        max_rounds: 3,
        previous: &blocked,
        team: &Default::default(),
        engine: &Default::default(),
    };
    assert!(!round.can_delegate(&tools));
    assert!(round.driver_tools(&tools).is_empty());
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
fn agent_driver_only_observes_effective_names_and_cannot_bypass_subtask_approval() {
    let hooks = PluginHooks::default();
    let mut round = WorkflowRound {
        registry: &Default::default(),
        hooks: &hooks,
        round: 1,
        max_rounds: 2,
        previous: &[],
        team: &Default::default(),
        engine: &Default::default(),
    };
    let definitions =
        ["subagent", "local_subagent", "read_file", "bash"].map(|name| ToolDefinition {
            name: name.to_string(),
            description: "不要把说明、参数或输出交给流程".into(),
            parameters: json!({"private":true}),
        });
    let names = round.driver_tools(&definitions);
    assert_eq!(
        round.driver_input(&AgentMode::Auto, true, &names),
        json!({
            "event":"agentDriver","phase":"round","mode":"auto","round":1,"maxRounds":2,
            "canDelegate":true,"canCallTool":true,"tools":["read_file","bash"],"previousTools":[]
        })
    );
    let parse = |value| Action::parse(value, &AgentMode::Auto, true, Some(&names));
    assert!(matches!(
        parse(json!({"model":true})),
        Ok(Some(Action::Model(true)))
    ));
    let tool = json!({"tool":{"name":"read_file","arguments":{"limit":9007199254740993_u64}}});
    let Ok(Some(Action::Tool(request))) = parse(tool.clone()) else {
        panic!("合法工具应被接受");
    };
    assert!(request.approval()["argumentsJson"]
        .as_str()
        .unwrap()
        .contains("9007199254740993"));
    assert!(Action::parse(tool.clone(), &AgentMode::Auto, true, None).is_err());
    assert!(Action::parse(json!({"model":true}), &AgentMode::Auto, true, None).is_err());
    for invalid in [
        json!({"model":false}),
        json!({"model":true, "finish":"完成"}),
        json!({"tool":{"name":"subagent","arguments":{}}}),
        json!({"tool":{"name":"local_subagent","arguments":{}}}),
        json!({"tool":{"name":"not_available","arguments":{}}}),
        json!({"tool":{"name":"bash","arguments":null}}),
        json!({"tool":["bash",{}]}),
        json!({"subtask":["检查","检查目录"]}),
        json!({"tool":{"name":"bash","arguments":{},"id":"fake"}}),
    ] {
        assert!(parse(invalid).is_err());
    }
    let previous = [ToolStatus {
        tool: "bash".into(),
        success: false,
        blocked: true,
        timed_out: false,
        handed_back: false,
    }];
    round.previous = &previous;
    assert!(round.driver_tools(&definitions).is_empty());
    round.previous = &[];
    round.round = round.max_rounds;
    let names = round.driver_tools(&definitions);
    assert!(names.is_empty());
    assert!(Action::parse(tool, &AgentMode::Auto, false, Some(&names)).is_err());
}

#[test]
fn workflow_directory_approval_displays_effective_arguments_without_rewriting_the_request() {
    use crate::agent::tools::ToolRegistry;
    let registry = ToolRegistry::with_builtins();
    let preview = |name: &str, arguments: Value, other: bool| {
        let request = RequestedTool {
            name: name.into(),
            arguments: arguments.as_object().unwrap().clone(),
        };
        let input = registry.get(name).unwrap().task_directory_input().unwrap();
        let mut approval = request.approval();
        request
            .resolve_approval(&mut approval, input, "/work", other)
            .unwrap();
        assert_eq!(Value::Object(request.arguments), arguments);
        let displayed: Value =
            serde_json::from_str(approval["argumentsJson"].as_str().unwrap()).unwrap();
        (approval["host"].clone(), displayed)
    };
    let (host, file) = preview(
        "read_file",
        json!({"path":"link/../f", "host":"ignored", "limit":9007199254740993_u64}),
        false,
    );
    assert!(host.is_null());
    assert_eq!(file["path"], "/work/link/../f");
    assert_eq!(file["limit"], 9007199254740993_u64);
    assert_eq!(
        preview("list_directory", json!({}), false).1["path"],
        "/work"
    );
    assert_eq!(
        preview("search_files", json!({}), false).1["directory"],
        "/work"
    );
    let absolute = json!({"path":"/outside"});
    assert_eq!(preview("write_file", absolute.clone(), false).1, absolute);

    let raw = "cd -P '/tmp' || exit 1\npwd";
    let command = json!({"command":raw, "description":"核对当前目录"});
    for mut args in [command, json!({"command":raw, "host":"current"})] {
        let (_, actual) = preview("bash", args.clone(), false);
        args["command"] = json!(format!("cd -P '/work' || exit 1\n{raw}"));
        assert_eq!(actual, args);
    }
    let remote = json!({"command":"pwd", "host":"another"});
    let (host, actual) = preview("bash", remote.clone(), true);
    assert_eq!(host, "another");
    assert_eq!(actual, remote);
}

#[test]
fn workflow_directory_approval_checks_all_arguments_before_reusing_the_request() {
    let request = WorkflowCall {
        call: ToolCall {
            id: "request".into(),
            name: "list_directory".into(),
            arguments: json!({"limit": 2}),
        },
        approved_other_host: None,
        result: None,
    };
    let input = TaskDirectoryInput::Directory("path");
    let mut effective = request.call.clone();
    effective.arguments["path"] = json!("/work");
    let matches = |call: &ToolCall| {
        request
            .matches_directory_call(call, input, "/work")
            .unwrap()
    };
    assert!(matches(&effective));
    assert_eq!(request.call.arguments, json!({"limit": 2}));
    effective.arguments["limit"] = json!(3);
    assert!(!matches(&effective));
    effective.arguments["limit"] = json!(2);
    effective.arguments["path"] = json!("/another");
    assert!(!matches(&effective));
    effective.arguments["path"] = json!("/work");
    effective.id = "another-request".into();
    assert!(!matches(&effective));
}

#[test]
fn directory_approval_pins_the_actual_connection_until_dispatch() {
    let mut request = WorkflowCall {
        call: ToolCall {
            id: "request".into(),
            name: "bash".into(),
            arguments: json!({"host":"alias", "command":"pwd"}),
        },
        approved_other_host: Some("first".into()),
        result: None,
    };
    let first = TaskTarget::OtherHost("first".into());
    let changed = TaskTarget::OtherHost("second".into());
    let local = TaskTarget::Command("pwd".into());
    request.verify_target(&request.call, Some(&first)).unwrap();
    for target in [Some(&changed), Some(&local), None] {
        assert!(request.verify_target(&request.call, target).is_err());
    }
    request.approved_other_host = None;
    request.verify_target(&request.call, Some(&local)).unwrap();
    assert!(request.verify_target(&request.call, Some(&first)).is_err());
}

#[test]
fn agent_driver_role_is_explicit_and_only_narrows_the_parents_tools() {
    let request = json!({"subtask":{"description":"核对","prompt":"检查",
        "role":{"name":"只读检查员","instructions":"只检查状态","tools":["read_file"]}}});
    let parse = |value| Action::parse(value, &AgentMode::Agent, true, Some(&["read_file"]));
    assert!(matches!(
        parse(request.clone()),
        Ok(Some(Action::Subtask(_)))
    ));
    assert!(Action::parse(request.clone(), &AgentMode::Agent, true, None).is_err());
    let mut none = request.clone();
    none["subtask"]["role"]["tools"] = json!([]);
    assert!(parse(none).is_ok());
    for (field, value) in [
        ("tools", json!(["read_file", "read_file"])),
        ("tools", json!(["bash"])),
        ("tools", json!(["subagent"])),
        ("name", json!("伪造\n来源")),
        ("instructions", json!(" ")),
        ("mode", json!("agent")),
    ] {
        let mut invalid = request.clone();
        invalid["subtask"]["role"][field] = value;
        assert!(parse(invalid).is_err());
    }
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
