//! 用实际安装的 WASM 验证扩展入口。客体从 run 取得操作号，从共享缓冲区读取
//! 回包。数据库和工作文件放在每个测试独立的临时目录。
use super::*;
use serde_json::{json, Value};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;
use tokio::{sync::mpsc, time::timeout};

#[path = "automation_sessions.rs"]
mod automation_sessions;

#[path = "catalog_sessions.rs"]
mod catalog_sessions;

#[path = "card_sessions.rs"]
mod card_sessions;

const TOOL: &str = "tool:lookup";
const HOOK: &str = "hook:userMessage";
const MEMORY: &str = "provider:memory";
const PULSE: &str = r#"{"progress":{"message":"准备 📦","percent":30}}"#;
const WAIT: &str = r#"{"wait":{"milliseconds":5}}"#;
const LONG_WAIT: &str = r#"{"wait":{"milliseconds":30000}}"#;
const CREATE: &str = r#"{"file":{"op":"create","name":"test.txt","base64":"b2s="}}"#;
const TRANSFER: &str = r#"{"transfer":{"route":"absent","output":{"name":"test.txt"}}}"#;
const PICK: &str = r#"{"file":{"op":"pick"}}"#;
const DONE: &str = r#"{"result":{"text":"已完成"}}"#;
const DEADLINE: Duration = Duration::from_secs(10);

fn query() -> Value {
    json!({"arguments":{"query":"查一下 🌍"}})
}

async fn load(host: &PluginManager, code: &str, grants: &[&str]) -> Installed {
    let bytes = bundle_with("test.extensions", "1.0.0", code, |m| {
        m["api"] = json!("^2.3");
        m["permissions"]["optional"] =
            json!([TOOL, HOOK, MEMORY, FILES_READ, FILES_WRITE, STORAGE_LOCAL]);
        m["services"] = json!({
            "tools":[{"id":"lookup","name":"查询","description":"查本地资料","op":2,
                "parameters":{"type":"object","properties":{"query":{"type":"string"}},
                              "additionalProperties":false,"required":["query"]}}],
            "hooks":[{"event":"userMessage","op":3}],
            "providers":[{"kind":"memory","op":4}]
        });
        if grants.contains(&MODEL_PROVIDER) {
            m["permissions"]["required"] = json!([MODEL_PROVIDER]);
            m["modelProvider"] = json!({"auth":"none","endpoint":"https://example.invalid/model",
                "modelsOp":5,"requestOp":6,"eventOp":7});
        }
    });
    install_with_grants(host, &bytes, grants.iter().map(|g| g.to_string()).collect())
        .await
        .unwrap()
}

