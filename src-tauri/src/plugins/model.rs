//! 服务调用和模型请求各占一份实例。一次调用的多步往返、流式事件共享状态，
//! 完成后不进入手动缓存，也不会交给另一次请求或重试。
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::diagnostics::{Kind, Outcome, Peak, Trace};
use super::dispatch::Dispatch;
use super::execution::{Idle, Pool, Reservation, Slot, Target, Ticket};
use super::extensions::Authority;
use super::manager::{blocking, enabled};
use super::registry::Registry;
use super::resources::Permit;
use super::runtime::{Guest, Program};
use super::workflow::{network, object, Entry, Workflow};
use super::{
    AccountCredential, Installed, ModelProvider, PluginError, PluginManager, Result,
    MAX_BUFFER_BYTES,
};

// 按字段顺序先销毁实例，再归还名额。等待网络时保留状态和内存预算，
// 不持有数据库锁、手动试运行的串行锁或阻塞线程。
struct Instance {
    guest: Guest,
    slot: Slot,
    memory_bytes: usize,
    next_js_sample: Option<Instant>,
}

pub(super) enum GuestCall {
    Workflow,
    Credential(Box<super::credentials_local::Delivery>),
    StreamRead,
    Direct,
    ModelEvent,
}

impl Instance {
    fn sample_due(&mut self, entry: &GuestCall) -> bool {
        // QuickJS 计算内存时遍历堆对象。流式模型只在首帧和之后每秒采样，
        // 避免手机逐个 token 扫描整个堆。WASM 的线性内存大小可以直接读取。
        if let (GuestCall::ModelEvent | GuestCall::StreamRead, Some(due)) =
            (entry, self.next_js_sample.as_mut())
        {
            let now = Instant::now();
            if now < *due {
                return false;
            }
            *due = now + Duration::from_secs(1);
        }
        true
    }
}

pub(crate) struct ModelSession {
    revision: String,
    provider: ModelProvider,
    route: ModelRoute,
    guest: GuestSession,
    authority: Authority,
    trace: Trace,
}

// 只按清单选通道，不能从空地址或返回正文猜测。撤权监视早于请求转换启动，
// 发包取得的许可必须对同一次尝试已经启动的监视器可见，且不能中途更换。
#[derive(Clone)]
enum ModelRoute {
    Fixed,
    Network(Arc<OnceLock<Permit>>),
}

impl ModelRoute {
    async fn verify(&self, authority: &Authority) -> Result<()> {
        if let Self::Network(slot) = self {
            if let Some(permit) = slot.get() {
                return permit.verify().await;
            }
        }
        authority.verify().await
    }
}

fn network_request(output: &str) -> Result<network::Network> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        network: network::Network,
    }
    // Network 自行核对内层对象，不先转 Value 覆盖重复键或改写数字。
    Ok(object::<Request>(output)?.network)
}

pub(super) struct GuestSession {
    cancel: watch::Receiver<bool>,
    active: Option<(Ticket, Box<Instance>)>,
    workflow: Option<Arc<Workflow>>,
    peak: Peak,
}

pub(super) struct Paused {
    ticket: Ticket,
    extension: bool,
}

/// 旧客户端要求完整路径是单个插件标识，否则连其他设置也无法同步。
/// 长度以 ASCII 字节计，允许插件与供应商名称都含分隔符，不允许多层编码。
pub(crate) fn model_channel_parts(id: &str) -> Option<(&str, Option<&str>)> {
    use super::package::PROVIDER_CHANNEL_PREFIX as PREFIX;
    if !super::valid_plugin_id(id) {
        return None;
    }
    let Some(encoded) = id.strip_prefix(PREFIX) else {
        return Some((id, None));
    };
    let (length, ids) = encoded.split_once('-')?;
    if length.starts_with('0') || !length.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (plugin, tail) = ids.split_at_checked(length.parse().ok()?)?;
    let variant = tail.strip_prefix('-')?;
    let valid = |s: &str| super::valid_plugin_id(s) && !s.starts_with(PREFIX);
    (valid(plugin) && valid(variant)).then_some((plugin, Some(variant)))
}

/// 2.5 及更早版本没有保留该前缀。如设备确实有同名旧包，不能把旧渠道交给新接收方。
fn check_collision(db: &Registry, alias: Option<String>) -> Result<()> {
    if let Some(id) = alias {
        if db.current(&id)?.is_some() {
            return Err(PluginError::Denied(
                "此模型渠道与旧插件标识冲突，请先核对本机插件".into(),
            ));
        }
    }
    Ok(())
}

fn model_unavailable() -> PluginError {
    PluginError::Denied("本机模型供应商不可用，请检查安装和授权".into())
}

