//! 每个调用先登记，再等待同一实例和全局资源。停用不排在运行队列尾部，
//! 新修订提交时，正在执行和仍在排队的旧修订一起失去调用权。
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::{watch, Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

use crate::cancel::{CancellationRegistry, Registration};

use super::{
    runtime::{Guest, Program},
    PluginError, Result,
};

const IDLE: Duration = Duration::from_secs(60);
// 用户确认主动申请期间，调用方仍持有实例和同修订执行锁。回调若排队等待这些
// 资源可能永远无法唤醒。在本次受托调用内只尝试立即获取，不影响普通请求排队。
tokio::task_local! { pub(super) static HOST_CALLBACK: Option<Pool>; }

fn busy_callback() -> PluginError {
    PluginError::Limit("其他插件正在占用所需的运行名额，请先结束等待中的操作再重试".into())
}
// 资源预算针对同时在内存中的实例，不限制用户安装或启用的插件个数。
pub(super) const SLOTS: usize = if cfg!(mobile) { 2 } else { 4 };

#[derive(Clone, Hash, PartialEq, Eq)]
pub(super) struct Target {
    pub id: String,
    pub revision: String,
}

// 旧版手动操作可以跨调用保存临时状态。扩展只能留下不含实例的程序。
pub(super) enum Idle {
    Manual(Box<Guest>),
    Program(Box<Program>),
}

struct Cached {
    key: Target,
    value: Idle,
    since: Instant,
}

#[derive(Default)]
struct State {
    closed: bool,
    requests: HashMap<String, Pending>,
    /// 已取走相应缓存项的任务数。刚拿到信号量、还未查缓存的任务不在内。
    checked_out: usize,
    idle: VecDeque<Cached>,
    reaping: bool,
    #[cfg(test)]
    program_hits: usize,
}

impl State {
    fn lane_for(&self, key: &Target) -> Arc<AsyncMutex<()>> {
        self.requests
            .values()
            .find(|task| task.target.as_ref() == Some(key))
            .and_then(|job| job.lane.clone())
            .unwrap_or_default()
    }
}

struct Pending {
    _registration: Registration,
    target: Option<Target>,
    lane: Option<Arc<AsyncMutex<()>>>,
    observed: Option<WatchList>,
}

pub(super) type WatchList = Arc<Mutex<HashSet<Target>>>;

pub(super) struct Execution {
    signals: CancellationRegistry,
    state: Mutex<State>,
    capacity: Arc<Semaphore>,
    pub(super) limit: usize,
    automation_capacity: Arc<Semaphore>,
    pub(super) automation_limit: usize,
}

/// 持有到阻塞任务真正结束，避免丢弃 await 提前归还名额。
pub(super) struct Slot {
    permit: Option<OwnedSemaphorePermit>,
    pool: Option<Pool>,
    owner: Option<Arc<Execution>>,
    pub cached: Option<Idle>,
    pub extension: bool,
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.take() {
            drop(self.cached.take());
            owner.state.lock().checked_out -= 1;
        }
        if let (Some(pool), Some(permit)) = (&self.pool, self.permit.take()) {
            pool.inner.spare.lock().merge(permit);
        }
    }
}

/// 整条调用链一次预订峰值名额。递归等待全局信号量会在手机上让两个
/// 各占一个实例的调用永远相互等待。借出的名额随阻塞实例一起释放。
#[derive(Clone)]
pub(super) struct Pool {
    inner: Arc<Reserve>,
    // 持有到最后一个子调用或阻塞中的实例结束。只丢弃外层 Future 不能提前归还。
    _automation: Option<Arc<OwnedSemaphorePermit>>,
}

struct Reserve {
    spare: Mutex<OwnedSemaphorePermit>,
    repay: Option<(Pool, usize)>,
}

impl Drop for Reserve {
    fn drop(&mut self) {
        // 等到本次回调及它的所有阻塞实例都释放后，再原数交还借来的名额。
        // 临时从全局取得的部分随本池释放，不会被原调用长期占用。
        if let Some((origin, count)) = self.repay.take() {
            if let Some(held) = self.spare.get_mut().split(count) {
                origin.inner.spare.lock().merge(held);
            }
        }
    }
}

