//! 插件只点名一项公共能力或事件。谁能取得这次输入、该运行哪个 op，
//! 由本机选择、调用开始时的快照和接收方自己的授权共同决定。
mod around;
#[cfg(test)]
mod module_tests;
mod modules;

use std::collections::HashMap;
use std::future::Future;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{value::RawValue, Value};
use zeroize::Zeroizing;

use super::exchange::{ExchangeRoute, ExchangeSnapshot};
use super::execution::{Pool, Reservation, Target, Ticket, WatchList};
use super::extensions::{Authority, ExtensionIo};
use super::manager::blocking;
use super::media::Media;
use super::model::{GuestSession, Paused};
use super::native;
use super::package::{CapabilityExport, EventDispatch, EventExport};
use super::workflow::{bad_step, object, present, MAX_OPERATIONS};
use super::{
    ExtensionContext, ExtensionOutput, ExtensionTarget, Installed, PluginError, PluginManager,
    Result, Services, FILES_READ,
};

const CALL_TIMEOUT: Duration = Duration::from_secs(300);

// 在跨包处断开递归 Future；环绕链的所有阶段共享一次超时。
fn timed<'a, T: Send + 'a>(
    call: impl Future<Output = Result<T>> + Send + 'a,
) -> BoxFuture<'a, Result<T>> {
    Box::pin(async move {
        tokio::time::timeout(CALL_TIMEOUT, call)
            .await
            .map_err(|_| PluginError::Runtime("跨插件调用超时，请先核对已完成的操作".into()))?
    })
}

/// 顶层工具返回后其运行票据已释放。交付文件或确认分享文字仍须核对已用链路。
/// 这里只保留本次已走过的选择，不持有原始请求、工作文件或运行名额。
#[derive(Clone)]
pub(crate) struct ExchangeReceipt {
    root: Authority,
    routes: Vec<ExchangeRoute>,
}

impl ExchangeReceipt {
    pub(crate) async fn verify(&self) -> Result<()> {
        let receipt = self.clone();
        blocking(move || {
            receipt.root.registry.with_db(|db| {
                let tx = db.transaction()?;
                receipt.root.check(&tx)?;
                for route in &receipt.routes {
                    route.check(&tx)?;
                }
                tx.commit()?;
                Ok(())
            })
        })
        .await
    }
}

impl From<&ExtensionTarget> for Target {
    fn from(t: &ExtensionTarget) -> Self {
        Self {
            id: t.id.clone(),
            revision: t.revision.clone(),
        }
    }
}

/// 本次根调用共享已走过的选择和剩余步数。子调用完成不撤下监听，
/// 防止祖先还在处理结果时使用已换包、重新授权或切换账号的链路。
pub(super) struct Chain {
    observed: WatchList,
    root: tokio::sync::watch::Receiver<bool>,
    routes: Mutex<HashMap<String, ExchangeRoute>>,
    remaining: AtomicUsize,
    // 由根入口决定；任务、自动化和后台连接不能借嵌套调用递归启动服务。
    allow_demand: bool,
}

impl Chain {
    /// 读取共享状态不执行对方代码，但后续步骤和附件交付仍须复核同一条依赖链。
    pub(super) fn observe_store(
        &self,
        snapshot: &ExchangeSnapshot,
        route: &ExchangeRoute,
    ) -> Result<()> {
        self.require(snapshot, &Target::from(&route.target))?;
        self.observe(route.clone());
        Ok(())
    }

    pub(super) fn receipt(&self, mut root: Authority) -> Option<ExchangeReceipt> {
        let routes = self.routes.lock();
        root.chain = None;
        root.memory = None;
        (!routes.is_empty()).then(|| ExchangeReceipt {
            root,
            routes: routes.values().cloned().collect(),
        })
    }

    fn require(&self, snapshot: &ExchangeSnapshot, target: &Target) -> Result<()> {
        snapshot.visit_required(&target.id, &target.revision, |route| {
            self.observe(route);
            Ok(())
        })
    }