// 每个实例从第一个步骤开始。检查进度和等待的实际回包，避免把初始输入、
// 上一步的原始数据或权限重复交给客体也误算成功。
fn script(steps: &[&str]) -> String {
    let mut data = String::new();
    let mut code = String::new();
    let mut offset = 8192;
    for (index, output) in steps.iter().enumerate() {
        let text = serde_json::to_string(output).unwrap();
        let n = output.len();
        writeln!(data, "(data (i32.const {offset}) {text})").unwrap();
        writeln!(code, "global.get $step i32.const {index} i32.eq if").unwrap();
        let ack = match index.checked_sub(1).map(|p| steps[p]) {
            Some(PULSE) => Some(r#"{"progress":true}"#),
            Some(WAIT) => Some(r#"{"wait":true}"#),
            _ => None,
        };
        if let Some(ack) = ack {
            writeln!(
                code,
                "local.get 1 i32.const {} i32.ne if unreachable end",
                ack.len()
            )
            .unwrap();
            for (i, byte) in ack.bytes().enumerate() {
                writeln!(
                    code,
                    "i32.const {i} i32.load8_u i32.const {byte} i32.ne if unreachable end"
                )
                .unwrap();
            }
        }
        writeln!(
            code,
            "i32.const {} global.set $step
            i32.const 0 i32.const {offset} i32.const {n} memory.copy
            i32.const {n} return end",
            index + 1
        )
        .unwrap();
        offset += n;
    }
    format!(
        r#"{data}
        (global $step (mut i32) (i32.const 0))
        (func (export "run") (param i32 i32) (result i32) {code} unreachable)"#
    )
}

fn monitor() -> (ExtensionContext, mpsc::UnboundedReceiver<Progress>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let context = ExtensionContext {
        progress: Some(Arc::new(move |p| tx.send(p).unwrap())),
        ..Default::default()
    };
    (context, rx)
}

async fn lookup(
    host: &PluginManager,
    item: &Installed,
    context: ExtensionContext,
) -> Result<ExtensionOutput> {
    host.invoke_extension(
        &ExtensionTarget::from(item),
        ExtensionCall::Tool("lookup"),
        query(),
        context,
    )
    .await
}

async fn choose_memory(host: &PluginManager, item: &Installed) -> ExtensionTarget {
    let kind = ProviderKind::Memory;
    let selection = host.provider_binding(kind).await.unwrap().selection;
    host.select_provider(kind, selection, Some(item.into()))
        .await
        .unwrap()
        .into_iter()
        .find(|b| b.kind == kind)
        .unwrap()
        .target()
        .unwrap()
}

#[tokio::test]
async fn declared_entry_grant_and_opcode_come_from_this_install() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let answer = r#"{"result":{"text":"!"}}"#;
    let code = format!(
        r#"
        (data (i32.const 8192) {answer:?})
        (func (export "run") (param i32 i32) (result i32)
            i32.const 0 i32.const 8192 i32.const {n} memory.copy
            i32.const {pos} local.get 0 i32.const 48 i32.add i32.store8 i32.const {n})"#,
        n = answer.len(),
        pos = answer.find('!').unwrap()
    );
    let mut empty = load(&host, &code, &[]).await;
    empty.grants.push(TOOL.into());
    assert!(matches!(
        lookup(&host, &empty, Default::default()).await,
        Err(PluginError::Denied(_))
    ));
    assert!(host
        .select_provider(ProviderKind::Memory, String::new(), Some((&empty).into()))
        .await
        .is_err());
    let mut item = load(&host, &code, &[TOOL, MEMORY]).await;
    item.manifest.services.as_mut().unwrap().tools[0].op = 3;
    let target = ExtensionTarget::from(&item);
    let invoke = |call| host.invoke_extension(&target, call, query(), Default::default());
    assert_eq!(
        invoke(ExtensionCall::Tool("lookup")).await.unwrap().result["text"],
        "2"
    );
    for call in [
        ExtensionCall::Tool("execute"),
        ExtensionCall::Tool("3"),
        ExtensionCall::Hook(HookEvent::UserMessage),
        ExtensionCall::Hook(HookEvent::TaskFinished),
        ExtensionCall::Provider(ProviderKind::Memory),
    ] {
        assert!(invoke(call).await.is_err());
    }
    assert!(host
        .run(
            target.id.clone(),
            target.revision.clone(),
            "lookup".into(),
            "".into(),
            request()
        )
        .await
        .is_err());
    let bound = choose_memory(&host, &item).await;
    let result = host
        .invoke_extension(
            &bound,
            ExtensionCall::Provider(ProviderKind::Memory),
            json!({"action":"inject"}),
            Default::default(),
        )
        .await
        .unwrap();
    assert_eq!(result.result["text"], "4");
    let item = load(&host, &code, &[HOOK]).await;
    let result = host
        .invoke_extension(
            &(&item).into(),
            ExtensionCall::Hook(HookEvent::UserMessage),
            json!({"text":"hi"}),
            Default::default(),
        )
        .await
        .unwrap();
    assert_eq!(result.result["text"], "3");
    assert!(invoke(ExtensionCall::Tool("lookup")).await.is_err());
    assert_eq!(host.counts(), (0, 0));
}

#[tokio::test]
async fn warm_code_is_shared_without_reusing_memory_or_consuming_extra_slots() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    // 第二次复用实例会从错误的步骤开始，并直接触发 unreachable。
    let item = load(&host, &script(&[PULSE, WAIT, DONE]), &[TOOL]).await;
    let run = || lookup(&host, &item, Default::default());
    for _ in 0..3 {
        assert_eq!(run().await.unwrap().result["text"], "已完成");
        assert_eq!(host.execution.idle_programs(), 1);
        assert_eq!(host.counts(), (0, 0));
    }
    assert_eq!(host.execution.program_hits(), 2);
    let (left, right) = tokio::join!(run(), run());
    left.unwrap();
    right.unwrap();
    assert_eq!(host.execution.idle_programs(), 1);
    let mut slots = vec![];
    for _ in 0..super::super::execution::SLOTS {
        slots.push(host.execution.reserve(None).await.unwrap());
    }
    assert_eq!(host.execution.idle_programs(), 0);
    drop(slots);
    run().await.unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(65)).await;
    tokio::task::yield_now().await;
    tokio::time::resume();
    assert_eq!(host.execution.idle_programs(), 0);
    run().await.unwrap();
    let off = change(&host, &item, Change::Disable)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(host.execution.idle_programs(), 0);
    let on = change(&host, &off, Change::Enable).await.unwrap().unwrap();
    assert!(run().await.is_err());
    assert!(matches!(
        lookup(&host, &on, Default::default()).await,
        Err(PluginError::Denied(_))
    ));
}

