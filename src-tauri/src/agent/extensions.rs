//! 每个任务只取一次本机扩展快照。工具名、审批对象、服务选择和事件订阅
//! 跟随这一轮，后台刷新或换包不能把进行中的操作转交给另一份代码。
use std::sync::Arc;
use tauri::{AppHandle, Manager};
use tokio::sync::watch;

use super::conversation::{Conversation, ConversationDb};
use super::hooks::PluginHooks;
use super::task::AgentMode;
use super::templates::TemplateManager;
use super::tools::{self, ToolRegistry};
use crate::config::connections::ConnectionStore;
use crate::data::JsonStore;
use crate::error::AppError;
use crate::llm::provider::LlmMessage;
use crate::memory::scope::{self, ManagementTargets, ScopeContext};
use crate::plugins::{
    Installed, PluginError, PluginManager, ProviderBinding, ProviderKind, TaskContextSnapshot,
};
use crate::ssh::connection::SshManager;
use crate::AppState;

#[derive(Clone)]
pub(super) struct TaskExtensions {
    host: PluginManager,
    installed: Arc<[Installed]>,
    bindings: Arc<[ProviderBinding]>,
    interactive: bool,
    task_context: Option<TaskContextSnapshot>,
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
            task_context: None,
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

    pub(in crate::agent) fn task_context(&self) -> Option<&TaskContextSnapshot> {
        self.task_context.as_ref()
    }

    pub(in crate::agent) async fn bind_task_context(
        &mut self,
        app: &AppHandle,
        session_id: &str,
        conversation_id: &str,
        child: bool,
        local_side: bool,
    ) -> Result<(), AppError> {
        // 后台唤醒不重新挑选上下文。子任务只能继承父快照，不能按子对话另取一份。
        let inherited = self.task_context.take();
        let next = if child {
            inherited.and_then(|parent| parent.for_child(session_id, conversation_id, local_side))
        } else if local_side || !self.interactive {
            None
        } else {
            let target = Arc::new(TaskContextTarget::new(
                &app.state::<AppState>(),
                session_id,
                conversation_id,
            ));
            self.host
                .task_context_snapshot(session_id, conversation_id, move |child| {
                    let target = target.clone();
                    async move { target.resolve(child.as_deref()).await }
                })
        };
        if let Some(snapshot) = &next {
            snapshot.verify_for_start().await?;
        }
        self.task_context = next;
        Ok(())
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

fn active_conversation(
    db: &ConversationDb,
    conversation_id: &str,
) -> Result<Conversation, PluginError> {
    db.get_conversation(conversation_id)
        .map_err(|_| PluginError::Runtime("无法读取任务对话，请稍后重试".into()))?
        .filter(|c| c.archived_at.is_none())
        .ok_or_else(|| PluginError::Denied("任务对话已归档或不存在，请重新选择".into()))
}

fn task_connection(
    db: &ConversationDb,
    main: &str,
    child: Option<&str>,
) -> Result<String, PluginError> {
    let conversation = active_conversation(db, main)?;
    if conversation.parent_conversation_id.is_some() || conversation.connection_id.is_empty() {
        return Err(PluginError::Denied("请重新打开对应机器的主对话".into()));
    }
    if let Some(child) = child {
        let child = active_conversation(db, child)?;
        if child.parent_conversation_id.as_deref() != Some(main)
            || child.connection_id != conversation.connection_id
        {
            return Err(PluginError::Conflict);
        }
    }
    Ok(conversation.connection_id)
}

/// 任务记录本身保存在 AppState 内；只保留目标复核所需的句柄，避免循环持有任务表。
pub(crate) struct TaskContextTarget {
    session: String,
    main: String,
    ssh: SshManager,
    connections: JsonStore<ConnectionStore>,
    conversations: Arc<ConversationDb>,
}

impl TaskContextTarget {
    pub(crate) fn new(state: &AppState, session: &str, main: &str) -> Self {
        Self {
            session: session.to_owned(),
            main: main.to_owned(),
            ssh: state.ssh_manager.clone(),
            connections: state.connection_store.clone(),
            conversations: state.conversation_db.clone(),
        }
    }

    /// 确认和执行采用同一判断。重连可复用终端编号，但不能沿用原握手的审批。
    pub(crate) async fn resolve(&self, child: Option<&str>) -> Result<(String, u64), PluginError> {
        let id = task_connection(&self.conversations, &self.main, child)?;
        if self.connections.read().await.is_missing_server(&id) {
            return Err(PluginError::Denied("请重新打开对应机器的主对话".into()));
        }
        // 无头连接没有用户可见的终端；端口 0 是本机 Linux 的私有套接字。
        let connection = self
            .ssh
            .get_connection(&self.session)
            .await
            .filter(|c| {
                !c.headless && c.port != 0 && c.connection_id.as_deref() == Some(id.as_str())
            })
            .ok_or_else(|| PluginError::Denied("请重新选择已连接的远程终端".into()))?;
        Ok((id, connection.generation))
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

#[cfg(test)]
mod task_context_tests {
    use super::*;

    #[test]
    fn only_live_main_and_its_same_machine_child_are_eligible() {
        let db = ConversationDb::in_memory().unwrap();
        let main = db.create_conversation("server", "主对话").unwrap();
        let other = db.create_conversation("server", "另一主对话").unwrap();
        let child = db
            .create_sub_conversation("server", "同机", &main.id)
            .unwrap();
        let remote = db
            .create_sub_conversation("other", "异机", &main.id)
            .unwrap();
        assert_eq!(task_connection(&db, &main.id, None).unwrap(), "server");
        assert_eq!(
            task_connection(&db, &main.id, Some(&child.id)).unwrap(),
            "server"
        );
        assert!(task_connection(&db, &other.id, Some(&child.id)).is_err());
        assert!(task_connection(&db, &main.id, Some(&remote.id)).is_err());
        assert!(task_connection(&db, &child.id, None).is_err());
        db.archive_conversation(&child.id).unwrap();
        assert!(task_connection(&db, &main.id, Some(&child.id)).is_err());
        db.archive_conversation(&main.id).unwrap();
        assert!(task_connection(&db, &main.id, None).is_err());
    }
}
