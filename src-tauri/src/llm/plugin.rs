//! 本机插件可转换模型请求和响应，或在列模型、准备请求时调用已授权的服务。
//! 网络、凭据、超时由 Marcel 管理，工具仍由 Agent 在整轮成功后按原流程派发。
use std::collections::HashSet;
use std::future::Future;
use std::sync::OnceLock;
use std::time::Duration;

use futures::StreamExt;
use serde::Deserialize;
use tokio::sync::{mpsc, watch};
use zeroize::Zeroizing;

use super::error::{LlmError, RequestPhase};
use super::manager::RetryPolicy;
use super::openai::{build_request_body_bytes_with_max_tokens, ChatChunk, ChatOutput};
use super::provider::{
    check_send, LlmConfig, LlmMessage, LlmProvider, StreamOptions, ToolDefinition,
};
use super::registry::plugin_channel_id;
use super::stream_common::TextSink;
use super::streaming::StreamEvent;
use super::transport::{parse_plugin_models, LlmHttp, ModelInfo};
use super::PluginListRequest;
use crate::plugins::{
    model_key, AccountCredential, ModelAuth, ModelSession, ModelStreamFormat, PluginError,
    PluginManager, PluginRunOutcome,
};

mod frames;
mod guard;
use guard::StreamGuard;

pub(crate) struct PluginProvider {
    config: LlmConfig,
    host: Option<PluginManager>,
    // 同一 manager 的并行请求和重试只能交给最先确认的安装修订。
    revision: OnceLock<String>,
}

impl PluginProvider {
    pub(crate) fn new(config: LlmConfig) -> Self {
        Self {
            config,
            host: super::plugin_host().map(PluginManager::pin_exchange),
            revision: OnceLock::new(),
        }
    }