    fn observe(&self, route: ExchangeRoute) {
        let mut routes = self.routes.lock();
        if routes.contains_key(&route.selection) {
            return;
        }
        self.observed.lock().extend([
            Target::from(&route.source()),
            Target::from(&route.target),
            Target {
                id: route.scope(),
                revision: route.selection.clone(),
            },
        ]);
        routes.insert(route.selection.clone(), route);
    }

    pub(super) fn includes_receiver(&self, id: &str, revision: &str) -> bool {
        self.routes
            .lock()
            .values()
            .any(|route| route.target.id == id && route.target.revision == revision)
    }

    pub(super) fn check(&self, db: &Connection) -> Result<()> {
        super::workflow::active(&self.root)?;
        for route in self.routes.lock().values() {
            route.check(db)?;
        }
        Ok(())
    }

    pub(super) fn charge(&self, count: usize) -> Result<()> {
        self.remaining
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |r| {
                r.checked_sub(count)
            })
            .map(|_| ())
            .map_err(|_| PluginError::Limit("跨插件调用超过整次操作的服务步骤预算".into()))
    }
}

pub(super) struct Dispatch {
    host: PluginManager,
    snapshot: ExchangeSnapshot,
    current: Target,
    capacity: usize,
    ancestors: Vec<String>,
    pub(super) chain: Arc<Chain>,
    pub(super) available: Option<Vec<String>>,
}

pub(super) enum Delivery<'a> {
    Call(&'a RawValue),
    Emit(&'a RawValue),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Outbound<'a> {
    id: String,
    #[serde(borrow)]
    input: &'a RawValue,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default, borrow, deserialize_with = "present")]
    resume: Option<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Wrap<'a> {
    id: String,
    service: String,
    #[serde(borrow)]
    input: &'a RawValue,
    #[serde(default, borrow, deserialize_with = "present")]
    resume: Option<&'a RawValue>,
}

// 阶段、已进入的处理方和原服务契约均由宿主指定，不能由插件自行构造。
#[derive(Clone, Copy)]
enum Channel<'a> {
    Call,
    Emit(&'a EventExport),
    Wrap(around::Leg<'a>),
}

impl<'a> Channel<'a> {
    fn event(self) -> Option<&'a EventExport> {
        match self {
            Self::Call => None,
            Self::Emit(event) => Some(event),
            Self::Wrap(leg) => leg.event(),
        }
    }
}

#[derive(Serialize)]
struct Inbound<'a, A> {
    id: &'a str,
    #[serde(flatten)]
    phase: Option<around::Phase<'a>>,
    arguments: A,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    files: Vec<Value>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum Ack<'a> {
    Response {
        id: &'a str,
        result: Value,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        files: Vec<Value>,
    },
    Wrapped {
        id: &'a str,
        result: Value,
    },
    Emitted {
        id: &'a str,
        delivered: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        results: Option<Vec<Box<RawValue>>>,
    },
}

#[derive(Serialize)]
struct Reply<'a> {
    #[serde(flatten)]
    ack: Ack<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resume: Option<&'a RawValue>,
}

fn point_limit() -> PluginError {
    PluginError::Limit("扩展点的结果与恢复状态超过发布插件的缓冲区容量".into())
}

impl Outbound<'_> {
    /// 用实际回包计算封装、投递数和 resume 的长度。collect 必须为每位处理者留出
    /// 至少一个 {} 和相邻的逗号，first 可能全部跳过，不提前扣除尚未命中的结果。
    fn point_room(&self, capacity: usize, delivered: usize, required: usize) -> Result<usize> {
        let envelope = Reply {
            ack: Ack::Emitted {
                id: &self.id,
                delivered,
                results: Some(Vec::new()),
            },
            resume: self.resume,
        };
        let size = super::json_size(&envelope).map_err(|_| bad_step())?;
        capacity
            .checked_sub(size)
            .and_then(|n| n.checked_sub(required.saturating_sub(1)))
            .and_then(|n| n.checked_sub(required.saturating_mul("{}".len())))
            .ok_or_else(point_limit)
    }
}

fn checked_object(raw: &RawValue) -> Result<Value> {
    let mut de = serde_json::Deserializer::from_str(raw.get());
    let value = super::package::read_unique_value(&mut de).map_err(|_| bad_step())?;
    if !value.is_object() {
        return Err(bad_step());
    }
    Ok(value)
}

