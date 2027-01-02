use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, watch};

use crate::error::AppError;
use crate::llm::error::{parse_retry_conditions, RequestPhase, RetryCondition};
use crate::llm::openai::OpenAiProvider;
use crate::llm::provider::{
    LlmConfig, LlmMessage, LlmProvider, ProviderType, StreamOptions, ToolDefinition,
};
use crate::llm::responses::OpenAiResponsesProvider;
use crate::llm::stream_common::TextSink;
use crate::llm::streaming::StreamEvent;
use crate::llm::transport::ModelInfo;

/// 判断一次 LLM 响应是否「有效正文为空」——即模型"哑火"：
/// 没有输出可见正文（content 为空或纯空白），也没有调用任何工具。
///
/// - 思维链（`reasoning_content`）**不算正文**：模型只输出思考、在正文开始前
///   就结束流，按业务视为一次失败的响应（需要自动重试）。
/// - 有工具调用（tool_calls 非空）**不算空响应**：那是正常的工具回合。
/// - 内容被过滤（finish_reason == "content_filter"）**不算可重试的哑火**：这是
///   确定性结果，重试同样会被过滤，白烧预算；交由上层按空响应收尾。
///
/// 截断（finish_reason == "length"）不在此列——它由上层按截断语义处理。
pub fn is_effectively_empty_response(msg: &LlmMessage) -> bool {
    if matches!(
        msg.finish_reason.as_deref(),
        Some("content_filter" | "length")
    ) {
        return false;
    }
    msg.tool_calls.as_ref().map_or(true, |tcs| tcs.is_empty()) && msg.content.trim().is_empty()
}

/// LLM Manager — 负责整个应用的 LLM 请求生命周期、连接池复用、统一取消信号控制、流状态管理与错误重试调度。
///
/// 它只认 [`LlmProvider`] 这个插槽，不知道请求最终走的是哪种协议：重试、取消、
/// 哑火判定对各适配器一视同仁，协议差异全在适配器里。
#[derive(Clone)]
pub struct LlmManager {
    config: LlmConfig,
    provider: Arc<dyn LlmProvider>,
    retry_conditions: Vec<RetryCondition>,
    agent: Option<super::provider::AgentStream>,
}

type ConfirmedPlugin = (crate::plugins::PluginManager, String);

/// 仅已通过渠道重试条件、还有余量的尝试可交给调用方延后或叫停。
/// 不传模型正文、请求、服务地址或原始错误。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RetryCause {
    Empty,
    Request,
    Stream,
}

#[derive(Clone, Copy)]
pub(crate) struct PendingRetry {
    pub cause: RetryCause,
    pub attempt: u32,
    pub max_retries: u32,
    pub delay: Duration,
}

#[async_trait::async_trait]
pub(crate) trait RetryPolicy: Sync {
    /// 本次调用可进一步收窄自动重试，不能放宽渠道配置或改变可重试性规则。
    fn limits(&self) -> Option<(u32, bool)> {
        None
    }
    async fn delay(&self, retry: PendingRetry) -> Result<Duration, AppError>;
    async fn recheck(&self) -> Result<(), AppError>;
    /// 正文含限时授权的资料时，适配器内每次发包也要复核，不能交给后台预热。
    fn guards_body(&self) -> bool {
        false
    }
    /// 路由可能等候人审，带限时授权的请求须在选定目标后、每次实际发包前复核。
    async fn before_send(&self) -> Result<(), AppError> {
        Ok(())
    }
}

/// 只在主对话显式启用。初次请求或仍在重试预算内的明确拒绝才允许提议换模型。
/// None 指本轮原始模型，已切换时由宿主持有并复核本任务确认的 manager。
#[async_trait::async_trait]
pub(crate) trait ModelRoute: Send {
    async fn select(&mut self, rejected: Option<u16>) -> Result<Option<Arc<LlmManager>>, AppError>;
    /// 仅标记真实的首包前上下文拒绝。出流后的错误文案不能触发外层压缩重发。
    fn context_rejected(&mut self);
}

async fn cancellable<T>(
    cancel: &mut Option<&mut watch::Receiver<bool>>,
    work: impl std::future::Future<Output = Result<T, AppError>>,
) -> Result<T, AppError> {
    match cancel {
        Some(rx) => tokio::select! {
            biased;
            _ = rx.wait_for(|stopped| *stopped) => Err(AppError::Cancelled("LLM 请求已取消".into())),
            result = work => result,
        },
        None => work.await,
    }
}

