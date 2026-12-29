//! 每个任务只取一次本机扩展快照。工具名、审批对象、服务选择和事件订阅
//! 跟随这一轮，后台刷新或换包不能把进行中的操作转交给另一份代码。
use tauri::{AppHandle, Manager};
use tokio::sync::watch;

use super::hooks::PluginHooks;
use super::task::AgentMode;
use super::templates::TemplateManager;
use super::tools::{self, ToolRegistry};
use crate::error::AppError;
use crate::llm::provider::LlmMessage;
use crate::memory::scope::ScopeContext;
use crate::plugins::{Installed, PluginManager, ProviderBinding, ProviderKind};
use crate::AppState;

pub(super) struct TaskExtensions {
    host: PluginManager,
    installed: Vec<Installed>,
    bindings: Vec<ProviderBinding>,
    interactive: bool,
}

impl TaskExtensions {
    pub(super) async fn load(app: &AppHandle, interactive: bool) -> Result<Option<Self>, AppError> {
        // 无界面的测试和评测没有挂载本机插件。已挂载但读取失败时保留错误，
        // 不能静默跳过用户设置的消息拦截器，也不能把已选服务换回内置。
        let Some(host) = app.try_state::<PluginManager>() else {
            return Ok(None);
        };
        let (installed, bindings) = host.extension_snapshot().await?;
        Ok(Some(Self {
            host: host.inner().clone(),
            installed,
            bindings,
            interactive,
        }))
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

    pub(super) fn hooks(&self, main: bool) -> PluginHooks {
        if self.interactive {
            PluginHooks::new(&self.host, &self.installed)
        } else if main {
            // 作业唤醒本身不触发事件；若用户中途插话，先检查新消息再激活。
            PluginHooks::dormant(&self.host, &self.installed)
        } else {
            PluginHooks::default()
        }
    }

    pub(super) fn register(&self, registry: &mut ToolRegistry, mode: &AgentMode) {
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
            tools::plugin::register_plugin_tools(registry, &self.host, &self.installed);
            tools::plugin::register_image_tool(
                registry,
                &self.host,
                &self.installed,
                self.binding(ProviderKind::ImageGeneration),
            );
        }
    }
}

/// 内置记忆保持原来的会话快照语义。插件可能联网，必须等任务登记、
/// 用户消息处理成功后才读取，这样停止按钮能覆盖排队和实际调用。
pub(super) async fn prepare_memory(
    extensions: Option<&TaskExtensions>,
    state: &AppState,
    conversation_id: &str,
    scope: &ScopeContext,
    sub: bool,
) -> Result<(String, Option<PluginMemory>), AppError> {
    if !state.settings.read().await.memory_settings.enabled {
        return Ok(Default::default());
    }
    let builtin = async {
        if sub {
            crate::memory::inject::section_for_sub(state, scope).await
        } else {
            crate::memory::inject::section_for_main(state, conversation_id, scope).await
        }
    };
    let Some(ext) = extensions else {
        return Ok((builtin.await, None));
    };
    let binding = ext.binding(ProviderKind::Memory);
    if binding.plugin_id.is_none() {
        return Ok((ext.host.while_builtin(binding, builtin).await?, None));
    }
    Ok((
        String::new(),
        Some(PluginMemory {
            host: ext.host.clone(),
            binding: binding.clone(),
            scope: scope.clone(),
            sub,
        }),
    ))
}

pub(crate) struct PluginMemory {
    host: PluginManager,
    binding: ProviderBinding,
    scope: ScopeContext,
    sub: bool,
}

impl PluginMemory {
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
                &self.host, &self.binding, &self.scope, self.sub
            ) => result?,
        };
        if !state.settings.read().await.memory_settings.enabled {
            return Ok(());
        }
        let system = messages
            .first_mut()
            .ok_or_else(|| AppError::Agent("缺少系统提示词".into()))?;
        TemplateManager::append_memory(&mut system.content, &section);
        system.estimate_cache.invalidate();
        Ok(())
    }
}
