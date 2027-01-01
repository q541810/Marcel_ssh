//! 每个任务只取一次本机扩展快照。工具名、审批对象、服务选择和事件订阅
//! 跟随这一轮，后台刷新或换包不能把进行中的操作转交给另一份代码。
use std::sync::Arc;
use tauri::{AppHandle, Manager};
use tokio::sync::watch;

use super::hooks::PluginHooks;
use super::task::AgentMode;
use super::templates::TemplateManager;
use super::tools::{self, ToolRegistry};
use crate::error::AppError;
use crate::llm::provider::LlmMessage;
use crate::memory::scope::{self, ManagementTargets, ScopeContext};
use crate::plugins::{Installed, PluginError, PluginManager, ProviderBinding, ProviderKind};
use crate::AppState;

#[derive(Clone)]
pub(super) struct TaskExtensions {
    host: PluginManager,
    installed: Arc<[Installed]>,
    bindings: Arc<[ProviderBinding]>,
    interactive: bool,
    hooks: PluginHooks,
    inherited_tools: Option<Arc<std::collections::HashSet<String>>>,
}

impl std::fmt::Debug for TaskExtensions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskExtensions")
            .field("count", &self.installed.len())
            .finish_non_exhaustive()
    }
}

impl TaskExtensions {
    pub(super) async fn load(
        app: &AppHandle,
        conversation_id: &str,
        interactive: bool,
    ) -> Result<Option<Self>, AppError> {
        // 无界面的测试和评测没有挂载本机插件。已挂载但读取失败时保留错误，
        // 不能静默跳过用户设置的消息拦截器，也不能把已选服务换回内置。
        let Some(host) = app.try_state::<PluginManager>() else {
            return Ok(None);
        };
        let (host, installed, bindings) = host.scoped_extensions(conversation_id).await?;
        let hooks = if interactive {
            PluginHooks::new(&host, &installed)
        } else {
            // 作业唤醒本身不触发事件；若用户中途插话，先检查新消息再激活。
            PluginHooks::dormant(&host, &installed)
        };
        Ok(Some(Self {
            host,
            installed: installed.into(),
            bindings: bindings.into(),
            interactive,
            hooks,
            inherited_tools: None,
        }))
    }

    /// 继承服务、依赖以及父任务收窄后的权限。子任务只复核修订，不对外发送事件。
    pub(super) fn for_child(&self) -> Self {
        Self {
            interactive: false,
            hooks: self.hooks.for_child(),
            inherited_tools: self
                .hooks
                .child_tools()
                .or_else(|| self.inherited_tools.clone()),
            ..self.clone()
        }
    }

    fn binding(&self, kind: ProviderKind) -> &ProviderBinding {
        self.bindings
            .iter()
            .find(|b| b.kind == kind)
            .expect("provider snapshot includes every kind")
    }

    pub(super) fn custom_search(&self) -> bool {
        self.binding(ProviderKind::WebSearch).plugin_id.is_some()
    }

    pub(super) fn history_service(&self, kind: ProviderKind) -> super::history_services::Selection {
        super::history_services::Selection::new(self.host.clone(), self.binding(kind).clone())
    }

    pub(super) fn model_routing(&self) -> Option<(PluginManager, ProviderBinding)> {
        let binding = self.binding(ProviderKind::ModelRouting);
        (self.interactive && binding.plugin_id.is_some())
            .then(|| (self.host.clone(), binding.clone()))
    }

    pub(super) fn hooks(&self) -> PluginHooks {
        self.hooks.clone()
    }

    fn register(&self, registry: &mut ToolRegistry, mode: &AgentMode) {
        // 替换操作仅包装当前角色和模式已有的工具，总开关关闭时不能把工具加回来。
        tools::plugin_web::register_web_providers(
            registry,
            &self.host,
            &self.installed,
            &self.bindings,
        );
        tools::memory::register_memory_provider(
            registry,
            &self.host,
            &self.installed,
            self.binding(ProviderKind::Memory),
        );
        if self.interactive && *mode != AgentMode::Plan {
            tools::plugin::register_tool_replacements(
                registry,
                &self.host,
                &self.installed,
                &self.bindings,
            );
            tools::plugin::register_plugin_tools(registry, &self.host, &self.installed);
            tools::plugin::register_image_tool(
                registry,
                &self.host,
                &self.installed,
                self.binding(ProviderKind::ImageGeneration),
            );
        }
        if let Some(names) = &self.inherited_tools {
            registry.limit_to_parent_tools(names);
        }
    }
}