impl Pool {
    fn new(spare: OwnedSemaphorePermit) -> Self {
        Self {
            inner: Arc::new(Reserve {
                spare: Mutex::new(spare),
                repay: None,
            }),
            _automation: None,
        }
    }

    // 外层插件暂停等待宿主，此时协作者的预留可以借给所选服务。
    // 单独建立子池，使服务内部依赖仍受本次核定的峰值约束。
    fn lend(&self, capacity: &Arc<Semaphore>, count: usize) -> Result<Option<Pool>> {
        let mut spare = self.inner.spare.lock();
        let borrowed = count.min(spare.num_permits());
        if borrowed == 0 || !Arc::ptr_eq(spare.semaphore(), capacity) {
            return Ok(None);
        }
        let extra = (count > borrowed)
            .then(|| {
                capacity
                    .clone()
                    .try_acquire_many_owned((count - borrowed) as u32)
                    .map_err(|_| busy_callback())
            })
            .transpose()?;
        let mut permits = spare.split(borrowed).ok_or(PluginError::Conflict)?;
        if let Some(extra) = extra {
            permits.merge(extra);
        }
        Ok(Some(Pool {
            inner: Arc::new(Reserve {
                spare: Mutex::new(permits),
                repay: Some((self.clone(), borrowed)),
            }),
            _automation: None,
        }))
    }
}

pub(super) enum Reservation {
    Borrow(Pool),
    Group(usize),
    Automation(usize),
}

impl Slot {
    pub(super) fn pool(&mut self) -> Result<Pool> {
        if let Some(pool) = &self.pool {
            return Ok(pool.clone());
        }
        // 零订阅事件也可请求 resume，此时只有当前实例自己的一个名额。
        let empty = self
            .permit
            .as_mut()
            .and_then(|p| p.split(0))
            .ok_or(PluginError::Conflict)?;
        let pool = Pool::new(empty);
        self.pool = Some(pool.clone());
        Ok(pool)
    }

    /// 显式交回实例时只记住原来的分配方式，不把整组名额留给等待审批的请求。
    /// 嵌套调用不能向全局重新排队，否则会等到持有原池的父调用自己退出。
    pub(super) fn reservation(&self, nested: bool) -> Reservation {
        match &self.pool {
            None => Reservation::Group(1),
            Some(pool) if nested || pool.inner.repay.is_some() => Reservation::Borrow(pool.clone()),
            Some(pool) if pool._automation.is_some() => {
                Reservation::Automation(1 + pool.inner.spare.lock().num_permits())
            }
            Some(pool) => Reservation::Group(1 + pool.inner.spare.lock().num_permits()),
        }
    }

    /// 模型请求的后续流式事件不再发起跨插件调用，立即归还预留名额。
    pub(super) fn release_spare(&mut self) {
        if self
            .pool
            .as_ref()
            .is_none_or(|pool| pool.inner.repay.is_none())
        {
            self.pool = None;
        }
    }
}

pub(super) struct Ticket {
    owner: Arc<Execution>,
    id: String,
    rx: watch::Receiver<bool>,
    lane: Option<Arc<AsyncMutex<()>>>,
    finished: bool,
}

impl Execution {
    pub fn new() -> Arc<Self> {
        Self::with_slots(SLOTS)
    }

    pub(super) fn with_slots(limit: usize) -> Arc<Self> {
        assert!((1..=SLOTS).contains(&limit));
        let automation_limit = (limit - 1).max(1);
        Arc::new(Self {
            signals: CancellationRegistry::new(),
            state: Mutex::default(),
            capacity: Arc::new(Semaphore::new(limit)),
            limit,
            automation_capacity: Arc::new(Semaphore::new(automation_limit)),
            automation_limit,
        })
    }

