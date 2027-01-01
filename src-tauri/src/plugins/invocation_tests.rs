//! 只跑临时插件库里的一段 JS。审批由测试直接响应，绝不进入真实模型、SSH 或记忆实现。
use super::*;
use crate::plugins::{
    execution::{Execution, Target, HOST_CALLBACK},
    tests::{archive_with, bundle_with, install_with_grants, ECHO},
    Change, ExchangeChange, ExtensionCall, ExtensionContext, ExtensionTarget, JobAction,
    ProviderKind,
};
use serde_json::json;
use tokio::time::timeout;

const ID: &str = "host.requests";
const MODEL: &str = "invoke:model.ask";
const SOURCE: &str = r#"
export async function run(op, raw, host) {
    const requests = op === 3 ? [{operation:"terminal.execute",input:"do not run"}]
        : op === 2 ? [{operation:"model.ask",input:"工具"}] : JSON.parse(JSON.parse(raw).input);
    let text = "";
    for (const item of requests) {
        const result = await host.step(item.direct ? item.direct : {service:{host:item}});
        if ("ticket" in result.host || "permit" in result.host || "conversationId" in result.host) throw 1;
        text += result.host.result;
    }
    return {result:op === 2 ? {text} : text};
}
"#;

fn declaration() -> serde_json::Value {
    json!({
        "formatVersion":1, "name":"请求测试","id":ID,"version":"1.0.0",
        "runtime":"javascript","platforms":[std::env::consts::OS], "api":"^2.8",
        "bufferBytes":4096,"moduleSha256":package::digest(SOURCE.as_bytes()),
        "actions":[{"id":"check","name":"核对","op":1}],
        "permissions":{"required":[],"optional":[MODEL,"tool:query","invoke:terminal.inspect"]},
        "services":{
            "hostOperations":["model.ask","terminal.inspect"],
            "tools":[{"id":"query","name":"提问","description":"离线执行","parameters":{"type":"object"},"op":2}]
        }
    })
}

fn archive() -> Vec<u8> {
    archive_with(declaration(), SOURCE.as_bytes().to_vec())
}

async fn installed(dir: &tempfile::TempDir) -> (PluginManager, Installed) {
    let host = PluginManager::new(dir.path());
    host.observe_invocations(|| {});
    let item = install_with_grants(
        &host,
        &archive(),
        vec![
            MODEL.into(),
            "tool:query".into(),
            "invoke:terminal.inspect".into(),
        ],
    )
    .await
    .unwrap();
    (host, item)
}

fn run(
    host: &PluginManager,
    item: &Installed,
    input: serde_json::Value,
) -> tokio::task::JoinHandle<Result<String>> {
    let host = host.clone();
    let revision = item.revision.clone();
    tokio::spawn(async move {
        host.run(
            ID.into(),
            revision,
            "check".into(),
            input.to_string(),
            "run".into(),
        )
        .await
        .map(|v| v.output)
    })
}

