//! 按需资源的审批与撤权。执行方提供规范目标、持有许可并在使用与交付前复核；
//! 这里不接收请求内容，也不负责发包。动态授权只存在于本进程的插件库中。
use std::{
    collections::BTreeMap,
    sync::{Arc, Weak},
    time::Duration,
};

use parking_lot::Mutex;
use serde::Serialize;
use tokio::sync::{oneshot, watch};
use uuid::Uuid;

use super::{
    extensions::Authority, manager::blocking, package, registry, workflow, Installed, PluginError,
    PluginManager, Result,
};

#[cfg(test)]
mod tests;

const APPROVAL_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceRequest {
    pub ticket: String,
    pub plugin_id: String,
    pub plugin_name: String,
    pub revision: String,
    pub origin: String,
    pub method: String,
}

#[derive(Clone, Serialize)]
pub struct ResourceGrant {
    pub token: String,
    pub origin: String,
    pub method: String,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Owner {
    id: String,
    revision: String,
    account: Option<String>,
}

impl Owner {
    fn from_plugin(item: &Installed) -> Result<Self> {
        if !item.services_available()
            || !item.grants.iter().any(|p| p == package::NETWORK_REQUEST)
            || !item
                .manifest
                .services
                .as_ref()
                .is_some_and(|s| s.requests_network())
        {
            return Err(PluginError::Denied("插件没有申请网络资源的权限".into()));
        }
        Ok(Self {
            id: item.manifest.id.clone(),
            revision: item.revision.clone(),
            account: item
                .services
                .as_ref()
                .and_then(|s| s.active_account.clone()),
        })
    }

    // 同一快照内校验调用链和账号，避免另一进程恰好在两次查询间切换账号。
    async fn checked(
        authority: &Arc<Authority>,
        id: &str,
        revision: &str,
    ) -> Result<(Self, String)> {
        let authority = authority.clone();
        let id = id.to_owned();
        let revision = revision.to_owned();
        blocking(move || {
            authority.registry.with_db(|db| {
                let tx = db.transaction()?;
                authority.check(&tx)?;
                // 根票据保留用户选择、任务和整条调用链。真正使用网络的接收方另按
                // 自己的修订、账号和授权申请，不继承发起方的许可。
                if (authority.target.id != id || authority.target.revision != revision)
                    && !authority
                        .chain
                        .as_ref()
                        .is_some_and(|chain| chain.includes_receiver(&id, &revision))
                {
                    return Err(PluginError::Conflict);
                }
                let item = registry::active_services(&tx, &id, &revision)?;
                let owner = Self::from_plugin(&item)?;
                tx.commit()?;
                Ok((owner, item.manifest.name))
            })
        })
        .await
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Scope {
    owner: Owner,
    origin: String,
    method: String,
}

/// 单次许可只随此次调用存活；会话许可另绑定授权本身，而非可重新批准的范围。
#[derive(Clone)]
pub(super) struct Permit {
    authority: Arc<Authority>,
    cancel: watch::Receiver<bool>,
    scope: Scope,
    token: Option<String>,
}

impl Permit {
    pub(super) async fn verify(&self) -> Result<()> {
        workflow::active(&self.cancel)?;
        // 安装、重新授权和账号变更都会换修订，即使切回原账号也不能复活。
        self.authority.verify().await?;
        self.check_local()
    }

    pub(super) fn check_local(&self) -> Result<()> {
        workflow::active(&self.cancel)?;
        let state = self.authority.registry.resources.state.lock();
        if state.closed {
            return Err(PluginError::Cancelled);
        }
        if let Some(token) = &self.token {
            if state.grants.get(&self.scope) != Some(token) {
                return Err(PluginError::Denied("此项资源授权已撤销".into()));
            }
        }
        Ok(())
    }
}

struct Pending {
    request: ResourceRequest,
    scope: Scope,
    // Registry 持有队列，只有真正等待的任务才能延长授权链的生命。
    authority: Weak<Authority>,
    cancel: watch::Receiver<bool>,
    deadline: tokio::time::Instant,
    reply: oneshot::Sender<Result<Option<String>>>,
}

impl Pending {
    fn active(&self) -> bool {
        tokio::time::Instant::now() < self.deadline
            && !self.reply.is_closed()
            && workflow::active(&self.cancel).is_ok()
    }
}

type Notify = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct State {
    closed: bool,
    notify: Option<Notify>,
    queue: Vec<Pending>,
    grants: BTreeMap<Scope, String>,
}

#[derive(Default)]
pub(super) struct Resources {
    state: Mutex<State>,
}

struct Waiting<'a> {
    resources: &'a Resources,
    ticket: String,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.resources.take(&self.ticket);
    }
}

impl Resources {
    pub(super) fn close(&self) {
        let mut state = self.state.lock();
        state.closed = true;
        state.notify = None;
        state.queue.clear();
        state.grants.clear();
    }

