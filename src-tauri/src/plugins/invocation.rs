//! 模块主动发起的服务申请。只在本机内存中保存宿主审批用的输入。模块既
//! 不能选中上下文也拿不到审批令牌。一次授权在来源任务结束或撤销后立即失效。
use super::{
    extensions::Authority, package, ui::Permits, workflow, Installed, PluginError, PluginManager,
    Result,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use zeroize::{Zeroize, Zeroizing};

pub(super) const ENTRY_PREFIX: &str = "@invoke:";

#[path = "invocation_guards.rs"]
mod guards;
pub(super) use guards::InvocationContext;
#[cfg(test)]
#[path = "invocation_tests.rs"]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Intent {
    pub(super) operation: String,
    #[serde(default)]
    pub(super) input: String,
}

/// 运行来源和可借用的名额只能由宿主提供，插件提交的步骤只包含 Intent。
pub(super) struct Caller<'a> {
    pub name: &'a str,
    pub source: &'static str,
    pub context: Option<Arc<InvocationContext>>,
    pub pool: super::execution::Pool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceRequest {
    pub(super) ticket: String,
    plugin_id: String,
    plugin_name: String,
    revision: String,
    operation: String,
    input: String,
    source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    conversation_id: Option<String>,
}

impl Drop for ServiceRequest {
    fn drop(&mut self) {
        self.input.zeroize();
    }
}

struct Lease {
    permits: Weak<Permits>,
    key: String,
    interrupt: Option<Box<dyn FnOnce() + Send>>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(interrupt) = self.interrupt.take() {
            interrupt();
        }
        if let Some(permits) = self.permits.upgrade() {
            permits.release(&self.key);
        }
    }
}

struct Pending {
    request: ServiceRequest,
    context: Option<Arc<InvocationContext>>,
    authority: Weak<Authority>,
    pool: super::execution::Pool,
    cancel: watch::Receiver<bool>,
    scope: Option<String>,
    lease: Option<Lease>,
    reply: oneshot::Sender<Zeroizing<String>>,
    budget: ModelBudget,
}

/// 不落盘，且只在一次 Workflow::run 中共享。模型预检的选择已经绑定
/// 对话、模型、服务地址和账号代次。异步长任务下一个检查点重新确认。
#[derive(Default, Clone)]
pub(super) struct ModelBudget(Arc<Mutex<Option<Allowance>>>);

struct Allowance {
    selection: String,
    remaining: usize,
}

impl Pending {
    fn active(&self) -> bool {
        workflow::active(&self.cancel).is_ok()
            && !self.reply.is_closed()
            && self.lease.as_ref().is_none_or(|lease| {
                lease
                    .permits
                    .upgrade()
                    .is_some_and(|permits| permits.live(&lease.key))
            })
    }
}

type Notify = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
pub(super) struct Requests {
    queue: Mutex<Vec<Pending>>,
    notify: Mutex<Option<Notify>>,
}

struct Waiting<'a> {
    requests: &'a Requests,
    ticket: String,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if self.requests.take(&self.ticket).is_some() {
            self.requests.changed();
        }
    }
}

impl Requests {
    fn changed(&self) {
        let notify = self.notify.lock().clone();
        if let Some(notify) = notify {
            notify();
        }
    }

    pub(super) fn close(&self) {
        self.notify.lock().take();
        let pending = std::mem::take(&mut *self.queue.lock());
        drop(pending);
    }

    pub(super) fn track(&self, entry: &str, execution: &super::execution::Ticket) -> Result<()> {
        let Some(ticket) = entry.strip_prefix(ENTRY_PREFIX) else {
            return Ok(());
        };
        let mut queue = self.queue.lock();
        let lease = queue
            .iter_mut()
            .find(|p| p.request.ticket == ticket && p.active())
            .and_then(|p| p.lease.as_mut())
            .ok_or(PluginError::Cancelled)?;
        if lease.interrupt.is_some() {
            return Err(PluginError::Conflict);
        }
        lease.interrupt = Some(Box::new(execution.canceller()));
        Ok(())
    }

    fn take(&self, ticket: &str) -> Option<Pending> {
        let mut queue = self.queue.lock();
        let index = queue.iter().position(|p| p.request.ticket == ticket)?;
        Some(queue.remove(index))
    }

