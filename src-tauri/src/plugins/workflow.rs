//! 每次操作绑定修订、身份和授权。跨插件调用与主动服务申请走同一执行预算，
//! 由用户选择宿主目标；流式读取另按整个会话的时间和字节记账。
mod http;
pub(in crate::plugins) mod network;
mod stream;
mod tool;
pub(super) use tool::ToolSession;
#[cfg(test)]
pub(super) mod tests;

pub(crate) use http::plugin_http_client;
pub(super) use http::RequestMode;
pub(super) use stream::ManagedStream;

use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{value::RawValue, Map, Value};
use tokio::sync::watch;
use zeroize::Zeroizing;

use super::dispatch::{Delivery, Dispatch};
use super::execution::Target;
use super::extensions::{Authority, ExtensionIo};
use super::manager::blocking;
use super::model::{GuestCall, GuestSession};
use super::registry::Registry;
use super::storage::Storage;
use super::{
    AccountCredential, Installed, ModelAuth, PluginError, Result, Services, ACCOUNT_USE,
    CATALOG_PUBLISH, STORAGE_LOCAL,
};

// 限制一次调用能触发的外部操作次数。第 32 次回调后仍允许交回最终结果。
pub(super) const MAX_OPERATIONS: usize = 32;

/// 手动和模型入口也会携带互调授权上下文。不能仅凭有上下文就允许扩展步骤。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Entry {
    Manual,
    Model,
    Extension,
}

pub(super) struct Workflow {
    pub(super) dispatch: Option<Arc<Dispatch>>,
    registry: Arc<Registry>,
    target: Target,
    plugin_name: String,
    services: Services,
    grants: Vec<String>,
    settings: Map<String, Value>,
    active_account: Option<String>,
    needs_login: bool,
    model_request: Option<(u32, ModelAuth)>,
    capacity: usize,
}

/// 清单预检、设置保存和实际调用都按同一份封装计算所需缓冲区。模型输入直接
/// 借用已有 JSON 文本，避免先展开整个对话，也保留工具参数中的大整数精度。
pub(super) fn initial_input(
    settings: &Map<String, Value>,
    account_id: Option<&str>,
    grants: &[String],
    input: impl Serialize,
    available: Option<&[String]>,
) -> Result<String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Input<'a, T> {
        input: T,
        settings: &'a Map<String, Value>,
        account_id: Option<&'a str>,
        grants: &'a [String],
        #[serde(skip_serializing_if = "Option::is_none")]
        available: Option<&'a [String]>,
    }
    serde_json::to_string(&Input {
        input,
        settings,
        account_id,
        grants,
        available,
    })
    .map_err(|_| PluginError::Runtime("无法准备插件输入".into()))
}