// 路径长度只需算到本机实例上限。可选双向能力可以共存，但实际调用不能重入。
fn peak(
    graph: &ExchangeSnapshot,
    target: &Target,
    path: &mut Vec<String>,
    limit: usize,
) -> Result<usize> {
    path.push(target.id.clone());
    let mut depth = path.len();
    if depth < limit {
        for next in graph.targets(&target.id, &target.revision)? {
            if !path.contains(&next.id) {
                depth = depth.max(peak(graph, &Target::from(&next), path, limit)?);
                if depth == limit {
                    break;
                }
            }
        }
    }
    path.pop();
    Ok(depth)
}

impl Dispatch {
    pub(super) fn store_snapshot(&self) -> ExchangeSnapshot {
        self.snapshot.clone()
    }

    pub(super) async fn plan(
        host: &PluginManager,
        item: &Installed,
        ticket: &Ticket,
        allow_demand: bool,
    ) -> Result<(Option<Arc<Self>>, usize)> {
        if !item
            .manifest
            .services
            .as_ref()
            .is_some_and(Services::has_contracts)
        {
            return Ok((None, 1));
        }
        let snapshot = ticket.wait(host.exchange_for_call()).await?;
        let chain = Arc::new(Chain {
            observed: ticket.watch_list()?,
            root: ticket.receiver(),
            routes: Mutex::default(),
            remaining: AtomicUsize::new(MAX_OPERATIONS),
            allow_demand,
        });
        let dispatch = Self::for_item(host.clone(), snapshot, item, chain, Vec::new())?;
        let count = peak(
            &dispatch.snapshot,
            &dispatch.current,
            &mut Vec::new(),
            host.execution.limit,
        )?;
        Ok((Some(dispatch), count))
    }

    fn for_item(
        host: PluginManager,
        snapshot: ExchangeSnapshot,
        item: &Installed,
        chain: Arc<Chain>,
        ancestors: Vec<String>,
    ) -> Result<Arc<Self>> {
        let services = item
            .manifest
            .services
            .as_ref()
            .ok_or(PluginError::Conflict)?;
        let id = &item.manifest.id;
        let revision = &item.revision;
        let current = Target {
            id: id.clone(),
            revision: revision.clone(),
        };
        chain.require(&snapshot, &current)?;
        let available = if services.requires.is_empty() {
            None
        } else {
            Some(snapshot.available(id, revision)?)
        };
        Ok(Arc::new(Self {
            host,
            snapshot,
            available,
            ancestors,
            chain,
            current,
            capacity: item.manifest.buffer_bytes as usize,
        }))
    }

    pub(super) fn nested(&self) -> bool {
        !self.ancestors.is_empty()
    }

    /// 前一段的检查点也可能来自可选协作者。本段尚未再次调用对方时，
    /// 每个 HTTP、存储等服务步骤仍须检查那份选择，包含其他进程发起的撤销。
    pub(super) fn watch_job_routes(&self, target: &ExtensionTarget) -> Result<()> {
        for route in self.snapshot.job_routes(target)? {
            self.chain.observe(route);
        }
        Ok(())
    }

    /// 手动操作可用本次工作文件串联服务，但没有选择器，更不向模型请求附加文件。
    pub(super) fn standalone(&self, grants: &[String], files: bool) -> Result<ExtensionIo> {
        let media = if files {
            Some(Media::new(
                self.host.clone(),
                &mut ExtensionContext::default(),
                grants,
            )?)
        } else {
            None
        };
        Ok(ExtensionIo {
            nested_tool: false,
            tools: None,
            invocation_conversation: self.host.invocation_conversation.clone(),
            authority: Authority {
                registry: self.host.registry.clone(),
                target: ExtensionTarget {
                    id: self.current.id.clone(),
                    revision: self.current.revision.clone(),
                    selection: None,
                },
                kind: None,
                chain: Some(self.chain.clone()),
                memory: None,
                job_attempt: None,
            },
            progress: None,
            media,
        })
    }