    pub(super) fn authorized(
        &self,
        db: &rusqlite::Connection,
        ticket: &str,
        item: &Installed,
        op: &str,
        scope: &str,
    ) -> Result<bool> {
        if !item.services_available()
            || !item
                .grants
                .iter()
                .any(|g| g.strip_prefix("invoke:") == Some(op))
            || !item
                .manifest
                .services
                .as_ref()
                .is_some_and(|s| s.host_operations.iter().any(|o| o == op))
        {
            return Ok(false);
        }
        let authority = self
            .queue
            .lock()
            .iter()
            .find(|p| {
                p.request.ticket == ticket
                    && p.active()
                    && p.request.plugin_id == item.manifest.id
                    && p.request.revision == item.revision
                    && p.request.operation == op
                    && p.scope.as_deref() == Some(scope)
            })
            .and_then(|pending| pending.authority.upgrade());
        let Some(authority) = authority else {
            return Ok(false);
        };
        // 另一个桌面进程可能刚取消长任务或改选了协作者。与安装包复核共用
        // 一次读事务，不能等到下一次后台检查才收回执行权。
        authority.check(db)?;
        Ok(true)
    }

    pub(super) fn pool(&self, ticket: &str) -> Result<super::execution::Pool> {
        self.queue
            .lock()
            .iter()
            .find(|p| p.request.ticket == ticket && p.active() && p.lease.is_some())
            .map(|pending| pending.pool.clone())
            .ok_or(PluginError::Cancelled)
    }

    pub(super) async fn submit(
        &self,
        authority: &Authority,
        caller: Caller<'_>,
        intent: Intent,
        budget: &ModelBudget,
        cancel: &watch::Receiver<bool>,
    ) -> Result<String> {
        let Caller {
            name,
            source,
            context,
            pool,
        } = caller;
        if self.notify.lock().is_none() {
            return Err(PluginError::Denied("此操作需要在 Marcel 中确认".into()));
        }
        let mut cancelled = cancel.clone();
        workflow::active(&cancelled)?;
        let authority = Arc::new(authority.clone());
        let ticket = uuid::Uuid::new_v4().to_string();
        let waiting = Waiting {
            requests: self,
            ticket: ticket.clone(),
        };
        let (reply, mut result) = oneshot::channel();
        let request = ServiceRequest {
            ticket,
            plugin_id: authority.target.id.clone(),
            plugin_name: name.to_owned(),
            revision: authority.target.revision.clone(),
            operation: intent.operation.clone(),
            input: intent.input,
            source,
            conversation_id: context.as_ref().map(|ctx| ctx.conversation.clone()),
        };
        self.queue.lock().push(Pending {
            request,
            context,
            authority: Arc::downgrade(&authority),
            pool,
            cancel: cancel.clone(),
            scope: None,
            lease: None,
            reply,
            budget: budget.clone(),
        });
        self.changed();
        // 同进程撤权由调用票据即时取消。另一个窗口改权、作废账号时主动收回提示。
        let text = loop {
            tokio::select! {
                biased;
                _ = cancelled.changed() => return Err(PluginError::Cancelled),
                result = &mut result => break result.map_err(|_| PluginError::Cancelled)?,
                _ = tokio::time::sleep(Duration::from_secs(2)) => {
                    // 界面失联时沿用一次性授权的过期机制。正在执行的服务仍由
                    // 运行票据保护，不能因等待模型或传输耗时而中断。
                    if self.queue.lock().iter().any(|p| p.request.ticket == waiting.ticket && !p.active()) {
                        return Err(PluginError::Cancelled);
                    }
                    authority.verify().await?;
                },
            }
        };
        drop(waiting);
        workflow::active(cancel)?;
        authority.verify().await?;
        #[derive(Serialize)]
        struct Response<'a> {
            operation: &'a str,
            result: &'a str,
        }
        #[derive(Serialize)]
        struct Answer<'a> {
            host: Response<'a>,
        }
        serde_json::to_string(&Answer {
            host: Response {
                operation: &intent.operation,
                result: &text,
            },
        })
        .map_err(|_| workflow::bad_step())
    }
}

impl PluginManager {
    pub(crate) fn observe_invocations(&self, notify: impl Fn() + Send + Sync + 'static) {
        self.registry
            .invocations
            .notify
            .lock()
            .replace(Arc::new(notify));
    }

    pub(crate) fn service_requests(&self) -> Vec<ServiceRequest> {
        self.registry
            .invocations
            .queue
            .lock()
            .iter()
            .filter(|p| p.active())
            .map(|p| p.request.clone())
            .collect()
    }

