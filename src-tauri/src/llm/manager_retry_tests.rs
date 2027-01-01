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
    cancel: Option<watch::Sender<bool>>,
    allow: bool,
    revoked: bool,
}

#[async_trait::async_trait]
impl RetryPolicy for Policy {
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
