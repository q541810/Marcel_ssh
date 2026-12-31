//! 预览和复盘遵循这段对话实际使用的记忆库，读取失败时不退回全局选择。

use std::future::Future;

use chrono::{DateTime, Utc};
use tauri::Manager;

use crate::plugins::{PluginManager, ProviderBinding, ProviderKind};
use crate::AppState;

pub(crate) enum MemoryProvider {
    Builtin(BuiltinMemory),
    Plugin(ProviderBinding),
}

pub(crate) struct BuiltinMemory {
    /// 只有无 GUI 的宿主没有插件管理器。
    selection: Option<(PluginManager, ProviderBinding)>,
    pub(super) since: Option<DateTime<Utc>>,
}

impl MemoryProvider {
    pub(crate) async fn current(state: &AppState) -> Option<Self> {
        Self::resolve(state, None).await
    }

    pub(crate) async fn current_for_conversation(
        state: &AppState,
        conversation_id: &str,
    ) -> Option<Self> {
        Self::resolve(state, Some(conversation_id)).await
    }

    async fn resolve(state: &AppState, conversation_id: Option<&str>) -> Option<Self> {
        let Some(app) = state.memory.app() else {
            return Some(Self::Builtin(BuiltinMemory {
                selection: None,
                since: None,
            }));
        };
        let host = app.try_state::<PluginManager>()?;
        let binding = match conversation_id {
            Some(cid) => host.conversation_binding(cid, ProviderKind::Memory).await,
            None => host.provider_binding(ProviderKind::Memory).await,
        }
        .ok()?;
        // 即使已选插件被卸载、失效或撤权，也不允许回落内置。
        if binding.plugin_id.is_some() {
            return Some(Self::Plugin(binding));
        }
        let since = if binding.changed_at == 0 {
            None
        } else {
            // 选择只精确到毫秒。转写下界包含端点，同一毫秒内的消息无法区分先后。
            Some(DateTime::from_timestamp_millis(
                binding.changed_at.checked_add(1)?,
            )?)
        };
        Some(Self::Builtin(BuiltinMemory {
            selection: Some((host.inner().clone(), binding)),
            since,
        }))
    }
}

impl BuiltinMemory {
    /// 切换时丢弃正在等待的结果，即使立刻切回内置也不能继续旧请求。
    pub(crate) async fn run<T>(&self, task: impl Future<Output = T>) -> Option<T> {
        match &self.selection {
            Some((host, binding)) => host.while_builtin(binding, task).await.ok(),
            None => Some(task.await),
        }
    }

    /// 只在同步落库期间和服务切换互斥，不能持锁等模型或发事件。
    pub(super) fn commit<T>(&self, write: impl FnOnce() -> T) -> Option<T> {
        match &self.selection {
            Some((host, binding)) => host.commit_builtin(binding, write).ok(),
            None => Some(write()),
        }
    }
}