    pub fn start(self: &Arc<Self>, id: String, target: Option<Target>) -> Result<Ticket> {
        let mut state = self.state.lock();
        if state.closed {
            return Err(PluginError::Cancelled);
        }
        // 取消只发信号；旧请求尚未收尾前不能用同一个编号占位。
        if id.trim().is_empty() || state.requests.contains_key(&id) {
            return Err(PluginError::Invalid(
                "操作编号为空或仍在使用，请重新发起".into(),
            ));
        }
        let registration = self.signals.register(&id);
        let rx = registration.receiver();
        let lane = target.as_ref().map(|key| state.lane_for(key));
        state.requests.insert(
            id.clone(),
            Pending {
                _registration: registration,
                target,
                lane: lane.clone(),
                observed: None,
            },
        );
        Ok(Ticket {
            owner: self.clone(),
            id,
            rx,
            lane,
            finished: false,
        })
    }

    pub fn cancel(&self, id: &str) -> bool {
        // 与完成、提交在同一把锁下划定取消生效的最后一刻。
        let _state = self.state.lock();
        self.signals.cancel(id)
    }

    pub fn close(&self) {
        let mut state = self.state.lock();
        state.closed = true;
        self.signals.cancel_all();
        self.capacity.close();
        self.automation_capacity.close();
        state.idle.clear();
    }

    pub async fn reserve(self: &Arc<Self>, key: Option<&Target>) -> Result<Slot> {
        self.reserve_group(key, false, 1).await
    }

    /// 先领取整条自动化调用链的预算，再预订实际名额。即使多个插件都有依赖，
    /// 自动化总计也不能占满手机的两席或桌面的四席。深层调用通过 resume 让位。
    pub(super) async fn reserve_automation(
        self: &Arc<Self>,
        key: &Target,
        peak: usize,
    ) -> Result<Slot> {
        let count = peak.min(self.automation_limit);
        let budget = self
            .automation_capacity
            .clone()
            .acquire_many_owned(count as u32)
            .await
            .map_err(|_| PluginError::Cancelled)?;
        let mut slot = self.reserve_group(Some(key), true, count).await?;
        // 只有一席时也建空池，父插件暂停后，这一席才能转给被调用方再归还。
        let mut pool = slot.pool()?;
        pool._automation = Some(Arc::new(budget));
        slot.pool = Some(pool);
        Ok(slot)
    }

    pub async fn reserve_group(
        self: &Arc<Self>,
        key: Option<&Target>,
        extension: bool,
        count: usize,
    ) -> Result<Slot> {
        if !(1..=self.limit).contains(&count) {
            return Err(PluginError::Conflict);
        }
        let capacity = self.capacity.clone();
        let mut permit = if let Ok(origin) = HOST_CALLBACK.try_with(Clone::clone) {
            if let Some(origin) = origin {
                if let Some(pool) = origin.lend(&capacity, count)? {
                    return self.borrow_slot(&pool, key, extension);
                }
            }
            capacity
                .try_acquire_many_owned(count as u32)
                .map_err(|_| busy_callback())?
        } else {
            capacity
                .acquire_many_owned(count as u32)
                .await
                .map_err(|_| PluginError::Cancelled)?
        };
        let pool = if count > 1 {
            let spare = permit.split(count - 1).ok_or(PluginError::Conflict)?;
            Some(Pool::new(spare))
        } else {
            None
        };
        self.checkout(key, extension, permit, pool)
    }

    pub(super) fn borrow_slot(
        self: &Arc<Self>,
        pool: &Pool,
        key: Option<&Target>,
        extension: bool,
    ) -> Result<Slot> {
        let permit = pool.inner.spare.lock().split(1).ok_or_else(|| {
            PluginError::Limit(
                "插件嵌套调用超出本设备的运行名额，请让上游插件通过 resume 释放实例".into(),
            )
        })?;
        self.checkout(key, extension, permit, Some(pool.clone()))
    }

