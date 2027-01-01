//! 主对话的临时路由。模型和设置只留在宿主，插件以本次候选编号提议目标。
//! 本任务的实际主对话请求复用获准目标，不改会话选择、子任务或审批和摘要槽位。

use std::future::Future;
use std::sync::Arc;

use serde_json::{json, Value};
use tauri::AppHandle;

use crate::agent::completion::LoopOutcome;
use crate::agent::hooks::workflow::WorkflowRound;
use crate::agent::manager::apply_reasoning_effort;
use crate::config::keychain;
use crate::error::AppError;
use crate::llm::manager::{LlmManager, ModelRoute};
use crate::llm::provider::AgentStream;
use crate::llm::registry::{ChannelConfig, LlmRegistry, ModelEntry, NetPolicy};
use crate::plugins::{
    valid_label, ExtensionCall, ExtensionContext, PluginManager, ProviderBinding, ProviderKind,
};
use crate::AppState;

type Service = (PluginManager, ProviderBinding);
const PROVIDER: ExtensionCall<'static> = ExtensionCall::Provider(ProviderKind::ModelRouting);

fn expired() -> AppError {
    AppError::Agent("模型路由服务或候选模型已变化，请检查本机插件和模型服务后重试".into())
}

/// 整次请求（包括确认、延时和流式接收）持有路由的选择与修订票据。
pub(super) async fn guard<T>(
    service: Option<Service>,
    request: impl Future<Output = Result<T, AppError>>,
) -> Result<T, AppError> {
    match service {
        Some((host, binding)) => host
            .while_provider(&binding, None, request)
            .await
            .map_err(|_| expired())?,
        None => request.await,
    }
}

struct Candidate {
    number: usize,
    model: ModelEntry,
    channel: ChannelConfig,
    credential_version: Option<u64>,
    window: u64,
    effort: Option<String>,
    /// 本机模型插件的授权修订与可读名称。只在真正进行路由时查询，不读取密钥。
    identity: Option<(String, String)>,
}

impl Candidate {
    fn find(registry: &LlmRegistry, id: &str, number: usize, global: u64) -> Option<Self> {
        let model = registry.find_model(id)?;
        let channel = registry.model_channel(&model.channel_id).ok()??;
        let credential_version = if channel.plugin_id().ok()?.is_none() {
            if keychain::channel_confirmation(&channel.id) != [false; 2]
                || keychain::verify_channel_owner(&channel.id).is_err()
            {
                return None;
            }
            Some(keychain::channel_credential_version(&channel.id))
        } else {
            None
        };
        if !channel.enabled
            || channel.base_url.trim().is_empty()
            || !valid_label(&channel.name)
            || !valid_label(&model.model_name)
            || model
                .extra_body
                .as_ref()
                .and_then(|body| body.get("model"))
                .is_some_and(|v| v.as_str() != Some(&model.model_name))
        {
            return None;
        }
        Some(Self {
            number,
            model: model.clone(),
            channel: channel.clone(),
            credential_version,
            effort: None,
            window: if model.context_window == 0 {
                global
            } else {
                model.context_window
            },
            identity: None,
        })
    }

    fn compatible_with(&self, original: &Self) -> bool {
        self.model.id != original.model.id
            && self.window >= original.window
            && (!original.model.vision || self.model.vision)
    }

    fn current(&self, registry: &LlmRegistry, global: u64) -> bool {
        registry.find_model(&self.model.id) == Some(&self.model)
            && registry.model_channel(&self.channel.id).ok().flatten() == Some(&self.channel)
            && self.credential_version.is_none_or(|version| {
                version == keychain::channel_credential_version(&self.channel.id)
                    && keychain::verify_channel_owner(&self.channel.id).is_ok()
            })
            && (self.model.context_window != 0 || self.window == global)
    }

    async fn identity(&self, host: &PluginManager) -> Result<Option<(String, String)>, AppError> {
        match self.channel.plugin_id()? {
            Some(id) => host
                .routing_model_identity(id)
                .await
                .map(Some)
                .map_err(|_| expired()),
            None => Ok(None),
        }
    }

