//! 每个终端和主对话只保留最后一次明确批准的上下文，不落库、不跨进程。
//! 注册表只保存数据。SSH 与对话的复核由任务侧注入，避免在注册表里持有应用句柄。
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use serde::Deserialize;
use zeroize::ZeroizeOnDrop;

use super::invocation::ENTRY_PREFIX;
use super::manager::blocking;
use super::registry::{self, Registry};
use super::{workflow, Installed, PluginError, PluginManager, Result};

const OPERATION: &str = "task.context";

#[derive(Deserialize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
struct Input {
    #[serde(default, deserialize_with = "workflow::present")]
    directory: Option<String>,
    #[serde(default, deserialize_with = "workflow::present")]
    context: Option<String>,
    #[serde(default, deserialize_with = "workflow::present")]
    clear: Option<bool>,
}

impl Input {
    fn parse(raw: &str) -> Result<Option<Self>> {
        let invalid = || PluginError::Invalid("请指定任务目录或上下文，或单独申请清除".into());
        let input: Self = workflow::object(raw).map_err(|_| invalid())?;
        let empty = input.directory.is_none() && input.context.is_none();
        if input.clear == Some(true) && empty {
            return Ok(None);
        }
        if input.clear.is_some() || empty {
            return Err(invalid());
        }
        // 远端按 POSIX 解释，不能用宿主系统的 Path 或折叠符号链接前后的 `..`。
        if input
            .directory
            .as_deref()
            .is_some_and(|path| !path.starts_with('/') || path.chars().any(char::is_control))
        {
            return Err(PluginError::Invalid(
                "任务目录须为不含控制字符的远程绝对路径".into(),
            ));
        }
        if input
            .context
            .as_deref()
            .is_some_and(|text| text.trim().is_empty() || text.contains('\0'))
        {
            return Err(invalid());
        }
        Ok(Some(input))
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Scope {
    session: String,
    conversation: String,
}

impl Scope {
    fn new(session: &str, conversation: &str) -> Self {
        Self {
            session: session.to_owned(),
            conversation: conversation.to_owned(),
        }
    }
}

#[derive(PartialEq, Eq)]
struct Owner {
    id: String,
    revision: String,
    digest: String,
    account: Option<String>,
}

impl Owner {
    fn from_item(item: &Installed) -> Result<Self> {
        let state = item.services.as_ref().ok_or_else(stale)?;
        if !item.services_available()
            || !item.grants.iter().any(|g| g == "invoke:task.context")
            || !item
                .manifest
                .services
                .as_ref()
                .is_some_and(|services| services.host_operations.iter().any(|op| op == OPERATION))
            || state
                .active_account
                .as_ref()
                .is_some_and(|id| !state.accounts.iter().any(|a| &a.id == id && !a.needs_login))
        {
            return Err(stale());
        }
        Ok(Self {
            id: item.manifest.id.clone(),
            revision: item.revision.clone(),
            digest: item.digest.clone(),
            account: state.active_account.clone(),
        })
    }
}

struct Binding {
    owner: Owner,
    connection: String,
    generation: u64,
    input: Input,
}

#[derive(Default)]
struct Slot {
    revision: u64,
    binding: Option<Arc<Binding>>,
}

#[derive(Default)]
pub(super) struct Contexts(Mutex<HashMap<Scope, Slot>>);

impl Contexts {
    fn get(&self, scope: &Scope) -> Option<Arc<Binding>> {
        self.0.lock().get(scope)?.binding.clone()
    }

    fn revision(&self, scope: &Scope) -> u64 {
        self.0.lock().get(scope).map_or(0, |slot| slot.revision)
    }

    fn clear_if_current(&self, scope: &Scope, binding: &Arc<Binding>) -> bool {
        let mut entries = self.0.lock();
        let Some(slot) = entries.get_mut(scope) else {
            return false;
        };
        if !slot
            .binding
            .as_ref()
            .is_some_and(|b| Arc::ptr_eq(b, binding))
        {
            return false;
        }
        slot.revision += 1;
        slot.binding = None;
        true
    }

    // 清除也推进代次，但不保留文本。否则最初为空的请求可能在另一请求设置、
    // 清除后才完成，把用户刚清掉的内容写回来。同值重设也生成新的快照身份。
    fn replace(&self, scope: Scope, previous: u64, next: Option<Binding>) -> Result<()> {
        let mut entries = self.0.lock();
        let slot = entries.entry(scope).or_default();
        if slot.revision != previous {
            return Err(stale());
        }
        slot.revision += 1;
        slot.binding = next.map(Arc::new);
        Ok(())
    }
}

fn stale() -> PluginError {
    PluginError::Denied("任务上下文已更改或失效，请重新设置或清除后再试".into())
}

type LiveTarget =
    Arc<dyn Fn(Option<String>) -> BoxFuture<'static, Result<(String, u64)>> + Send + Sync>;

#[derive(Clone)]
pub(crate) struct TaskContextSnapshot {
    registry: Arc<Registry>,
    scope: Scope,
    binding: Arc<Binding>,
    child: Option<String>,
    live_target: LiveTarget,
}

impl TaskContextSnapshot {
    pub(crate) fn directory(&self) -> Option<&str> {
        self.binding.input.directory.as_deref()
    }

    pub(crate) fn context(&self) -> Option<&str> {
        self.binding.input.context.as_deref()
    }

    /// 仍然查询父任务绑定的主对话。子对话只是额外的约束，不是新的选择来源。
    pub(crate) fn for_child(
        mut self,
        session: &str,
        conversation: &str,
        local_side: bool,
    ) -> Option<Self> {
        if local_side || session != self.scope.session || self.child.is_some() {
            return None;
        }
        self.child = Some(conversation.to_owned());
        Some(self)
    }

    // 当前请求不能悄悄改用默认目录。仅主任务启动时回收确已失效的同一份绑定，
    // 否则卸载插件后既不能重新审批，也永远无法再启动任务。
    pub(crate) async fn verify_for_start(&self) -> Result<()> {
        let result = self.verify().await;
        if self.child.is_none()
            && matches!(result, Err(PluginError::Denied(_) | PluginError::Conflict))
            && self
                .registry
                .task_contexts
                .clear_if_current(&self.scope, &self.binding)
        {
            return Err(PluginError::Denied(
                "任务目录或参考资料已失效，旧设置已清除。请重新设置或重新发起任务".into(),
            ));
        }
        result
    }

    pub(crate) async fn verify(&self) -> Result<()> {
        let registry = self.registry.clone();
        let binding = self.binding.clone();
        // 另一桌面进程也能换包、切账号或撤权。读取时不持有上下文锁。
        blocking(move || {
            registry.with_db(|db| {
                let tx = db.transaction()?;
                let item = registry::current(&tx, &binding.owner.id)?.ok_or_else(stale)?;
                if Owner::from_item(&item)? != binding.owner
                    || !registry::ui_archive_matches(&tx, &item)?
                {
                    return Err(stale());
                }
                tx.commit()?;
                Ok(())
            })
        })
        .await?;
        let (connection, generation) = (self.live_target)(self.child.clone()).await?;
        if connection != self.binding.connection
            || generation != self.binding.generation
            || !self
                .registry
                .task_contexts
                .get(&self.scope)
                .is_some_and(|current| Arc::ptr_eq(&current, &self.binding))
        {
            return Err(stale());
        }
        Ok(())
    }
}

impl PluginManager {
    /// 仅供宿主确认界面；scope 来自一次性许可选中的终端和主对话，不解析插件自报的目标。
    pub(crate) async fn apply_task_context<F: Future<Output = Result<(String, u64)>>>(
        &self,
        id: String,
        revision: String,
        entry: String,
        input: &str,
        (session, conversation): (&str, &str),
        live_target: impl Fn() -> F,
    ) -> Result<()> {
        // 普通声明式按钮的输入不走主动申请核对，不能用它替代本次显式审批。
        let ticket = entry
            .strip_prefix(ENTRY_PREFIX)
            .ok_or(PluginError::Conflict)?;
        self.check_invoke_input(&entry, input)?;
        let parsed = Input::parse(input)?;
        let scope = Scope::new(session, conversation);
        let previous = self.registry.task_contexts.revision(&scope);
        let target = live_target().await?;
        let request = self
            .ui_host_request(
                id.clone(),
                revision.clone(),
                entry.clone(),
                OPERATION.into(),
                uuid::Uuid::new_v4().to_string(),
            )
            .await?;
        request.finish().await?;
        // 验包期间可能重连，复核目标后再读取最新修订，避免跨进程撤权后仍提交。
        if live_target().await? != target {
            return Err(stale());
        }
        let registry = self.registry.clone();
        let ticket = ticket.to_owned();
        let conversation = conversation.to_owned();
        let owner = blocking(move || {
            registry.with_db(|db| {
                let tx = db.transaction()?;
                let item = registry::active_services(&tx, &id, &revision)?;
                if !registry.invocations.authorized(
                    &tx,
                    &ticket,
                    &item,
                    OPERATION,
                    &conversation,
                )? {
                    return Err(PluginError::Conflict);
                }
                let owner = Owner::from_item(&item)?;
                tx.commit()?;
                Ok(owner)
            })
        })
        .await?;
        // 等待注册表时也可能取消审批。最后一次检查后不再让出执行权。
        self.check_invoke_input(&entry, input)?;
        let (connection, generation) = target;
        let next = parsed.map(|input| Binding {
            owner,
            connection,
            generation,
            input,
        });
        self.registry.task_contexts.replace(scope, previous, next)
    }

    pub(crate) fn task_context_snapshot<F>(
        &self,
        session: &str,
        conversation: &str,
        live_target: impl Fn(Option<String>) -> F + Send + Sync + 'static,
    ) -> Option<TaskContextSnapshot>
    where
        F: Future<Output = Result<(String, u64)>> + Send + 'static,
    {
        let scope = Scope::new(session, conversation);
        let binding = self.registry.task_contexts.get(&scope)?;
        Some(TaskContextSnapshot {
            registry: self.registry.clone(),
            scope,
            binding,
            child: None,
            live_target: Arc::new(move |child| Box::pin(live_target(child))),
        })
    }
}

#[cfg(test)]
mod tests;