/// 续派和跨端恢复也要先按父任务、临时角色和模型能力收窄。能力查询只保留
/// 最终注册的工具，后续每次模型请求的模式限制在查询时另行复核。
pub(super) fn finish_registry(
    mut registry: ToolRegistry,
    mode: &AgentMode,
    extensions: Option<&TaskExtensions>,
    role_tools: Option<&std::collections::HashSet<String>>,
    vision: bool,
) -> Arc<ToolRegistry> {
    if let Some(extensions) = extensions {
        extensions.register(&mut registry, mode);
    }
    if let Some(names) = role_tools {
        registry.limit_to_parent_tools(names);
    }
    registry.apply_vision(vision);
    if let Some(extensions) = extensions {
        tools::plugin_capabilities::bind(&mut registry, &extensions.host, &extensions.hooks);
    }
    Arc::new(registry)
}

/// 内置记忆保持原来的会话快照语义。插件可能联网，必须等任务登记、
/// 用户消息处理成功后才读取，这样停止按钮能覆盖排队和实际调用。
pub(super) async fn prepare_memory(
    extensions: Option<&TaskExtensions>,
    state: &AppState,
    conversation_id: &str,
    session_id: &str,
    sub: bool,
) -> Result<(ScopeContext, String, Option<PluginMemory>), AppError> {
    let enabled = state.settings.read().await.memory_settings.enabled;
    if let Some(ext) =
        extensions.filter(|ext| enabled && ext.binding(ProviderKind::Memory).plugin_id.is_some())
    {
        // 在用户消息钩子之前一起固定作用域和组内机器，不让异步钩子改变这轮的目标。
        let (scope, targets) = plugin_scope(state, session_id).await;
        let plugin = PluginMemory {
            host: ext.host.clone(),
            binding: ext.binding(ProviderKind::Memory).clone(),
            session_id: session_id.to_owned(),
            scope: scope.clone(),
            targets,
            sub,
        };
        return Ok((scope, String::new(), Some(plugin)));
    }
    let scope = scope::for_session(state, session_id).await;
    if !enabled {
        return Ok((scope, String::new(), None));
    }
    let builtin = async {
        if sub {
            crate::memory::inject::section_for_sub(state, &scope).await
        } else {
            crate::memory::inject::section_for_main(state, conversation_id, &scope).await
        }
    };
    let section = match extensions {
        Some(ext) => {
            ext.host
                .while_builtin(ext.binding(ProviderKind::Memory), builtin)
                .await?
        }
        None => builtin.await,
    };
    Ok((scope, section, None))
}

async fn plugin_scope(state: &AppState, session_id: &str) -> (ScopeContext, ManagementTargets) {
    let connection_id = state.ssh_manager.get_connection_id(session_id).await;
    let store = state.connection_store.read().await;
    let scope = scope::from_connections(store.get_all(), connection_id.as_deref());
    let targets = scope::management_targets(store.get_all(), &scope.scopes());
    (scope, targets)
}

pub(crate) struct PluginMemory {
    host: PluginManager,
    binding: ProviderBinding,
    session_id: String,
    scope: ScopeContext,
    targets: ManagementTargets,
    sub: bool,
}

impl PluginMemory {
    async fn check(&self, state: &AppState) -> crate::plugins::Result<()> {
        let (scope, targets) = plugin_scope(state, &self.session_id).await;
        if scope != self.scope || targets != self.targets {
            return Err(PluginError::Conflict);
        }
        if !state.settings.read().await.memory_settings.enabled {
            return Err(PluginError::Denied("长期记忆已关闭".into()));
        }
        Ok(())
    }

    pub(super) async fn inject(
        self,
        state: &AppState,
        messages: &mut [LlmMessage],
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(), AppError> {
        if !state.settings.read().await.memory_settings.enabled {
            return Ok(());
        }
        if *cancel.borrow() {
            return Err(AppError::Cancelled("插件记忆".into()));
        }
        let section = tokio::select! {
            biased;
            _ = cancel.changed() => return Err(AppError::Cancelled("插件记忆".into())),
            result = tools::memory::plugin_memory_section(
                &self.host, &self.binding, &self.scope, self.sub, self.check(state)
            ) => result,
        };
        if !state.settings.read().await.memory_settings.enabled {
            return Ok(());
        }
        let section = section?;
        self.check(state).await?;
        let system = messages
            .first_mut()
            .ok_or_else(|| AppError::Agent("缺少系统提示词".into()))?;
        TemplateManager::append_memory(&mut system.content, &section);
        system.estimate_cache.invalidate();
        Ok(())
    }
}
