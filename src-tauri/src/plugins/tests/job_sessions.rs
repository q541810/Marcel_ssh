//! 从安装、授权到实际调度。只用临时库及固定的协议帧，无账号、网络或凭据。
use super::*;
use crate::plugins::JobAction;

const JOB: &str = "job:index";
const COMPLETE: &str = r#"{"result":{"done":true}}"#;
const SAVE: &str = r#"{"result":{"checkpoint":{"page":"private-cursor"},"progress":35}}"#;
const MARK: &str = r#"{"storage":{"op":"set","key":"entered","value":"yes"}}"#;

#[tokio::test]
async fn switching_accounts_and_back_never_revives_the_previous_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let bytes = bundle_with(
        "test.jobs.accounts",
        "1.0.0",
        &script(2, &[(None, SAVE)]),
        |m| {
            m["api"] = json!("^2.7");
            m["actions"] = json!([]);
            m["permissions"] =
                json!({"required":[ACCOUNT_USE,STORAGE_LOCAL,JOB],"optional":["network:offline"]});
            m["services"] = json!({
                "accounts":{},
                "jobs":[{"id":"index","name":"本机索引","op":2}],
                "routes":[{"id":"offline","name":"未授权","method":"GET","useAccount":true,
                    "endpoint":"https://example.invalid/offline"}],
            });
        },
    );
    let item = install_with_grants(
        &host,
        &bytes,
        vec![ACCOUNT_USE.into(), STORAGE_LOCAL.into(), JOB.into()],
    )
    .await
    .unwrap();
    // 只造临时库的账号摘要，没有凭据槽、密钥或网络授权。
    let first = request();
    let second = request();
    host.registry
        .with_db(|db| {
            db.execute(
            "INSERT INTO plugin_accounts(plugin_id,revision,account_id,label,active,access_slot)
             VALUES(?1,?2,?3,'甲',1,'offline-a'),(?1,?2,?4,'乙',0,'offline-b')",
            rusqlite::params![item.manifest.id, item.revision, first, second],
        )?;
            Ok(())
        })
        .unwrap();
    let active = edit(&host, &item, None, JobAction::Start).await.unwrap();
    wait_for(&host, &item, |r| r["progress"] == 35).await;
    let mut next = item.clone();
    for account_id in [second, first] {
        next = host
            .configure(
                next.manifest.id.clone(),
                next.revision.clone(),
                ServiceChange::SelectAccount {
                    account_id: account_id.clone(),
                },
                request(),
            )
            .await
            .unwrap();
        let state = next.services.as_ref().unwrap();
        assert_eq!(state.active_account.as_deref(), Some(account_id.as_str()));
        assert!(!state.has_data);
        assert!(row(&host, &next).await.is_null());
    }
    wait_idle(&host).await;
    assert!(matches!(
        edit(&host, &item, Some(&active), JobAction::Resume).await,
        Err(PluginError::Conflict)
    ));
}