#[tokio::test]
async fn warm_code_still_rechecks_the_package_and_manifest_before_running() {
    for update in [
        "UPDATE plugins SET archive=zeroblob(length(archive))",
        "UPDATE plugins SET manifest=json_set(manifest, '$.name', 'modified')",
        "UPDATE plugins SET digest=lower(hex(zeroblob(32)))",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let item = load(&host, &script(&[PULSE, DONE]), &[TOOL]).await;
        lookup(&host, &item, Default::default()).await.unwrap();
        assert_eq!(host.execution.idle_programs(), 1);
        host.registry
            .with_db(|db| {
                db.execute(update, [])?;
                Ok(())
            })
            .unwrap();
        let (context, mut rx) = monitor();
        assert!(lookup(&host, &item, context).await.is_err(), "{update}");
        assert!(rx.try_recv().is_err());
        assert_eq!(host.execution.idle_programs(), 0);
    }
}

#[tokio::test]
async fn bad_arguments_or_supplied_handles_never_enter_guest() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let item = load(&host, &script(&[PULSE, DONE]), &[TOOL, FILES_READ]).await;
    for input in [
        json!(null),
        json!([]),
        json!({}),
        json!({"arguments":null}),
        json!({"arguments":{"query":0}}),
        json!({"arguments":{"query":"a","op":1}}),
        json!({"arguments":{"query":"a"},"files":[{"id":"elsewhere","name":"private.txt"}]}),
    ] {
        let (ctx, mut rx) = monitor();
        let result = host
            .invoke_extension(
                &(&item).into(),
                ExtensionCall::Tool("lookup"),
                input.clone(),
                ctx,
            )
            .await;
        assert!(result.is_err(), "{input}");
        assert!(rx.try_recv().is_err(), "不合规的输入已进入 WASM：{input}");
    }
    let (ctx, mut rx) = monitor();
    lookup(&host, &item, ctx).await.unwrap();
    assert!(rx.try_recv().is_ok());
}

#[tokio::test(start_paused = true)]
async fn progress_and_wait_share_the_service_step_budget_and_end_with_a_result() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let mut steps = vec![PULSE; 31];
    steps.extend([WAIT, DONE]);
    let item = load(&host, &script(&steps), &[TOOL]).await;
    for _ in 0..2 {
        let (ctx, mut rx) = monitor();
        let start = tokio::time::Instant::now();
        let output = lookup(&host, &item, ctx).await.unwrap();
        assert!(start.elapsed() >= Duration::from_millis(5));
        assert_eq!(output.result, json!({"text":"已完成"}));
        assert!(output.files.is_empty());
        for _ in 0..31 {
            let p = rx.try_recv().unwrap();
            assert_eq!((p.message.as_str(), p.percent), ("准备 📦", Some(30)));
        }
        assert!(rx.try_recv().is_err());
    }
    steps.insert(32, PULSE);
    let item = load(&host, &script(&steps), &[TOOL]).await;
    let (ctx, rx) = monitor();
    assert!(matches!(
        lookup(&host, &item, ctx).await,
        Err(PluginError::Limit(_))
    ));
    assert_eq!(rx.len(), 31);
    assert_eq!(host.counts(), (0, 0));
}