    /// 只在实际跨包时装箱，旧协议与每个普通服务步骤都不增加分配。
    pub(super) fn send<'a>(
        &'a self,
        guest: &'a mut GuestSession,
        io: &'a mut ExtensionIo,
        services: &'a Services,
        delivery: Delivery<'a>,
    ) -> BoxFuture<'a, Result<String>> {
        timed(self.deliver(guest, io, services, delivery))
    }

    pub(super) fn wrap<'a>(
        &'a self,
        guest: &'a mut GuestSession,
        io: &'a mut ExtensionIo,
        services: &'a Services,
        request: Wrap<'a>,
    ) -> BoxFuture<'a, Result<String>> {
        timed(self.around(guest, io, services, request))
    }

    fn service_route(&self, id: &str) -> Result<ExchangeRoute> {
        self.snapshot
            .call(&self.current.id, &self.current.revision, id)?
            .ok_or_else(|| {
                PluginError::Denied("此能力尚未就绪，请在「本机插件」中选择兼容的提供方".into())
            })
    }

    async fn deliver(
        &self,
        guest: &mut GuestSession,
        io: &mut ExtensionIo,
        services: &Services,
        delivery: Delivery<'_>,
    ) -> Result<String> {
        let event = matches!(delivery, Delivery::Emit(_));
        let (Delivery::Call(raw) | Delivery::Emit(raw)) = delivery;
        let request: Outbound = object(raw.get())?;
        if let Some(state) = request.resume {
            checked_object(state)?;
        }
        let id = &request.id;
        let who = &self.current;
        let (event, routes) = if event {
            let routes = self.snapshot.subscribers(&who.id, &who.revision, id)?;
            let export = services
                .publishes
                .iter()
                .find(|p| p.id == *id)
                .ok_or(PluginError::Conflict)?;
            if export.dispatch == Some(EventDispatch::Around) {
                return Err(bad_step());
            }
            export
                .validate_arguments(&checked_object(request.input)?)
                .map_err(PluginError::Invalid)?;
            (Some(export), routes)
        } else {
            (None, vec![self.service_route(id)?])
        };
        let first = event.is_some_and(|e| e.dispatch == Some(EventDispatch::First));
        if !first {
            // 广播先预检全体接收方。首个接管的扩展点则只消耗实际尝试的步骤和授权。
            if routes.len() > 1 {
                self.chain.charge(routes.len() - 1)?;
            }
            for route in &routes {
                self.observe(route)?;
            }
        }
        if !request.files.is_empty() {
            if routes.iter().any(|route| route.target.id == native::ID) {
                return Err(PluginError::Denied("内置服务不能接收文件".into()));
            }
            io.media()?.validate_share(&request.files)?;
            if !first {
                self.preflight_readers(&routes).await?;
            }
        }
        io.authority.verify().await?;
        let pool = guest.pool()?;
        let paused = request.resume.map(|_| guest.pause()).transpose()?;
        let ack = if let Some(export) = event {
            let mut delivered = 0;
            let mut results = export.dispatch.map(|_| Vec::new());
            let mut remaining = match export.dispatch {
                Some(EventDispatch::Collect) => {
                    request.point_room(self.capacity, routes.len(), routes.len())?
                }
                _ => 0,
            };
            for route in &routes {
                if first {
                    // 只为本次尝试计数，避免第十位才出现的投递位数挤掉第一位可交付的回答。
                    remaining = request.point_room(self.capacity, delivered + 1, 0)?;
                    if delivered > 0 {
                        self.chain.charge(1)?;
                    }
                    self.observe(route)?;
                    io.authority.verify().await?;
                }
                let output = self
                    .invoke(io, &pool, &request, route, Channel::Emit(export))
                    .await?;
                delivered += 1;
                if let Some(results) = &mut results {
                    if export.declined(&output.result) {
                        continue;
                    }
                    // 手机上只保留紧凑的 JSON 文本，避免同时保留一整组已展开的结果树。
                    let value =
                        serde_json::value::to_raw_value(&output.result).map_err(|_| bad_step())?;
                    let reserved = if first { 0 } else { "{}".len() };
                    let cost = value
                        .get()
                        .len()
                        .checked_sub(reserved)
                        .ok_or_else(bad_step)?;
                    remaining = remaining.checked_sub(cost).ok_or_else(point_limit)?;
                    results.push(value);
                    if first {
                        break;
                    }
                }
            }
            Ack::Emitted {
                id,
                delivered,
                results,
            }
        } else {
            let output = self
                .invoke(io, &pool, &request, &routes[0], Channel::Call)
                .await?;
            let files = if output.files.is_empty() {
                Vec::new()
            } else {
                io.media()?.accept(output.files)?
            };
            Ack::Response {
                id,
                result: output.result,
                files,
            }
        };
        self.reply(
            guest,
            io,
            &pool,
            paused,
            Reply {
                ack,
                resume: request.resume,
            },
        )
        .await
    }

    async fn reply(
        &self,
        guest: &mut GuestSession,
        io: &ExtensionIo,
        pool: &Pool,
        paused: Option<Paused>,
        reply: Reply<'_>,
    ) -> Result<String> {
        if let Some(paused) = paused {
            guest
                .resume(
                    &self.host.registry,
                    Reservation::Borrow(pool.clone()),
                    &self.current,
                    paused,
                )
                .await?;
        }
        io.authority.verify().await?;
        serde_json::to_string(&reply).map_err(|_| bad_step())
    }

    fn observe(&self, route: &ExchangeRoute) -> Result<()> {
        if route.target.id == self.current.id || self.ancestors.contains(&route.target.id) {
            return Err(PluginError::Denied(
                "检测到循环调用，请检查插件之间的连接".into(),
            ));
        }
        self.chain.observe(route.clone());
        Ok(())
    }

    /// 广播前检查所有接收者的读权限，避免只给部分订阅者交付文件。
    async fn preflight_readers(&self, routes: &[ExchangeRoute]) -> Result<()> {
        let registry = self.host.registry.clone();
        let recipients: Vec<_> = routes.iter().map(|r| r.target.clone()).collect();
        blocking(move || {
            registry.with_db(|db| {
                let tx = db.transaction()?;
                for target in recipients {
                    let item = super::registry::active_services(&tx, &target.id, &target.revision)?;
                    if !item.grants.iter().any(|g| g == FILES_READ) {
                        return Err(PluginError::Denied("接收插件未获准读取文件".into()));
                    }
                }
                tx.commit()?;
                Ok(())
            })
        })
        .await
    }

    fn granted(item: &Installed, permission: String) -> Result<()> {
        if !item.services_available() || !item.grants.contains(&permission) {
            return Err(PluginError::Denied("接收插件未获准执行此操作".into()));
        }
        Ok(())
    }

    fn provider<'a>(
        item: &'a Installed,
        route: &ExchangeRoute,
        id: &str,
    ) -> Result<&'a CapabilityExport> {
        let export = item
            .manifest
            .services
            .as_ref()
            .and_then(|s| {
                s.provides
                    .iter()
                    .find(|p| p.id == id && p.version == route.version)
            })
            .ok_or(PluginError::Conflict)?;
        Self::granted(item, export.permission())?;
        Ok(export)
    }

    async fn invoke(
        &self,
        parent: &ExtensionIo,
        pool: &Pool,
        request: &Outbound<'_>,
        route: &ExchangeRoute,
        channel: Channel<'_>,
    ) -> Result<ExtensionOutput> {
        use super::diagnostics::{Kind, Outcome};

        if route.target.id == native::ID {
            return Self::invoke_native(request, route, channel);
        }
        let kind = match channel.event() {
            Some(p) if p.dispatch.is_some() => Kind::POINT,
            Some(_) => Kind::EVENT,
            None => Kind::CALL,
        };
        let trace = self
            .host
            .diagnostics
            .start(&route.target.id, &route.target.revision, kind);
        let peak = trace.peak.clone();
        // 接收方持有完整的加载和执行状态。把它留在堆上，避免每层事件、
        // 环绕回程和超时包装都在调用线程上搬运整个下游 Future。
        let receiver = self.run_receiver(parent, pool, request, route, channel, peak);
        trace.record(Box::pin(receiver), Outcome::Success).await
    }

    async fn run_receiver(
        &self,
        parent: &ExtensionIo,
        pool: &Pool,
        request: &Outbound<'_>,
        route: &ExchangeRoute,
        channel: Channel<'_>,
        peak: super::diagnostics::Peak,
    ) -> Result<ExtensionOutput> {
        let (ticket, item) = self.host.extension_item(&route.target).await?;
        let event = channel.event();
        let (op, export) = if let Some(publisher) = event {
            let receiver = item
                .manifest
                .services
                .as_ref()
                .ok_or(PluginError::Conflict)?
                .subscribes
                .iter()
                .find(|s| {
                    s.id == request.id
                        && s.dispatch == publisher.dispatch
                        && publisher.version == route.version
                })
                .ok_or(PluginError::Conflict)?;
            Self::granted(&item, receiver.permission())?;
            (receiver.op, None)
        } else {
            let export = Self::provider(&item, route, &request.id)?;
            export
                .validate_arguments(&checked_object(request.input)?)
                .map_err(PluginError::Invalid)?;
            (export.op, Some(export.clone()))
        };
        let mut ancestors = self.ancestors.clone();
        ancestors.push(self.current.id.clone());
        let (phase, media) = match channel {
            Channel::Wrap(leg) => {
                leg.enter(&mut ancestors, route)?;
                (leg.phase, None)
            }
            _ => (
                None,
                parent
                    .media
                    .as_ref()
                    .map(|m| m.child(&request.files, &item.grants))
                    .transpose()?,
            ),
        };
        let dispatch = Self::for_item(
            self.host.clone(),
            self.snapshot.clone(),
            &item,
            self.chain.clone(),
            ancestors,
        )?;
        let input = Zeroizing::new(
            serde_json::to_string(&Inbound {
                id: &request.id,
                phase,
                arguments: request.input,
                files: media.as_ref().map(Media::inputs).unwrap_or_default(),
            })
            .map_err(|_| bad_step())?,
        );
        let mut authority = parent.authority.clone();
        // 记忆的乐观更新只属于记忆服务自身，不跨包共享键值空间。
        authority.memory = None;
        let io = ExtensionIo {
            nested_tool: parent.nested_tool,
            tools: None,
            invocation_conversation: parent.invocation_conversation.clone(),
            authority,
            progress: parent.progress.clone(),
            media,
        };
        let slot = self
            .host
            .execution
            .borrow_slot(pool, Some(&dispatch.current), true)?;
        let demand = self.chain.allow_demand && event.is_none() && item.has_demand_service();
        let child = GuestSession::load(
            self.host.registry.clone(),
            item,
            ticket,
            slot,
            Some(dispatch),
            peak,
        )
        .await?;
        if demand {
            // 包体及参数已通过验证，加载期间被撤销的调用不能唤起独立服务。
            io.authority.verify().await?;
            self.host
                .demand_services(&route.target.id, &route.target.revision)
                .await;
        }
        // resume 能让调用深度超过同时实例数。在释放实例的边界另起受托管的
        // 异步任务，避免深链反复 poll / drop 同一调用栈，撑爆手机线程栈。
        // JoinSet 随父操作释放即中止子任务；交付前还要复查根票据。
        let output = if self.nested() && request.resume.is_some() {
            let mut pending = tokio::task::JoinSet::new();
            pending.spawn(async move { child.extension(op, &input, io).await });
            pending
                .join_next()
                .await
                .ok_or(PluginError::Cancelled)?
                .map_err(|_| PluginError::Runtime("插件子任务意外结束".into()))??
        } else {
            child.extension(op, &input, io).await?
        };
        if let Some(export) = export {
            export
                .validate_result(&output.result)
                .map_err(PluginError::Invalid)?;
        }
        if let Channel::Wrap(leg) = channel {
            leg.validate(&output.result)?;
        } else if let Some(point) = event.filter(|p| p.dispatch.is_some()) {
            if !output.files.is_empty() {
                return Err(bad_step());
            }
            point
                .validate_result(&output.result)
                .map_err(PluginError::Invalid)?;
        } else if event.is_some()
            && (!output
                .result
                .as_object()
                .is_some_and(|body| body.is_empty())
                || !output.files.is_empty())
        {
            return Err(bad_step());
        }
        Ok(output)
    }
}