#[tokio::test]
async fn another_process_changing_optional_collaboration_blocks_the_next_service_write() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let other = PluginManager::new(dir.path());
    let provider = echo(&host).await;
    let alternative = package(
        &host,
        "test.alternative",
        &script(2, &[(None, RETURN)]),
        offers_echo(),
        &["provide:echo"],
        &[],
    )
    .await;
    let mut services = needs_echo();
    services["jobs"] = json!([{"id":"index","name":"本地任务","op":2}]);
    let item = package(
        &host,
        "test.optional",
        &script(
            2,
            &[
                (None, MARK),
                (None, r#"{"wait":{"milliseconds":1200}}"#),
                (
                    None,
                    r#"{"storage":{"op":"set","key":"late","value":"stale"}}"#,
                ),
                (None, COMPLETE),
            ],
        ),
        services,
        &[STORAGE_LOCAL, JOB],
        &["require:echo"],
    )
    .await;
    select(&host, &item, "echo", &provider).await;
    edit(&host, &item, None, JobAction::Start).await.unwrap();
    wait_entered(&host).await;
    // 不共享执行器。此时旧进程的票据未收到失效信号，必须靠逐步复核阻断写入。
    select(&other, &item, "echo", &alternative).await;
    let ended = wait_for(&host, &item, |r| r["status"] != "running").await;
    assert_eq!(ended["status"], "failed");
    wait_idle(&host).await;
    host.registry
        .with_db(|db| {
            let wrote: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM plugin_kv WHERE name='late')",
                [],
                |r| r.get(0),
            )?;
            assert!(!wrote);
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn next_slice_receives_only_the_committed_checkpoint_and_releases_it_on_completion() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let envelope = |checkpoint: Value| {
        workflow::initial_input(
            &Default::default(),
            None,
            &[STORAGE_LOCAL.into(), JOB.into()],
            json!({"jobId":"index","checkpoint":checkpoint}),
            None,
        )
        .unwrap()
    };
    let initial = envelope(Value::Null);
    let before = expected(&initial);
    let after = expected(&envelope(json!({"page":"private-cursor"})));
    let fixture = format!(
        r#"(data (i32.const 8192) {save})
           (data (i32.const 9216) {done})
           (func (export "run") (param i32 i32) (result i32)
             local.get 0 i32.const 2 i32.ne if unreachable end
             global.get $count i32.const 48 i32.ne if unreachable end
             i32.const 49 global.set $count
             local.get 1 i32.const {first_len} i32.eq if
                 {before}
                 i32.const 0 i32.const 8192 i32.const {save_len} memory.copy i32.const {save_len} return
             end
             {after}
             i32.const 0 i32.const 9216 i32.const {done_len} memory.copy i32.const {done_len})"#,
        save = serde_json::to_string(SAVE).unwrap(),
        done = serde_json::to_string(COMPLETE).unwrap(),
        first_len = initial.len(),
        save_len = SAVE.len(),
        done_len = COMPLETE.len(),
    );
    let item = load(&host, &fixture).await;
    let start = edit(&host, &item, None, JobAction::Start).await.unwrap();
    let final_row = wait_for(&host, &item, |r| r["status"] != "running").await;
    assert_eq!(final_row["status"], "completed");
    assert_eq!(final_row["progress"], 100);
    assert_eq!(final_row["attempt"], start["attempt"]);
    wait_idle(&host).await;
    host.registry
        .with_db(|db| {
            let cleared: bool = db.query_row(
                "SELECT checkpoint IS NULL AND cost=0 FROM plugin_jobs",
                [],
                |r| r.get(0),
            )?;
            assert!(cleared);
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn a_response_fitting_output_but_not_the_next_input_never_replaces_the_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let large = json!({"result":{"checkpoint":{"body":"a".repeat(4010)}}}).to_string();
    assert!(large.len() < 4096);
    let item = load(&host, &script(2, &[(None, &large)])).await;
    edit(&host, &item, None, JobAction::Start).await.unwrap();
    let failed = wait_for(&host, &item, |r| r["status"] != "running").await;
    assert_eq!(failed["status"], "failed");
    assert!(!failed.to_string().contains("body"));
    wait_idle(&host).await;
    host.registry
        .with_db(|db| {
            let cleared: bool = db.query_row(
                "SELECT checkpoint IS NULL AND cost=0 FROM plugin_jobs",
                [],
                |r| r.get(0),
            )?;
            assert!(cleared);
            Ok(())
        })
        .unwrap();
}

fn fixture(code: &str, with_echo: bool) -> Vec<u8> {
    bundle_with("test.jobs", "1.0.0", code, |m| {
        m["api"] = json!("^2.7");
        m["actions"] = json!([]);
        m["permissions"]["optional"] = json!([STORAGE_LOCAL, JOB]);
        m["services"] = if with_echo {
            m["permissions"]["required"] = json!(["require:echo"]);
            needs_echo()
        } else {
            json!({})
        };
        m["services"]["jobs"] = json!([{"id":"index","name":"更新索引","op":2}]);
    })
}

async fn load(host: &PluginManager, code: &str) -> Installed {
    install_with_grants(
        host,
        &fixture(code, false),
        vec![STORAGE_LOCAL.into(), JOB.into()],
    )
    .await
    .unwrap()
}

async fn edit(
    host: &PluginManager,
    item: &Installed,
    previous: Option<&Value>,
    action: JobAction,
) -> Result<Value> {
    let jobs = host
        .change_job(
            item.manifest.id.clone(),
            item.revision.clone(),
            "index".into(),
            previous.map(|row| row["attempt"].as_str().unwrap().to_owned()),
            action,
            None,
        )
        .await?;
    Ok(serde_json::to_value(jobs)
        .unwrap()
        .as_array_mut()
        .unwrap()
        .pop()
        .unwrap_or(Value::Null))
}

async fn row(host: &PluginManager, item: &Installed) -> Value {
    let jobs = host
        .jobs(item.manifest.id.clone(), item.revision.clone())
        .await
        .unwrap();
    serde_json::to_value(jobs)
        .unwrap()
        .as_array_mut()
        .unwrap()
        .pop()
        .unwrap_or(Value::Null)
}

async fn wait_for(
    host: &PluginManager,
    item: &Installed,
    matches: impl Fn(&Value) -> bool,
) -> Value {
    timeout(TIMEOUT, async {
        loop {
            let current = row(host, item).await;
            if matches(&current) {
                return current;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}

async fn wait_idle(host: &PluginManager) {
    timeout(TIMEOUT, async {
        while host.counts().0 != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

fn stored(host: &PluginManager) -> bool {
    host.registry
        .with_db(|db| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM plugin_kv WHERE name='entered')",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap()
}

async fn wait_entered(host: &PluginManager) {
    timeout(TIMEOUT, async {
        while !stored(host) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn jobs_are_opt_in_and_expire_on_regrant_clear_and_uninstall() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let bytes = fixture(&script(2, &[(None, SAVE)]), false);
    let ungranted = install(&host, &bytes).await.unwrap();
    assert!(row(&host, &ungranted).await.is_null());
    assert!(matches!(
        edit(&host, &ungranted, None, JobAction::Start).await,
        Err(PluginError::Denied(_))
    ));
    assert!(host
        .ui_service_state(ungranted.manifest.id.clone(), ungranted.revision.clone())
        .await
        .is_err());

    let item = host
        .change(
            ungranted.manifest.id.clone(),
            ungranted.revision.clone(),
            Change::Permissions,
            vec![STORAGE_LOCAL.into(), JOB.into()],
            request(),
        )
        .await
        .unwrap()
        .unwrap();
    edit(&host, &item, None, JobAction::Start).await.unwrap();
    let record = wait_for(&host, &item, |r| r["progress"] == 35).await;
    let summary = host
        .ui_service_state(item.manifest.id.clone(), item.revision.clone())
        .await
        .unwrap();
    assert!(summary.has_data);
    assert!(!record.to_string().contains("private-cursor"));
    assert!(record.get("checkpoint").is_none());
    let next = host
        .configure(
            item.manifest.id.clone(),
            item.revision.clone(),
            ServiceChange::ClearData,
            request(),
        )
        .await
        .unwrap();
    wait_idle(&host).await;
    assert!(row(&host, &next).await.is_null());
    assert!(!next.services.as_ref().unwrap().has_data);
    assert!(matches!(
        edit(&host, &item, Some(&record), JobAction::Cancel).await,
        Err(PluginError::Conflict)
    ));

    edit(&host, &next, None, JobAction::Start).await.unwrap();
    let revoked = change(&host, &next, Change::Permissions)
        .await
        .unwrap()
        .unwrap();
    wait_idle(&host).await;
    assert!(row(&host, &revoked).await.is_null());
    assert!(!revoked.services.as_ref().unwrap().has_data);
    let active = load(&host, &script(2, &[(None, SAVE)])).await;
    edit(&host, &active, None, JobAction::Start).await.unwrap();
    change(&host, &active, Change::Remove).await.unwrap();
    wait_idle(&host).await;
    host.registry
        .with_db(|db| {
            assert_eq!(
                db.query_row("SELECT COUNT(*) FROM plugin_jobs", [], |r| r
                    .get::<_, usize>(0))?,
                0
            );
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn mobile_job_and_automations_share_one_budget_and_remote_cancel_stops_wait() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let other = PluginManager::new(dir.path());
    let item = load(
        &host,
        &script(2, &[(None, MARK), (None, WAIT), (None, COMPLETE)]),
    )
    .await;
    let started = edit(&host, &item, None, JobAction::Start).await.unwrap();
    wait_entered(&host).await;
    assert_eq!(row(&other, &item).await["status"], "running");
    let target = execution::Target::from(&ExtensionTarget::from(&item));
    assert!(timeout(
        Duration::from_millis(30),
        host.execution.reserve_automation(&target, 1)
    )
    .await
    .is_err());
    let foreground = timeout(TIMEOUT, host.execution.reserve(None))
        .await
        .unwrap()
        .unwrap();
    let pausing = edit(&other, &item, Some(&started), JobAction::Pause)
        .await
        .unwrap();
    assert_eq!(pausing["status"], "pausing");
    let cancelled = edit(&other, &item, Some(&pausing), JobAction::Cancel)
        .await
        .unwrap();
    assert_eq!(cancelled["status"], "cancelled");
    wait_idle(&host).await;
    assert_eq!(row(&host, &item).await["status"], "cancelled");
    drop(foreground);
    let replacement = edit(&host, &item, Some(&cancelled), JobAction::Start)
        .await
        .unwrap();
    assert_ne!(replacement["attempt"], cancelled["attempt"]);
    assert!(matches!(
        edit(&other, &item, Some(&cancelled), JobAction::Cancel).await,
        Err(PluginError::Conflict)
    ));
    edit(&host, &item, Some(&replacement), JobAction::Cancel)
        .await
        .unwrap();
    wait_idle(&host).await;
}

#[tokio::test]
async fn queued_pause_does_not_start_a_slice_and_resume_rotates_the_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let item = load(&host, &script(2, &[(None, MARK), (None, COMPLETE)])).await;
    let target = execution::Target::from(&ExtensionTarget::from(&item));
    let busy = host.execution.reserve_automation(&target, 1).await.unwrap();
    let active = edit(&host, &item, None, JobAction::Start).await.unwrap();
    assert!(matches!(
        edit(&host, &item, None, JobAction::Start).await,
        Err(PluginError::Conflict)
    ));
    let paused = edit(&host, &item, Some(&active), JobAction::Pause)
        .await
        .unwrap();
    assert_eq!(paused["status"], "paused");
    wait_idle(&host).await;
    drop(busy);
    assert!(!stored(&host));
    let resumed = edit(&host, &item, Some(&paused), JobAction::Resume)
        .await
        .unwrap();
    assert_ne!(paused["attempt"], resumed["attempt"]);
    let done = wait_for(&host, &item, |r| r["status"] == "completed").await;
    assert!(stored(&host));
    assert_eq!(done["progress"], 100);
    wait_idle(&host).await;
    assert!(edit(&host, &item, Some(&done), JobAction::Clear)
        .await
        .unwrap()
        .is_null());
    assert!(row(&host, &item).await.is_null());
}

#[tokio::test]
async fn paused_cursor_survives_reopen_but_abandoned_attempts_never_auto_replay() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let item = load(&host, &script(2, &[(None, SAVE)])).await;
    let active = edit(&host, &item, None, JobAction::Start).await.unwrap();
    wait_for(&host, &item, |r| r["progress"] == 35).await;
    edit(&host, &item, Some(&active), JobAction::Pause)
        .await
        .unwrap();
    let paused = wait_for(&host, &item, |r| r["status"] == "paused").await;
    wait_idle(&host).await;
    drop(host);
    let reopened = PluginManager::new(dir.path());
    assert_eq!(paused, row(&reopened, &item).await);
    reopened
        .registry
        .with_db(|db| {
            // 模拟系统在下一段中途回收进程，既保留先前检查点，也没有本进程的活跃票据。
            db.execute(
                "UPDATE plugin_jobs SET status='running',owner=?1,updated_at=0",
                [u32::MAX],
            )?;
            Ok(())
        })
        .unwrap();
    let interrupted = row(&reopened, &item).await;
    assert_eq!(interrupted["status"], "interrupted");
    assert_eq!(interrupted["progress"], 35);
    assert_eq!(reopened.counts().0, 0);
    assert!(matches!(
        edit(&reopened, &item, Some(&interrupted), JobAction::Start).await,
        Err(PluginError::Conflict)
    ));
    let again = edit(&reopened, &item, Some(&interrupted), JobAction::Resume)
        .await
        .unwrap();
    assert_ne!(again["attempt"], interrupted["attempt"]);
    edit(&reopened, &item, Some(&again), JobAction::Cancel)
        .await
        .unwrap();
    wait_idle(&reopened).await;
    reopened
        .registry
        .with_db(|db| {
            let erased: bool = db.query_row(
                "SELECT checkpoint IS NULL AND cost=0 FROM plugin_jobs",
                [],
                |r| r.get(0),
            )?;
            assert!(erased);
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn a_checkpoint_can_only_resume_with_the_same_exchange_selection() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let provider = echo(&host).await;
    let item = install_with_grants(
        &host,
        &fixture(&script(2, &[(None, SAVE)]), true),
        vec!["require:echo".into(), STORAGE_LOCAL.into(), JOB.into()],
    )
    .await
    .unwrap();
    select(&host, &item, "echo", &provider).await;
    let started = edit(&host, &item, None, JobAction::Start).await.unwrap();
    wait_for(&host, &item, |r| r["progress"] == 35).await;
    edit(&host, &item, Some(&started), JobAction::Pause)
        .await
        .unwrap();
    let paused = wait_for(&host, &item, |r| r["status"] == "paused").await;
    wait_idle(&host).await;
    let fresh = package(
        &host,
        "test.second",
        &script(2, &[(None, RETURN)]),
        offers_echo(),
        &["provide:echo"],
        &[],
    )
    .await;
    select(&host, &item, "echo", &fresh).await;
    assert!(matches!(
        edit(&host, &item, Some(&paused), JobAction::Resume).await,
        Err(PluginError::Denied(_))
    ));
    assert_eq!(row(&host, &item).await, paused);
    edit(&host, &item, Some(&paused), JobAction::Cancel)
        .await
        .unwrap();
}

#[tokio::test]
async fn only_gui_invocations_start_the_selected_capability_service_on_demand() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let bytes = javascript_bundle(
        "example.ondemand",
        "1.0.0",
        r#"export function run(op) {
            if (op === 2) return {result:{v:8}};
            if (op === 3) return {result:{done:true}};
            throw Error('wrong op');
        }"#,
        |m| {
            m["api"] = json!("^2.13");
            m["actions"] = json!([]);
            m["permissions"] =
                json!({"required":["provide:echo", STORAGE_LOCAL, JOB],"optional":[]});
            m["services"] = offers_echo();
            m["services"]["jobs"] =
                json!([{"id":"index","name":"索引","op":3,"service":{"start":"onDemand"}}]);
        },
    );
    let provider = install_with_grants(
        &host,
        &bytes,
        vec!["provide:echo".into(), STORAGE_LOCAL.into(), JOB.into()],
    )
    .await
    .unwrap();
    let code = script(1, &[(None, CALL), (Some(ACK), DONE)]);
    let user = caller(&host, "example.consumer", &code).await;
    select(&host, &user, "echo", &provider).await;
    // 独立无头管理器没有生命周期调度，不能占有界面进程的服务租约。
    let headless = phone(dir.path());
    assert_eq!(run(&headless, &user, "").await.unwrap(), "done");
    assert!(row(&host, &provider).await.is_null());
    let scheduler = tokio::spawn(host.clone().run_automations());
    timeout(TIMEOUT, async {
        while !host.registry.automations.running() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(run(&host, &user, "").await.unwrap(), "done");
    wait_for(&host, &provider, |r| r["status"] == "completed").await;
    host.shutdown();
    scheduler.await.unwrap();
}

#[tokio::test]
async fn restored_startup_and_shutdown_waits_get_one_real_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let first = phone(dir.path());
    let bytes = javascript_bundle(
        "example.lifecycle",
        "1.0.0",
        r#"export function run(op, wire) {
            const {input:{checkpoint, wake}} = JSON.parse(wire);
            if (!checkpoint) return {result:{checkpoint:{step:1},waitFor:'appStarted'}};
            if (checkpoint.step === 1 && wake.event === 'appStarted')
                return {result:{checkpoint:{step:2},waitFor:'appStopping'}};
            if (checkpoint.step === 2 && wake.event === 'appStopping') return {result:{done:true}};
            throw Error('wrong event');
        }"#,
        |m| {
            m["api"] = json!("^2.13");
            m["actions"] = json!([]);
            m["permissions"] = json!({"required":[STORAGE_LOCAL, JOB],"optional":[]});
            m["services"] = json!({"jobs":[{"id":"index","name":"索引","op":2,
                "waitFor":["appStarted","appStopping"],"service":{"start":"manual","restore":true}}]});
        },
    );
    let item = install_with_grants(&first, &bytes, vec![STORAGE_LOCAL.into(), JOB.into()])
        .await
        .unwrap();
    edit(&first, &item, None, JobAction::Start).await.unwrap();
    wait_for(&first, &item, |r| r["waitFor"] == "appStarted").await;
    first.shutdown();
    wait_idle(&first).await;
    let second = phone(dir.path());
    let scheduler = tokio::spawn(second.clone().run_automations());
    wait_for(&second, &item, |r| r["waitFor"] == "appStopping").await;
    let closing = second.clone();
    tokio::task::spawn_blocking(move || {
        closing.finish_automations();
        closing.shutdown();
    })
    .await
    .unwrap();
    scheduler.await.unwrap();
    wait_idle(&second).await;
    assert_eq!(row(&second, &item).await["status"], "completed");
}

#[path = "job_wait_sessions.rs"]
mod waiting;