impl Installed {
    fn selected_model(&self, variant: Option<&str>) -> Result<(ModelProvider, &str, ModelRoute)> {
        if !self.enabled
            || self.needs_regrant
            || self.problem.is_some()
            || !self.grants.iter().any(|g| g == super::MODEL_PROVIDER)
        {
            return Err(model_unavailable());
        }
        let Some(id) = variant else {
            let provider = self
                .manifest
                .model_provider
                .clone()
                .ok_or_else(model_unavailable)?;
            return Ok((provider, &self.manifest.name, ModelRoute::Fixed));
        };
        let services = self
            .manifest
            .services
            .as_ref()
            .ok_or_else(model_unavailable)?;
        let provider = services
            .model_providers
            .iter()
            .find(|p| p.id == id)
            .ok_or_else(model_unavailable)?;
        if provider.uses_network() {
            if !self.services_available()
                || !services.requests_network()
                || !self
                    .grants
                    .iter()
                    .any(|g| g == super::package::NETWORK_REQUEST)
            {
                return Err(model_unavailable());
            }
            return Ok((
                provider.network_provider(),
                &provider.name,
                ModelRoute::Network(Default::default()),
            ));
        }
        let route = provider.route(services).ok_or_else(model_unavailable)?;
        if !self.services_available()
            || !self.grants.contains(&route.permission())
            || (route.use_account && !self.grants.iter().any(|g| g == super::ACCOUNT_USE))
        {
            return Err(PluginError::Denied(
                "请先授权此模型供应商所需的网络服务和账号".into(),
            ));
        }
        Ok((provider.resolve(route), &provider.name, ModelRoute::Fixed))
    }
}

impl PluginManager {
    /// 仅确认用户即将选择的模型插件，不扫描其他包或探测密钥链。
    pub(crate) async fn model_identity(&self, id: &str) -> Result<(String, String)> {
        self.read_model_identity(id, false).await
    }

    /// 模型路由仅核对本机库里的凭据登记和账号状态，获准使用后再由适配器取凭据。
    pub(crate) async fn routing_model_identity(&self, id: &str) -> Result<(String, String)> {
        self.read_model_identity(id, true).await
    }