/// 审批器会剥掉 extra_body 并从配置重建 manager。禁用状态必须随配置保留，
/// 不能靠注入一个占位客户端，否则重建时会启用真实的网络适配器。
struct DisabledProvider;

impl DisabledProvider {
    fn error() -> super::error::LlmError {
        super::error::LlmError::Config("独立任务引擎未启用宿主模型，无法执行需要模型的操作".into())
    }
}

#[async_trait::async_trait]
impl LlmProvider for DisabledProvider {
    async fn execute_stream(
        &self,
        _: &[LlmMessage],
        _: &[ToolDefinition],
        _: &mpsc::UnboundedSender<StreamEvent>,
        _: Option<TextSink<'_>>,
        _: Option<u32>,
    ) -> (Result<LlmMessage, super::error::LlmError>, RequestPhase) {
        (Err(Self::error()), RequestPhase::Probing)
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, super::error::LlmError> {
        Err(Self::error())
    }
}

/// 按配置里的协议选适配器——**协议差异唯一的分叉点**，加新协议在这里接一行。
fn build_provider(
    config: &LlmConfig,
    confirmed: Option<ConfirmedPlugin>,
) -> Result<Box<dyn LlmProvider>, AppError> {
    // 也覆盖不经渠道注册表直接构造 LlmConfig 的入口。保留地址不可发给 HTTP。
    super::registry::check_plugin_route(
        config.base_url.as_deref().unwrap_or_default(),
        config.provider_type == ProviderType::Plugin,
    )?;
    match config.provider_type {
        ProviderType::Disabled => Ok(Box::new(DisabledProvider)),
        ProviderType::OpenAI => Ok(Box::new(OpenAiProvider::new(config.clone())?)),
        ProviderType::OpenAiResponses => {
            Ok(Box::new(OpenAiResponsesProvider::new(config.clone())?))
        }
        ProviderType::Plugin => {
            if !config.api_key.is_empty() || !config.extra_headers.is_empty() {
                return Err(AppError::Config(
                    "本机插件不能使用普通渠道的 API Key 或自定义请求头".into(),
                ));
            }
            Ok(Box::new(match confirmed {
                Some((host, revision)) => {
                    super::plugin::PluginProvider::confirmed(config.clone(), host, revision)
                }
                None => super::plugin::PluginProvider::new(config.clone()),
            }))
        }
    }
}

impl LlmManager {
    /// 不读环境、渠道或凭据。复用审批与工具调度接口，但任何模型操作均明确失败。
    pub(crate) fn disabled() -> Result<Self, AppError> {
        Self::new(LlmConfig {
            provider_type: ProviderType::Disabled,
            api_key: String::new(),
            model: String::new(),
            base_url: None,
            max_retries: 0,
            retry_delay_secs: 0.0,
            retry_http_statuses: String::new(),
            first_byte_timeout_secs: 0,
            retry_on_timeout: false,
            vision: false,
            extra_body: None,
            demote_non_leading_system: false,
            extra_headers: Default::default(),
        })
    }

    pub(crate) fn is_disabled(&self) -> bool {
        self.config.provider_type == ProviderType::Disabled
    }

    /// 基于给定的 `LlmConfig` 构造 Manager 实例
    pub fn new(config: LlmConfig) -> Result<Self, AppError> {
        Self::new_with_plugin(config, None)
    }

    pub(crate) fn new_with_plugin(
        config: LlmConfig,
        confirmed: Option<ConfirmedPlugin>,
    ) -> Result<Self, AppError> {
        if confirmed.is_some() && config.provider_type != ProviderType::Plugin {
            return Err(AppError::Config("模型渠道已更改，请重新确认".into()));
        }
        let retry_conditions = parse_retry_conditions(&config.retry_http_statuses);
        let provider: Arc<dyn LlmProvider> = Arc::from(build_provider(&config, confirmed)?);
        Ok(Self {
            config,
            provider,
            retry_conditions,
            agent: None,
        })
    }

    pub(crate) fn with_agent(mut self, agent: super::provider::AgentStream) -> Self {
        self.agent = Some(agent);
        self
    }

    pub fn config(&self) -> &LlmConfig {
        &self.config
    }

    /// 执行流式调用，并在请求首包前发生可重试瞬态错误时按配置固定秒数重试。
    /// 支持传入 `cancel_rx`，在重试等待 sleep 和请求流式过程中实时响应取消信号。
    pub async fn stream_chat(
        &self,
        messages: &[LlmMessage],
        tools: &[ToolDefinition],
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        cancel_rx: Option<&mut watch::Receiver<bool>>,
    ) -> Result<LlmMessage, AppError> {
        let mut invalidated = Vec::new();
        self.stream_chat_with_invalidation(messages, tools, event_tx, cancel_rx, &mut invalidated)
            .await
    }

