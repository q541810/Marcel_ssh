//! GUI 进程共用一个调度器。定时器只保存下次唤醒时间，事件只保存种类。
//! 不注册系统作业，不保留 WASM 实例，不把 SSH 或文件句柄交给插件。
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::OnceLock;
use std::time::Duration;

use futures::{future::BoxFuture, stream::FuturesUnordered, StreamExt};
use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio::time::{sleep_until, Instant};

use super::execution::Target;
use super::{
    manager::blocking, AutomationEvent, ExtensionCall, ExtensionContext, ExtensionTarget,
    Installed, PluginError, PluginManager,
};

impl AutomationEvent {
    /// 安装预检和实际交付共用，防止将来新增的宿主事件信息意外进入客体。
    pub(super) fn input(self) -> serde_json::Value {
        serde_json::json!({ "event": self })
    }
}

#[derive(Default)]
struct Pending {
    started: bool,
    closed: bool,
    refresh: bool,
    events: VecDeque<(AutomationEvent, i64)>,
    sequence: i64,
    // 新修订的自动化只接受此位置之后的事件。长任务有自己的登记序号。
    automation_after: i64,
}

#[derive(Default)]
pub(super) struct Signals {
    pending: Mutex<Pending>,
    wake: Notify,
    // 不跨启动沿用。普通自动化及未等待事件的手机无需为长任务访问数据库。
    job_owner: OnceLock<String>,
}

enum Signal {
    Stop,
    Refresh,
    Events(VecDeque<(AutomationEvent, i64)>),
}

impl Signals {
    fn start(&self) -> bool {
        let mut pending = self.pending.lock();
        if pending.closed || pending.started {
            return false;
        }
        pending.started = true;
        pending.refresh = true;
        true
    }

    fn push(&self, event: AutomationEvent) {
        let mut pending = self.pending.lock();
        // 定时只由本机时钟触发。同类事件合并，批量上传也不会积攒无限队列。
        if pending.closed || event == AutomationEvent::Timer {
            return;
        }
        // 保持最近一次变化的顺序。例如连接、断开、再连接以后最后看到的是连接。
        pending.events.retain(|(e, _)| *e != event);
        pending.sequence += 1;
        let seq = pending.sequence;
        pending.events.push_back((event, seq));
        self.wake.notify_one();
    }

    pub(super) fn job_owner(&self) -> Option<&str> {
        self.job_owner.get().map(String::as_str)
    }

    /// 和 push 共用顺序。已经发生但尚在排队的事件不能继续刚提交的等待。
    pub(super) fn arm_job(&self) -> super::Result<(&str, i64)> {
        let pending = self.pending.lock();
        if pending.closed {
            return Err(PluginError::Cancelled);
        }
        let owner = self
            .job_owner
            .get_or_init(|| uuid::Uuid::new_v4().to_string());
        Ok((owner, pending.sequence))
    }

    pub(super) fn changed(&self) {
        let mut pending = self.pending.lock();
        pending.automation_after = pending.sequence;
        // 未登记长任务时直接丢弃旧事件。已有等待时，其他包改设置不能吞掉
        // 已经发生但尚未交付的信号。队列仍然每种事件最多保留一项。
        if self.job_owner().is_none() {
            pending.events.clear();
        }
        pending.refresh = true;
        self.wake.notify_one();
    }

    fn current_events(
        &self,
        events: VecDeque<(AutomationEvent, i64)>,
    ) -> VecDeque<AutomationEvent> {
        let after = self.pending.lock().automation_after;
        events
            .into_iter()
            .filter_map(|(event, sequence)| (sequence > after).then_some(event))
            .collect()
    }

    pub(super) fn stop(&self) {
        self.pending.lock().closed = true;
        self.wake.notify_one();
    }

    fn take(&self) -> Signal {
        let mut pending = self.pending.lock();
        if pending.closed {
            Signal::Stop
        } else if std::mem::take(&mut pending.refresh) {
            Signal::Refresh
        } else {
            Signal::Events(std::mem::take(&mut pending.events))
        }
    }
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct Key {
    target: Target,
    entry: String,
}

struct Timer {
    period: Duration,
    next: Instant,
}

impl Timer {
    fn new(seconds: u32, now: Instant) -> Self {
        let period = Duration::from_secs(seconds.into());
        Self {
            period,
            next: now + period,
        }
    }