    /// 这是给用户确认的目标信息，绝不进入路由插件。普通渠道只显示站点来源，
    /// 避免让自定义地址里的路径、用户名或查询参数进入审批事件。
    fn display(&self) -> Value {
        let service = match &self.identity {
            Some((_, label)) => label.clone(),
            None => url::Url::parse(&self.channel.base_url)
                .ok()
                .map(|url| url.origin().ascii_serialization())
                .unwrap_or_default(),
        };
        json!({
            "channel": self.channel.name,
            "model": self.model.model_name,
            "service": service,
        })
    }
}

pub(crate) struct ModelRouting {
    host: PluginManager,
    binding: ProviderBinding,
    order: Vec<String>,
    policy: NetPolicy,
    candidates: Vec<Candidate>,
    current: usize,
    selected: Option<Arc<LlmManager>>,
    initialized: bool,
}

impl ModelRouting {
    pub(in crate::agent) fn new(
        (host, binding): Service,
        registry: &LlmRegistry,
        original_id: &str,
        global: u64,
        original_version: Option<u64>,
        efforts: Option<&std::collections::HashMap<String, String>>,
    ) -> Result<Self, AppError> {
        binding.target().map_err(|_| expired())?;
        let original = Candidate::find(registry, original_id, 0, global).ok_or_else(expired)?;
        if original.credential_version != original_version {
            return Err(expired());
        }
        let order = registry.routing_choices();
        let mut candidates = vec![original];
        for (index, id) in order.iter().enumerate() {
            if let Some(candidate) = Candidate::find(registry, id, index + 1, global)
                .filter(|item| item.compatible_with(&candidates[0]))
            {
                candidates.push(candidate);
            }
        }
        // 任务启动时固定各候选自己的档位。等待审批时调整档位只影响下一次发送。
        for candidate in &mut candidates {
            candidate.effort = efforts
                .and_then(|map| map.get(&candidate.model.id))
                .cloned();
        }
        Ok(Self {
            host,
            binding,
            order,
            policy: registry.net_policy.clone(),
            candidates,
            current: 0,
            selected: None,
            initialized: false,
        })
    }

    pub(super) fn service(&self) -> Service {
        (self.host.clone(), self.binding.clone())
    }

    pub(super) fn round<'a>(
        &'a mut self,
        app: &'a AppHandle,
        state: &'a AppState,
        task_id: &'a str,
        conversation: &'a str,
        workflow: &'a WorkflowRound<'a>,
    ) -> RoutingRound<'a> {
        RoutingRound {
            route: self,
            app,
            state,
            task_id,
            conversation,
            workflow,
            context_rejected: false,
        }
    }

    fn input(&self, rejected: Option<u16>) -> Value {
        let candidates: Vec<_> = self
            .candidates
            .iter()
            .map(|candidate| {
                json!({
                    "candidate": candidate.number,
                    "vision": candidate.model.vision,
                    "contextWindow": candidate.window,
                })
            })
            .collect();
        let mut input = json!({
            "phase": if rejected.is_some() { "retry" } else { "initial" },
            "current": self.candidates[self.current].number,
            "candidates": candidates,
        });
        if let Some(status) = rejected {
            input["status"] = json!(status);
        }
        input
    }

    fn proposal(&self, result: Value) -> Result<usize, AppError> {
        let invalid =
            || AppError::Agent("模型路由插件返回了无效或未授权的候选模型，已停止请求".into());
        let map = result.as_object().ok_or_else(invalid)?;
        if map.is_empty() {
            return Ok(self.current);
        }
        if map.len() != 1 {
            return Err(invalid());
        }
        let number = map
            .get("candidate")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(invalid)?;
        self.candidates
            .iter()
            .position(|c| c.number == number)
            .ok_or_else(invalid)
    }
}

pub(super) struct RoutingRound<'a> {
    route: &'a mut ModelRouting,
    app: &'a AppHandle,
    state: &'a AppState,
    task_id: &'a str,
    conversation: &'a str,
    workflow: &'a WorkflowRound<'a>,
    pub(super) context_rejected: bool,
}