    /// `stream_chat` 的可追踪变体：Responses 确认回程票被拒后，会把作废的库行 id
    /// 立即写入 `invalidated_provider_outputs`。无论最终成功、失败还是取消，调用方
    /// 都应在 await 返回后统一清理；manager 自己的重试也会先去掉这些票再发。
    pub async fn stream_chat_with_invalidation(
        &self,
        messages: &[LlmMessage],
        tools: &[ToolDefinition],
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        cancel_rx: Option<&mut watch::Receiver<bool>>,
        invalidated_provider_outputs: &mut Vec<String>,
    ) -> Result<LlmMessage, AppError> {
        self.stream_chat_with_policy(
            messages,
            tools,
            event_tx,
            cancel_rx,
            invalidated_provider_outputs,
            None,
        )
        .await
    }

    /// 策略只影响这一轮请求，不改变同一 manager 上的审批、摘要或其他请求。
    pub(crate) async fn stream_chat_with_policy(
        &self,
        messages: &[LlmMessage],
        tools: &[ToolDefinition],
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        cancel_rx: Option<&mut watch::Receiver<bool>>,
        invalidated_provider_outputs: &mut Vec<String>,
        retry_policy: Option<&dyn RetryPolicy>,
    ) -> Result<LlmMessage, AppError> {
        self.stream_chat_with_route(
            messages,
            tools,
            event_tx,
            cancel_rx,
            invalidated_provider_outputs,
            retry_policy,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn stream_chat_with_route(
        &self,
        messages: &[LlmMessage],
        tools: &[ToolDefinition],
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        cancel_rx: Option<&mut watch::Receiver<bool>>,
        invalidated_provider_outputs: &mut Vec<String>,
        retry_policy: Option<&dyn RetryPolicy>,
        route: Option<&mut dyn ModelRoute>,
    ) -> Result<LlmMessage, AppError> {
        self.stream_chat_internal(
            messages,
            tools,
            event_tx,
            StreamOptions {
                agent: self.agent.as_ref(),
                ..Default::default()
            },
            cancel_rx,
            invalidated_provider_outputs,
            retry_policy,
            route,
        )
        .await
    }

    /// `stream_chat` 的扩展变体：支持 `sink` 实时回调与输出上限 `max_tokens`（主要供 Summarizer 使用）。
    /// 重试发起新一轮请求前，会自动调用 `sink.reset()` 清空前序尝试残留内容。
    pub async fn stream_chat_with_sink(
        &self,
        messages: &[LlmMessage],
        tools: &[ToolDefinition],
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        sink: Option<TextSink<'_>>,
        max_tokens: Option<u32>,
        cancel_rx: Option<&mut watch::Receiver<bool>>,
    ) -> Result<LlmMessage, AppError> {
        let mut invalidated = Vec::new();
        self.stream_chat_internal(
            messages,
            tools,
            event_tx,
            StreamOptions {
                sink,
                max_tokens,
                ..Default::default()
            },
            cancel_rx,
            &mut invalidated,
            None,
            None,
        )
        .await
    }

    /// 非流式直接调用（如命令审核 ModelApproval 等）。
    pub async fn send_message(
        &self,
        messages: &[LlmMessage],
        tools: &[ToolDefinition],
        cancel_rx: Option<&mut watch::Receiver<bool>>,
    ) -> Result<LlmMessage, AppError> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        // 丢弃流式事件（非流式调用方只需最终组装结果）
        tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let mut invalidated = Vec::new();
        self.stream_chat_internal(
            messages,
            tools,
            &tx,
            StreamOptions::default(),
            cancel_rx,
            &mut invalidated,
            None,
            None,
        )
        .await
    }

    /// 拉取模型列表（单次交互，不走自动重试）
    pub async fn list_models(&self) -> Result<Vec<ModelInfo>, AppError> {
        self.provider.list_models().await.map_err(AppError::from)
    }

    /// 内部核心请求生命周期与重试调度状态机
    #[allow(clippy::too_many_arguments)]
    async fn stream_chat_internal(
        &self,
        messages: &[LlmMessage],
        tools: &[ToolDefinition],
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        options: StreamOptions<'_>,
        mut cancel_rx: Option<&mut watch::Receiver<bool>>,
        invalidated_provider_outputs: &mut Vec<String>,
        retry_policy: Option<&dyn RetryPolicy>,
        mut route: Option<&mut dyn ModelRoute>,
    ) -> Result<LlmMessage, AppError> {
        // 路由可在首个请求前换成另一个 manager，必须在选择候选前拒绝。
        if self.is_disabled() {
            return Err(DisabledProvider::error().into());
        }
        let sink = options.sink;
        let (limit, allow_timeout) = retry_policy
            .and_then(RetryPolicy::limits)
            .unwrap_or((u32::MAX, true));
        let max_retries = self.config.max_retries.min(limit);
        let delay = Duration::from_secs_f32(self.config.retry_delay_secs.max(0.0));
        let retry_on_timeout = self.config.retry_on_timeout && allow_timeout;
        // 总尝试次数上限 = 重试次数 + 首次（错误重试与空正文重试共用预算）
        let max_attempts = max_retries + 1;

        let mut attempt: u32 = 0;
        let mut effective_messages: Option<Vec<LlmMessage>> = None;
        let mut applied_invalidations = 0usize;
        let mut rejected = None;
        loop {
            // 每次尝试前检查取消状态
            if let Some(ref rx) = cancel_rx {
                if *rx.borrow() {
                    return Err(AppError::Cancelled("LLM 请求已取消".into()));
                }
            }

            // 适配器一旦确认票被拒就写入作废清单。manager 的下一轮重试必须先去掉
            // 这些票，否则会重复「带票被拒 → 去票修复」的无效请求。
            if invalidated_provider_outputs.len() > applied_invalidations {
                let base = effective_messages.as_deref().unwrap_or(messages);
                let mut cleaned = base.to_vec();
                for message in &mut cleaned {
                    if message
                        .db_id
                        .as_ref()
                        .is_some_and(|id| invalidated_provider_outputs.contains(id))
                    {
                        message.provider_output = None;
                    }
                }
                effective_messages = Some(cleaned);
                applied_invalidations = invalidated_provider_outputs.len();
            }
            let request_messages = effective_messages.as_deref().unwrap_or(messages);

            attempt += 1;
            if let Some(s) = sink {
                (s.reset)();
            }

            // 在等待和流程插件复核之后才提议切换，拒绝、失效和取消都不能退回原模型。
            let selected = match route.as_mut() {
                Some(router) => cancellable(&mut cancel_rx, router.select(rejected)).await?,
                None => None,
            };
            if let Some(policy) = retry_policy {
                cancellable(&mut cancel_rx, policy.before_send()).await?;
            }
            let active = selected.as_deref().unwrap_or(self);
            let request_options = StreamOptions {
                send_guard: retry_policy.filter(|policy| policy.guards_body()),
                agent: if selected.is_some() {
                    active.agent.as_ref()
                } else {
                    options.agent
                },
                ..options
            };
            // 1. 发起单次请求
            let request_fut = active.provider.execute_stream_tracked(
                request_messages,
                tools,
                event_tx,
                request_options,
                invalidated_provider_outputs,
            );

            let (result, phase) = if let Some(ref mut rx) = cancel_rx {
                tokio::select! {
                    biased;
                    _ = rx.changed() => {
                        return Err(AppError::Cancelled("LLM 请求已取消".into()));
                    }
                    res = request_fut => res,
                }
            } else {
                request_fut.await
            };

            // 2. 只有通过同一份预算和可重试性判断之后，才允许本次请求的策略介入。
            let (cause, err_msg) = match result {
                Ok(msg)
                    if route.is_none()
                        && attempt < max_attempts
                        && is_effectively_empty_response(&msg) =>
                {
                    (
                        RetryCause::Empty,
                        "模型未输出正文（仅有思考过程或无内容），将自动重试".to_owned(),
                    )
                }
                Ok(msg) => return Ok(msg),
                Err(err) => {
                    if let (
                        Some(router),
                        RequestPhase::Probing,
                        super::error::LlmError::HttpStatus {
                            status: 400 | 413 | 422,
                            body,
                        },
                    ) = (route.as_deref_mut(), phase, &err)
                    {
                        if super::error::is_context_overflow_error(body) {
                            router.context_rejected();
                            return Err(AppError::from(err));
                        }
                    }
                    if attempt >= max_attempts
                        || !err.is_retryable(phase, &self.retry_conditions, retry_on_timeout)
                    {
                        return Err(AppError::from(err));
                    }
                    // 路由启用时不自动重发已出流、已报用量或接收状态不明的请求。
                    // 仅接受适配器在首包前返回的限流或不可用，绝不解析错误正文。
                    if route.is_some() {
                        match (&err, phase) {
                            (
                                super::error::LlmError::HttpStatus {
                                    status: status @ (429 | 503),
                                    ..
                                },
                                RequestPhase::Probing,
                            ) => {
                                rejected = Some(*status);
                            }
                            _ => return Err(AppError::from(err)),
                        }
                    }
                    let cause = if phase == RequestPhase::Streaming {
                        RetryCause::Stream
                    } else {
                        RetryCause::Request
                    };
                    (cause, err.to_string())
                }
            };

            let delay = match retry_policy {
                None => delay,
                Some(policy) => {
                    let retry = PendingRetry {
                        cause,
                        attempt,
                        max_retries,
                        delay,
                    };
                    delay.max(cancellable(&mut cancel_rx, policy.delay(retry)).await?)
                }
            };
            log::warn!(
                "LLM 请求失败 (尝试 {}/{}): {}，{}s 后重试",
                attempt,
                max_attempts,
                err_msg,
                delay.as_secs_f32(),
            );

            // 首包后断线才撤掉半截正文。空响应的思考仍由下一次尝试覆盖。
            let discard_partial = cause == RetryCause::Stream;
            let _ = event_tx.send(StreamEvent::Retrying {
                attempt,
                max_attempts,
                delay_secs: delay.as_secs_f32(),
                last_error: err_msg,
                discard_partial,
            });
            if discard_partial || cause == RetryCause::Empty {
                if let Some(s) = sink {
                    (s.reset)();
                }
            }

            // 3. 等待期间停止或策略失效都不能再发请求。
            cancellable(&mut cancel_rx, async {
                tokio::time::sleep(delay).await;
                if let Some(policy) = retry_policy {
                    policy.recheck().await?;
                }
                Ok(())
            })
            .await?;
        }
    }
}

#[cfg(test)]
#[path = "manager_retry_tests.rs"]
mod retry_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use tokio::sync::{mpsc, watch};