async fn next(host: &PluginManager) -> ServiceRequest {
    timeout(Duration::from_secs(6), async {
        loop {
            if let Some(request) = host.service_requests().pop() {
                return request;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("没有收到宿主申请")
}

#[tokio::test]
async fn permission_is_per_operation_and_origin_and_selection_expires_at_end_of_call() {
    let dir = tempfile::tempdir().unwrap();
    let (host, item) = installed(&dir).await;
    let input = json!([
        {"operation":"model.ask","input":"甲"},
        {"direct":{"host":{"operation":"model.ask","input":"乙"}}}
    ]);
    let task = run(&host, &item, input.clone());
    let first = next(&host).await;
    assert_eq!(first.input, "甲");
    assert_eq!(first.plugin_id, ID);
    assert_eq!(first.revision, item.revision);
    let scope = "primary";
    let ticket = first.ticket.clone();
    let entry = format!("{ENTRY_PREFIX}{ticket}");
    assert!(host
        .grant_ui_once(
            ID.into(),
            item.revision.clone(),
            entry.clone(),
            "model.ask".into(),
            scope.into()
        )
        .await
        .is_err());
    let key = host
        .service_permit(ticket.clone(), scope.into())
        .await
        .unwrap();
    assert!(host
        .service_permit(ticket.clone(), scope.into())
        .await
        .is_err());
    assert!(host.for_ui(Some(&key), "other").is_err());
    let approved = host.for_ui(Some(&key), scope).unwrap();
    let check = |op: &str| {
        approved.check_ui_host(ID.into(), item.revision.clone(), entry.clone(), op.into())
    };
    check("model.ask").await.unwrap();
    assert!(check("terminal.inspect").await.is_err());
    assert!(host
        .check_ui_host(
            ID.into(),
            item.revision.clone(),
            entry.clone(),
            "model.ask".into()
        )
        .await
        .is_err());
    approved.check_invoke_input(&entry, "甲").unwrap();
    assert!(approved.check_invoke_input(&entry, "乙").is_err());
    let selection = "a".repeat(64);
    assert!(!host
        .service_model_budget(&ticket, selection.clone(), None)
        .unwrap());
    assert!(host
        .service_model_budget(&ticket, selection.clone(), Some(0))
        .is_err());
    assert!(host
        .service_model_budget(&ticket, selection.clone(), Some(33))
        .is_err());
    assert!(host
        .service_model_budget(&ticket, selection.clone(), Some(2))
        .unwrap());
    let consume = |request_id: &str| {
        approved.ui_host_request(
            ID.into(),
            item.revision.clone(),
            entry.clone(),
            "model.ask".into(),
            request_id.into(),
        )
    };
    let pending = consume("one").await.unwrap();
    assert!(consume("two").await.is_err());
    approved.charge_service_model(&entry, &selection).unwrap();
    pending.finish().await.unwrap();
    host.service_reply(&ticket, Some("一".into())).unwrap();
    assert!(host.service_reply(&ticket, Some("重放".into())).is_err());
    assert!(host.for_ui(Some(&key), scope).is_err());
    assert!(check("model.ask").await.is_err());
    let second = next(&host).await;
    assert_eq!(second.input, "乙");
    let key = host
        .service_permit(second.ticket.clone(), scope.into())
        .await
        .unwrap();
    let approved = host.for_ui(Some(&key), scope).unwrap();
    assert!(host
        .service_model_budget(&second.ticket, selection.clone(), None)
        .unwrap());
    let entry = format!("{ENTRY_PREFIX}{}", second.ticket);
    approved.charge_service_model(&entry, &selection).unwrap();
    assert!(approved.charge_service_model(&entry, &selection).is_err());
    host.service_reply(&second.ticket, Some("二".into()))
        .unwrap();
    assert_eq!(task.await.unwrap().unwrap(), "一二");
    let again = run(&host, &item, input);
    let pending = next(&host).await;
    host.service_permit(pending.ticket.clone(), scope.into())
        .await
        .unwrap();
    assert!(!host
        .service_model_budget(&pending.ticket, selection.clone(), None)
        .unwrap());
    host.service_model_budget(&pending.ticket, selection.clone(), Some(3))
        .unwrap();
    assert!(!host
        .service_model_budget(&pending.ticket, "b".repeat(64), None)
        .unwrap());
    assert!(!host
        .service_model_budget(&pending.ticket, selection, None)
        .unwrap());
    host.service_reply(&pending.ticket, None).unwrap();
    assert!(matches!(again.await.unwrap(), Err(PluginError::Cancelled)));
    assert!(host.service_requests().is_empty());
}

#[tokio::test]
async fn cancelled_tool_removes_the_dialog_and_interrupts_the_approved_host_operation() {
    let dir = tempfile::tempdir().unwrap();
    let (host, item) = installed(&dir).await;
    let (caller, _, _) = host.scoped_extensions("thread").await.unwrap();
    let target = ExtensionTarget::from(&item);
    let invoked = tokio::spawn(async move {
        caller
            .invoke_extension(
                &target,
                ExtensionCall::Tool("query"),
                json!({"arguments":{}}),
                ExtensionContext::default(),
            )
            .await
    });
    let request = next(&host).await;
    assert_eq!(request.conversation_id.as_deref(), Some("thread"));
    assert_eq!(request.source, "对话工具");
    assert!(host
        .service_permit(request.ticket.clone(), "other".into())
        .await
        .is_err());
    let key = host
        .service_permit(request.ticket.clone(), "thread".into())
        .await
        .unwrap();
    let approved = host.for_ui(Some(&key), "thread").unwrap();
    let entry = format!("{ENTRY_PREFIX}{}", request.ticket);
    assert!(approved
        .check_invocation_target(&entry, &ExtensionTarget::from(&item))
        .await
        .is_err());
    let pending = approved
        .ui_host_request(
            ID.into(),
            item.revision.clone(),
            entry,
            "model.ask".into(),
            "nested".into(),
        )
        .await
        .unwrap();
    let mut cancelled = pending.cancel_receiver();
    invoked.abort();
    let _ = invoked.await;
    timeout(Duration::from_secs(2), cancelled.changed())
        .await
        .unwrap()
        .unwrap();
    assert!(*cancelled.borrow());
    assert!(pending.finish().await.is_err());
    assert!(host.service_requests().is_empty());
    assert!(host.for_ui(Some(&key), "thread").is_err());
}

#[tokio::test]
async fn denied_unknown_or_edited_inputs_never_run_and_changing_revision_retracts_the_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let (host, item) = installed(&dir).await;
    for request in [
        json!({"operation":"memory.search","input":"内容"}),
        json!({"operation":"model.ask","conversationId":"forged"}),
        json!({"operation":"model.ask","input":123}),
        json!({"operation":"terminal.execute","input":"echo test"}),
    ] {
        assert!(run(&host, &item, json!([request])).await.unwrap().is_err());
        assert!(host.service_requests().is_empty());
    }
    let metrics = json!({"command":"echo test", "fields":["ok"]}).to_string();
    let task = run(
        &host,
        &item,
        json!([{"operation":"terminal.inspect","input":metrics}]),
    );
    let request = next(&host).await;
    let key = host
        .service_permit(request.ticket.clone(), "session".into())
        .await
        .unwrap();
    let active = host.for_ui(Some(&key), "session").unwrap();
    let entry = format!("{ENTRY_PREFIX}{}", request.ticket);
    active
        .check_invoke_command(&entry, "echo test", &["ok".into()])
        .unwrap();
    assert!(active
        .check_invoke_command(&entry, "echo other", &["ok".into()])
        .is_err());
    assert!(active
        .check_invoke_command(&entry, "echo test", &["other".into()])
        .is_err());
    host.change(
        ID.into(),
        item.revision.clone(),
        Change::Permissions,
        vec![MODEL.into()],
        uuid::Uuid::new_v4().to_string(),
    )
    .await
    .unwrap();
    assert!(timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap()
        .is_err());
    assert!(host.service_requests().is_empty());
    assert!(host.for_ui(Some(&key), "session").is_err());
}

#[tokio::test]
async fn a_removed_permit_with_a_lost_reply_does_not_occupy_a_mobile_slot_forever() {
    let dir = tempfile::tempdir().unwrap();
    let (host, item) = installed(&dir).await;
    let task = run(
        &host,
        &item,
        json!([{"operation":"model.ask","input":"offline"}]),
    );
    let request = next(&host).await;
    let key = host
        .service_permit(request.ticket.clone(), "thread".into())
        .await
        .unwrap();
    host.release_ui_permit(&key);
    assert!(host.service_requests().is_empty());
    assert!(matches!(
        timeout(Duration::from_secs(6), task)
            .await
            .unwrap()
            .unwrap(),
        Err(PluginError::Cancelled)
    ));
    assert!(host.registry.invocations.queue.lock().is_empty());
    assert!(host.service_reply(&request.ticket, None).is_ok());
}

#[tokio::test]
async fn busy_host_callback_never_waits_for_its_own_lane_or_exhausted_mobile_slots() {
    let engine = Execution::new();
    let key = Target {
        id: ID.into(),
        revision: "rev".into(),
    };
    let first = engine.start("outer".into(), Some(key.clone())).unwrap();
    let lock = first.serialize().await.unwrap();
    let slot = engine
        .reserve_group(Some(&key), true, engine.limit)
        .await
        .unwrap();
    let second = engine.start("nested".into(), Some(key.clone())).unwrap();
    timeout(
        Duration::from_secs(1),
        HOST_CALLBACK.scope(None, async {
            assert!(matches!(
                second.serialize().await,
                Err(PluginError::Limit(_))
            ));
            assert!(matches!(
                engine.reserve(None).await,
                Err(PluginError::Limit(_))
            ));
        }),
    )
    .await
    .unwrap();
    drop((slot, lock));
    assert!(second.serialize().await.is_ok());
    assert!(engine.reserve(None).await.is_ok());
}

#[tokio::test]
async fn active_service_borrows_unused_collaborator_slot_on_two_instance_devices() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = PluginManager::new(dir.path());
    host.execution = Execution::with_slots(2);
    host.observe_invocations(|| {});
    let helper = bundle_with("demo.helper", "1.0.0", ECHO, |m| {
        m["permissions"]["optional"] = json!(["provide:demo.format"]);
        m["services"] =
            json!({"provides":[{"id":"demo.format","name":"格式化","version":"1.0.0","op":2}]});
    });
    let helper = install_with_grants(&host, &helper, vec!["provide:demo.format".into()])
        .await
        .unwrap();
    let mut declaration = declaration();
    declaration["permissions"]["optional"] =
        json!(["invoke:web.search", "require:demo.format", "tool:query"]);
    declaration["services"]["hostOperations"] = json!(["web.search"]);
    declaration["services"]["requires"] =
        json!([{"id":"demo.format","name":"格式化","version":"^1"}]);
    let item = install_with_grants(
        &host,
        &archive_with(declaration, SOURCE.as_bytes().to_vec()),
        vec!["invoke:web.search".into(), "require:demo.format".into()],
    )
    .await
    .unwrap();
    let row = host.exchange_bindings().await.unwrap().pop().unwrap();
    host.select_exchange(ExchangeChange {
        consumer_id: row.consumer_id,
        consumer_revision: row.consumer_revision,
        kind: row.kind,
        id: row.id,
        selection: row.selection,
        plugin_id: Some(helper.manifest.id),
        revision: Some(helper.revision),
    })
    .await
    .unwrap();
    let result = r#"{"result":{"text":"OK"}}"#;
    let code = format!(
        r#"(data (i32.const 8192) {1})
        (func (export "run") (param i32 i32) (result i32)
        i32.const 0 i32.const 8192 i32.const {0} memory.copy i32.const {0})"#,
        result.len(),
        serde_json::to_string(result).unwrap()
    );
    let provider = bundle_with("demo.provider", "1.0.0", &code, |m| {
        m["permissions"]["optional"] = json!(["provider:webSearch"]);
        m["services"] = json!({"providers":[{"kind":"webSearch","op":2}]});
    });
    let provider = install_with_grants(&host, &provider, vec!["provider:webSearch".into()])
        .await
        .unwrap();
    let kind = ProviderKind::WebSearch;
    host.select_provider(kind, String::new(), Some((&provider).into()))
        .await
        .unwrap();
    let target = host.provider_binding(kind).await.unwrap().target().unwrap();
    let request = json!({"operation":"web.search","input":"query"});
    let task = run(&host, &item, json!([request, request]));
    for index in 0..2 {
        let pending = next(&host).await;
        let scope = "thread";
        let key = host
            .service_permit(pending.ticket.clone(), scope.into())
            .await
            .unwrap();
        let approved = host.for_ui(Some(&key), scope).unwrap();
        let entry = format!("{ENTRY_PREFIX}{}", pending.ticket);
        approved
            .check_invocation_target(&entry, &target)
            .await
            .unwrap();
        let answer = timeout(
            Duration::from_secs(4),
            approved.with_ui_host(
                ID.into(),
                item.revision.clone(),
                entry,
                "web.search".into(),
                format!("call{index}"),
                async {
                    let reply = host
                        .invoke_extension(
                            &target,
                            ExtensionCall::Provider(kind),
                            json!({"query":"query"}),
                            ExtensionContext::default(),
                        )
                        .await?;
                    Ok(reply.result["text"].as_str().unwrap().to_owned())
                },
            ),
        )
        .await
        .unwrap()
        .unwrap();
        host.service_reply(&pending.ticket, Some(answer)).unwrap();
    }
    assert_eq!(task.await.unwrap().unwrap(), "OKOK");
    let _all = timeout(
        Duration::from_secs(1),
        host.execution.reserve_group(None, false, 2),
    )
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test]
async fn cancellation_in_another_process_expires_a_job_approval_before_the_next_background_check() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    host.observe_invocations(|| {});
    let mut spec = declaration();
    spec["permissions"]["optional"] = json!([
        "invoke:terminal.execute",
        "job:check",
        "storage.local",
        "tool:query"
    ]);
    spec["services"]["hostOperations"] = json!(["terminal.execute"]);
    spec["services"]["jobs"] = json!([{"id":"check","op":3,"name":"长任务"}]);
    let item = install_with_grants(
        &host,
        &archive_with(spec, SOURCE.as_bytes().to_vec()),
        vec![
            "invoke:terminal.execute".into(),
            "job:check".into(),
            "storage.local".into(),
        ],
    )
    .await
    .unwrap();
    host.change_job(
        ID.into(),
        item.revision.clone(),
        "check".into(),
        None,
        JobAction::Start,
        None,
    )
    .await
    .unwrap();
    let pending = next(&host).await;
    assert_eq!(pending.source, "插件长任务");
    let key = host
        .service_permit(pending.ticket.clone(), "terminal".into())
        .await
        .unwrap();
    let approved = host.for_ui(Some(&key), "terminal").unwrap();
    let check = || {
        approved.check_ui_host(
            ID.into(),
            item.revision.clone(),
            format!("{ENTRY_PREFIX}{}", pending.ticket),
            "terminal.execute".into(),
        )
    };
    check().await.unwrap();
    // 直接改临时库模拟另一个进程。两个本机管理器共用 ACTIVE，不能模拟这个窗口。
    let other = PluginManager::new(dir.path());
    other.registry.with_db(|db| {
        assert_eq!(db.execute("UPDATE plugin_jobs SET status='cancelled',checkpoint=NULL,cost=0 WHERE revision=?1 AND status='running'", [&item.revision])?,1);
        Ok(())
    }).unwrap();
    assert!(check().await.is_err());
    host.service_reply(&pending.ticket, None).unwrap();
}

#[tokio::test]
async fn borrowed_slots_return_after_delayed_children_and_do_not_keep_extra_permits() {
    let engine = Execution::with_slots(3);
    let mut caller = engine.reserve_group(None, false, 2).await.unwrap();
    let pool = caller.pool().unwrap();
    let late = HOST_CALLBACK
        .scope(Some(pool.clone()), async {
            let mut service = engine.reserve_group(None, false, 2).await.unwrap();
            let late = engine
                .borrow_slot(&service.pool().unwrap(), None, false)
                .unwrap();
            service.release_spare();
            drop(service);
            assert!(engine.borrow_slot(&pool, None, false).is_err());
            late
        })
        .await;
    drop(late);
    let _reserved = engine.borrow_slot(&pool, None, false).unwrap();
    let _extra = timeout(Duration::from_secs(1), engine.reserve(None))
        .await
        .unwrap()
        .unwrap();
}