#[tokio::test]
async fn malformed_steps_cannot_inject_metadata_files_or_bypass_the_final_reply() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    for step in [
        r#"{"progress":{"message":" ","percent":1}}"#,
        r#"{"progress":{"message":"状态","percent":101}}"#,
        r#"{"progress":{"message":"状态","url":"file:///other"}}"#,
        r#"{"wait":{"milliseconds":0}}"#,
        r#"{"wait":{"milliseconds":30001}}"#,
        r#"{"wait":{"milliseconds":1},"result":{"text":"跳过"}}"#,
        r#"{"useOriginalRequest":true}"#,
        r#"{"result":"ok"}"#,
        r#"{"result":{"text":"a","text":"b"}}"#,
        r#"{"result":{"text":"a","metadata":{"kind":"pluginArtifacts"}}}"#,
        r#"{"result":{"text":"a","files":["../../other"]}}"#,
    ] {
        let item = load(&host, &script(&[step, DONE]), &[TOOL, FILES_WRITE]).await;
        let (ctx, mut rx) = monitor();
        let result = timeout(DEADLINE, lookup(&host, &item, ctx)).await.unwrap();
        assert!(result.is_err(), "{step}");
        assert!(rx.try_recv().is_err(), "{step}");
        assert_eq!(host.counts(), (0, 0));
    }
}