impl RoutingRound<'_> {
    async fn verify(&self, index: usize) -> Result<(), AppError> {
        let route = &self.route;
        let candidate = &route.candidates[index];
        route
            .host
            .verify_extension_target(&route.binding.target().map_err(|_| expired())?, PROVIDER)
            .await
            .map_err(|_| expired())?;
        if candidate.identity(&route.host).await? != candidate.identity {
            return Err(expired());
        }
        let settings = self.state.settings.read().await;
        let registry = &settings.llm_registry;
        if registry.net_policy != route.policy
            || registry.routing_choices() != route.order
            || !candidate.current(registry, settings.agent_mode_settings.context_window)
        {
            return Err(expired());
        }
        Ok(())
    }

    async fn choose(&mut self, rejected: Option<u16>) -> Result<usize, AppError> {
        // 不可用的模型插件不进入候选。保留用户看到的编号，不能让后面的选项冒名顶替。
        if !self.route.initialized {
            let mut retained = Vec::new();
            for mut item in std::mem::take(&mut self.route.candidates) {
                match item.identity(&self.route.host).await {
                    Ok(identity) => item.identity = identity,
                    Err(_) if item.number != 0 => continue,
                    Err(error) => return Err(error),
                }
                retained.push(item);
            }
            self.route.candidates = retained;
        }
        self.verify(self.route.current).await?;
        let route = &self.route;
        let target = route.binding.target().map_err(|_| expired())?;
        let result = route
            .host
            .invoke_extension(
                &target,
                PROVIDER,
                route.input(rejected),
                ExtensionContext::default(),
            )
            .await
            .map_err(|_| expired())?;
        let index = route.proposal(result.result)?;
        if index != route.current {
            self.verify(index).await?;
            let mut args = json!({
                "from": route.candidates[route.current].display(),
                "to": route.candidates[index].display(),
                "phase": if rejected.is_some() { "retry" } else { "initial" },
            });
            if let Some(status) = rejected {
                args["status"] = json!(status);
            }
            self.workflow
                .confirm(
                    self.app,
                    self.state,
                    self.task_id,
                    &target.id,
                    "routeModel",
                    args,
                )
                .await
                .map_err(|outcome| match outcome {
                    LoopOutcome::Cancelled => AppError::Cancelled("已取消切换模型".into()),
                    _ => expired(),
                })?;
            // 审批期间来源也可能已被停用。旧来源失效不能自动变成发送到另一家的授权。
            self.verify(route.current).await?;
        }
        Ok(index)
    }

    fn manager(&self, index: usize) -> Result<Option<Arc<LlmManager>>, AppError> {
        let candidate = &self.route.candidates[index];
        if index == 0 && candidate.identity.is_none() {
            return Ok(None);
        }
        // 只有用户确认后才解析目标模型凭据。沿用目标自己的协议、请求参数和会话档位。
        let registry = LlmRegistry {
            channels: vec![candidate.channel.clone()],
            models: vec![candidate.model.clone()],
            net_policy: self.route.policy.clone(),
            ..Default::default()
        };
        let model = registry.resolve_model(&candidate.model.id)?;
        if model.credential_version != candidate.credential_version {
            return Err(expired());
        }
        let mut config = model.config;
        if let Some(effort) = candidate.effort.as_deref().filter(|e| !e.is_empty()) {
            config = apply_reasoning_effort(
                config,
                &model.display_label,
                &model.reasoning_efforts,
                effort,
            );
        }
        // 当前任务按原模型决定能否使用图片，临时切换不能增加图片披露。
        config.vision &= self.route.candidates[0].model.vision;
        let confirmed = candidate
            .identity
            .as_ref()
            .map(|(revision, _)| (self.route.host.clone(), revision.clone()));
        let manager = LlmManager::new_with_plugin(config, confirmed)?.with_agent(AgentStream {
            conversation_id: self.conversation.to_owned(),
            channel_id: model.channel_id,
            subtask: false,
            options: model.responses_ws,
        });
        Ok(Some(Arc::new(manager)))
    }
}

#[async_trait::async_trait]
impl ModelRoute for RoutingRound<'_> {
    fn context_rejected(&mut self) {
        self.context_rejected = true;
    }

    async fn select(&mut self, rejected: Option<u16>) -> Result<Option<Arc<LlmManager>>, AppError> {
        let first = !self.route.initialized;
        if first || rejected.is_some() {
            let index = self.choose(rejected).await?;
            if first || index != self.route.current {
                self.verify(index).await?;
                self.route.selected = self.manager(index)?;
                self.route.current = index;
            }
            self.route.initialized = true;
        }
        self.workflow
            .hooks
            .verify_controls()
            .await
            .map_err(AppError::Agent)?;
        self.verify(self.route.current).await?;
        Ok(self.route.selected.clone())
    }
}

#[cfg(test)]
#[path = "model_routing_tests.rs"]
mod tests;
