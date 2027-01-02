use super::*;
use crate::plugins::execution::SLOTS;
use std::time::Duration;
use tokio::time::timeout;

fn model_bundle(code: &str) -> Vec<u8> {
    bundle_with("adapter", "1.0.0", code, |manifest| {
        manifest["api"] = "^2.1".into();
        manifest["permissions"]["required"] = serde_json::json!([MODEL_PROVIDER]);
        manifest["modelProvider"] = serde_json::json!({
            "endpoint":"https://example.invalid/model", "auth":"none",
            "modelsOp":2, "requestOp":3, "eventOp":4
        });
    })
}

async fn provider(manager: &PluginManager, code: &str) -> Installed {
    install_with_grants(manager, &model_bundle(code), vec![MODEL_PROVIDER.into()])
        .await
        .unwrap()
}

const NETWORK_MODEL: &str = "marcel-model-v26-7-adapter-remote";

async fn network_adapter(host: &PluginManager, format: &str, source: &str) -> Installed {
    use serde_json::json;
    let grants = [MODEL_PROVIDER, package::NETWORK_REQUEST];
    let bytes = javascript_bundle("adapter", "1.0.0", source, |manifest| {
        manifest["api"] = json!("^2.14");
        manifest["permissions"]["required"] = json!(grants);
        manifest["modelProvider"] = json!({
            "endpoint":"https://fixed.invalid/chat", "auth":"none",
            "modelsOp":2, "requestOp":3, "eventOp":4
        });
        manifest["services"] = json!({
            "resources":["network"],
            "modelProviders":[{
                "id":"remote", "name":"按需模型", "route":"$network", "streamFormat":format,
                "modelsOp":5, "requestOp":6, "eventOp":7
            }]
        });
    });
    install_with_grants(host, &bytes, grants.map(str::to_owned).into())
        .await
        .unwrap()
}