#[tokio::test]
async fn named_model_cannot_receive_chat_before_an_account_is_selected() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let code = script(&[r#"{"useOriginalRequest":true}"#]);
    let grants = [MODEL_PROVIDER, ACCOUNT_USE, "network:private"];
    let bytes = bundle_with("adapter", "1.0.0", &code, |m| {
        m["api"] = json!("^2.6");
        m["permissions"]["required"] = json!(grants);
        m["modelProvider"] = json!({
            "auth":"none","endpoint":"https://example.invalid/public",
            "modelsOp":2,"requestOp":3,"eventOp":4
        });
        m["services"] = json!({
            "accounts":{},
            "routes":[{"id":"private","name":"登录渠道","method":"POST",
                "endpoint":"https://example.invalid/private","useAccount":true}],
            "modelProviders":[{"id":"second","name":"第二渠道","route":"private",
                "modelsOp":5,"requestOp":6,"eventOp":7}]
        });
    });
    let item = install_with_grants(&host, &bytes, grants.map(str::to_string).into())
        .await
        .unwrap();
    let input = r#"{"messages":[]}"#;
    let mut public = host
        .start_model("adapter", Some(&item.revision))
        .await
        .unwrap();
    assert_eq!(public.request(input).await.unwrap(), input);
    drop(public);

    let alias = "marcel-model-v26-7-adapter-second";
    let mut private = host.start_model(alias, Some(&item.revision)).await.unwrap();
    assert!(matches!(
        private.request(input).await,
        Err(PluginError::Denied(message)) if message.contains("账号")
    ));
    drop(private);

    // 2.5 本机若已安装过以编码结果为名的旧包，不能把其历史渠道改投新包。
    install(&host, &bundle("old.plugin", "1.0.0", ECHO))
        .await
        .unwrap();
    let db = rusqlite::Connection::open(crate::data::DataSourceId::PluginRegistry.path(dir.path()))
        .unwrap();
    db.execute("UPDATE plugins SET id=?1 WHERE id='old.plugin'", [alias])
        .unwrap();
    assert!(matches!(
        host.model_identity(alias).await,
        Err(PluginError::Denied(_))
    ));
    assert!(matches!(
        host.start_model(alias, None).await,
        Err(PluginError::Denied(_))
    ));
}

#[tokio::test]
async fn manual_and_model_calls_do_not_inherit_extension_steps() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    for first in [PULSE, WAIT, CREATE, TRANSFER] {
        let grants = [TOOL, FILES_WRITE, MODEL_PROVIDER];
        let item = load(&host, &script(&[first, r#"{"result":"完成"}"#]), &grants).await;
        assert!(
            matches!(
                run(&host, &item, "手动执行").await,
                Err(PluginError::Runtime(_))
            ),
            "{first}"
        );
        let item = load(&host, &script(&[first, DONE]), &grants).await;
        // 同一脚本走扩展入口能正常执行。传输会进入路由授权检查，
        // 手动操作或模型调用则必须在识别步骤时即停止。
        let output = lookup(&host, &item, Default::default()).await;
        if first == TRANSFER {
            assert!(matches!(output, Err(PluginError::Denied(_))));
        } else {
            output.unwrap();
        }
        let mut session = host
            .start_model(&item.manifest.id, Some(&item.revision))
            .await
            .unwrap();
        assert!(
            matches!(session.request("{}").await, Err(PluginError::Runtime(_))),
            "{first}"
        );
        assert_eq!(host.counts(), (0, 0));
    }
}

#[tokio::test]
async fn file_steps_are_scoped_to_tools_and_image_generation_even_in_a_mixed_plugin() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let code = script(&[CREATE, DONE]);
    let item = load(&host, &code, &[TOOL]).await;
    assert!(matches!(
        lookup(&host, &item, Default::default()).await,
        Err(PluginError::Denied(_))
    ));
    let item = load(&host, &code, &[TOOL, FILES_WRITE, MEMORY, HOOK]).await;
    let output = lookup(&host, &item, Default::default()).await.unwrap();
    assert!(output.files.is_empty());
    let memory = choose_memory(&host, &item).await;
    assert!(host
        .invoke_extension(
            &memory,
            ExtensionCall::Provider(ProviderKind::Memory),
            json!({"action":"inject"}),
            Default::default()
        )
        .await
        .is_err());
    assert!(host
        .invoke_extension(
            &(&item).into(),
            ExtensionCall::Hook(HookEvent::UserMessage),
            json!({"text":"hi"}),
            Default::default()
        )
        .await
        .is_err());
    assert_eq!(host.counts(), (0, 0));
}

fn file(host: &PluginManager) -> PluginFile {
    let mut raw = host.new_temp_file().unwrap();
    raw.write_all(b"sample").unwrap();
    PluginFile::finish(raw, "sample.txt", "text/plain").unwrap()
}

#[tokio::test]
async fn only_live_handles_can_be_returned_and_raw_ids_never_escape_result() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let input = file(&host);
    let path = input.path().to_owned();
    let reply = json!({"result":{"text":"文件","files":[input.id]}}).to_string();
    let code = script(&[&reply]);
    let item = load(&host, &code, &[TOOL, FILES_WRITE]).await;
    let ctx = ExtensionContext {
        files: vec![input.clone()],
        ..Default::default()
    };
    assert!(matches!(
        lookup(&host, &item, ctx).await,
        Err(PluginError::Denied(_))
    ));
    let item = load(&host, &code, &[TOOL, FILES_READ, FILES_WRITE]).await;
    let ctx = ExtensionContext {
        files: vec![input],
        ..Default::default()
    };
    let output = lookup(&host, &item, ctx).await.unwrap();
    assert_eq!(output.result, json!({"text":"文件"}));
    assert_eq!(output.files.len(), 1);
    assert_eq!(std::fs::read(output.files[0].path()).unwrap(), b"sample");
    // 前一次的工作文件仍存在，但相同修订的第二次调用不能复用其编号。
    assert!(matches!(
        lookup(&host, &item, Default::default()).await,
        Err(PluginError::Denied(_))
    ));
    drop(output);
    assert!(!path.exists());
}

#[tokio::test]
async fn dropping_a_pending_picker_releases_the_guest_and_its_work_files() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let item = load(
        &host,
        &script(&[CREATE, PICK, DONE]),
        &[TOOL, FILES_READ, FILES_WRITE],
    )
    .await;
    let input = file(&host);
    let work = input.path().parent().unwrap().to_owned();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let ctx = ExtensionContext {
        files: vec![input],
        pick: Some(Arc::new(move || {
            tx.send(()).unwrap();
            Box::pin(std::future::pending())
        })),
        ..Default::default()
    };
    let mut call = Box::pin(lookup(&host, &item, ctx));
    tokio::select! {
        _ = &mut call => panic!("选择器尚未返回"),
        signal=timeout(DEADLINE,rx.recv())=>signal.unwrap().unwrap()
    }
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 2);
    drop(call);
    assert_eq!(host.counts(), (0, 0));
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);

    let ctx = ExtensionContext {
        pick: Some(Arc::new(|| Box::pin(async { Err(PluginError::Cancelled) }))),
        ..Default::default()
    };
    assert!(matches!(
        lookup(&host, &item, ctx).await,
        Err(PluginError::Cancelled)
    ));
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
}