    /// 显式确认过的模型插件从第一次调用起绑定安装修订，排队期间换包也不能接手。
    pub(super) fn confirmed(config: LlmConfig, host: PluginManager, revision: String) -> Self {
        Self {
            config,
            host: Some(host.pin_exchange()),
            revision: OnceLock::from(revision),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_host(config: LlmConfig, host: PluginManager) -> Self {
        Self {
            config,
            host: Some(host.pin_exchange()),
            revision: OnceLock::new(),
        }
    }

    async fn session(&self, request: Option<PluginListRequest>) -> Result<ModelSession, LlmError> {
        let host = self.host.as_ref().ok_or_else(|| {
            LlmError::Config("当前进程未加载本机插件，请在 Marcel 中使用插件模型".into())
        })?;
        let id = plugin_channel_id(self.config.base_url.as_deref().unwrap_or_default())
            .map_err(|_| LlmError::Config("本机插件渠道地址无效，请重新选择插件".into()))?;
        let pinned = self.revision.get().map(String::as_str);
        let session = match request {
            Some(request) => {
                if pinned.is_some_and(|r| r != request.revision) {
                    return Err(plugin_error(PluginError::Conflict));
                }
                host.start_model_at(id, &request.revision, request.request_id)
                    .await
            }
            None => host.start_model(id, pinned).await,
        }
        .map_err(plugin_error)?;
        // 两次并发首次调用可能都未传 expected_revision，读取期间又恰逢换包。
        let revision = self.revision.get_or_init(|| session.revision().to_owned());
        if revision != session.revision() {
            return Err(plugin_error(PluginError::Conflict));
        }
        Ok(session)
    }

    pub(super) async fn list_models_for(
        &self,
        request: Option<PluginListRequest>,
    ) -> Result<Vec<ModelInfo>, LlmError> {
        let mut session = self.session(request).await?;
        // 旧版在本地列模型。新版如需查询服务，仍由同一修订的工作流处理。
        let result = while_active(session.cancel_receiver(), async {
            let raw = session.models().await.map_err(plugin_error)?;
            session.verify_revision().await.map_err(plugin_error)?;
            parse_plugin_models(&raw)
        })
        .await;
        session.complete(model_outcome(&result));
        result
    }
}

// 只传固定分类。状态码、响应体、URL 和错误详情都不能进入插件诊断。
fn model_outcome<T>(result: &Result<T, LlmError>) -> PluginRunOutcome {
    match result {
        Ok(_) => PluginRunOutcome::Success,
        Err(LlmError::Cancelled) => PluginRunOutcome::Cancelled,
        Err(LlmError::Timeout { .. }) => PluginRunOutcome::Timeout,
        Err(LlmError::HttpStatus { .. } | LlmError::Network(_) | LlmError::StreamFailed { .. }) => {
            PluginRunOutcome::Service
        }
        Err(LlmError::ParseError(_)) => PluginRunOutcome::Invalid,
        Err(LlmError::Config(_) | LlmError::SendDenied(_)) => PluginRunOutcome::Runtime,
    }
}

fn plugin_error(error: PluginError) -> LlmError {
    match error {
        PluginError::Cancelled => LlmError::Cancelled,
        PluginError::ModelNetwork => LlmError::Network(error.to_string()),
        PluginError::ModelTimeout => LlmError::Timeout {
            detail: error.to_string(),
        },
        PluginError::Conflict => {
            LlmError::Config("模型插件或授权已变更，请确认本机插件状态后重试".into())
        }
        // PluginError 由宿主产生，不含插件原始输出、输入或底层系统错误。
        other => LlmError::Config(other.to_string()),
    }
}

fn bearer(secret: Zeroizing<String>) -> AccountCredential {
    AccountCredential {
        header: "Authorization".into(),
        prefix: "Bearer ".into(),
        secret,
    }
}

fn check_active(cancel: &watch::Receiver<bool>) -> Result<(), LlmError> {
    if *cancel.borrow() || cancel.has_changed().is_err() {
        return Err(LlmError::Cancelled);
    }
    Ok(())
}

// 用户停止聊天由 LlmManager 负责。关闭模型选择器或撤销安装修订会通过插件票据
// 立即结束等待中的请求。销毁 Future 会一起释放实例和连接。
async fn while_active<T>(
    mut cancel: watch::Receiver<bool>,
    work: impl Future<Output = Result<T, LlmError>>,
) -> Result<T, LlmError> {
    check_active(&cancel)?;
    tokio::select! {
        biased;
        _ = cancel.changed() => Err(LlmError::Cancelled),
        result = work => {
            let value = result?;
            check_active(&cancel)?;
            Ok(value)
        }
    }
}

#[async_trait::async_trait]
impl LlmProvider for PluginProvider {
    async fn list_models(&self) -> Result<Vec<ModelInfo>, LlmError> {
        self.list_models_for(None).await
    }

    async fn execute_stream(
        &self,
        messages: &[LlmMessage],
        tools: &[ToolDefinition],
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        sink: Option<TextSink<'_>>,
        max_tokens: Option<u32>,
    ) -> (Result<LlmMessage, LlmError>, RequestPhase) {
        self.execute_stream_tracked(
            messages,
            tools,
            event_tx,
            StreamOptions {
                sink,
                max_tokens,
                ..Default::default()
            },
            &mut Vec::new(),
        )
        .await
    }

    async fn execute_stream_tracked(
        &self,
        messages: &[LlmMessage],
        tools: &[ToolDefinition],
        event_tx: &mpsc::UnboundedSender<StreamEvent>,
        options: StreamOptions<'_>,
        _invalidated_provider_outputs: &mut Vec<String>,
    ) -> (Result<LlmMessage, LlmError>, RequestPhase) {
        let StreamOptions {
            sink,
            max_tokens,
            send_guard,
            ..
        } = options;
        let mut phase = RequestPhase::Probing;
        let mut session = match self.session(None).await {
            Ok(session) => session,
            Err(error) => return (Err(error), phase),
        };
        let cancel = session.cancel_receiver();
        let revoked = session.watch_revision();
        let stream = async {
            // 旧版插件仍在转换之前检查本机密钥，缺失时不向插件交出请求正文。
            let auth = session.provider().auth;
            let network = session.uses_network();
            if network && auth != ModelAuth::None
                || !network && session.provider().endpoint.is_empty()
            {
                return Err(plugin_error(PluginError::Conflict));
            }
            let format = session.provider().stream_format.unwrap_or_default();
            let mut credential = match auth {
                ModelAuth::None | ModelAuth::Account => None,
                ModelAuth::Bearer => {
                    let revision = session.revision().to_owned();
                    let value = tokio::task::spawn_blocking(move || model_key(&revision))
                        .await
                        .map_err(|_| LlmError::Config("读取本机插件密钥失败，请重试".into()))?
                        .map_err(plugin_error)?;
                    Some(bearer(value))
                }
            };
            let request = {
                // 使用 Chat 的序列化结果，绝不把 LlmConfig、请求头或回程票交给插件。
                let input = Zeroizing::new(
                    build_request_body_bytes_with_max_tokens(
                        &self.config,
                        messages,
                        tools,
                        format != ModelStreamFormat::Json,
                        max_tokens,
                    )
                    .map_err(|_| LlmError::Config("无法构建模型请求".into()))?,
                );
                let text = std::str::from_utf8(&input)
                    .map_err(|_| LlmError::Config("模型请求编码无效".into()))?;
                // 排队获取实例和读取本机密钥期间，任务资料可能已被撤销。
                check_send(send_guard).await?;
                session.request(text).await.map_err(plugin_error)?
            };
            let timeout = self.config.first_byte_timeout();
            let response = if network {
                // 此分支只使用插件本次给出的网络请求。拒绝、撤权、格式错误都不能
                // 落到固定 POST，也不读取或刷新当前账号。
                let send = session
                    .prepare_network(request, timeout)
                    .await
                    .map_err(plugin_error)?;
                // 同意某个网络目的地不表示任务资料仍获准发送。
                check_send(send_guard).await?;
                let response = send.await.map_err(plugin_error)?;
                LlmHttp::check_plugin_response(response, timeout).await?
            } else {
                post_fixed(&mut session, &mut credential, request, timeout, send_guard).await?
            };
            let mut guard = StreamGuard::new(credential);
            let mut output = ChatOutput::default();
            let mut frames = frames::Frames::new(format);
            let mut stream = response.bytes_stream();
            loop {
                let part = tokio::time::timeout(timeout, stream.next())
                    .await
                    .map_err(|_| idle_timeout(phase, timeout))?
                    .transpose()
                    .map_err(|error| {
                        if network && error.is_timeout() {
                            idle_timeout(phase, timeout)
                        } else {
                            LlmError::Network("读取模型插件响应失败".into())
                        }
                    })?;
                if part.is_some() {
                    phase = RequestPhase::Streaming;
                }
                for line in frames.read(part.as_deref())? {
                    let Some(payload) = frames.payload(&line)? else {
                        continue;
                    };
                    guard.check_input(payload)?;
                    let raw = session.event(payload).await.map_err(plugin_error)?;
                    let event = decode_frame(format, &raw)?;
                    // 交付前复核另一进程的改权；同一帧可能含多个分片，分片之间
                    // 再同步检查本机令牌。终态另行复核，避免交出已撤权的工具调用。
                    if network && !event.chunks.is_empty() {
                        session.verify_revision().await.map_err(plugin_error)?;
                    }
                    for chunk in event.chunks {
                        guard.check_chunk(&chunk)?;
                        check_active(&cancel)?;
                        session.check_delivery().map_err(plugin_error)?;
                        output.push(chunk, event_tx, sink);
                    }
                    if event.done {
                        session.verify_revision().await.map_err(plugin_error)?;
                        return finish_model(output, &guard);
                    }
                }
                if part.is_none() {
                    return Err(LlmError::Network("模型流在插件确认结束前断开".into()));
                }
            }
        };
        let result = while_active(cancel.clone(), async {
            tokio::select! {
                biased;
                error = revoked => Err(plugin_error(error)),
                result = stream => result,
            }
        })
        .await;
        session.complete(model_outcome(&result));
        (result, phase)
    }
}

async fn post_fixed(
    session: &mut ModelSession,
    credential: &mut Option<AccountCredential>,
    request: String,
    timeout: Duration,
    send_guard: Option<&dyn RetryPolicy>,
) -> Result<reqwest::Response, LlmError> {
    // 旧协议始终把整个对象当作正文，不识别 network 等业务字段。
    let body = validate_body(request)?;
    let cancel = session.cancel_receiver();
    let auth = session.provider().auth;
    // 多步转换可能触发令牌刷新。只在最终发包前取同一修订、同一账号的最新凭据。
    if auth == ModelAuth::Account {
        check_active(&cancel)?;
        *credential = Some(session.credential().await.map_err(plugin_error)?);
    }
    session.verify_revision().await.map_err(plugin_error)?;
    check_send(send_guard).await?;
    check_active(&cancel)?;
    let response = LlmHttp::post_plugin_stream(
        &session.provider().endpoint,
        credential.as_ref(),
        body,
        timeout,
    )
    .await;
    // 只标记本次真正被拒绝的令牌。是否重试由 LlmManager 决定，不能自动换账号重发。
    if let (ModelAuth::Account, Some(sent), Err(LlmError::HttpStatus { status: 401, .. })) =
        (auth, credential.as_ref(), &response)
    {
        check_active(&cancel)?;
        session.rejected(&sent.secret).await.map_err(plugin_error)?;
        return Err(LlmError::HttpStatus {
            status: 401,
            body: "当前账号验证失败，请重试。若仍失败，请在「本机插件」中重新登录或更新密钥".into(),
        });
    }
    response
}

fn idle_timeout(phase: RequestPhase, timeout: Duration) -> LlmError {
    let detail = match phase {
        RequestPhase::Probing => format!("首字超时（{}s 内未收到模型响应）", timeout.as_secs()),
        RequestPhase::Streaming => format!("读取模型流超时（{}s 内无数据）", timeout.as_secs()),
    };
    LlmError::Timeout { detail }
}

fn validate_body(body: String) -> Result<Vec<u8>, LlmError> {
    if !serde_json::from_str::<serde_json::Value>(&body).is_ok_and(|v| v.is_object()) {
        return Err(LlmError::Config(
            "插件须返回一个有效的 JSON 请求对象".into(),
        ));
    }
    Ok(body.into_bytes())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelEvent {
    #[serde(default)]
    chunks: Vec<ChatChunk>,
    #[serde(default)]
    done: bool,
}

fn decode_frame(format: ModelStreamFormat, raw: &str) -> Result<ModelEvent, LlmError> {
    let event = decode_event(raw)?;
    // 整段 JSON 只有一次翻译机会。缺少 done 是协议错误，不能显示半截回复再自动重发。
    if format == ModelStreamFormat::Json && !event.done {
        return Err(LlmError::ParseError(
            "模型插件未确认完整 JSON 响应已经结束".into(),
        ));
    }
    Ok(event)
}

fn decode_event(raw: &str) -> Result<ModelEvent, LlmError> {
    // 第三方数据可能含会话或凭据，不透传反序列化的原始错误。
    let invalid = || LlmError::ParseError("插件返回的模型事件格式不正确".into());
    // serde 可按结构体字段顺序接受数组，不能让 [[], true] 充当明确的 done。
    if !raw.trim_start().starts_with('{') {
        return Err(invalid());
    }
    serde_json::from_str(raw).map_err(|_| invalid())
}

fn finish_model(output: ChatOutput, guard: &StreamGuard) -> Result<LlmMessage, LlmError> {
    // 原 Chat 兼容逻辑会跳过无 ID 调用，参数不完整则保留原串。
    // 插件只在显式 done 后交回完整的一批调用，不能默默执行剩余的一部分。
    let expected = output.tool_count();
    let message = output.finish();
    let calls = message.tool_calls.as_deref().unwrap_or_default();
    let mut ids = HashSet::new();
    let finish = message.finish_reason.as_deref();
    if calls.len() != expected
        || calls.is_empty() && finish == Some("tool_calls")
        || !calls.is_empty() && matches!(finish, Some("length" | "content_filter"))
        || calls.iter().any(|call| {
            call.id.trim().is_empty()
                || call.name.trim().is_empty()
                || !ids.insert(&call.id)
                || !call.arguments.is_object()
        })
    {
        return Err(LlmError::ParseError(
            "模型插件的工具调用不完整，已停止此次调用".into(),
        ));
    }
    for call in calls {
        guard.check_arguments(&call.arguments)?;
    }
    Ok(message)
}

#[cfg(test)]
mod tests;