    pub(crate) async fn service_permit(&self, ticket: String, scope: String) -> Result<String> {
        if scope.trim().is_empty() {
            return Err(PluginError::Conflict);
        }
        let requests = &self.registry.invocations;
        let (id, revision, operation) = {
            let mut queue = requests.queue.lock();
            let pending = queue
                .iter_mut()
                .find(|p| p.request.ticket == ticket && p.active())
                .ok_or(PluginError::Cancelled)?;
            let request = &pending.request;
            if pending.scope.is_some()
                || (package::conversation_operation(&request.operation)
                    && request
                        .conversation_id
                        .as_ref()
                        .is_some_and(|id| id != &scope))
            {
                return Err(PluginError::Conflict);
            }
            pending.scope = Some(scope.clone());
            (
                request.plugin_id.clone(),
                request.revision.clone(),
                request.operation.clone(),
            )
        };
        let key = self
            .grant_host_once(
                id,
                revision,
                format!("{ENTRY_PREFIX}{ticket}"),
                operation,
                scope,
            )
            .await?;
        let lease = Lease {
            permits: Arc::downgrade(&self.ui_permits),
            key: key.clone(),
            interrupt: None,
        };
        let mut queue = requests.queue.lock();
        let pending = queue
            .iter_mut()
            .find(|p| p.request.ticket == ticket && p.active())
            .ok_or(PluginError::Cancelled)?;
        pending.lease = Some(lease);
        Ok(key)
    }

    pub(crate) fn service_reply(&self, ticket: &str, result: Option<String>) -> Result<()> {
        let requests = &self.registry.invocations;
        let Some(pending) = requests.take(ticket) else {
            return if result.is_none() {
                Ok(())
            } else {
                Err(PluginError::Cancelled)
            };
        };
        requests.changed();
        if let Some(text) = result {
            let text = Zeroizing::new(text);
            if !pending.active() || pending.lease.is_none() {
                return Err(PluginError::Conflict);
            }
            pending
                .reply
                .send(text)
                .map_err(|_| PluginError::Cancelled)?;
        }
        Ok(())
    }

    fn model_budget(&self, ticket: &str) -> Result<ModelBudget> {
        self.registry
            .invocations
            .queue
            .lock()
            .iter()
            .find(|p| {
                p.request.ticket == ticket
                    && p.request.operation == "model.ask"
                    && p.active()
                    && p.lease.is_some()
            })
            .map(|p| p.budget.clone())
            .ok_or(PluginError::Conflict)
    }

    pub(crate) fn service_model_budget(
        &self,
        ticket: &str,
        selection: String,
        limit: Option<usize>,
    ) -> Result<bool> {
        if selection.len() != 64 || !selection.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(PluginError::Conflict);
        }
        let budget = self.model_budget(ticket)?;
        let mut current = budget.0.lock();
        if let Some(limit) = limit {
            if !(1..=workflow::MAX_OPERATIONS).contains(&limit) {
                return Err(PluginError::Invalid("请核对这次允许的模型请求次数".into()));
            }
            *current = Some(Allowance {
                selection,
                remaining: limit,
            });
            return Ok(true);
        }
        if current.as_ref().is_some_and(|a| a.selection != selection) {
            *current = None;
        }
        Ok(current.as_ref().is_some_and(|a| a.remaining > 0))
    }

    /// 返回本次是否消耗了主动调用额度，供下游关闭重试。
    pub(crate) fn charge_service_model(&self, entry: &str, selection: &str) -> Result<bool> {
        let Some(ticket) = entry.strip_prefix(ENTRY_PREFIX) else {
            return Ok(false);
        };
        let budget = self.model_budget(ticket)?;
        let mut current = budget.0.lock();
        let allowance = current
            .as_mut()
            .filter(|a| a.selection == selection && a.remaining > 0)
            .ok_or_else(|| PluginError::Denied("模型或授权次数已变化，请重新确认".into()))?;
        allowance.remaining -= 1;
        Ok(true)
    }

    pub(crate) fn check_invoke_command(
        &self,
        entry: &str,
        command: &str,
        fields: &[String],
    ) -> Result<()> {
        if fields.is_empty() {
            return self.check_invoke_input(entry, command);
        }
        let Some(ticket) = entry.strip_prefix(ENTRY_PREFIX) else {
            return Ok(());
        };
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Metrics {
            command: String,
            fields: Vec<String>,
        }
        let queue = self.registry.invocations.queue.lock();
        let pending = queue
            .iter()
            .find(|p| p.request.ticket == ticket && p.active() && p.lease.is_some())
            .ok_or(PluginError::Conflict)?;
        let approved: Metrics = workflow::object(&pending.request.input)?;
        if approved.command != command || approved.fields != fields {
            return Err(PluginError::Conflict);
        }
        Ok(())
    }

    /// 共享按钮原有的宿主操作。主动调用还须核对模块在申请时给出的原文。
    pub(crate) fn check_invoke_input(&self, entry: &str, input: &str) -> Result<()> {
        let Some(ticket) = entry.strip_prefix(ENTRY_PREFIX) else {
            return Ok(());
        };
        if self.registry.invocations.queue.lock().iter().any(|p| {
            p.request.ticket == ticket
                && p.active()
                && p.request.input == input
                && p.lease.is_some()
        }) {
            Ok(())
        } else {
            Err(PluginError::Conflict)
        }
    }
}