    fn tick(&mut self, now: Instant) -> bool {
        if now < self.next {
            return false;
        }
        // 设备休眠错过整个周期时直接重新计时，不集中补跑。
        let due = now.duration_since(self.next) < self.period;
        self.next = now + self.period;
        due
    }
}

struct Subscription {
    event: AutomationEvent,
    timer: Option<Timer>,
}

struct Request {
    key: Key,
    event: AutomationEvent,
    expires: Option<Instant>,
}

impl Request {
    async fn run(self, host: PluginManager) -> Target {
        let target = ExtensionTarget {
            id: self.key.target.id.clone(),
            revision: self.key.target.revision.clone(),
            selection: None,
        };
        // 复用受控的扩展调用。通知没有文件选择器，返回内容不执行、也不上屏。
        let expires = self.expires;
        let result = host
            .invoke_extension_checked(
                &target,
                ExtensionCall::Automation(&self.key.entry),
                self.event.input(),
                ExtensionContext::default(),
                // 等候解释器或加载包时也可能错过这一拍。
                Some(Box::pin(async move {
                    if expires.is_some_and(|deadline| Instant::now() >= deadline) {
                        Err(PluginError::Cancelled)
                    } else {
                        Ok(())
                    }
                })),
            )
            .await;
        if matches!(result, Err(PluginError::Conflict)) {
            // 另一进程切换了同一份安装，丢掉本次调用，重新读声明。
            host.registry.automations.changed();
        }
        self.key.target
    }
}

#[derive(Default)]
struct Schedule {
    subscriptions: HashMap<Key, Subscription>,
    queue: VecDeque<Request>,
    busy: HashSet<Target>,
    jobs: FuturesUnordered<BoxFuture<'static, Target>>,
}

impl Schedule {
    fn replace(&mut self, items: Vec<Installed>, now: Instant) {
        let mut current = HashMap::new();
        for item in items {
            let Some(services) = item.manifest.services else {
                continue;
            };
            for trigger in services.automations {
                if !item.grants.contains(&trigger.permission()) {
                    continue;
                }
                let key = Key {
                    target: Target {
                        id: item.manifest.id.clone(),
                        revision: item.revision.clone(),
                    },
                    entry: trigger.id,
                };
                // 修改其他插件不应重置此任务的周期，也不取消已在运行的调用。
                let subscription =
                    self.subscriptions
                        .remove(&key)
                        .unwrap_or_else(|| Subscription {
                            event: trigger.event,
                            timer: trigger.interval_seconds.map(|secs| Timer::new(secs, now)),
                        });
                current.insert(key, subscription);
            }
        }
        self.queue
            .retain(|request| current.contains_key(&request.key));
        self.subscriptions = current;
    }

    fn enqueue(&mut self, events: VecDeque<AutomationEvent>, now: Instant) -> Option<Instant> {
        // 每个入口只排最新的一次。慢任务不能积攒旧事件，排队错过周期也不补发。
        self.queue.retain(|request| {
            request.expires.is_none_or(|deadline| now < deadline)
                && !events.contains(&request.event)
        });
        for event in events {
            for (key, subscription) in &self.subscriptions {
                if subscription.event == event {
                    self.queue.push_back(Request {
                        key: key.clone(),
                        event,
                        expires: None,
                    });
                }
            }
        }
        let mut wake = None;
        for (key, subscription) in &mut self.subscriptions {
            let Some(timer) = &mut subscription.timer else {
                continue;
            };
            if timer.tick(now) {
                self.queue.push_back(Request {
                    key: key.clone(),
                    event: subscription.event,
                    expires: Some(timer.next),
                });
            }
            wake = Some(timer.next.min(wake.unwrap_or(timer.next)));
        }
        wake
    }

    fn dispatch(&mut self, host: &PluginManager) {
        // 同一插件按事件先后执行。这里只限制排队任务数，实际名额由执行器按调用链计。
        while self.jobs.len() < host.execution.automation_limit {
            let Some(index) = self
                .queue
                .iter()
                .position(|r| !self.busy.contains(&r.key.target))
            else {
                break;
            };
            let Some(request) = self.queue.remove(index) else {
                break;
            };
            self.busy.insert(request.key.target.clone());
            self.jobs.push(Box::pin(request.run(host.clone())));
        }
    }
}

impl PluginManager {
    pub(crate) fn notify_automation(&self, event: AutomationEvent) {
        self.registry.automations.push(event);
    }

    /// 只随 GUI 进程启动一次。没有定时任务时只等通知，空库不轮询。
    pub(crate) async fn run_automations(self) {
        let signals = &self.registry.automations;
        if !signals.start() {
            return;
        }
        let mut schedule = Schedule::default();
        let mut retry = None;
        loop {
            let events = match signals.take() {
                Signal::Stop => return,
                Signal::Refresh => {
                    let db = self.registry.clone();
                    match blocking(move || db.automation_snapshot()).await {
                        Ok(items) => {
                            schedule.replace(items, Instant::now());
                            retry = None;
                        }
                        Err(error) => {
                            schedule = Schedule::default();
                            retry = matches!(error, PluginError::Storage)
                                .then(|| Instant::now() + Duration::from_secs(30));
                        }
                    }
                    continue;
                }
                Signal::Events(events) => events,
            };
            if !events.is_empty() && signals.job_owner().is_some() {
                self.wake_jobs(&events).await;
            }
            // 读取失败时没有活动自动化。恢复前不投递旧通知，也不沿用旧授权。
            if retry.is_some_and(|deadline| Instant::now() >= deadline) {
                signals.changed();
                continue;
            }
            let deadline =
                retry.or_else(|| schedule.enqueue(signals.current_events(events), Instant::now()));
            schedule.dispatch(&self);
            tokio::select! {
                _ = signals.wake.notified() => {},
                _ = async {
                    if let Some(at) = deadline {
                        sleep_until(at).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {},
                Some(done) = schedule.jobs.next(), if !schedule.jobs.is_empty() => {
                    schedule.busy.remove(&done);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