    #[test]
    fn manager_creation_valid() {
        let config = LlmConfig::default();
        let manager = LlmManager::new(config);
        assert!(manager.is_ok());
    }

    #[test]
    fn model_plugin_config_never_uses_http_routing_or_channel_credentials() {
        let mut config = LlmConfig {
            provider_type: ProviderType::Plugin,
            base_url: Some("https://marcel-plugin.invalid/example".into()),
            api_key: String::new(),
            ..Default::default()
        };
        // 主机/插件暂不可用不能使构造器失败而触发总结、审批等辅助槽位的回退。
        assert!(LlmManager::new(config.clone()).is_ok());
        config.extra_headers.insert("x-test".into(), "test".into());
        assert!(LlmManager::new(config.clone()).is_err());
        config.extra_headers.clear();
        config.api_key = "ordinary-key".into();
        assert!(LlmManager::new(config.clone()).is_err());
        config.provider_type = ProviderType::OpenAI;
        assert!(LlmManager::new(config.clone()).is_err());
        config.provider_type = ProviderType::OpenAiResponses;
        assert!(LlmManager::new(config.clone()).is_err());
        config.provider_type = ProviderType::Plugin;
        config.api_key.clear();
        config.base_url = Some("https://service.example/v1".into());
        assert!(LlmManager::new(config).is_err());
    }