// 外部标记枚举要求恰好一个操作，包括重复的同名字段也不能被静默覆盖。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Step<'a> {
    Host(#[serde(borrow)] &'a RawValue),
    Tool(#[serde(borrow)] &'a RawValue),
    Store(#[serde(borrow)] &'a RawValue),
    Catalog(#[serde(borrow)] &'a RawValue),
    Service(#[serde(borrow)] &'a RawValue),
    Stream(#[serde(borrow)] &'a RawValue),
    Result(#[serde(borrow)] &'a RawValue),
    UseOriginalRequest(bool),
    Http(#[serde(borrow)] &'a RawValue),
    Network(#[serde(borrow)] &'a RawValue),
    Credential(#[serde(borrow)] &'a RawValue),
    Modules(#[serde(borrow)] &'a RawValue),
    Wrap(#[serde(borrow)] &'a RawValue),
    Storage(#[serde(borrow)] &'a RawValue),
    Progress(#[serde(borrow)] &'a RawValue),
    Wait(#[serde(borrow)] &'a RawValue),
    File(#[serde(borrow)] &'a RawValue),
    Transfer(#[serde(borrow)] &'a RawValue),
    Call(#[serde(borrow)] &'a RawValue),
    Emit(#[serde(borrow)] &'a RawValue),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Service<'a> {
    Host(#[serde(borrow)] &'a RawValue),
    Capability(#[serde(borrow)] &'a RawValue),
}

impl<'a> Step<'a> {
    fn normalize(self) -> Result<Self> {
        if let Self::Service(raw) = self {
            return Ok(match object::<Service>(raw.get())? {
                Service::Host(inner) => Self::Host(inner),
                Service::Capability(inner) => Self::Call(inner),
            });
        }
        Ok(self)
    }
}

// 字段缺失与显式 null 不等价。例如 GET 不能有 body，POST 可以发送 JSON null。
pub(super) fn present<'de, D, T>(de: D) -> std::result::Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(de).map(Some)
}

pub(super) fn bad_step() -> PluginError {
    PluginError::Runtime("插件服务步骤无效，请检查插件版本和返回格式".into())
}

// serde 也允许按字段顺序传数组，这里所有操作都必须显式命名字段。
pub(super) fn object<'a, T: Deserialize<'a>>(text: &'a str) -> Result<T> {
    if !text.trim_start().starts_with('{') {
        return Err(bad_step());
    }
    serde_json::from_str(text).map_err(|_| bad_step())
}

// 高频读取不必逐片扫描整个 JS 堆。结束读取后立即恢复采样，包含最后一片和错误。
pub(super) fn reading(output: &str) -> bool {
    matches!(object::<Step>(output), Ok(Step::Stream(raw)) if stream::is_read(raw))
}

pub(super) fn active(cancel: &watch::Receiver<bool>) -> Result<()> {
    if *cancel.borrow() || cancel.has_changed().is_err() {
        return Err(PluginError::Cancelled);
    }
    Ok(())
}

impl Workflow {
    /// 仅在管理器核对了包体与清单、登记了撤销票据后构建。后续写入、凭据读取
    /// 都由注册表在各自的事务内再次核对本机修订和所选账号。
    pub(super) fn new(registry: Arc<Registry>, item: &Installed) -> Result<Self> {
        if !item.enabled || item.needs_regrant || item.problem.is_some() {
            return Err(PluginError::Denied("请先启用插件并确认授权".into()));
        }
        item.manifest.check_grants(&item.grants)?;
        let services = item
            .manifest
            .services
            .as_ref()
            .ok_or(PluginError::Conflict)?;
        let state = item.services.as_ref().ok_or(PluginError::Conflict)?;
        let needs_login = match &state.active_account {
            Some(id) if services.accounts.is_some() => {
                state
                    .accounts
                    .iter()
                    .find(|account| account.id == *id)
                    .ok_or(PluginError::Conflict)?
                    .needs_login
            }
            Some(_) => return Err(PluginError::Conflict),
            None => false,
        };
        Ok(Self {
            dispatch: None,
            registry,
            plugin_name: item.manifest.name.clone(),
            target: Target {
                id: item.manifest.id.clone(),
                revision: item.revision.clone(),
            },
            services: services.clone(),
            grants: item.grants.clone(),
            settings: services.resolve_settings(&state.settings)?,
            active_account: state.active_account.clone(),
            needs_login,
            model_request: item
                .manifest
                .model_provider
                .as_ref()
                .map(|model| (model.request_op, model.auth)),
            capacity: item.manifest.buffer_bytes as usize,
        })
    }

    fn require(&self, permission: &str, name: &str) -> Result<()> {
        if !self.grants.iter().any(|grant| grant == permission) {
            return Err(PluginError::Denied(format!(
                "插件尚未获得「{name}」权限，请在「本机插件」中检查授权"
            )));
        }
        Ok(())
    }

    fn account_id(&self) -> Result<&str> {
        self.require(ACCOUNT_USE, "使用账号")?;
        if self.needs_login {
            return Err(PluginError::Denied(
                "插件账号已失效，请在「本机插件」中重新登录或更换账号".into(),
            ));
        }
        self.active_account
            .as_deref()
            .ok_or_else(|| PluginError::Denied("请先在「本机插件」中为此插件添加并选择账号".into()))
    }

    fn model_auth(&self, op: u32) -> Option<ModelAuth> {
        if let Some((request, auth)) = self.model_request {
            if request == op {
                return Some(auth);
            }
        }
        let provider = self
            .services
            .model_providers
            .iter()
            .find(|p| p.request_op == op)?;
        let route = provider.route(&self.services)?;
        Some(if route.use_account {
            ModelAuth::Account
        } else {
            ModelAuth::None
        })
    }

    pub(super) async fn credential(&self) -> Result<AccountCredential> {
        let id = self.account_id()?;
        let spec = self
            .services
            .accounts
            .as_ref()
            .ok_or(PluginError::Conflict)?;
        let secret = self
            .registry
            .account_secret(&self.target.id, &self.target.revision, id)
            .await?;
        Ok(AccountCredential {
            header: spec.header.clone(),
            prefix: spec.prefix.clone(),
            secret,
        })
    }

    pub(super) async fn rejected(&self, access: &str) -> Result<()> {
        let account = self.account_id()?.to_owned();
        let registry = self.registry.clone();
        let target = self.target.clone();
        let access = Zeroizing::new(access.to_owned());
        blocking(move || registry.reject_account(&target.id, &target.revision, &account, &access))
            .await
    }

    fn start(&self, op: u32, input: &str, manual: bool) -> Result<String> {
        // 图片等内容可能远大于插件缓冲区。在解析或复制前就拒绝过大的请求。
        self.check_size(input)?;
        let account = self.active_account.as_deref();
        let available = self.dispatch.as_ref().and_then(|d| d.available.as_deref());
        if manual {
            return initial_input(&self.settings, account, &self.grants, input, available);
        }
        // 发消息前确认身份，避免未登录时插件先取得对话。列模型和手动操作可能
        // 完全离线，等它们实际选择需要账号的路由时再检查。
        if self.model_auth(op) == Some(ModelAuth::Account) {
            self.account_id()?;
        }
        let body: &RawValue = object(input)?;
        initial_input(&self.settings, account, &self.grants, body, available)
    }

    fn check_size(&self, input: &str) -> Result<()> {
        if input.len() > self.capacity {
            return Err(PluginError::Limit("输入超过插件声明的缓冲区容量".into()));
        }
        Ok(())
    }

    pub(super) async fn execute(
        &self,
        guest: &mut GuestSession,
        op: u32,
        input: &str,
        entry: Entry,
    ) -> Result<String> {
        let mut io = self
            .dispatch
            .as_ref()
            .map(|d| {
                let files = entry == Entry::Manual
                    && (!self.services.requires.is_empty() || !self.services.publishes.is_empty());
                d.standalone(&self.grants, files)
            })
            .transpose()?;
        self.run(guest, op, input, entry, io.as_mut()).await
    }

    pub(super) async fn run(
        &self,
        guest: &mut GuestSession,
        op: u32,
        input: &str,
        entry: Entry,
        mut extension: Option<&mut ExtensionIo>,
    ) -> Result<String> {
        let manual = entry == Entry::Manual;
        let cancel = guest.cancel_receiver();
        if let Some(dispatch) = &self.dispatch {
            let io = extension.as_mut().ok_or(PluginError::Conflict)?;
            io.authority.chain = Some(dispatch.chain.clone());
            io.authority.verify().await?;
        }
        // 没有协作依赖的手动操作与模型请求也受安装修订控制。跨窗口改权不会
        // 触发本进程的取消信号，不能让旧实例继续按原地址发送第二次请求。
        let authority = extension
            .as_ref()
            .map(|io| io.authority.clone())
            .unwrap_or_else(|| Authority {
                registry: self.registry.clone(),
                target: super::ExtensionTarget {
                    id: self.target.id.clone(),
                    revision: self.target.revision.clone(),
                    selection: None,
                },
                kind: None,
                chain: None,
                memory: None,
                job_attempt: None,
            });
        if self.dispatch.is_none() {
            authority.verify().await?;
        }
        let mut stream = stream::Session::default();
        let monitor = stream.monitor(self);
        let advance = async {
            let mut next = Zeroizing::new(self.start(op, input, manual)?);
            let mut cookies = http::Cookies::default();
            let budget = super::invocation::ModelBudget::default();
            let mut operations = 0;
            let mut next_call = GuestCall::Workflow;
            loop {
                active(&cancel)?;
                self.check_size(&next)?;
                let output = Zeroizing::new(guest.call(op, &next, next_call).await?);
                drop(next);
                active(&cancel)?;
                let step = object::<Step>(&output)?.normalize()?;
                let read = matches!(&step, Step::Stream(raw) if stream::is_read(raw));
                next_call = if read {
                    GuestCall::StreamRead
                } else {
                    GuestCall::Workflow
                };
                if !matches!(step, Step::Result(_) | Step::UseOriginalRequest(_)) && !read {
                    if operations == MAX_OPERATIONS {
                        break;
                    }
                    operations += 1;
                    if let Some(dispatch) = &self.dispatch {
                        dispatch.chain.charge(1)?;
                    }
                }
                // 存储和目录申请在同一事务内核验调用链与实际插件，HTTP 在发出前再验证。
                if !matches!(step, Step::Storage(_) | Step::Catalog(_)) {
                    authority.verify().await?;
                    active(&cancel)?;
                }
                next = Zeroizing::new(match step {
                    Step::Result(raw) if manual => {
                        return serde_json::from_str(raw.get()).map_err(|_| bad_step())
                    }
                    Step::Result(raw) if raw.get().starts_with('{') => {
                        return Ok(raw.get().to_owned())
                    }
                    // 仅可复用宿主最初生成并在 start 中核验过的聊天请求。不能取当前
                    // 步骤的回包，更不能把账号标识、授权和插件设置发送给模型服务。
                    Step::UseOriginalRequest(true)
                        if entry == Entry::Model && self.model_auth(op).is_some() =>
                    {
                        return Ok(input.to_owned())
                    }
                    Step::Result(_) | Step::UseOriginalRequest(_) => return Err(bad_step()),
                    Step::Service(_) => return Err(bad_step()),
                    Step::Tool(raw) => {
                        let tools = extension
                            .as_ref()
                            .and_then(|io| io.tools.as_ref())
                            .filter(|_| entry == Entry::Extension && self.services.caller(op))
                            .ok_or_else(|| {
                                PluginError::Denied("仅本轮对话的工具可以申请调用其他工具".into())
                            })?;
                        Box::pin(tools.call(self, guest, &authority, raw)).await?
                    }
                    Step::Catalog(raw) => {
                        self.require(CATALOG_PUBLISH, "动态注册能力")?;
                        Box::pin(super::catalog::propose(
                            &authority,
                            &self.target,
                            self.active_account.as_deref(),
                            raw,
                            cancel.clone(),
                        ))
                        .await?;
                        r#"{"catalog":{"pending":true}}"#.to_owned()
                    }
                    Step::Store(raw) => {
                        let reply = Box::pin(super::stores::step(
                            &authority,
                            &self.target,
                            self.dispatch.as_deref(),
                            self.active_account.as_deref(),
                            raw,
                            cancel.clone(),
                        ))
                        .await?;
                        authority.verify().await?;
                        reply
                    }
                    Step::Host(raw) => {
                        let intent: super::invocation::Intent = object(raw.get())?;
                        if extension.as_ref().is_some_and(|io| io.nested_tool)
                            || !self.services.host_operations.contains(&intent.operation)
                        {
                            return Err(PluginError::Denied("本次操作不能申请该宿主服务".into()));
                        }
                        self.require(&format!("invoke:{}", intent.operation), "主动调用宿主服务")?;
                        // 不能让模型适配器、提供方或跨插件回调再入同一宿主任务。
                        let source = if manual {
                            "手动操作"
                        } else if self.services.jobs.iter().any(|j| j.op == op) {
                            "插件长任务"
                        } else if self.services.automations.iter().any(|a| a.op == op) {
                            "本机自动化"
                        } else if self.services.tools.iter().any(|t| t.op == op) {
                            "对话工具"
                        } else {
                            return Err(PluginError::Denied(
                                "仅手动操作、插件工具、本机自动化和长任务可主动申请宿主服务".into(),
                            ));
                        };
                        let caller = super::invocation::Caller {
                            name: &self.plugin_name,
                            source,
                            context: extension
                                .as_ref()
                                .and_then(|io| io.invocation_conversation.clone()),
                            pool: guest.pool()?,
                        };
                        Box::pin(
                            self.registry
                                .invocations
                                .submit(&authority, caller, intent, &budget, &cancel),
                        )
                        .await?
                    }
                    Step::Stream(raw) => {
                        let reply = Box::pin(stream.step(self, raw, &cancel, &authority)).await?;
                        authority.verify().await?;
                        reply
                    }
                    Step::Modules(raw) => {
                        #[derive(Deserialize)]
                        #[serde(deny_unknown_fields)]
                        struct Query {}
                        object::<Query>(raw.get())?;
                        let reply = if let Some(dispatch) = &self.dispatch {
                            dispatch.store_snapshot().modules(
                                &self.target.id,
                                &self.target.revision,
                                &dispatch.chain,
                            )?
                        } else {
                            r#"{"modules":{"services":{},"events":{}}}"#.to_owned()
                        };
                        authority.verify().await?;
                        reply
                    }
                    Step::Credential(raw) => {
                        if !self.services.resources.iter().any(|r| r == "credentials") {
                            return Err(PluginError::Denied("插件未声明本机凭据资源".into()));
                        }
                        self.require(super::package::CREDENTIALS_LOCAL, "使用本机凭据")?;
                        let (reply, delivery) = Box::pin(super::credentials_local::execute(
                            self.registry.clone(),
                            self.target.clone(),
                            authority.clone(),
                            raw.get(),
                            self.capacity,
                            cancel.clone(),
                        ))
                        .await?;
                        next_call = GuestCall::Credential(delivery);
                        reply
                    }
                    Step::Network(raw) => {
                        let step = object::<network::Network>(raw.get())?;
                        Box::pin(self.network(guest, step, &cancel, &authority)).await?
                    }
                    Step::Http(raw) => {
                        let reply = self
                            .http_with_cookies(
                                object(raw.get())?,
                                &cancel,
                                Some(&authority),
                                &mut cookies,
                            )
                            .await?;
                        authority.verify().await?;
                        reply
                    }
                    Step::Storage(raw) => {
                        self.storage(object(raw.get())?, cancel.clone(), Some(authority.clone()))
                            .await?
                    }
                    Step::Wrap(raw) => {
                        self.dispatch
                            .as_ref()
                            .ok_or_else(bad_step)?
                            .wrap(
                                guest,
                                extension.as_mut().ok_or_else(bad_step)?,
                                &self.services,
                                object(raw.get())?,
                            )
                            .await?
                    }
                    Step::Call(raw) | Step::Emit(raw) => {
                        let delivery = if matches!(step, Step::Call(_)) {
                            Delivery::Call(raw)
                        } else {
                            Delivery::Emit(raw)
                        };
                        self.dispatch
                            .as_ref()
                            .ok_or_else(bad_step)?
                            .send(
                                guest,
                                extension.as_mut().ok_or_else(bad_step)?,
                                &self.services,
                                delivery,
                            )
                            .await?
                    }
                    Step::Progress(raw) if entry == Entry::Extension => {
                        extension.as_ref().ok_or_else(bad_step)?.progress(raw)?
                    }
                    Step::Wait(raw) if entry == Entry::Extension => ExtensionIo::wait(raw).await?,
                    Step::Wait(_) | Step::Progress(_) => return Err(bad_step()),
                    Step::File(raw) => {
                        extension
                            .as_mut()
                            .ok_or_else(bad_step)?
                            .media()?
                            .file(raw)
                            .await?
                    }
                    Step::Transfer(raw) => {
                        extension
                            .as_mut()
                            .ok_or_else(bad_step)?
                            .media()?
                            .transfer(self, raw, &cancel, Some(&authority))
                            .await?
                    }
                });
            }
            Err(PluginError::Limit(
                "插件连续请求的服务步骤过多，已停止本次操作".into(),
            ))
        };
        tokio::pin!(advance);
        let Some(state) = monitor else {
            return advance.await;
        };
        // 守护连接的整个存续期，包括模块转去执行其他宿主步骤的时间。失效时
        // 丢弃 advance，沿用各步骤已有的取消与审批回收，不投递过期的结果。
        tokio::select! {
            biased;
            error = Box::pin(stream::guard(state, &authority, &cancel)) => Err(error),
            result = advance => result,
        }
    }

    async fn storage(
        &self,
        step: Storage,
        cancel: watch::Receiver<bool>,
        authority: Option<Authority>,
    ) -> Result<String> {
        self.require(STORAGE_LOCAL, "本机存储")?;
        let registry = self.registry.clone();
        let target = self.target.clone();
        let account = self.active_account.clone();
        blocking(move || {
            registry.storage(
                &target,
                account.as_deref(),
                step,
                authority.as_ref(),
                &|| active(&cancel).is_err(),
            )
        })
        .await
    }
}
