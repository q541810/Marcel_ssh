//! 服务调用和模型请求各占一份实例。一次调用的多步往返、流式事件共享状态，
//! 完成后不进入手动缓存，也不会交给另一次请求或重试。
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::dispatch::Dispatch;
use super::execution::{Idle, Pool, Slot, Target, Ticket};
use super::extensions::Authority;
use super::manager::{blocking, enabled};
use super::registry::Registry;
use super::runtime::{Guest, Program};
use super::workflow::{Entry, Workflow};
use super::{
    AccountCredential, Installed, ModelProvider, PluginError, PluginManager, Result,
    MAX_BUFFER_BYTES,
};

// 按字段顺序先销毁实例，再归还名额。等待网络时保留状态和内存预算，
// 不持有数据库锁、手动试运行的串行锁或阻塞线程。
struct Instance {
    guest: Guest,
    slot: Slot,
}

pub(crate) struct ModelSession {
    revision: String,
    provider: ModelProvider,
    guest: GuestSession,
    authority: Authority,
}

pub(super) struct GuestSession {
    cancel: watch::Receiver<bool>,
    active: Option<(Ticket, Box<Instance>)>,
    workflow: Option<Arc<Workflow>>,
}

pub(super) struct Paused {
    ticket: Ticket,
    extension: bool,
}

impl PluginManager {
    /// 仅确认用户即将选择的模型插件，不扫描其他包或探测密钥链。
    pub(crate) async fn model_identity(&self, id: &str) -> Result<(String, String)> {
        let id = id.to_owned();
        let db = self.registry.clone();
        let item = blocking(move || db.current(&id))
            .await?
            .filter(|item| {
                item.enabled
                    && !item.needs_regrant
                    && item.problem.is_none()
                    && item.manifest.model_provider.is_some()
                    && item.grants.iter().any(|g| g == super::MODEL_PROVIDER)
            })
            .ok_or_else(|| PluginError::Denied("本机模型插件不可用，请检查安装和授权".into()))?;
        Ok((item.revision, item.manifest.name))
    }

    pub(crate) async fn start_model(
        &self,
        id: &str,
        expected_revision: Option<&str>,
    ) -> Result<ModelSession> {
        let revision = match expected_revision {
            Some(revision) => revision.to_owned(),
            None => {
                let db = self.registry.clone();
                let id = id.to_owned();
                blocking(move || db.current(&id))
                    .await?
                    .ok_or_else(|| {
                        PluginError::Denied("本机未安装此模型插件，请先在「本机插件」中导入".into())
                    })?
                    .revision
            }
        };
        self.start_model_at(id, &revision, Uuid::new_v4().to_string())
            .await
    }

    /// 模型选择器传入看到的修订和可取消的操作编号。登记后再等数据库和名额，
    /// 确保关闭弹层可以叫停排队与服务往返，不能把旧选择交给新包。
    pub(crate) async fn start_model_at(
        &self,
        id: &str,
        revision: &str,
        request_id: String,
    ) -> Result<ModelSession> {
        let key = Target {
            id: id.into(),
            revision: revision.into(),
        };
        let ticket = self.execution.start(request_id, Some(key.clone()))?;
        let db = self.registry.clone();
        let current = ticket.wait(blocking(move || enabled(&db, &key))).await?;
        let provider = current
            .manifest
            .model_provider
            .clone()
            .ok_or_else(|| PluginError::Denied("此插件未提供模型服务".into()))?;

        let revision = current.revision.clone();
        let plan = Dispatch::plan(self, &current, &ticket).await?;
        let authority = Authority {
            registry: self.registry.clone(),
            target: (&current).into(),
            kind: None,
            chain: plan.0.as_ref().map(|d| d.chain.clone()),
            memory: None,
        };
        // 不指定缓存目标，防止取走同一插件的手动试运行实例。
        let guest = GuestSession::prepared(self, current, ticket, false, plan).await?;
        Ok(ModelSession {
            revision,
            provider,
            guest,
            authority,
        })
    }
}

impl GuestSession {
    pub(super) async fn prepared(
        host: &PluginManager,
        current: Installed,
        ticket: Ticket,
        extension: bool,
        (dispatch, count): (Option<Arc<Dispatch>>, usize),
    ) -> Result<Self> {
        let key = extension.then(|| Target {
            id: current.manifest.id.clone(),
            revision: current.revision.clone(),
        });
        let slot = ticket
            .wait(host.execution.reserve_group(key.as_ref(), extension, count))
            .await?;
        Self::load(host.registry.clone(), current, ticket, slot, dispatch).await
    }

