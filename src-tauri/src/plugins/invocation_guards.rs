//! 插件主动请求时，当前实例仍在等待宿主答复。服务提供方不能再进入这个包。
use super::{PluginError, PluginManager, Result, ENTRY_PREFIX};
use crate::plugins::{
    exchange::ExchangeSnapshot, ExtensionTarget, Installed, ProviderBinding, ProviderKind,
};
use std::{collections::HashSet, sync::Arc};
use tokio::sync::OnceCell;

#[cfg(test)]
#[path = "invocation_scope_tests.rs"]
mod scope_tests;

/// 与本轮的工具注册共用同一份协作图。不保留管理器、插件数据或密钥。
pub(in crate::plugins) struct InvocationContext {
    pub(super) conversation: String,
    bindings: Box<[ProviderBinding]>,
    exchange: Arc<OnceCell<ExchangeSnapshot>>,
}

impl InvocationContext {
    pub(in crate::plugins) fn new(
        conversation: String,
        bindings: &[ProviderBinding],
        exchange: Arc<OnceCell<ExchangeSnapshot>>,
    ) -> Self {
        Self {
            conversation,
            bindings: bindings.into(),
            exchange,
        }
    }
}

fn reentry() -> PluginError {
    PluginError::Denied("所选服务会再次调用发起请求的插件，请选择其他服务".into())
}

impl PluginManager {
    fn invocation_context(
        &self,
        entry: &str,
        conversation: &str,
    ) -> Result<Option<Arc<InvocationContext>>> {
        let Some(ticket) = entry.strip_prefix(ENTRY_PREFIX) else {
            return Ok(None);
        };
        let pending = self.registry.invocations.queue.lock();
        let request = pending
            .iter()
            .find(|p| {
                p.request.ticket == ticket
                    && p.active()
                    && p.lease.is_some()
                    && p.scope.as_deref() == Some(conversation)
            })
            .ok_or(PluginError::Conflict)?;
        if request
            .context
            .as_ref()
            .is_some_and(|ctx| ctx.conversation != conversation)
        {
            return Err(PluginError::Conflict);
        }
        Ok(request.context.clone())
    }

    /// 工具请求中的模型仍由用户核对。模型适配器若使用协作能力，也只能沿本轮的图调用。
    pub(crate) fn invocation_model(&self, entry: &str, conversation: &str) -> Result<Self> {
        let mut host = self.clone();
        if let Some(context) = self.invocation_context(entry, conversation)? {
            host.exchange = Some(context.exchange.clone());
        }
        Ok(host.pin_exchange())
    }

    /// 用户可以为独立操作现选对话。来自工具的申请则只许核对本轮的服务，
    /// 不允许在确认前改投最新的提供方。即使切回同一提供方，选择令牌也已失效。
    pub(crate) async fn invocation_extensions(
        &self,
        entry: &str,
        conversation: &str,
        kind: ProviderKind,
    ) -> Result<(Self, Vec<Installed>, ProviderBinding)> {
        let context = self.invocation_context(entry, conversation)?;
        let (mut host, installed, bindings) = self.scoped_extensions(conversation).await?;
        let binding = bindings
            .into_iter()
            .find(|b| b.kind == kind)
            .ok_or(PluginError::Conflict)?;
        if let Some(context) = context {
            if !context.bindings.contains(&binding) {
                return Err(PluginError::Denied(
                    "本轮对话的服务或插件组合已更改，请在新任务中重试".into(),
                ));
            }
            host.exchange = Some(context.exchange.clone());
            host.invocation_conversation = Some(context);
        }
        Ok((host, installed, binding))
    }

    /// 执行时使用与提供方相同的协作快照，避免检查过后改走另一条依赖。
    /// 声明式按钮本身没有运行中的插件实例，保留原有行为。
    pub(crate) async fn check_invocation_target(
        &self,
        entry: &str,
        target: &ExtensionTarget,
    ) -> Result<()> {
        let Some(ticket) = entry.strip_prefix(ENTRY_PREFIX) else {
            return Ok(());
        };
        let caller = self
            .registry
            .invocations
            .queue
            .lock()
            .iter()
            .find(|p| p.request.ticket == ticket && p.active() && p.lease.is_some())
            .map(|p| p.request.plugin_id.clone())
            .ok_or(PluginError::Conflict)?;
        self.check_tool_path(&caller, target).await
    }

    /// 目标插件的协作请求是新的运行链。审批前先确认整条可达路径不会绕回
    /// 等待答复的调用者，实际执行时也必须沿用本轮的协作快照。
    pub(crate) async fn check_tool_path(
        &self,
        caller: &str,
        target: &ExtensionTarget,
    ) -> Result<()> {
        if target.id == caller {
            return Err(reentry());
        }
        let (_ticket, item) = self.extension_item(target).await?;
        if !item
            .manifest
            .services
            .as_ref()
            .is_some_and(|s| s.has_contracts())
        {
            return Ok(());
        }
        // 只沿调用方能抵达的方向查看能力调用和事件，不把反向订阅当作回调。
        let graph = self.exchange_for_call().await?;
        let mut seen = HashSet::new();
        let mut pending = vec![target.clone()];
        while let Some(next) = pending.pop() {
            if next.id == caller {
                return Err(reentry());
            }
            if seen.insert(next.id.clone()) {
                pending.extend(graph.targets(&next.id, &next.revision)?);
            }
        }
        Ok(())
    }
}
