//! 完全内存的适配器与策略。测试重试时无需真实模型、网络或凭据。
use super::*;
use crate::llm::error::LlmError;
use parking_lot::Mutex;
use std::collections::VecDeque;

type Attempt = (Result<LlmMessage, LlmError>, RequestPhase);

struct Script(Mutex<VecDeque<Attempt>>);

#[async_trait::async_trait]
impl LlmProvider for Script {
    async fn execute_stream(
        &self,
        _: &[LlmMessage],
        _: &[ToolDefinition],
        _: &mpsc::UnboundedSender<StreamEvent>,
        _: Option<TextSink<'_>>,
        _: Option<u32>,
    ) -> Attempt {
        self.0.lock().pop_front().expect("多发了一次模型请求")
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, LlmError> {
        unreachable!()
    }
}

fn manager(budget: u32, attempts: Vec<Attempt>) -> LlmManager {
    LlmManager {
        config: LlmConfig {
            max_retries: budget,
            retry_delay_secs: 0.01,
            ..Default::default()
        },
        provider: Arc::new(Script(Mutex::new(attempts.into()))),
        retry_conditions: parse_retry_conditions("503"),
        agent: None,
    }
}

#[derive(Default)]
struct Policy {
    pending: Mutex<Vec<PendingRetry>>,
    checks: Mutex<usize>,
    sends: Mutex<usize>,
    stop_before: Option<usize>,
    limits: Option<(u32, bool)>,
    cancel: Option<watch::Sender<bool>>,
    allow: bool,
    revoked: bool,
}

#[async_trait::async_trait]
impl RetryPolicy for Policy {
    fn limits(&self) -> Option<(u32, bool)> {
        self.limits
    }

    async fn delay(&self, retry: PendingRetry) -> Result<Duration, AppError> {
        self.pending.lock().push(retry);
        if let Some(tx) = &self.cancel {
            tx.send(true).unwrap();
            return std::future::pending().await;
        }
        if !self.allow {
            return Err(AppError::Agent("测试停止重试".into()));
        }
        Ok(if retry.attempt == 2 {
            Duration::from_millis(20)
        } else {
            Duration::ZERO
        })
    }

    async fn before_send(&self) -> Result<(), AppError> {
        let mut sends = self.sends.lock();
        *sends += 1;
        if self.stop_before == Some(*sends) {
            return Err(AppError::Agent("任务资料已撤销".into()));
        }
        Ok(())
    }