    pub(super) async fn load(
        db: Arc<Registry>,
        current: Installed,
        ticket: Ticket,
        mut slot: Slot,
        dispatch: Option<Arc<Dispatch>>,
    ) -> Result<Self> {
        let cancelled = ticket.cancel_probe();
        let (instance, workflow) = ticket
            .wait(blocking(move || {
                if cancelled() {
                    return Err(PluginError::Cancelled);
                }
                let guest = if let Some(Idle::Program(program)) = &slot.cached {
                    if program.manifest != current.manifest || program.digest != current.digest {
                        return Err(PluginError::Conflict);
                    }
                    db.recheck_package(&current)?;
                    program.instantiate(&current.grants, &cancelled)?
                } else {
                    let pkg = db.package(&current.manifest.id, &current.revision, false)?;
                    if pkg.manifest != current.manifest || pkg.digest != current.digest {
                        return Err(PluginError::Conflict);
                    }
                    if slot.extension {
                        if cancelled() {
                            return Err(PluginError::Cancelled);
                        }
                        let program = Box::new(Program::compile(pkg)?);
                        let guest = program.instantiate(&current.grants, &cancelled)?;
                        slot.cached = Some(Idle::Program(program));
                        guest
                    } else {
                        Guest::load(&pkg.wasm, &pkg.manifest, &current.grants, &cancelled)?
                    }
                };
                let workflow = if current.manifest.services.is_some() {
                    let mut workflow = Workflow::new(db, &current)?;
                    workflow.dispatch = dispatch;
                    Some(Arc::new(workflow))
                } else {
                    None
                };
                Ok((Box::new(Instance { guest, slot }), workflow))
            }))
            .await?;
        ticket.check()?;
        Ok(Self {
            cancel: ticket.receiver(),
            active: Some((ticket, instance)),
            workflow,
        })
    }

    pub(super) fn pool(&mut self) -> Result<Pool> {
        self.active
            .as_mut()
            .ok_or(PluginError::Cancelled)?
            .1
            .slot
            .pool()
    }

    /// 仅由调用方显式选择。原有实例（含可变全局、栈与内存）在此销毁。
    pub(super) fn pause(&mut self) -> Result<Paused> {
        let (ticket, instance) = self.active.take().ok_or(PluginError::Cancelled)?;
        Ok(Paused {
            ticket,
            extension: instance.slot.extension,
        })
    }

    /// 新实例只能重新加载原修订，不把实例内存序列化或调换到磁盘。
    pub(super) async fn resume(
        &mut self,
        host: &PluginManager,
        pool: &Pool,
        target: &Target,
        paused: Paused,
    ) -> Result<()> {
        let Paused { ticket, extension } = paused;
        let key = target.clone();
        let registry = host.registry.clone();
        let current = ticket
            .wait(blocking(move || enabled(&registry, &key)))
            .await?;
        let slot = host
            .execution
            .borrow_slot(pool, extension.then_some(target), extension)?;
        let dispatch = self.workflow.as_ref().and_then(|w| w.dispatch.clone());
        let restored = Self::load(host.registry.clone(), current, ticket, slot, dispatch).await?;
        self.active = restored.active;
        Ok(())
    }

    pub(super) fn cancel_receiver(&self) -> watch::Receiver<bool> {
        self.cancel.clone()
    }

    pub(super) async fn extension(
        mut self,
        op: u32,
        input: &str,
        mut io: super::extensions::ExtensionIo,
    ) -> Result<super::extensions::ExtensionOutput> {
        let workflow = self.workflow.clone().ok_or(PluginError::Conflict)?;
        let mut cancel = self.cancel_receiver();
        let output = tokio::select! {
            biased;
            _ = cancel.changed() => return Err(PluginError::Cancelled),
            result = workflow.run(&mut self, op, input, Entry::Extension, Some(&mut io)) => result?,
        };
        let nested = workflow.dispatch.as_ref().is_some_and(|d| d.nested());
        let result = io.finish(&Zeroizing::new(output), nested)?;
        let (mut ticket, instance) = self.active.take().ok_or(PluginError::Cancelled)?;
        let Instance { guest, mut slot } = *instance;
        // 先销毁所有可变状态，再交回程序和名额。旧修订即使此刻撤销也不能重新入池。
        drop(guest);
        let Some(value @ Idle::Program(_)) = slot.cached.take() else {
            return Err(PluginError::Conflict);
        };
        ticket.complete(slot, value)?;
        Ok(result)
    }