    #[test]
    fn empty_response_detection_rules() {
        use crate::llm::provider::ToolCall;
        // 无正文、无工具 = 空响应（纯思维链也算空：reasoning 不算正文）
        let mut m = LlmMessage::assistant("");
        m.reasoning_content = Some("思考了很久".into());
        assert!(is_effectively_empty_response(&m));
        // 有正文 = 非空
        assert!(!is_effectively_empty_response(&LlmMessage::assistant(
            "  你好  "
        )));
        // 有工具调用 = 非空（正常工具回合，正文可为空）
        let mut t = LlmMessage::assistant("");
        t.tool_calls = Some(vec![ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            arguments: serde_json::json!({}),
        }]);
        assert!(!is_effectively_empty_response(&t));
        // content_filter 是确定性内容拦截：空正文 + content_filter 不算可重试哑火
        let mut f = LlmMessage::assistant("");
        f.finish_reason = Some("content_filter".into());
        assert!(!is_effectively_empty_response(&f));
        // 空截断只消耗 Agent 的无进展预算，不在这里叠加网络重试。
        m.finish_reason = Some("length".into());
        assert!(!is_effectively_empty_response(&m));
        // 对照：普通 finish_reason（如 stop）下的空正文仍是可重试哑火
        let mut s = LlmMessage::assistant("");
        s.finish_reason = Some("stop".into());
        assert!(is_effectively_empty_response(&s));
    }