    fn checkout(
        self: &Arc<Self>,
        key: Option<&Target>,
        extension: bool,
        permit: OwnedSemaphorePermit,
        pool: Option<Pool>,
    ) -> Result<Slot> {
        let mut state = self.state.lock();
        if state.closed {
            return Err(PluginError::Cancelled);
        }
        let cached = state
            .idle
            .iter()
            .position(|v| {
                Some(&v.key) == key
                    && matches!(v.value, Idle::Program(_)) == extension
                    && v.since.elapsed() < IDLE
            })
            .and_then(|i| state.idle.remove(i))
            .map(|v| v.value);
        #[cfg(test)]
        if matches!(cached, Some(Idle::Program(_))) {
            state.program_hits += 1;
        }
        // 即将加载的新实例优先占用名额，先回收最久没用的空闲实例。
        // 不能用信号量剩余数：并发调用可能已领名额、还没进这把锁取走自己的实例。
        state.checked_out += 1;
        let room = self.limit - state.checked_out;
        state.idle.truncate(room);
        Ok(Slot {
            permit: Some(permit),
            pool,
            cached,
            extension,
            owner: Some(self.clone()),
        })
    }

    /// 每个管理器最多一个回收任务。没有插件时不唤醒，退出时不持有管理器。
    async fn reap(weak: Weak<Self>) {
        loop {
            let deadline = {
                let Some(owner) = weak.upgrade() else { return };
                let mut state = owner.state.lock();
                while state.idle.back().is_some_and(|v| v.since.elapsed() >= IDLE) {
                    state.idle.pop_back();
                }
                let Some(last) = state.idle.back() else {
                    state.reaping = false;
                    return;
                };
                last.since + IDLE
            };
            tokio::time::sleep_until(deadline).await;
        }
    }

    #[cfg(test)]
    pub fn frozen(&self, id: &str) -> bool {
        self.state
            .lock()
            .requests
            .get(id)
            .is_some_and(|p| p.observed.is_some())
    }

    #[cfg(test)]
    pub fn counts(&self) -> (usize, usize) {
        let state = self.state.lock();
        let guests = state
            .idle
            .iter()
            .filter(|v| matches!(v.value, Idle::Manual(_)))
            .count();
        (state.requests.len(), guests)
    }

    #[cfg(test)]
    pub fn program_hits(&self) -> usize {
        self.state.lock().program_hits
    }

    #[cfg(test)]
    pub fn idle_programs(&self) -> usize {
        self.state
            .lock()
            .idle
            .iter()
            .filter(|v| matches!(v.value, Idle::Program(_)))
            .count()
    }
}

impl Ticket {
    /// 宿主在读完本次装配快照后才知道目标。沿用请求原来的取消信号，只能绑定一次。
    pub(super) fn bind(&mut self, target: Target) -> Result<()> {
        let mut state = self.owner.state.lock();
        self.check()?;
        let lane = state.lane_for(&target);
        let pending = state
            .requests
            .get_mut(&self.id)
            .ok_or(PluginError::Cancelled)?;
        if pending.target.is_some() {
            return Err(PluginError::Conflict);
        }
        pending.target = Some(target);
        pending.lane = Some(lane.clone());
        self.lane = Some(lane);
        Ok(())
    }

    /// 一旦将数据交给某条链路，该选择或任一端的撤销都要终止整次请求。
    /// 登记后还会用持久状态核验，补上绑定快照至登记完成之间的变化。
    pub(super) fn watch_list(&self) -> Result<WatchList> {
        let mut state = self.owner.state.lock();
        self.check()?;
        let pending = state
            .requests
            .get_mut(&self.id)
            .ok_or(PluginError::Cancelled)?;
        Ok(pending
            .observed
            .get_or_insert_with(Default::default)
            .clone())
    }

    pub(super) async fn reacquire(
        &self,
        target: &Target,
        extension: bool,
        reservation: Reservation,
    ) -> Result<Slot> {
        let key = extension.then_some(target);
        match reservation {
            Reservation::Borrow(pool) => self.owner.borrow_slot(&pool, key, extension),
            Reservation::Group(count) => {
                self.wait(self.owner.reserve_group(key, extension, count))
                    .await
            }
            Reservation::Automation(count) => {
                self.wait(self.owner.reserve_automation(target, count))
                    .await
            }
        }
    }

    pub fn receiver(&self) -> watch::Receiver<bool> {
        self.rx.clone()
    }