    async fn read_model_identity(&self, id: &str, routing: bool) -> Result<(String, String)> {
        let (plugin, variant) = model_channel_parts(id).ok_or_else(model_unavailable)?;
        let alias = variant.map(|_| id.to_owned());
        let id = plugin.to_owned();
        let db = self.registry.clone();
        let item = blocking(move || {
            check_collision(&db, alias)?;
            db.current(&id)
        })
        .await?
        .ok_or_else(model_unavailable)?;
        let (provider, name, _) = item.selected_model(variant)?;
        let label = if variant.is_some() {
            format!("{} · {name}", item.manifest.name)
        } else {
            name.into()
        };
        if routing {
            let ready = match provider.auth {
                super::ModelAuth::None => true,
                super::ModelAuth::Bearer => item.has_model_key,
                super::ModelAuth::Account => item.services.as_ref().is_some_and(|state| {
                    state.accounts.iter().any(|account| {
                        !account.needs_login
                            && state.active_account.as_deref() == Some(account.id.as_str())
                    })
                }),
            };
            if !ready {
                return Err(model_unavailable());
            }
            return Ok((item.revision, format!("{label} · {plugin}")));
        }
        Ok((item.revision, label))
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
                let id = model_channel_parts(id)
                    .ok_or_else(model_unavailable)?
                    .0
                    .to_owned();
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
        let (plugin, variant) = model_channel_parts(id).ok_or_else(model_unavailable)?;
        let alias = variant.map(|_| id.to_owned());
        let key = Target {
            id: plugin.into(),
            revision: revision.into(),
        };
        let mut trace = self.diagnostics.start(plugin, revision, Kind::MODEL);
        let ticket = trace.stage(self.execution.start(request_id, Some(key.clone())))?;
        let db = self.registry.clone();
        let current = trace.stage(
            ticket
                .wait(blocking(move || {
                    check_collision(&db, alias)?;
                    enabled(&db, &key)
                }))
                .await,
        )?;
        let (provider, _, route) = trace.stage(current.selected_model(variant))?;

        let revision = current.revision.clone();
        let plan = trace.stage(Dispatch::plan(self, &current, &ticket, true).await)?;
        if current.has_demand_service() {
            self.demand_services(&current.manifest.id, &revision).await;
        }
        let authority = Authority {
            registry: self.registry.clone(),
            target: (&current).into(),
            kind: None,
            chain: plan.0.as_ref().map(|d| d.chain.clone()),
            memory: None,
            job_attempt: None,
        };
        // 不指定缓存目标，防止取走同一插件的手动试运行实例。
        let peak = trace.peak.clone();
        let guest =
            trace.stage(GuestSession::prepared(self, current, ticket, false, plan, peak).await)?;
        Ok(ModelSession {
            revision,
            provider,
            route,
            guest,
            authority,
            trace,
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
        peak: Peak,
    ) -> Result<Self> {
        let key = extension.then(|| Target {
            id: current.manifest.id.clone(),
            revision: current.revision.clone(),
        });
        let slot = ticket
            .wait(host.execution.reserve_group(key.as_ref(), extension, count))
            .await?;
        Self::load(host.registry.clone(), current, ticket, slot, dispatch, peak).await
    }

    pub(super) async fn load(
        db: Arc<Registry>,
        current: Installed,
        ticket: Ticket,
        mut slot: Slot,
        dispatch: Option<Arc<Dispatch>>,
        peak: Peak,
    ) -> Result<Self> {
        let cancelled = ticket.cancel_probe();
        let loading = peak.clone();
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
                    program.instantiate(&current.grants, cancelled)?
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
                        let guest = program.instantiate(&current.grants, cancelled)?;
                        slot.cached = Some(Idle::Program(program));
                        guest
                    } else {
                        Guest::load(&pkg.wasm, &pkg.manifest, &current.grants, cancelled)?
                    }
                };
                let memory_bytes = guest.memory_bytes();
                loading.sample(memory_bytes);
                let workflow = if current.manifest.services.is_some() {
                    let mut workflow = Workflow::new(db, &current)?;
                    workflow.dispatch = dispatch;
                    Some(Arc::new(workflow))
                } else {
                    None
                };
                let next_js_sample =
                    (current.manifest.runtime == super::package::RUNTIME_JS).then(Instant::now);
                Ok((
                    Box::new(Instance {
                        guest,
                        slot,
                        memory_bytes,
                        next_js_sample,
                    }),
                    workflow,
                ))
            }))
            .await?;
        ticket.check()?;
        Ok(Self {
            cancel: ticket.receiver(),
            active: Some((ticket, instance)),
            workflow,
            peak,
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

    /// 根调用可交还整组名额；协作方仍须从祖先持有的池中借还。
    pub(super) fn pause_network(&mut self) -> Result<(Paused, Reservation)> {
        let nested = self
            .workflow
            .as_ref()
            .and_then(|w| w.dispatch.as_ref())
            .is_some_and(|d| d.nested());
        let (_, instance) = self.active.as_ref().ok_or(PluginError::Cancelled)?;
        let reservation = instance.slot.reservation(nested);
        Ok((self.pause()?, reservation))
    }

    /// 新实例只能重新加载原修订，不把实例内存序列化或调换到磁盘。
    pub(super) async fn resume(
        &mut self,
        db: &Arc<Registry>,
        slots: Reservation,
        target: &Target,
        paused: Paused,
    ) -> Result<()> {
        let Paused { ticket, extension } = paused;
        let key = target.clone();
        let registry = db.clone();
        let current = ticket
            .wait(blocking(move || enabled(&registry, &key)))
            .await?;
        let slot = ticket.reacquire(target, extension, slots).await?;
        let dispatch = self.workflow.as_ref().and_then(|w| w.dispatch.clone());
        let restored = Self::load(
            db.clone(),
            current,
            ticket,
            slot,
            dispatch,
            self.peak.clone(),
        )
        .await?;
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
        let Instance {
            guest, mut slot, ..
        } = *instance;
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
        // 最后一步已在阻塞线程采样，避免在异步线程上再次遍历 JS 堆。
        Ok((output, instance.memory_bytes))
    }

    async fn execute(&mut self, op: u32, input: &str, entry: Entry) -> Result<String> {
        let Some(workflow) = self.workflow.clone() else {
            return self.call(op, input, GuestCall::Direct).await;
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
    /// 列表解析或模型流完整收尾时再回填结果，中途取消由 Trace 析构处理。
    pub(crate) fn complete(self, outcome: Outcome) {
        self.trace.complete(outcome);
    }

    /// 同一进程的撤销由票据立即通知。共用插件库的另一个进程可能在
    /// 等待鉴权、网络或 SSE 时撤权，发包和交付终态前必须另行查库。
    pub(crate) async fn verify_revision(&mut self) -> Result<()> {
        self.route.verify(&self.authority).await?;
        super::workflow::active(&self.guest.cancel)
    }

    /// 即使网络长时间无数据也要检查撤权；按需网络另外在帧交付前复核许可。
    pub(crate) fn watch_revision(
        &self,
    ) -> impl std::future::Future<Output = PluginError> + Send + 'static {
        let authority = self.authority.clone();
        let route = self.route.clone();
        async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if let Err(error) = route.verify(&authority).await {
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

    pub(crate) fn uses_network(&self) -> bool {
        matches!(self.route, ModelRoute::Network(_))
    }

    /// 审批前 requestOp 已归还协作名额。只保留本次实例和票据供后续 eventOp 使用，
    /// 不持有数据库锁，也不再申请实例；取消时连同审批等待或响应一起丢弃。
    pub(crate) async fn prepare_network(
        &mut self,
        output: String,
        timeout: Duration,
    ) -> Result<impl std::future::Future<Output = Result<reqwest::Response>> + '_> {
        let ModelRoute::Network(slot) = &self.route else {
            return Err(PluginError::Conflict);
        };
        if slot.get().is_some() {
            return Err(PluginError::Conflict);
        }
        let request = self.trace.stage(network_request(&Zeroizing::new(output)))?;
        let prepared = network::prepare(
            request,
            &self.authority,
            &self.guest.cancel,
            network::Transfer::Model(timeout),
        )
        .await;
        let send = self.trace.stage(prepared)?;
        let trace = &mut self.trace;
        let route = &self.route;
        let authority = &self.authority;
        let cancel = &self.guest.cancel;
        Ok(async move {
            let (response, permit) = trace.stage(send.await)?;
            slot.set(permit).map_err(|_| PluginError::Conflict)?;
            route.verify(authority).await?;
            super::workflow::active(cancel)?;
            Ok(response)
        })
    }

    #[cfg(test)]
    pub(super) async fn send_network(
        &mut self,
        output: String,
        timeout: Duration,
    ) -> Result<reqwest::Response> {
        self.prepare_network(output, timeout).await?.await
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
        self.trace.kind = Kind::MODELS;
        let result = self
            .guest
            .execute(self.provider.models_op, "{}", Entry::Model)
            .await;
        self.trace.stage(result)
    }

    pub(crate) async fn request(&mut self, input: &str) -> Result<String> {
        let result = self
            .guest
            .execute(self.provider.request_op, input, Entry::Model)
            .await;
        self.trace.stage(result)
    }

    /// 分片可能包含多个工具增量；每次交付都要检查原令牌，不能仅依赖定时查库。
    pub(crate) fn check_delivery(&self) -> Result<()> {
        if let ModelRoute::Network(slot) = &self.route {
            slot.get().ok_or(PluginError::Conflict)?.check_local()?;
        }
        Ok(())
    }

    pub(crate) async fn event(&mut self, input: &str) -> Result<String> {
        let valid = self.check_delivery();
        self.trace.stage(valid)?;
        let result = self
            .guest
            .call(self.provider.event_op, input, GuestCall::ModelEvent)
            .await;
        self.trace.stage(result)
    }
}

impl GuestSession {
    pub(super) async fn call(&mut self, op: u32, input: &str, entry: GuestCall) -> Result<String> {
        // 异步端保留撤销凭据，阻塞端带走实例及其名额。中途取消、报错或
        // 直接丢弃这个 Future 都会关闭凭据，后台分段检查并释放实例。
        let (ticket, mut instance) = self.active.take().ok_or(PluginError::Cancelled)?;
        ticket.check()?;
        if input.len() > MAX_BUFFER_BYTES {
            return Err(PluginError::Limit("输入超过插件接口的最大缓冲区".into()));
        }
        let input = Zeroizing::new(input.to_owned());
        let cancelled = ticket.cancel_probe();
        let peak = self.peak.clone();
        let (instance, output) = ticket
            .wait(blocking(move || {
                // 另一进程撤权不会触发本地票据。只在凭据交付前复核，执行客体时不持锁。
                if let GuestCall::Credential(delivery) = &entry {
                    delivery.verify()?;
                }
                let output = instance.guest.invoke(
                    op,
                    &input,
                    matches!(
                        entry,
                        GuestCall::Workflow | GuestCall::StreamRead | GuestCall::Credential(_)
                    ),
                    cancelled,
                );
                if output.is_err()
                    || instance.sample_due(&entry)
                    || (matches!(entry, GuestCall::StreamRead)
                        && output
                            .as_deref()
                            .is_ok_and(|s| !super::workflow::reading(s)))
                {
                    instance.memory_bytes = instance.guest.memory_bytes();
                    peak.sample(instance.memory_bytes);
                }
                Ok((instance, output?))
            }))
            .await?;
        ticket.check()?;
        self.active = Some((ticket, instance));
        Ok(output)
    }
}