    pub(super) fn invalidate(&self, id: &str, revision: &str) {
        let notify = {
            let mut state = self.state.lock();
            let before = state.queue.len() + state.grants.len();
            state.queue.retain(|entry| {
                entry.scope.owner.id != id || entry.scope.owner.revision != revision
            });
            state
                .grants
                .retain(|scope, _| scope.owner.id != id || scope.owner.revision != revision);
            if before == state.queue.len() + state.grants.len() {
                return;
            }
            state.notify.clone()
        };
        if let Some(notify) = notify {
            notify();
        }
    }

    fn take(&self, ticket: &str) -> Option<Pending> {
        let (pending, notify) = {
            let mut state = self.state.lock();
            let index = state
                .queue
                .iter()
                .position(|p| p.request.ticket == ticket)?;
            (state.queue.remove(index), state.notify.clone())
        };
        if let Some(notify) = notify {
            notify();
        }
        Some(pending)
    }

    async fn permission(
        &self,
        authority: &Arc<Authority>,
        scope: &Scope,
        name: String,
        cancel: &watch::Receiver<bool>,
    ) -> Result<Option<String>> {
        let mut cancelled = cancel.clone();
        let ticket = Uuid::new_v4().to_string();
        let (reply, mut result) = oneshot::channel();
        let deadline = tokio::time::Instant::now() + APPROVAL_TIMEOUT;
        let notify = {
            let mut state = self.state.lock();
            workflow::active(cancel)?;
            if state.closed {
                return Err(PluginError::Cancelled);
            }
            if let Some(token) = state.grants.get(scope) {
                return Ok(Some(token.clone()));
            }
            let notify = state
                .notify
                .clone()
                .ok_or_else(|| PluginError::Denied("请在 Marcel 中确认插件的资源申请".into()))?;
            state.queue.push(Pending {
                request: ResourceRequest {
                    ticket: ticket.clone(),
                    plugin_id: scope.owner.id.clone(),
                    plugin_name: name,
                    revision: scope.owner.revision.clone(),
                    origin: scope.origin.clone(),
                    method: scope.method.clone(),
                },
                scope: scope.clone(),
                authority: Arc::downgrade(authority),
                cancel: cancel.clone(),
                deadline,
                reply,
            });
            notify
        };
        let _waiting = Waiting {
            resources: self,
            ticket,
        };
        notify();
        // 另一进程修改权限时，本进程收不到票据取消信号，主动收回仍在显示的申请。
        let invalidated = async {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                if let Err(error) = authority.verify().await {
                    break error;
                }
            }
        };
        tokio::select! {
            biased;
            _ = cancelled.wait_for(|value| *value) => Err(PluginError::Cancelled),
            _ = tokio::time::sleep_until(deadline) => Err(PluginError::Cancelled),
            error = invalidated => Err(error),
            answer = &mut result => answer.map_err(|_| PluginError::Cancelled)?,
        }
    }
}

pub(in crate::plugins) async fn authorize(
    authority: &Authority,
    origin: &str,
    method: &str,
    cancel: &watch::Receiver<bool>,
) -> Result<Permit> {
    authorize_for(
        authority,
        &(&authority.target).into(),
        origin,
        method,
        cancel,
    )
    .await
}