    /// 模型适配器以丢弃请求 Future 响应取消。后台任务只能持有接收端，
    /// 保证 Future 中的登记凭据释放后，仍在解释执行的实例能观察到通道关闭。
    pub fn cancel_probe(&self) -> impl Fn() -> bool + Send + 'static {
        let rx = self.receiver();
        move || cancelled(&rx)
    }

    pub fn cancelled(&self) -> bool {
        cancelled(&self.rx)
    }

    pub fn check(&self) -> Result<()> {
        if self.cancelled() {
            Err(PluginError::Cancelled)
        } else {
            Ok(())
        }
    }

    // 等待文件选择器提供的数据、实例和全局资源时也能取消。
    pub async fn wait<T>(&self, future: impl Future<Output = Result<T>>) -> Result<T> {
        let mut rx = self.rx.clone();
        self.check()?;
        tokio::select! {
            biased;
            _ = rx.changed() => Err(PluginError::Cancelled),
            result = future => result,
        }
    }

    pub async fn serialize(&self) -> Result<tokio::sync::OwnedMutexGuard<()>> {
        let lane = self.lane.clone().ok_or(PluginError::Conflict)?;
        if HOST_CALLBACK.try_with(|_| ()).is_ok() {
            self.check()?;
            return lane.try_lock_owned().map_err(|_| busy_callback());
        }
        self.wait(async move { Ok(lane.lock_owned().await) }).await
    }

    /// 原申请撤回时同步通知已经执行的服务。仅取消同一次登记，不能误伤复用编号的请求。
    pub(super) fn canceller(&self) -> impl FnOnce() + Send + 'static {
        let owner = Arc::downgrade(&self.owner);
        let id = self.id.clone();
        let expected = self.receiver();
        move || {
            if let Some(owner) = owner.upgrade() {
                let state = owner.state.lock();
                if state
                    .requests
                    .get(&id)
                    .is_some_and(|p| expected.same_channel(&p._registration.receiver()))
                {
                    owner.signals.cancel(&id);
                }
            }
        }
    }

    pub fn before_commit(&mut self) -> Result<()> {
        let mut state = self.owner.state.lock();
        self.check()?;
        state.requests.remove(&self.id);
        self.finished = true;
        Ok(())
    }

    pub fn invalidate(&self, id: &str, revision: &str) {
        self.invalidate_matching(|t| t.id == id && t.revision == revision);
    }

    pub(super) fn invalidate_matching(&self, old: impl Fn(&Target) -> bool + Copy) {
        let mut state = self.owner.state.lock();
        state.idle.retain(|v| !old(&v.key));
        for (request_id, request) in &state.requests {
            if request.target.as_ref().is_some_and(old)
                || request
                    .observed
                    .as_ref()
                    .is_some_and(|list| list.lock().iter().any(old))
            {
                self.owner.signals.cancel(request_id);
            }
        }
    }

    /// 取消、异常、中断或掉出作用域都不能把内容送回缓存。
    // 提前返回时也要先释放 value，再释放名额。形参按逆序析构。
    pub fn complete(&mut self, mut slot: Slot, value: Idle) -> Result<()> {
        let mut state = self.owner.state.lock();
        self.check()?;
        let key = state
            .requests
            .remove(&self.id)
            .and_then(|request| request.target)
            .ok_or(PluginError::Conflict)?;
        self.finished = true;
        // 同一修订可并行运行多项扩展，结束后至多留一份程序。
        state.idle.retain(|v| v.key != key);
        // 与交还实例同步归还计数，出错路径由 Slot::drop 兜底。
        state.checked_out -= 1;
        slot.owner = None;
        state.idle.push_front(Cached {
            key,
            value,
            since: Instant::now(),
        });
        if !state.reaping {
            state.reaping = true;
            tokio::spawn(Execution::reap(Arc::downgrade(&self.owner)));
        }
        Ok(())
    }
}

fn cancelled(rx: &watch::Receiver<bool>) -> bool {
    *rx.borrow() || rx.has_changed().is_err()
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if !self.finished {
            self.owner.state.lock().requests.remove(&self.id);
        }
    }
}
