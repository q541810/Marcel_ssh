use super::*;

fn example() -> Value {
    json!({"team":{
        "roles":[
            {"name":"复核","instructions":"验证结果","tools":["read_file"]},
            {"name":"总结","instructions":"整理已给的信息","tools":[]}
        ],
        "tasks":[
            {"role":"总结","description":"最后","prompt":"整理","priority":-1},
            {"role":"复核","description":"第一","prompt":"检查一","priority":10},
            {"role":"复核","description":"第二","prompt":"检查二","priority":10}
        ]
    }})
}

fn parse(input: Value) -> Result<Option<Schedule>, ()> {
    Schedule::parse(input, "team", &AgentMode::Plan, &["read_file"], 3)
}

fn task_state() -> ToolStatus {
    ToolStatus {
        tool: SUBTASK.into(),
        success: true,
        blocked: false,
        timed_out: false,
        handed_back: false,
    }
}

fn definitions() -> [ToolDefinition; 2] {
    [SUBTASK, "read_file"].map(|name| ToolDefinition {
        name: name.to_owned(),
        description: "不得发给插件".to_owned(),
        parameters: json!({}),
    })
}

#[test]
fn team_schedule_prioritizes_stably_without_transferring_authority() {
    let mut schedule = parse(example()).unwrap().unwrap();
    assert!(!schedule.stopped(&[task_state()]));
    let mut round = WorkflowRound {
        registry: &Default::default(),
        hooks: &PluginHooks::default(),
        round: 1,
        max_rounds: 4,
        previous: &[],
        team: &TeamQueue::default(),
        engine: &Default::default(),
    };
    for (position, (label, expected_role)) in [("第一", "复核"), ("第二", "复核"), ("最后", "总结")]
        .into_iter()
        .enumerate()
    {
        round.round = position + 1;
        let Ok(step) = schedule.next(&round, &AgentMode::Auto, &definitions(), true) else {
            panic!("应按顺序选出有效的角色与任务")
        };
        assert_eq!(step.request.description, label);
        assert_eq!(step.request.role.as_ref().unwrap().name, expected_role);
        assert!(step.request.mode == SubMode::Plan);
        assert!(json!(step.request).get("priority").is_none());
        schedule = step.schedule;
        assert_eq!(schedule.stopped(&[task_state()]), position == 2);
    }
}

#[test]
fn team_queue_is_validated_as_a_whole_before_dispatch() {
    assert!(parse(json!({})).unwrap().is_none());
    for budget in [0, 1, 2] {
        assert!(
            Schedule::parse(example(), "team", &AgentMode::Plan, &["read_file"], budget).is_err()
        );
    }
    for (path, invalid) in [
        ("/team/tasks", json!([])),
        ("/team/tasks/2", json!(["task", "text", "总结"])),
        ("/team/tasks/2/role", json!("不存在")),
        ("/team/tasks/2/description", json!("换行\n描述")),
        ("/team/tasks/2/prompt", json!("   ")),
        ("/team/tasks/0/priority", json!(4.5)),
        ("/team/tasks/2/priority", json!(u64::MAX)),
        ("/team/roles/1", json!(["角色", "要求", []])),
        ("/team/roles/1/name", json!("复核")),
        ("/team/roles/0/instructions", json!("\u{202e}反转排列")),
        ("/team/roles/0/tools", json!(["read_file", "read_file"])),
        ("/team/roles/1/tools", json!(["bash"])),
        ("/team/roles/1/tools", json!(["subagent"])),
    ] {
        let mut input = example();
        *input.pointer_mut(path).unwrap() = invalid;
        assert!(parse(input).is_err(), "{path}");
    }
    for (field, value) in [
        ("mode", json!("agent")),
        ("mode", json!("auto")),
        ("host", json!("other")),
        ("continue_id", json!("other")),
        ("model", json!("other")),
    ] {
        let mut input = example();
        input["team"]["tasks"][2][field] = value;
        assert!(parse(input).is_err(), "{field}");
    }
    let mut two = example();
    two["finish"] = json!("不能一边派遣一边收尾");
    assert!(parse(two).is_err());
    assert!(Action::parse(example(), &AgentMode::Agent, true, Some(&["read_file"])).is_err());
    assert!(single_decision(Some("same"), "same").is_err());
}

#[test]
fn team_stop_policy_cannot_override_handoff_timeout_or_blocked_operations() {
    for (stop_on, stop_on_success, stop_on_failure) in [
        ("success", true, false),
        ("failure", false, true),
        ("never", false, false),
    ] {
        let mut input = example();
        input["team"]["stopOn"] = json!(stop_on);
        let plan = parse(input).unwrap().unwrap();
        assert_eq!(plan.stopped(&[task_state()]), stop_on_success);
        assert_eq!(
            plan.stopped(&[ToolStatus {
                success: false,
                ..task_state()
            }]),
            stop_on_failure
        );
        assert!(plan.stopped(&[]));
        assert!(plan.stopped(&[task_state(), task_state()]));
        for unsafe_state in [
            ToolStatus {
                handed_back: true,
                ..task_state()
            },
            ToolStatus {
                blocked: true,
                ..task_state()
            },
            ToolStatus {
                timed_out: true,
                ..task_state()
            },
            ToolStatus {
                tool: "another".to_owned(),
                ..task_state()
            },
        ] {
            assert!(plan.stopped(&[unsafe_state]));
        }
    }
    let default = parse(example()).unwrap().unwrap();
    assert!(default.stopped(&[ToolStatus {
        success: false,
        ..task_state()
    }]));
    let mut bad = example();
    bad["team"]["stopOn"] = json!("retry");
    assert!(parse(bad).is_err());
    assert_eq!(
        json!(ToolStatus {
            handed_back: true,
            ..task_state()
        }),
        json!({"tool":"subagent", "success":true, "blocked":false, "timedOut":false})
    );
}

#[test]
fn team_next_rechecks_modes_rounds_and_tools() {
    let mut round = WorkflowRound {
        registry: &Default::default(),
        hooks: &PluginHooks::default(),
        round: 1,
        max_rounds: 4,
        previous: &[],
        team: &TeamQueue::default(),
        engine: &Default::default(),
    };
    let plan = || parse(example()).unwrap().unwrap();
    assert!(plan()
        .next(&round, &AgentMode::Agent, &definitions(), false)
        .is_err());
    assert!(plan()
        .next(&round, &AgentMode::Agent, &definitions()[..1], true)
        .is_err());
    let mut input = example();
    input["team"]["tasks"][1]["mode"] = json!("agent");
    let active = Schedule::parse(input, "team", &AgentMode::Agent, &["read_file"], 3)
        .unwrap()
        .unwrap();
    assert!(active
        .next(&round, &AgentMode::Plan, &definitions(), true)
        .is_err());
    round.round = 2;
    assert!(plan()
        .next(&round, &AgentMode::Agent, &definitions(), true)
        .is_err());
}