pub(in crate::plugins) async fn authorize_for(
    authority: &Authority,
    target: &super::execution::Target,
    origin: &str,
    method: &str,
    cancel: &watch::Receiver<bool>,
) -> Result<Permit> {
    workflow::active(cancel)?;
    // 即使未来的执行方误传完整 URL，也不能把路径、凭据或查询送到审批界面。
    if !package::valid_model_endpoint(origin)
        || !url::Url::parse(origin).is_ok_and(|url| url.origin().ascii_serialization() == origin)
        || method.is_empty()
        || !method.bytes().all(|b| b.is_ascii_uppercase())
    {
        return Err(PluginError::Invalid("网络申请需要规范的来源与方法".into()));
    }
    let authority = Arc::new(authority.clone());
    let (owner, name) = Owner::checked(&authority, &target.id, &target.revision).await?;
    let scope = Scope {
        owner,
        origin: origin.into(),
        method: method.into(),
    };
    let token = authority
        .registry
        .resources
        .permission(&authority, &scope, name, cancel)
        .await?;
    let permit = Permit {
        authority,
        cancel: cancel.clone(),
        scope,
        token,
    };
    permit.verify().await?;
    Ok(permit)
}

impl PluginManager {
    pub(crate) fn observe_resources(&self, notify: impl Fn() + Send + Sync + 'static) {
        let mut state = self.registry.resources.state.lock();
        if !state.closed {
            state.notify = Some(Arc::new(notify));
        }
    }

    pub fn resource_requests(&self) -> Vec<ResourceRequest> {
        self.registry
            .resources
            .state
            .lock()
            .queue
            .iter()
            .filter(|p| p.active())
            .map(|p| p.request.clone())
            .collect()
    }

    pub async fn resource_reply(&self, ticket: &str, decision: &str) -> Result<()> {
        if !matches!(decision, "deny" | "once" | "session") {
            return Err(PluginError::Invalid("请选择拒绝、仅本次或本次会话".into()));
        }
        let resources = &self.registry.resources;
        // 先取走再复核。重复点击不能批准第二次；回执被丢弃时直接关闭等待端。
        let pending = resources.take(ticket).ok_or(PluginError::Cancelled)?;
        if !pending.active() {
            return Err(PluginError::Cancelled);
        }
        if decision == "deny" {
            return pending
                .reply
                .send(Err(PluginError::Denied("用户拒绝了本次资源申请".into())))
                .map_err(|_| PluginError::Cancelled);
        }
        let authority = pending.authority.upgrade().ok_or(PluginError::Cancelled)?;
        let expected = &pending.scope.owner;
        let (owner, _) = Owner::checked(&authority, &expected.id, &expected.revision).await?;
        if owner != pending.scope.owner {
            return Err(PluginError::Conflict);
        }
        let notify = {
            let mut state = resources.state.lock();
            if state.closed || !pending.active() {
                return Err(PluginError::Cancelled);
            }
            if decision == "once" {
                return pending
                    .reply
                    .send(Ok(None))
                    .map_err(|_| PluginError::Cancelled);
            }
            // 同一范围并行获批时沿用已有身份；发送失败不能遗留无人领取的授权。
            let token = state
                .grants
                .get(&pending.scope)
                .cloned()
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            pending
                .reply
                .send(Ok(Some(token.clone())))
                .map_err(|_| PluginError::Cancelled)?;
            state.grants.insert(pending.scope, token);
            state.notify.clone()
        };
        if let Some(notify) = notify {
            notify();
        }
        Ok(())
    }

    pub fn resource_grants(&self, id: &str, revision: &str) -> Result<Vec<ResourceGrant>> {
        let Some(item) = self
            .registry
            .current(id)?
            .filter(|p| p.revision == revision)
        else {
            // 另一进程的换包不会触发本进程回调。只清理已确认失效的精确修订，
            // 不能按插件 ID 一并撤回刚刚获准的新版本。
            self.registry.resources.invalidate(id, revision);
            return Err(PluginError::Conflict);
        };
        let owner = Owner::from_plugin(&item)?;
        let state = self.registry.resources.state.lock();
        Ok(state
            .grants
            .iter()
            .filter(|(scope, _)| scope.owner == owner)
            .map(|(scope, token)| ResourceGrant {
                token: token.clone(),
                origin: scope.origin.clone(),
                method: scope.method.clone(),
            })
            .collect())
    }

    pub fn resource_revoke(&self, id: &str, revision: &str, token: &str) -> Result<()> {
        let notify = {
            let mut state = self.registry.resources.state.lock();
            let before = state.grants.len();
            state.grants.retain(|scope, key| {
                scope.owner.id != id || scope.owner.revision != revision || key != token
            });
            if before == state.grants.len() {
                return Err(PluginError::Conflict);
            }
            state.notify.clone()
        };
        if let Some(notify) = notify {
            notify();
        }
        Ok(())
    }
}
