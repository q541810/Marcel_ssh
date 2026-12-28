use super::*;
use crate::agent::transfer;
use crate::command_exec::{CommandSource, DetachableOutcome, JobCaller, JobStatus, SubmitOutcome};
use crate::commands::agent_lifecycle::{agent_change_interjection, agent_request_interjection};

/// 单条命令在现判时强制插入，双命令在并行预取时按停止。
/// 两次都必须在审批服务答复之前结束，不得进入人工审批或启动命令。
#[test]
fn scripted_production_loop_stop_during_model_approval() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut steps = Vec::new();
        for count in [1, 2] {
            let mut frames = tool_call_frames("first", "bash", &json!({
                "command":"echo first", "description":"检查第一条"
            }));
            if count == 2 {
                frames[0]["choices"][0]["delta"]["tool_calls"].as_array_mut().unwrap().push(json!({
                    "index":1,"id":"second","type":"function","function":{
                        "name":"bash","arguments":json!({"command":"echo second","description":"检查第二条"}).to_string()
                    }
                }));
            }
            steps.push(ModelStep {
                label: "commands",
                check: Box::new(|request| main_request_messages(request).map(|_| ())),
                frames,
                error_status: None,
                abort_stream: false,
            });
            for _ in 0..count {
                let tx = tx.clone();
                steps.push(ModelStep {
                    check: Box::new(move |request| {
                        require(is_approval_request(request), "必须等到审批发出再停止")?;
                        tx.send(()).unwrap();
                        Ok(())
                    }),
                    ..approval_step("delayed approval")
                });
            }
        }
        let model = ScriptedModel::start(steps).await;
        let exec = Arc::new(ScriptedExec::default());
        let state = isolated_state(dir.path(), &model.base_url, exec.clone());
        state.settings.mutate_transient(|s| {
            s.agent_mode_settings.enable_model_command_approval = true;
            s.agent_mode_settings.command_approval_engine =
                crate::config::settings::CommandApprovalEngine::Model;
            s.agent_mode_settings.confirm_each_command = true;
        }).await;
        app.manage(state.clone());
        state.ssh_manager.register_loopback_session(CARD_SESSION).await;
        let manager = AgentManager::new(state.clone());
        let (approval_tx, mut approval_rx) = mpsc::unbounded_channel();
        let listener = app.listen(AGENT_INTERACTION_EVENT, move |_| {
            let _ = approval_tx.send(());
        });
        for (id, count) in [("force-approval", 1), ("stop-prefetch", 2)] {
            let gate = Arc::new(tokio::sync::Barrier::new(count + 1));
            model.script.lock().concurrency_gate = Some((is_approval_request, gate));
            let conv = state.conversation_db.create_conversation("scripted-connection", id).unwrap();
            let mut spec = main_spec(id, &conv.id, PROMPT);
            if count == 2 {
                spec.mode = AgentMode::Agent;
            }
            let handle = manager.spawn(app.handle(), spec).await.unwrap();
            for _ in 0..count {
                tokio::time::timeout(DEADLINE, rx.recv()).await.expect("审批未发出").unwrap();
            }
            if count == 1 {
                assert!(agent_request_interjection(
                    app.state::<AppState>(), id.into(), conv.id.clone(), "pending".into(),
                    "改用新方案".into(), None, vec![],
                ).await.unwrap());
                assert!(state.agent_tasks.read()[id].status.is_running(), "普通插话不能停止审批");
                assert!(agent_change_interjection(
                    app.handle().clone(), app.state::<AppState>(), id.into(), "pending".into(), true,
                ).await.unwrap());
            } else {
                stop_task_cascade(app.handle(), &state, id).await;
            }
            // 脚本服务的闸门 3 秒后才会自动放行；任务不应等待它。
            assert!(tokio::time::timeout(Duration::from_secs(2), handle.join())
                .await.expect("停止未中断审批").is_none());
            assert_eq!(state.agent_tasks.read()[id].status, AgentStatus::Cancelled);
            let rows = state.conversation_db.load_messages(&conv.id).unwrap();
            assert_eq!(rows[0].turn_state.as_deref(), Some("cancelled"));
            assert!(rows.iter().any(|r| r.role == "tool" && r.content.contains("未执行")));
            assert!(exec.commands.lock().is_empty(), "旧命令被送往执行器");
            assert!(approval_rx.try_recv().is_err(), "取消后仍弹出人工审批");
        }
        model.assert_consumed();
        app.unlisten(listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    drop(app.unmanage::<AppState>());
    drop(app);
    dir.close().unwrap();
}