    async fn recheck(&self) -> Result<(), AppError> {
        *self.checks.lock() += 1;
        if self.revoked {
            return Err(AppError::Agent("测试撤权".into()));
        }
        Ok(())
    }
}

fn http(status: u16) -> Attempt {
    (
        Err(LlmError::HttpStatus {
            status,
            body: "仅宿主可见".into(),
        }),
        RequestPhase::Probing,
    )
}

#[tokio::test]
async fn request_limits_never_raise_the_channel_budget_and_expire_after_one_call() {
    let timed_out = || {
        (
            Err(LlmError::Timeout {
                detail: "测试".into(),
            }),
            RequestPhase::Probing,
        )
    };
    let success = || (Ok(LlmMessage::assistant("已完成")), RequestPhase::Streaming);
    for (configured, request, first) in [
        ((2, true), (0, true), http(503)),
        ((2, true), (2, false), timed_out()),
        ((2, false), (2, true), timed_out()),
        ((0, true), (3, true), http(503)),
    ] {
        let policy = Policy {
            allow: true,
            limits: Some(request),
            ..Default::default()
        };
        let mut host = manager(configured.0, vec![first, http(503), success()]);
        host.config.retry_on_timeout = configured.1;
        let (tx, mut rx) = mpsc::unbounded_channel();
        assert!(host
            .stream_chat_with_policy(&[], &[], &tx, None, &mut vec![], Some(&policy))
            .await
            .is_err());
        assert!(rx.is_empty() && policy.pending.lock().is_empty());
        if configured.0 > 0 {
            let result = host
                .stream_chat_with_policy(&[], &[], &tx, None, &mut vec![], None)
                .await
                .unwrap();
            assert_eq!(result.content, "已完成");
            assert!(matches!(
                rx.try_recv(),
                Ok(StreamEvent::Retrying {
                    max_attempts: 3,
                    ..
                })
            ));
        }
    }
}

#[tokio::test]
async fn retry_policy_cannot_shorten_delay_or_increase_budget() {
    let policy = Policy {
        allow: true,
        ..Default::default()
    };
    let manager = manager(
        3,
        vec![
            http(503),
            (
                Err(LlmError::Network("已断流".into())),
                RequestPhase::Streaming,
            ),
            (Ok(LlmMessage::assistant("")), RequestPhase::Streaming),
            http(503),
        ],
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    assert!(manager
        .stream_chat_with_policy(&[], &[], &tx, None, &mut vec![], Some(&policy))
        .await
        .is_err());
    let pending = policy.pending.lock();
    assert_eq!(pending.len(), 3);
    for (i, cause) in [RetryCause::Request, RetryCause::Stream, RetryCause::Empty]
        .into_iter()
        .enumerate()
    {
        let info = pending[i];
        assert_eq!(info.attempt, i as u32 + 1);
        assert_eq!(info.max_retries, 3);
        assert_eq!(info.delay, Duration::from_millis(10));
        assert_eq!(info.cause, cause);
        let StreamEvent::Retrying {
            discard_partial,
            max_attempts,
            delay_secs,
            ..
        } = rx.try_recv().unwrap()
        else {
            panic!("缺少重试事件");
        };
        assert_eq!(discard_partial, cause == RetryCause::Stream);
        assert_eq!(max_attempts, 4);
        assert_eq!(delay_secs, if i == 1 { 0.02 } else { 0.01 });
    }
    assert!(rx.is_empty());
    assert_eq!(*policy.checks.lock(), 3);
}

#[tokio::test]
async fn retry_policy_excludes_unconfigured_errors_and_respects_veto() {
    for (budget, status, callbacks) in [(2, 401, 0), (0, 503, 0), (2, 503, 1)] {
        let policy = Policy::default();
        let manager = manager(budget, vec![http(status)]);
        let (tx, rx) = mpsc::unbounded_channel();
        assert!(manager
            .stream_chat_with_policy(&[], &[], &tx, None, &mut vec![], Some(&policy))
            .await
            .is_err());
        assert_eq!(policy.pending.lock().len(), callbacks);
        assert_eq!(*policy.checks.lock(), 0);
        assert!(rx.is_empty());
    }
}

#[tokio::test]
async fn cancellation_interrupts_policy_and_scheduled_wait() {
    for during_wait in [false, true] {
        let (stop, mut cancel) = watch::channel(false);
        let policy = Policy {
            allow: true,
            cancel: (!during_wait).then(|| stop.clone()),
            ..Default::default()
        };
        let mut manager = manager(2, vec![http(503)]);
        manager.config.retry_delay_secs = 60.0;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let outcome = tokio::time::timeout(Duration::from_secs(1), async {
            let mut invalidated = vec![];
            let request = manager.stream_chat_with_policy(
                &[],
                &[],
                &tx,
                Some(&mut cancel),
                &mut invalidated,
                Some(&policy),
            );
            let signal = async {
                if during_wait {
                    assert!(matches!(
                        rx.recv().await,
                        Some(StreamEvent::Retrying { .. })
                    ));
                    stop.send(true).unwrap();
                }
            };
            tokio::join!(request, signal).0
        })
        .await
        .expect("停止时不应等到插件返回");
        assert!(matches!(outcome, Err(AppError::Cancelled(_))));
        assert_eq!(*policy.checks.lock(), 0);
    }
}

#[tokio::test]
async fn retry_rechecks_after_delay_before_reissuing_request() {
    let policy = Policy {
        allow: true,
        revoked: true,
        ..Default::default()
    };
    let manager = manager(2, vec![http(503)]);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = manager
        .stream_chat_with_policy(&[], &[], &tx, None, &mut vec![], Some(&policy))
        .await;
    assert!(matches!(result, Err(AppError::Agent(message)) if message == "测试撤权"));
    assert_eq!(*policy.checks.lock(), 1);
    assert!(matches!(rx.try_recv(), Ok(StreamEvent::Retrying { .. })));
}

#[derive(Default)]
struct Route {
    calls: Vec<Option<u16>>,
    alternate: Option<Arc<LlmManager>>,
    stop: Option<watch::Sender<bool>>,
    expired: bool,
    context_rejected: bool,
}

#[async_trait::async_trait]
impl ModelRoute for Route {
    fn context_rejected(&mut self) {
        self.context_rejected = true;
    }

    async fn select(&mut self, rejected: Option<u16>) -> Result<Option<Arc<LlmManager>>, AppError> {
        self.calls.push(rejected);
        if rejected.is_none() {
            return Ok(None);
        }
        if let Some(stop) = &self.stop {
            stop.send(true).unwrap();
            return std::future::pending().await;
        }
        if self.expired {
            return Err(AppError::Agent("路由已失效".into()));
        }
        Ok(self.alternate.clone())
    }
}

#[tokio::test]
async fn disabled_manager_cannot_route_retry_or_reconnect_when_rebuilt_for_approval() {
    let disabled = LlmManager::disabled().unwrap();
    let mut config = disabled.config().clone();
    assert!(config.model.is_empty() && config.api_key.is_empty() && config.base_url.is_none());
    assert!(serde_json::from_str::<ProviderType>(r#""disabled""#).is_err());
    config.extra_body = None;
    let rebuilt = LlmManager::new(config).unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut route = Route::default();
    for model in [&disabled, &rebuilt] {
        assert!(model.is_disabled());
        assert!(model.list_models().await.is_err());
        assert!(model.send_message(&[], &[], None).await.is_err());
        let result = model
            .stream_chat_with_route(&[], &[], &tx, None, &mut vec![], None, Some(&mut route))
            .await;
        assert!(matches!(result, Err(AppError::Config(reason)) if reason.contains("独立任务引擎")));
    }
    assert!(route.calls.is_empty());
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn permission_is_checked_after_routing_on_first_attempt_and_retry() {
    for stop_before in [1, 2] {
        let attempts = (1..stop_before).map(|_| http(503)).collect();
        let main = manager(1, attempts);
        let policy = Policy {
            allow: true,
            stop_before: Some(stop_before),
            ..Default::default()
        };
        let mut route = Route {
            alternate: Some(Arc::new(manager(0, vec![]))),
            ..Default::default()
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        let result = main
            .stream_chat_with_route(
                &[],
                &[],
                &tx,
                None,
                &mut vec![],
                Some(&policy),
                Some(&mut route),
            )
            .await;
        assert!(matches!(result, Err(AppError::Agent(reason)) if reason == "任务资料已撤销"));
        assert_eq!(route.calls.len(), stop_before);
        assert_eq!(*policy.sends.lock(), stop_before);
        assert_eq!(*policy.checks.lock(), stop_before - 1);
    }
}

#[tokio::test]
async fn model_routing_only_allows_compaction_for_a_confirmed_context_rejection() {
    let message = "context_length_exceeded";
    let http = |status| LlmError::HttpStatus {
        status,
        body: message.into(),
    };
    for (error, phase, recover) in [
        (http(400), RequestPhase::Probing, true),
        (http(400), RequestPhase::Streaming, false),
        (http(500), RequestPhase::Probing, false),
        (
            LlmError::StreamFailed {
                code: None,
                message: message.into(),
                transient: true,
            },
            RequestPhase::Streaming,
            false,
        ),
    ] {
        let main = manager(2, vec![(Err(error), phase)]);
        let (tx, _) = mpsc::unbounded_channel();
        let mut route = Route::default();
        assert!(main
            .stream_chat_with_route(&[], &[], &tx, None, &mut vec![], None, Some(&mut route),)
            .await
            .is_err());
        assert_eq!(route.context_rejected, recover);
        assert_eq!(route.calls, vec![None]);
    }
}

#[tokio::test]
async fn model_routing_uses_one_shared_budget_and_the_existing_workflow_veto() {
    for (budget, allow, expired, expected) in [
        (0, true, false, vec![None]),
        (1, false, false, vec![None]),
        (1, true, true, vec![None, Some(503)]),
        (1, true, false, vec![None, Some(503)]),
    ] {
        let policy = Policy {
            allow,
            ..Default::default()
        };
        let mut route = Route {
            // 即使新目标的重试预算更宽，也不得多发一次。
            alternate: Some(Arc::new(manager(8, vec![http(503)]))),
            expired,
            ..Default::default()
        };
        let main = manager(budget, vec![http(503)]);
        let (tx, _) = mpsc::unbounded_channel();
        let error = main
            .stream_chat_with_route(
                &[],
                &[],
                &tx,
                None,
                &mut vec![],
                Some(&policy),
                Some(&mut route),
            )
            .await
            .unwrap_err();
        assert_eq!(route.calls, expected);
        assert_eq!(error.to_string().contains("路由已失效"), expired);
    }
}

#[tokio::test]
async fn model_routing_never_replays_output_or_uncertain_failures() {
    for failure in [
        http(401),
        http(500),
        (
            Err(LlmError::Network("已断流".into())),
            RequestPhase::Streaming,
        ),
        (
            Err(LlmError::Network("不确定是否收到".into())),
            RequestPhase::Probing,
        ),
        (
            Err(LlmError::Timeout {
                detail: "等待首包".into(),
            }),
            RequestPhase::Probing,
        ),
        (
            Err(LlmError::HttpStatus {
                status: 503,
                body: String::new(),
            }),
            RequestPhase::Streaming,
        ),
        (Ok(LlmMessage::assistant("")), RequestPhase::Streaming),
    ] {
        let mut main = manager(3, vec![failure]);
        main.retry_conditions = parse_retry_conditions("401, 429, 500-599");
        let (tx, rx) = mpsc::unbounded_channel();
        let mut route = Route::default();
        let _ = main
            .stream_chat_with_route(&[], &[], &tx, None, &mut vec![], None, Some(&mut route))
            .await;
        assert_eq!(route.calls, vec![None]);
        assert!(rx.is_empty());
    }
}

#[tokio::test]
async fn model_routing_respects_cancellation_while_waiting_for_a_destination() {
    let main = manager(1, vec![http(503)]);
    let (stop, mut cancel) = watch::channel(false);
    let mut route = Route {
        stop: Some(stop),
        ..Default::default()
    };
    let (tx, _) = mpsc::unbounded_channel();
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        main.stream_chat_with_route(
            &[],
            &[],
            &tx,
            Some(&mut cancel),
            &mut vec![],
            None,
            Some(&mut route),
        ),
    )
    .await
    .unwrap();
    assert!(matches!(result, Err(AppError::Cancelled(_))));
    assert_eq!(route.calls, vec![None, Some(503)]);
}