#[tokio::test]
async fn only_an_explicit_network_model_can_request_a_runtime_destination() {
    use serde_json::json;
    use std::sync::Arc;
    let dir = tempfile::tempdir().unwrap();
    let mut host = PluginManager::new(dir.path());
    Arc::get_mut(&mut host.registry).unwrap().simulation =
        Some(Arc::new(|_| panic!("无效模型目标不应触发网络请求")));
    let item = network_adapter(
        &host,
        "ndjson",
        r#"
        export function run(op, raw) {
            if (op === 5) return {result:{data:[{id:'demo'}]}};
            if (op === 3 || op === 6) return JSON.parse(raw).input.answer;
            throw new Error('unexpected op');
        }
    "#,
    )
    .await;
    let identity = host.routing_model_identity(NETWORK_MODEL).await.unwrap();
    assert_eq!(identity.0, item.revision);
    assert!(identity.1.contains("按需模型"));
    let input = |answer: &str| json!({"answer":answer}).to_string();
    let timeout = Duration::from_secs(1);
    let mut fixed = host.start_model("adapter", None).await.unwrap();
    assert!(!fixed.uses_network());
    assert_eq!(fixed.provider().endpoint, "https://fixed.invalid/chat");
    let request = r#"{"network":{"endpoint":"https://dynamic.invalid/chat","method":"POST"}}"#;
    let body = fixed
        .request(&input(&format!(r#"{{"result":{request}}}"#)))
        .await
        .unwrap();
    assert_eq!(body, request);
    assert!(matches!(
        fixed.send_network(body, timeout).await,
        Err(PluginError::Conflict)
    ));
    drop(fixed);

    let mut listing = host.start_model(NETWORK_MODEL, None).await.unwrap();
    assert!(listing.uses_network());
    assert!(listing.provider().endpoint.is_empty());
    assert_eq!(listing.provider().auth, ModelAuth::None);
    assert_eq!(
        listing.provider().stream_format,
        Some(ModelStreamFormat::Ndjson)
    );
    assert_eq!(
        listing.models().await.unwrap(),
        r#"{"data":[{"id":"demo"}]}"#
    );
    drop(listing);

    // 即使原请求来自宿主，也不能把它当作目标或套用同包的默认 POST 地址。
    let mut pass = host.start_model(NETWORK_MODEL, None).await.unwrap();
    assert!(pass
        .request(&input(r#"{"useOriginalRequest":true}"#))
        .await
        .is_err());
    drop(pass);
    for invalid in [
        r#"{"messages":[]}"#,
        r#"{"network":null}"#,
        r#"{"network":["https://dynamic.invalid","POST"]}"#,
        r#"{"network":{"endpoint":"https://dynamic.invalid"}}"#,
        r#"{"network":{"endpoint":"","method":"POST"}}"#,
        r#"{"network":{"endpoint":"https://dynamic.invalid","method":"POST","unexpected":true}}"#,
        r#"{"network":{"endpoint":"https://dynamic.invalid","method":"POST","resume":{}}}"#,
        r#"{"network":{"endpoint":"https://dynamic.invalid","method":"POST","text":"ok","body":null}}"#,
        r#"{"network":{"endpoint":"https://dynamic.invalid","method":"POST"},"body":{}}"#,
        r#"{"network":{},"network":{"endpoint":"https://dynamic.invalid","method":"POST"}}"#,
        r#"{"network":{"endpoint":"https://dynamic.invalid","method":"GET","method":"POST"}}"#,
    ] {
        let mut session = host.start_model(NETWORK_MODEL, None).await.unwrap();
        let output = session
            .request(&input(&format!(r#"{{"result":{invalid}}}"#)))
            .await
            .unwrap();
        let error = session.send_network(output, timeout).await.unwrap_err();
        assert!(!error.to_string().contains("dynamic.invalid"));
        // 无界面首次授权会返回 Denied；不能让它掩盖本应在审批前拒绝的格式错误。
        assert!(matches!(
            error,
            PluginError::Runtime(_) | PluginError::Invalid(_)
        ));
        assert!(matches!(
            session.event("{}").await,
            Err(PluginError::Conflict)
        ));
    }
    assert_eq!(host.counts(), (0, 0));
}

async fn respond_to_network(host: &PluginManager, decision: &str) {
    loop {
        if let Some(request) = host.resource_requests().pop() {
            assert_eq!(request.plugin_id, "adapter");
            assert_eq!(request.origin, "https://dynamic.invalid");
            assert_eq!(request.method, "PATCH");
            host.resource_reply(&request.ticket, decision)
                .await
                .unwrap();
            return;
        }
        tokio::task::yield_now().await;
    }
}

const NETWORK_SCRIPT: &str = r#"
    let state;
    export function run(op, raw) {
        if (op === 6 && state === undefined) {
            if (raw.includes('host-test-only')) throw new Error('unexpected config');
            const { input } = JSON.parse(raw);
            state = 'same-instance';
            return { result: { network: {
                endpoint:'https://dynamic.invalid:443/v1/model', method:'PATCH',
                headers:{'X-Source':'plugin'}, query:{region:'a+b'}, body:input
            } } };
        }
        if (op === 7 && state === 'same-instance') {
            const content = JSON.parse(raw).answer;
            return {chunks:[{choices:[{delta:{content}, finish_reason:'stop'}]}], done:true};
        }
        throw new Error('unexpected operation or lost instance');
    }
"#;

#[tokio::test]
async fn plugin_model_rechecks_task_authority_after_network_approval() {
    use crate::error::AppError;
    use crate::llm::{
        manager::{LlmManager, PendingRetry, RetryPolicy},
        provider::{LlmConfig, LlmMessage, ProviderType},
    };
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    };

    struct Guard(AtomicBool);

    #[async_trait::async_trait]
    impl RetryPolicy for Guard {
        fn guards_body(&self) -> bool {
            true
        }

        async fn before_send(&self) -> std::result::Result<(), AppError> {
            if self.0.load(Ordering::SeqCst) {
                return Err(AppError::Agent("任务资料已撤销".into()));
            }
            Ok(())
        }

        async fn delay(&self, _: PendingRetry) -> std::result::Result<Duration, AppError> {
            panic!("授权失效不应重试")
        }

        async fn recheck(&self) -> std::result::Result<(), AppError> {
            unreachable!()
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let mut host = PluginManager::new(dir.path());
    let sent = Arc::new(AtomicUsize::new(0));
    let calls = sent.clone();
    Arc::get_mut(&mut host.registry).unwrap().simulation = Some(Arc::new(move |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(simulation::Reply::Json(
            200,
            serde_json::json!({"answer":"ok"}),
        ))
    }));
    host.observe_resources(|| {});
    let item = network_adapter(&host, "json", NETWORK_SCRIPT).await;
    let manager = LlmManager::new_with_plugin(
        LlmConfig {
            provider_type: ProviderType::Plugin,
            base_url: Some(format!("https://marcel-plugin.invalid/{NETWORK_MODEL}")),
            ..LlmConfig::default()
        },
        Some((host.clone(), item.revision)),
    )
    .unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    for revoke in [true, false] {
        let guard = Guard(AtomicBool::default());
        let messages = [LlmMessage::user("test-ref")];
        let mut invalidated = vec![];
        let (result, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(
                manager.stream_chat_with_policy(
                    &messages,
                    &[],
                    &tx,
                    None,
                    &mut invalidated,
                    Some(&guard),
                ),
                async {
                    while host.resource_requests().is_empty() {
                        tokio::task::yield_now().await;
                    }
                    guard.0.store(revoke, Ordering::SeqCst);
                    respond_to_network(&host, "once").await;
                }
            )
        })
        .await
        .unwrap();
        if revoke {
            assert_eq!(sent.load(Ordering::SeqCst), 0);
            assert!(matches!(result, Err(AppError::Agent(reason)) if reason == "任务资料已撤销"));
        } else {
            assert_eq!(result.unwrap().content, "ok");
            assert_eq!(sent.load(Ordering::SeqCst), 1);
        }
        assert!(host.resource_requests().is_empty());
        assert_eq!(host.counts(), (0, 0));
    }
}

#[tokio::test]
async fn provider_approves_only_the_declared_network_request_and_streams_the_same_guest() {
    use crate::llm::{
        error::{LlmError, RequestPhase},
        plugin::PluginProvider,
        provider::{LlmConfig, LlmMessage, LlmProvider, ProviderType},
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    for format in ["json", "ndjson"] {
        let dir = tempfile::tempdir().unwrap();
        let mut host = PluginManager::new(dir.path());
        let sent = Arc::new(AtomicUsize::new(0));
        let calls = sent.clone();
        Arc::get_mut(&mut host.registry).unwrap().simulation = Some(Arc::new(move |request| {
            assert_eq!(request.route, "$network");
            assert_eq!(request.method, "PATCH");
            assert_eq!(request.query, vec![("region".to_owned(), "a+b".to_owned())]);
            let body = request.body.unwrap();
            assert_eq!(body["stream"], format != "json");
            assert!(!body.to_string().contains("host-test-only"));
            assert_eq!(calls.fetch_add(1, Ordering::Relaxed), 0);
            Ok(simulation::Reply::Json(
                200,
                serde_json::json!({"answer":"你好🌏"}),
            ))
        }));
        host.observe_resources(|| {});
        let item = network_adapter(&host, format, NETWORK_SCRIPT).await;
        let provider = PluginProvider::with_host(
            LlmConfig {
                provider_type: ProviderType::Plugin,
                base_url: Some(format!("https://marcel-plugin.invalid/{NETWORK_MODEL}")),
                api_key: "host-test-only".into(),
                extra_headers: [("X-Host".into(), "host-test-only".into())].into(),
                ..LlmConfig::default()
            },
            host.clone(),
        );
        let messages = [LlmMessage::user("test")];
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        for decision in ["deny", "once"] {
            let ((result, phase), ()) = timeout(Duration::from_secs(5), async {
                tokio::join!(
                    provider.execute_stream(&messages, &[], &tx, None, None),
                    respond_to_network(&host, decision)
                )
            })
            .await
            .unwrap();
            if decision == "deny" {
                assert!(matches!(result, Err(LlmError::Config(_))));
                assert_eq!(phase, RequestPhase::Probing);
                assert_eq!(sent.load(Ordering::Relaxed), 0);
            } else {
                assert_eq!(result.unwrap().content, "你好🌏");
                assert_eq!(phase, RequestPhase::Streaming);
                assert_eq!(sent.load(Ordering::Relaxed), 1);
            }
            assert!(host.resource_requests().is_empty());
            assert!(host
                .resource_grants("adapter", &item.revision)
                .unwrap()
                .is_empty());
            assert_eq!(host.counts(), (0, 0));
        }
    }
}

#[tokio::test]
async fn revoking_during_a_model_frame_stops_further_chunks_and_the_terminal_result() {
    use crate::llm::{
        error::LlmError,
        plugin::PluginProvider,
        provider::{LlmConfig, LlmMessage, LlmProvider, ProviderType},
        stream_common::TextSink,
    };
    use std::sync::{Arc, Mutex};

    let dir = tempfile::tempdir().unwrap();
    let mut host = PluginManager::new(dir.path());
    Arc::get_mut(&mut host.registry).unwrap().simulation = Some(Arc::new(|_| {
        Ok(simulation::Reply::Json(
            200,
            serde_json::json!({"answer":"first"}),
        ))
    }));
    host.observe_resources(|| {});
    let source = NETWORK_SCRIPT.replace(
        "{delta:{content}, finish_reason:'stop'}]}",
        "{delta:{content}}]}, {choices:[{delta:{content:'second'}, finish_reason:'stop'}]}",
    );
    let item = network_adapter(&host, "ndjson", &source).await;
    let provider = PluginProvider::with_host(
        LlmConfig {
            provider_type: ProviderType::Plugin,
            base_url: Some(format!("https://marcel-plugin.invalid/{NETWORK_MODEL}")),
            ..LlmConfig::default()
        },
        host.clone(),
    );
    let received = Mutex::new(Vec::new());
    let on_text = |delta: &str| {
        received.lock().unwrap().push(delta.to_owned());
        let grants = host.resource_grants("adapter", &item.revision).unwrap();
        if let Some(grant) = grants.first() {
            host.resource_revoke("adapter", &item.revision, &grant.token)
                .unwrap();
        }
    };
    let sink = TextSink {
        reset: &|| {},
        delta: &on_text,
    };
    let messages = [LlmMessage::user("test")];
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let ((result, _), ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(
            provider.execute_stream(&messages, &[], &tx, Some(sink), None),
            respond_to_network(&host, "session")
        )
    })
    .await
    .unwrap();
    assert_eq!(*received.lock().unwrap(), ["first"]);
    assert!(matches!(result, Err(LlmError::Config(_))));
}

#[tokio::test]
async fn waiting_model_cancels_cleanly_and_reapproval_cannot_revive_the_old_stream() {
    use std::sync::Arc;
    let dir = tempfile::tempdir().unwrap();
    let mut host = PluginManager::new(dir.path());
    Arc::get_mut(&mut host.registry).unwrap().simulation = Some(Arc::new(|_| {
        Ok(simulation::Reply::Json(
            200,
            serde_json::json!({"answer":"ok"}),
        ))
    }));
    host.observe_resources(|| {});
    let item = network_adapter(&host, "json", NETWORK_SCRIPT).await;
    let limit = Duration::from_secs(5);
    let mut waiting = host
        .start_model_at(NETWORK_MODEL, &item.revision, "pending-model".into())
        .await
        .unwrap();
    let request = waiting.request("{}").await.unwrap();
    let (result, ()) = timeout(limit, async {
        tokio::join!(waiting.send_network(request, limit), async {
            while host.resource_requests().is_empty() {
                tokio::task::yield_now().await;
            }
            assert!(host.cancel("pending-model"));
        })
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(PluginError::Cancelled)));
    drop(waiting);
    assert!(host.resource_requests().is_empty());
    assert_eq!(host.counts(), (0, 0));

    let mut old = host.start_model(NETWORK_MODEL, None).await.unwrap();
    let monitor = old.watch_revision();
    let request = old.request("{}").await.unwrap();
    let (response, ()) = timeout(limit, async {
        tokio::join!(
            old.send_network(request, limit),
            respond_to_network(&host, "session")
        )
    })
    .await
    .unwrap();
    let body = response.unwrap().text().await.unwrap();
    let grant = host
        .resource_grants("adapter", &item.revision)
        .unwrap()
        .pop()
        .unwrap();
    host.resource_revoke("adapter", &item.revision, &grant.token)
        .unwrap();
    let mut new = host.start_model(NETWORK_MODEL, None).await.unwrap();
    let request = new.request("{}").await.unwrap();
    let (response, ()) = timeout(limit, async {
        tokio::join!(
            new.send_network(request, limit),
            respond_to_network(&host, "session")
        )
    })
    .await
    .unwrap();
    new.event(&response.unwrap().text().await.unwrap())
        .await
        .unwrap();
    assert!(matches!(
        old.verify_revision().await,
        Err(PluginError::Denied(_))
    ));
    assert!(matches!(
        old.event(&body).await,
        Err(PluginError::Denied(_))
    ));
    assert!(matches!(
        timeout(limit, monitor).await.unwrap(),
        PluginError::Denied(_)
    ));
}

#[tokio::test]
async fn model_calls_are_bound_to_declared_ops_and_one_request_instance() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    // 分别回显操作号与实例内计数，检验同一份模块里的手动调用和两条流。
    let code = r#"(func (export "run") (param i32 i32) (result i32)
        global.get $count i32.const 1 i32.add global.set $count
        i32.const 0 local.get 0 i32.const 48 i32.add i32.store8
        i32.const 1 global.get $count i32.store8 i32.const 2)"#;
    let p = provider(&manager, code).await;
    assert_eq!(run(&manager, &p, "").await.unwrap(), "11");
    let mut a = manager.start_model("adapter", None).await.unwrap();
    assert_eq!(a.revision(), p.revision);
    assert_eq!(a.provider().endpoint, "https://example.invalid/model");
    assert_eq!(a.request("{}").await.unwrap(), "31");
    assert_eq!(run(&manager, &p, "").await.unwrap(), "12");
    let mut b = manager
        .start_model("adapter", Some(&p.revision))
        .await
        .unwrap();
    assert_eq!(b.request("{}").await.unwrap(), "31");
    assert_eq!(a.event("分片").await.unwrap(), "42");
    assert_eq!(b.event("1").await.unwrap(), "42");
    assert_eq!(a.event("[DONE]").await.unwrap(), "43");
    drop((a, b));
    let mut listing = manager.start_model("adapter", None).await.unwrap();
    assert_eq!(listing.models().await.unwrap(), "21");
    assert!(matches!(
        manager
            .run(
                "adapter".into(),
                p.revision,
                "models".into(),
                String::new(),
                request()
            )
            .await,
        Err(PluginError::Denied(_))
    ));
    drop(listing);
    assert_eq!(manager.counts().0, 0);
}

#[tokio::test]
async fn model_requires_local_permission_and_valid_current_package() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    assert!(matches!(
        manager.start_model("adapter", None).await,
        Err(PluginError::Denied(_))
    ));
    install(&manager, &bundle("adapter", "1.0.0", ECHO))
        .await
        .unwrap();
    assert!(matches!(
        manager.start_model("adapter", None).await,
        Err(PluginError::Denied(_))
    ));
    assert!(matches!(
        install(&manager, &model_bundle(ECHO)).await,
        Err(PluginError::Denied(_))
    ));
    provider(&manager, ECHO).await;
    let db = rusqlite::Connection::open(crate::data::DataSourceId::PluginRegistry.path(dir.path()))
        .unwrap();
    db.execute("UPDATE plugins SET grants='[]'", []).unwrap();
    assert!(matches!(
        manager.start_model("adapter", None).await,
        Err(PluginError::Incompatible(_))
    ));
    db.execute(
        r#"UPDATE plugins SET grants='["model.provider"]', archive=previous_archive"#,
        [],
    )
    .unwrap();
    assert!(manager.start_model("adapter", None).await.is_err());
    assert_eq!(manager.counts(), (0, 0));
}

#[tokio::test]
async fn replacing_the_same_bytes_revokes_a_stream_and_denies_stale_retry() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let old = provider(&manager, ECHO).await;
    let mut stream = manager.start_model("adapter", None).await.unwrap();
    let signal = stream.cancel_receiver();
    assert_eq!(stream.request("中文 🦀").await.unwrap(), "中文 🦀");
    let new = provider(&manager, ECHO).await;
    assert_ne!(old.revision, new.revision);
    assert!(*signal.borrow());
    assert!(matches!(
        stream.event("迟到").await,
        Err(PluginError::Cancelled)
    ));
    assert!(matches!(
        manager.start_model("adapter", Some(&old.revision)).await,
        Err(PluginError::Conflict)
    ));
    let mut listing = manager
        .start_model("adapter", Some(&new.revision))
        .await
        .unwrap();
    assert_eq!(listing.models().await.unwrap(), "{}");
    manager.shutdown();
    assert!(*listing.cancel_receiver().borrow());
    assert!(matches!(
        listing.models().await,
        Err(PluginError::Cancelled)
    ));
    assert_eq!(manager.counts(), (0, 0));
}

#[tokio::test]
async fn failed_upgrade_preserves_the_open_model_stream_and_guest_failure_ends_only_one() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let p = provider(&manager, COUNT).await;
    let mut live = manager.start_model("adapter", None).await.unwrap();
    assert_eq!(live.request("start").await.unwrap(), "1");
    let bad = model_bundle(&format!(
        r#"(func (export "_initialize") unreachable) {ECHO}"#
    ));
    assert!(matches!(
        install_with_grants(&manager, &bad, vec![MODEL_PROVIDER.into()]).await,
        Err(PluginError::Runtime(_))
    ));
    let mut second = manager
        .start_model("adapter", Some(&p.revision))
        .await
        .unwrap();
    // 超过插件自己声明的缓冲区。出错的流不能再次调用，另一条流仍保留状态。
    assert!(matches!(
        second.request(&"x".repeat(4097)).await,
        Err(PluginError::Limit(_))
    ));
    assert!(matches!(
        second.event("again").await,
        Err(PluginError::Cancelled)
    ));
    assert_eq!(live.event("continue").await.unwrap(), "2");
    drop(live);
    assert_eq!(manager.counts(), (0, 0));
}

#[tokio::test]
async fn full_stream_pool_respects_shared_budget_and_disable_can_still_cancel_everyone() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let p = provider(&manager, ECHO).await;
    let mut streams = Vec::new();
    for _ in 0..SLOTS {
        streams.push(manager.start_model("adapter", None).await.unwrap());
    }
    let disable = async {
        until_running(&manager, SLOTS + 2).await;
        change(&manager, &p, Change::Disable).await.unwrap();
    };
    // 不先释放已经拿到的名额。漏掉排队中的调用会永远等在这里。
    let (model, manual, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(
            manager.start_model("adapter", Some(&p.revision)),
            run(&manager, &p, ""),
            disable
        )
    })
    .await
    .unwrap();
    assert!(matches!(
        model,
        Err(PluginError::Cancelled | PluginError::Conflict)
    ));
    assert!(matches!(manual, Err(PluginError::Cancelled)));
    for mut stream in streams {
        assert!(*stream.cancel_receiver().borrow());
        assert!(matches!(
            stream.event("迟到").await,
            Err(PluginError::Cancelled)
        ));
    }
    assert!(matches!(
        manager.start_model("adapter", None).await,
        Err(PluginError::Denied(_))
    ));
    assert_eq!(manager.counts(), (0, 0));
}

#[tokio::test]
async fn dropping_event_future_stops_guest_and_only_returns_slot_after_it_exits() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    provider(&manager, LOOP).await;
    let mut stream = manager.start_model("adapter", None).await.unwrap();
    let mut reserved = Vec::new();
    for _ in 1..SLOTS {
        reserved.push(manager.execution.reserve(None).await.unwrap());
    }
    let signal = stream.cancel_receiver();
    // 模拟 LlmManager 在 await 过程中丢掉模型调用，保留外面的对象也不能复用。
    assert!(timeout(Duration::from_millis(50), stream.event("loop"))
        .await
        .is_err());
    assert!(signal.has_changed().is_err());
    assert_eq!(manager.counts(), (0, 0));
    assert!(matches!(
        stream.event("again").await,
        Err(PluginError::Cancelled)
    ));
    // 正常超时预算 2 秒，如果后台没看见取消，唯一的名额无法提前归还。
    let _recovered = timeout(Duration::from_secs(1), manager.execution.reserve(None))
        .await
        .unwrap()
        .unwrap();
    drop(reserved);
}