#[tokio::test]
async fn disable_or_reinstall_interrupts_wait_and_invalidates_the_old_tool() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let code = script(&[PULSE, LONG_WAIT, DONE]);
    for disable in [true, false] {
        let item = load(&host, &code, &[TOOL]).await;
        let (ctx, mut rx) = monitor();
        let revoke = async {
            rx.recv().await.unwrap();
            if disable {
                change(&host, &item, Change::Disable).await.unwrap();
            } else {
                let replacement = load(&host, &code, &[TOOL]).await;
                assert_ne!(replacement.revision, item.revision);
            }
        };
        let (result, ()) = timeout(DEADLINE, async {
            tokio::join!(lookup(&host, &item, ctx), revoke)
        })
        .await
        .unwrap();
        assert!(matches!(result, Err(PluginError::Cancelled)));
        assert!(matches!(
            lookup(&host, &item, Default::default()).await,
            Err(PluginError::Conflict)
        ));
        assert_eq!(host.counts(), (0, 0));
    }
}

#[tokio::test]
async fn switching_memory_interrupts_guest_and_reselecting_cannot_revive_the_old_call() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let item = load(&host, &script(&[PULSE, LONG_WAIT, DONE]), &[MEMORY]).await;
    let target = choose_memory(&host, &item).await;
    let kind = ProviderKind::Memory;
    let invoke = |ctx| {
        host.invoke_extension(
            &target,
            ExtensionCall::Provider(kind),
            json!({"action":"inject"}),
            ctx,
        )
    };
    let (ctx, mut rx) = monitor();
    let switch = async {
        rx.recv().await.unwrap();
        host.select_provider(kind, target.selection.clone().unwrap(), None)
            .await
            .unwrap();
    };
    let (result, ()) = timeout(DEADLINE, async { tokio::join!(invoke(ctx), switch) })
        .await
        .unwrap();
    assert!(matches!(result, Err(PluginError::Cancelled)));
    let again = choose_memory(&host, &item).await;
    assert_ne!(again.selection, target.selection);
    assert_eq!(again.revision, target.revision);
    assert!(matches!(
        invoke(Default::default()).await,
        Err(PluginError::Conflict)
    ));
    assert_eq!(host.counts(), (0, 0));
}