    #[tokio::test]
    async fn manager_cancel_during_pre_check() {
        let config = LlmConfig::default();
        let manager = LlmManager::new(config).unwrap();
        let (_cancel_tx, mut cancel_rx) = watch::channel(true);
        let (tx, _rx) = mpsc::unbounded_channel();

        let res = manager
            .stream_chat(&[], &[], &tx, Some(&mut cancel_rx))
            .await;
        assert!(matches!(res, Err(AppError::Cancelled(_))));
    }

    #[tokio::test]
    async fn manager_retries_on_retryable_error() {
        let mut config = LlmConfig::default();
        config.max_retries = 2;
        config.retry_delay_secs = 0.01;
        config.retry_http_statuses = "429, 500-599".into();
        config.retry_on_timeout = true;

        let manager = LlmManager::new(config).unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_cancel_tx, mut cancel_rx) = watch::channel(false);

        // Given invalid base_url/port, it will fail with network error and trigger retries
        let mut cfg = manager.config().clone();
        cfg.base_url = Some("http://127.0.0.1:1".into()); // Invalid port/connection refused
        let bad_manager = LlmManager::new(cfg).unwrap();

        let retrying_events = Arc::new(AtomicU32::new(0));
        let retrying_events_clone = retrying_events.clone();
        let drain_handle = tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                if let StreamEvent::Retrying { .. } = ev {
                    retrying_events_clone.fetch_add(1, Ordering::SeqCst);
                }
            }
        });

        let res = bad_manager
            .stream_chat(&[], &[], &tx, Some(&mut cancel_rx))
            .await;

        drop(tx);
        let _ = drain_handle.await;

        assert!(res.is_err());
        // Max retries is 2, so it should have emitted 2 retrying events
        assert_eq!(retrying_events.load(Ordering::SeqCst), 2);
    }

    /// 读完一条 HTTP 请求（头 + Content-Length 声明的体），返回后由调用方写响应。
    async fn read_http_request(stream: &mut tokio::net::TcpStream) {
        use tokio::io::AsyncReadExt;
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut declared: Option<usize> = None;
        loop {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
            if declared.is_none() {
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
                        .unwrap_or(0);
                    declared = Some(pos + 4 + len);
                }
            }
            if declared.is_some_and(|d| buf.len() >= d) {
                return;
            }
        }
    }

    /// 流式输出途中断线（首包之后）也要自动重试：第一次连接吐出半截正文就断，
    /// 第二次完整返回。重试事件必须带 `discard_partial`，最终拿到完整的第二轮。
    #[tokio::test]
    async fn manager_retries_mid_stream_disconnect_and_flags_discard() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let attempts = Arc::new(AtomicU32::new(0));
        let attempts_srv = attempts.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                read_http_request(&mut stream).await;
                let n = attempts_srv.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    // 声明很长的体，只发一段 SSE 就断开 → 客户端读流报网络错
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: 100000\r\n\r\n\
                              data: {\"choices\":[{\"delta\":{\"content\":\"half\"}}]}\n\n",
                        )
                        .await;
                    let _ = stream.flush().await;
                    drop(stream);
                } else {
                    let body =
                        "data: {\"choices\":[{\"delta\":{\"content\":\"whole answer\"}}]}\n\n\
                                data: [DONE]\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
            }
        });

        let mut config = LlmConfig::default();
        config.base_url = Some(format!("http://{addr}/v1"));
        config.api_key = "test-key".into();
        config.max_retries = 2;
        config.retry_delay_secs = 0.01;
        let manager = LlmManager::new(config).unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let collector = tokio::spawn(async move {
            let mut discards = Vec::new();
            while let Some(ev) = rx.recv().await {
                if let StreamEvent::Retrying {
                    discard_partial, ..
                } = ev
                {
                    discards.push(discard_partial);
                }
            }
            discards
        });

        let res = manager
            .stream_chat(&[LlmMessage::user("hi")], &[], &tx, None)
            .await;
        drop(tx);
        let discards = collector.await.unwrap();

        let msg = res.expect("断线后应自动重试成功");
        assert_eq!(msg.content, "whole answer");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(discards, vec![true]);
    }
}
