//! 每次整理只认用户在打开助手时选定的记忆库。模型只读本次工具给出的内容，
//! 记忆插件只能收到范围和结构化的条目操作，不会拿到助手对话或历史转写。
use std::future::Future;

use tauri::Manager;

use super::{AppError, AppState, SavedConnection, ScopeRef};
use crate::memory::{
    scope::{management_scopes, management_targets, ManagementTargets},
    service::{MemoryUse, PluginMemory},
};
use crate::plugins::{PluginError, PluginManager, ProviderBinding, ProviderKind};

pub(super) enum Library {
    Builtin(Option<(PluginManager, ProviderBinding)>),
    Plugin {
        service: PluginMemory,
        scopes: Vec<ScopeRef>,
        targets: ManagementTargets,
    },
}

fn changed() -> AppError {
    AppError::PluginConflict("记忆库或授权已变更，请重新打开整理助手".into())
}

impl Library {
    pub(super) async fn open(
        state: &AppState,
        selection: Option<&str>,
        revision: Option<&str>,
        connections: &[SavedConnection],
        focus: Option<&ScopeRef>,
    ) -> Result<Self, AppError> {
        let Some(app) = state.memory.app() else {
            // 无界面宿主没有插件管理器，不能按它接收插件请求。
            return if selection.unwrap_or_default().is_empty() && revision.is_none() {
                Ok(Self::Builtin(None))
            } else {
                Err(changed())
            };
        };
        let host = app.try_state::<PluginManager>().ok_or_else(changed)?;
        let binding = host.provider_binding(ProviderKind::Memory).await?;
        if binding.selection != selection.unwrap_or_default()
            || binding.revision.as_deref() != revision
        {
            return Err(changed());
        }
        if binding.plugin_id.is_none() {
            return Ok(Self::Builtin(Some((host.inner().clone(), binding))));
        }
        let service = PluginMemory::bound(host.inner(), &binding, MemoryUse::Manage).await?;
        let scopes = management_scopes(connections);
        if focus.is_some_and(|item| !scopes.contains(item)) {
            return Err(AppError::Other("这个记忆范围已不可用，请刷新后再试".into()));
        }
        let targets = management_targets(connections, &scopes);
        Ok(Self::Plugin {
            service,
            scopes,
            targets,
        })
    }

    /// 切换时连同正在等待模型的阶段一起结束。不同进程下的修改在每次交付前后核对。
    pub(super) async fn while_current<T>(
        &self,
        task: impl Future<Output = Result<T, AppError>>,
    ) -> Result<T, AppError> {
        let result = match self {
            Self::Builtin(None) => return task.await,
            Self::Builtin(Some((host, binding))) => host.while_builtin(binding, task).await,
            Self::Plugin { service, .. } => service.while_current(task).await,
        };
        result.map_err(|err| match err {
            PluginError::Cancelled | PluginError::Conflict => changed(),
            other => AppError::from(other),
        })?
    }

    /// 两个分组都还有其他机器时，仅比较作用域集合发现不了移组。
    /// 按连接标识核对机器与分组关系，列表重排不改变本次指向。
    pub(super) async fn check_scopes(&self, state: &AppState) -> Result<(), PluginError> {
        if let Self::Plugin {
            scopes, targets, ..
        } = self
        {
            let connections = state.connection_store.read().await;
            let current = connections.get_all();
            if management_scopes(current) != *scopes
                || management_targets(current, scopes) != *targets
            {
                return Err(PluginError::Denied(
                    "机器或分组已变更，请刷新记忆管理后重试".into(),
                ));
            }
        }
        Ok(())
    }
}