#[test]
fn scripted_production_loop_stop_cancels_transfers_and_late_work() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let exec = Arc::new(ScriptedExec::default().with_output(COMMAND, OUTPUT));
        let state = isolated_state(dir.path(), "http://127.0.0.1:1", exec.clone());
        app.manage(state.clone());
        for id in ["running", "queued", "other"] {
            state
                .agent_tasks
                .write()
                .insert(id.into(), parent_task_fixture(id, id));
        }
        let _task = state.task_cancel.register("queued");
        let mut ticket = CommandTicket::new("local", COMMAND, CommandSource::Agent)
            .cancellable("queued", "取消");
        ticket.task_cancel = state.task_cancel.subscribe("queued");

        let active = state.upload_cancel.register("active-upload");
        let queued = state.download_cancel.register("queued-download");
        let other = state.upload_cancel.register("other-upload");
        assert!(transfer::register_transfer(&state, "running", "active-upload").await);
        assert!(transfer::register_transfer(&state, "queued", "queued-download").await);
        assert!(transfer::register_transfer(&state, "other", "other-upload").await);
        let mut active_rx = active.receiver();
        let active_permit = transfer::acquire_mutex(&state, &mut active_rx)
            .await
            .unwrap();
        let mut queued_rx = queued.receiver();
        let waiting = transfer::acquire_mutex(&state, &mut queued_rx);
        tokio::pin!(waiting);
        assert!(futures::poll!(&mut waiting).is_pending());
        stop_task_cascade(app.handle(), &state, "queued").await;
        assert!(matches!(
            tokio::time::timeout(DEADLINE, waiting).await.unwrap(),
            Err(AppError::Cancelled(_))
        ));
        assert!(
            !*active_rx.borrow(),
            "停止排队任务不能取消正在传输的另一任务"
        );
        assert!(!transfer::register_transfer(&state, "queued", "late").await);
        stop_task_cascade(app.handle(), &state, "running").await;
        assert!(*active_rx.borrow(), "正在传输的工具必须收到取消");
        drop(active_permit);
        assert!(!*other.receiver().borrow());
        assert!(transfer::acquire_mutex(&state, &mut other.receiver())
            .await
            .is_ok());

        // 停止先移除了任务信号，再到达审批队列与工具入口。
        let approval = state.agent_interaction.request_approval(
            app.handle(),
            "queued".into(),
            "local".into(),
            "queued".into(),
            "late".into(),
            "local_bash",
            json!({"command":COMMAND}),
            crate::agent::risk::Disposition::Approval,
            None,
            None,
            vec![],
        );
        assert!(
            !tokio::time::timeout(DEADLINE, approval)
                .await
                .unwrap()
                .approved
        );
        let context = crate::agent::tools::ToolContext::new(
            state.ssh_manager.clone(),
            "local",
            "queued",
            app.handle().clone(),
        )
        .with_task_id("queued")
        .with_command_exec(state.local_command_exec.clone());
        assert!(matches!(
            context.exec(COMMAND).await,
            Err(AppError::Cancelled(_))
        ));

        // 审批后票据已构造，但命令登记在停止之后。三种启动入口均不得触达 transport。
        let mgr = &state.local_command_exec;
        assert!(matches!(
            mgr.submit(app.handle(), ticket.clone()).await,
            SubmitOutcome::Cancelled {
                reason: CancelReason::Task
            }
        ));
        assert!(matches!(
            mgr.submit_detachable(None, ticket.clone(), None).await,
            DetachableOutcome::Finished(SubmitOutcome::Cancelled {
                reason: CancelReason::Task
            })
        ));
        for expected in [JobStatus::Killed, JobStatus::Completed] {
            if expected == JobStatus::Completed {
                // 正常收尾只关闭发送端，不得阻止已交接到后台的作业。
                let registration = state.task_cancel.register("other");
                ticket.task_id = Some("other".into());
                ticket.task_cancel = Some(registration.receiver());
                drop(registration);
            }
            let job = mgr
                .submit_background(None, ticket.clone(), None)
                .await
                .unwrap();
            let result = mgr
                .job_output(&job.job_id, None, 256, true, DEADLINE, JobCaller::Unscoped)
                .await
                .unwrap();
            assert_eq!(result.status, expected);
            if expected == JobStatus::Killed {
                assert!(exec.commands.lock().is_empty());
            }
        }
        assert_eq!(*exec.commands.lock(), vec![COMMAND]);
    });
    drop(runtime);
    #[allow(deprecated)]
    drop(app.unmanage::<AppState>());
    drop(app);
    dir.close().unwrap();
}