    pub(super) async fn manual(mut self, op: u32, input: &str) -> Result<(String, usize)> {
        let output = self.execute(op, input, Entry::Manual).await?;
        let (mut ticket, instance) = self.active.take().ok_or(PluginError::Cancelled)?;
        ticket.before_commit()?;
        Ok((output, instance.guest.memory_bytes()))
    }

    async fn execute(&mut self, op: u32, input: &str, entry: Entry) -> Result<String> {
        let Some(workflow) = self.workflow.clone() else {
            return self.call(op, input).await;
        };
        let mut cancel = self.cancel_receiver();
        let result = tokio::select! {
            biased;
            _ = cancel.changed() => Err(PluginError::Cancelled),
            result = workflow.execute(self, op, input, entry) => result,
        };
        if result.is_err() {
            self.active.take();
        } else if let Some((_, instance)) = &mut self.active {
            instance.slot.release_spare();
        }
        result
    }
}

impl ModelSession {
    /// 同一进程的撤销由票据立即通知。共用插件库的另一个进程可能在
    /// 等待鉴权、网络或 SSE 时撤权，发包和交付终态前必须另行查库。
    pub(crate) async fn verify_revision(&mut self) -> Result<()> {
        self.authority.verify().await?;
        super::workflow::active(&self.guest.cancel)
    }

    /// 网络长时间无数据也能及时停止，同时避免每个 token 都查一次 SQLite。
    pub(crate) fn watch_revision(
        &self,
    ) -> impl std::future::Future<Output = PluginError> + Send + 'static {
        let authority = self.authority.clone();
        async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if let Err(error) = authority.verify().await {
                    return error;
                }
            }
        }
    }

    pub(crate) fn revision(&self) -> &str {
        &self.revision
    }

    pub(crate) fn provider(&self) -> &ModelProvider {
        &self.provider
    }

    pub(crate) fn cancel_receiver(&self) -> watch::Receiver<bool> {
        self.guest.cancel_receiver()
    }

    pub(crate) async fn credential(&mut self) -> Result<AccountCredential> {
        let workflow = self.guest.workflow.as_ref().ok_or(PluginError::Conflict)?;
        workflow.credential().await
    }

    pub(crate) async fn rejected(&mut self, access: &str) -> Result<()> {
        let workflow = self.guest.workflow.as_ref().ok_or(PluginError::Conflict)?;
        workflow.rejected(access).await
    }

    pub(crate) async fn models(&mut self) -> Result<String> {
        self.guest
            .execute(self.provider.models_op, "{}", Entry::Model)
            .await
    }

    pub(crate) async fn request(&mut self, input: &str) -> Result<String> {
        self.guest
            .execute(self.provider.request_op, input, Entry::Model)
            .await
    }

    pub(crate) async fn event(&mut self, input: &str) -> Result<String> {
        self.guest.call(self.provider.event_op, input).await
    }
}

impl GuestSession {
    pub(super) async fn call(&mut self, op: u32, input: &str) -> Result<String> {
        // 异步端保留撤销凭据，阻塞端带走实例及其名额。中途取消、报错或
        // 直接丢弃这个 Future 都会关闭凭据，后台分段检查并释放实例。
        let (ticket, mut instance) = self.active.take().ok_or(PluginError::Cancelled)?;
        ticket.check()?;
        if input.len() > MAX_BUFFER_BYTES {
            return Err(PluginError::Limit("输入超过插件接口的最大缓冲区".into()));
        }
        let input = Zeroizing::new(input.to_owned());
        let cancelled = ticket.cancel_probe();
        let (instance, output) = ticket
            .wait(blocking(move || {
                let output = instance.guest.call(op, &input, &cancelled)?;
                Ok((instance, output))
            }))
            .await?;
        ticket.check()?;
        self.active = Some((ticket, instance));
        Ok(output)
    }
}