#[tokio::test]
async fn concurrent_memory_hosts_cannot_overwrite_a_later_state() {
    use crate::plugins::{execution::Target, storage::Storage};

    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let other = PluginManager::new(dir.path());
    let code = script(&[
        r#"{"storage":{"op":"get","key":"notes"}}"#,
        PULSE,
        r#"{"storage":{"op":"set","key":"notes","value":"stale"}}"#,
        r#"{"storage":{"op":"set","key":"digest","value":"also done"}}"#,
        DONE,
    ]);
    let item = load(&host, &code, &[MEMORY, STORAGE_LOCAL]).await;
    let target = choose_memory(&host, &item).await;
    let plain = Target {
        id: target.id.clone(),
        revision: target.revision.clone(),
    };
    let invoke = |ctx| {
        host.invoke_extension(
            &target,
            ExtensionCall::Provider(ProviderKind::Memory),
            json!({"action":"apply"}),
            ctx,
        )
    };
    // 第一次从没有命名空间开始。第二次复用原键，第三次删掉它。
    for update in [Some("new"), Some("newer"), None] {
        let other = other.clone();
        let peer = plain.clone();
        let ctx = ExtensionContext {
            progress: Some(Arc::new(move |_| {
                let key = "notes".to_owned();
                let step = match update {
                    Some(value) => Storage::Set {
                        key,
                        value: value.to_owned(),
                    },
                    None => Storage::Delete { key },
                };
                other
                    .registry
                    .storage(&peer, None, step, None, &|| false)
                    .unwrap();
            })),
            ..Default::default()
        };
        let error = invoke(ctx).await.err().unwrap();
        assert!(error.to_string().contains("刚被其他操作更新"));
        let read = Storage::Get {
            key: "notes".into(),
        };
        let body = host
            .registry
            .storage(&plain, None, read, None, &|| false)
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["storage"]["value"],
            json!(update)
        );
    }
    // 本操作自己连接写两个键不应误报版本冲突。
    invoke(Default::default()).await.unwrap();
}

#[tokio::test]
async fn runaway_tool_is_time_limited_and_does_not_poison_the_next_install() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let item = load(&host, LOOP, &[TOOL]).await;
    let result = timeout(DEADLINE, lookup(&host, &item, Default::default()))
        .await
        .unwrap();
    assert!(matches!(result, Err(PluginError::Limit(_))));
    assert_eq!(host.counts(), (0, 0));
    let item = load(&host, &script(&[DONE]), &[TOOL]).await;
    lookup(&host, &item, Default::default()).await.unwrap();
}

// 开发版和正式版可能共用插件库，但不共享进程内的取消信号。
// 在客体报告进度后让另一个管理器切回内置，再由虚拟时钟唤醒第一份调用。
async fn switch_during_wait(steps: &[&str]) -> (Result<ExtensionOutput>, bool) {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let other = PluginManager::new(dir.path());
    let item = load(&host, &script(steps), &[MEMORY, STORAGE_LOCAL]).await;
    let target = choose_memory(&host, &item).await;
    let kind = ProviderKind::Memory;
    let (ctx, mut rx) = monitor();
    let call = host.invoke_extension(
        &target,
        ExtensionCall::Provider(kind),
        json!({"action":"inject"}),
        ctx,
    );
    let switch = async {
        rx.recv().await.unwrap();
        let start = tokio::time::Instant::now();
        tokio::time::sleep(Duration::from_secs(1)).await;
        other
            .select_provider(kind, target.selection.clone().unwrap(), None)
            .await
            .unwrap();
        assert!(start.elapsed() < Duration::from_secs(30));
    };
    let (result, ()) = tokio::join!(call, switch);
    let current = host.list().await.unwrap().pop().unwrap();
    assert_eq!(current.revision, item.revision);
    assert_eq!(host.counts(), (0, 0));
    (result, current.services.unwrap().has_data)
}

#[tokio::test(start_paused = true)]
async fn another_process_switching_memory_blocks_the_old_result() {
    let (result, _) = switch_during_wait(&[PULSE, LONG_WAIT, DONE]).await;
    assert!(matches!(result, Err(PluginError::Conflict)));
}

#[tokio::test(start_paused = true)]
async fn another_process_switching_memory_prevents_a_later_storage_write() {
    let write = r#"{"storage":{"op":"set","key":"memo","value":"旧任务"}}"#;
    let (result, has_data) = switch_during_wait(&[PULSE, LONG_WAIT, write, DONE]).await;
    assert!(!has_data, "服务已切换，旧调用仍写入了本机存储");
    assert!(matches!(result, Err(PluginError::Conflict)));
}
