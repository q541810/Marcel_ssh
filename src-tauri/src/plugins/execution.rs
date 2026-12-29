//! 每个调用先登记，再等待同一实例和全局资源。停用不排在运行队列尾部，
//! 新修订提交时，正在执行和仍在排队的旧修订一起失去调用权。
use std::collections::{HashMap, VecDeque};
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
// 资源预算针对同时在内存中的实例，不限制用户安装或启用的插件个数。
pub(super) const SLOTS: usize = if cfg!(mobile) { 2 } else { 4 };

#[derive(Clone, PartialEq, Eq)]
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

struct Pending {
    _registration: Registration,
    target: Option<Target>,
    lane: Option<Arc<AsyncMutex<()>>>,
}

pub(super) struct Execution {
    signals: CancellationRegistry,
    state: Mutex<State>,
    capacity: Arc<Semaphore>,
}

/// 持有到阻塞任务真正结束，避免丢弃 await 提前归还名额。
pub(super) struct Slot {
    _permit: OwnedSemaphorePermit,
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
        Arc::new(Self {
            signals: CancellationRegistry::new(),
            state: Mutex::default(),
            capacity: Arc::new(Semaphore::new(SLOTS)),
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
        let lane = target.as_ref().map(|key| {
            state
                .requests
                .values()
                .find(|task| task.target.as_ref() == Some(key))
                .and_then(|job| job.lane.clone())
                .unwrap_or_default()
        });
        state.requests.insert(
            id.clone(),
            Pending {
                _registration: registration,
                target,
                lane: lane.clone(),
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
        state.idle.clear();
    }

    pub async fn reserve(self: &Arc<Self>, key: Option<&Target>) -> Result<Slot> {
        self.checkout(key, false).await
    }

    pub async fn reserve_extension(self: &Arc<Self>, key: &Target) -> Result<Slot> {
        self.checkout(Some(key), true).await
    }

    async fn checkout(self: &Arc<Self>, key: Option<&Target>, extension: bool) -> Result<Slot> {
        let permit = self
            .capacity
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| PluginError::Cancelled)?;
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
        let room = SLOTS - state.checked_out;
        state.idle.truncate(room);
        Ok(Slot {
            _permit: permit,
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
        self.wait(async move { Ok(lane.lock_owned().await) }).await
    }

    pub fn before_commit(&mut self) -> Result<()> {
        let mut state = self.owner.state.lock();
        self.check()?;
        state.requests.remove(&self.id);
        self.finished = true;
        Ok(())
    }

    pub fn invalidate(&self, id: &str, revision: &str) {
        let mut state = self.owner.state.lock();
        let old = |t: &Target| t.id == id && t.revision == revision;
        state.idle.retain(|v| !old(&v.key));
        for (request_id, request) in &state.requests {
            if request.target.as_ref().is_some_and(old) {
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
