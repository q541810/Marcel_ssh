//! 同步轮次的调度：什么时候该跑哪一轮。**纯逻辑**——时间由调用方传入，不碰真实时钟，单测直接钉。
//!
//! [`manager`] 的 actor 每次醒来先问 [`Scheduler::take_due`]，跑完一轮再用 [`Scheduler::after_round`]
//! 记账（成功重排周期、失败退避）；一轮把对端的增量段读满了、还有剩余时再调
//! [`Scheduler::follow_up_soon`]，下一轮紧接着来，不等周期计时。
//!
//! [`manager`]: super::manager

use std::time::Duration;

use tokio::time::Instant;

use super::engine::RoundKind;

/// 定时参数（测试里换成很短的）。
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// 前端一直不来调 `sync_now` 时，多久后兜底开始首轮。
    pub gate: Duration,
    /// 本机改动的防抖。
    pub debounce: Duration,
    /// SSH 通知只需合并同批文件，无需等本机编辑停下。
    pub remote_delay: Duration,
    /// 连续改动时防抖最多推迟多久（拖滑块这种会不停触发）。
    pub debounce_max: Duration,
    /// 有数据往来后提前复查，无新数据时逐步回到空闲周期。
    pub active: Duration,
    /// 空闲时完整一轮的周期。
    pub periodic: Duration,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    /// 一轮把增量段读满了、对端还有剩余时，隔多久开下一轮（不等周期计时）。
    pub follow_up: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            gate: Duration::from_secs(15),
            debounce: Duration::from_millis(150),
            remote_delay: Duration::from_millis(50),
            debounce_max: Duration::from_secs(5),
            active: Duration::from_secs(10),
            periodic: Duration::from_secs(60),
            backoff_min: Duration::from_secs(5),
            backoff_max: Duration::from_secs(300),
            follow_up: Duration::from_secs(1),
        }
    }
}

/// 什么时候该跑哪种轮次。
pub struct Scheduler {
    timing: Timing,
    started: Instant,
    ready: bool,
    dirty_since: Option<Instant>,
    last_change: Option<Instant>,
    next_full: Option<Instant>,
    next_remote: Option<Instant>,
    interval: Duration,
    backoff: Option<Duration>,
    retry_at: Option<Instant>,
}

impl Scheduler {
    pub fn new(timing: Timing, now: Instant) -> Self {
        Scheduler {
            timing,
            started: now,
            ready: false,
            dirty_since: None,
            last_change: None,
            next_full: None,
            next_remote: None,
            interval: timing.periodic,
            backoff: None,
            retry_at: None,
        }
    }

    /// 前端来过了（第一次 `sync_now`）：之后的轮次不再等兜底计时。
    pub fn mark_ready(&mut self) {
        self.ready = true;
    }

    pub fn is_ready(&self) -> bool {
        self.ready
    }

    /// 同步刚开启 / 刚停止：计时重来。开启意味着前端就在眼前，直接算 ready。
    pub fn reset(&mut self, enabled: bool, now: Instant) {
        self.dirty_since = None;
        self.last_change = None;
        self.backoff = None;
        self.retry_at = None;
        self.next_full = enabled.then(|| now + self.timing.periodic);
        self.next_remote = None;
        self.interval = self.timing.periodic;
        if enabled {
            self.ready = true;
        }
    }

    pub fn on_local_change(&mut self, now: Instant) {
        self.dirty_since.get_or_insert(now);
        self.last_change = Some(now);
    }

    /// 从第一条通知计时，连续通知也不会饿死定时检查。
    pub fn on_remote_change(&mut self, now: Instant) {
        self.next_remote
            .get_or_insert(now + self.timing.remote_delay);
    }

    fn dirty_deadline(&self) -> Option<Instant> {
        let (since, last) = (self.dirty_since?, self.last_change?);
        Some((last + self.timing.debounce).min(since + self.timing.debounce_max))
    }

    /// 下一次需要醒来的时刻；`None` = 没有计划中的轮次。
    pub fn next_wake(&self) -> Option<Instant> {
        if !self.ready {
            return Some(self.started + self.timing.gate);
        }
        let floor = self.retry_at;
        let clamp = |t: Instant| floor.map_or(t, |f| t.max(f));
        let candidates = [self.next_full, self.next_remote, self.dirty_deadline()];
        candidates.into_iter().flatten().map(clamp).min()
    }

    /// 取走到点的轮次（会清掉对应的待办标记）。
    pub fn take_due(&mut self, now: Instant) -> Option<RoundKind> {
        if !self.ready {
            if now >= self.started + self.timing.gate {
                self.ready = true; // 兜底：前端没来，自己上
                return Some(RoundKind::Full);
            }
            return None;
        }
        if self.retry_at.is_some_and(|t| now < t) {
            return None;
        }
        if self.next_full.is_some_and(|t| now >= t) {
            self.dirty_since = None;
            self.last_change = None;
            return Some(RoundKind::Full);
        }
        if self.next_remote.is_some_and(|t| now >= t) {
            self.next_remote = None;
            return Some(RoundKind::Remote);
        }
        if self.dirty_deadline().is_some_and(|t| now >= t) {
            self.dirty_since = None;
            self.last_change = None;
            return Some(RoundKind::Local);
        }
        None
    }

    /// 一轮跑完（不论谁触发的）。失败按指数退避，成功重新计时。
    pub fn after_round(&mut self, kind: RoundKind, ok: bool, now: Instant) {
        if kind != RoundKind::Local {
            // 完整轮次和通知轮次都会先捕获所有本机改动，且已处理之前积累的通知。
            self.next_remote = None;
            // 不清的话，退避期间攒下的脏标记会在成功之后把下一轮提前到「别处改了东西」的时刻，
            // 白跑一轮（内容为空，但会碰网络）。
            self.dirty_since = None;
            self.last_change = None;
        }
        if ok {
            self.backoff = None;
            self.retry_at = None;
            if kind == RoundKind::Full {
                self.interval = self.interval.saturating_mul(2).min(self.timing.periodic);
                self.next_full = Some(now + self.interval);
            }
            return;
        }
        let next = match self.backoff {
            None => self.timing.backoff_min,
            Some(b) => (b * 2).min(self.timing.backoff_max),
        };
        self.backoff = Some(next);
        let retry = now + next;
        self.retry_at = Some(retry);
        self.interval = self.timing.periodic;
        // 失败后的重试一律走完整一轮（它会顺带把没传上去的补传）
        self.next_full = Some(retry);
    }

    /// 成功上传或收到数据后短期加快复查。连续本机上传不能把已排好的拉取一直往后推。
    pub fn after_transfer(&mut self, now: Instant) {
        self.interval = self.timing.active.min(self.timing.periodic);
        self.advance_full(now + self.interval);
    }

    /// 上一轮把增量段读满了、对端还有剩余：下一轮很快就来，不等周期计时。
    ///
    /// 只会提前，不会把已经排好的轮次推后；失败后的退避下限（`retry_at`）照常生效。留一小段
    /// 间隔而不是 0：这一轮期间排队的用户命令（比如「把对话档关掉」）先被处理，再接着读。
    pub fn follow_up_soon(&mut self, now: Instant) {
        self.advance_full(now + self.timing.follow_up);
    }

    fn advance_full(&mut self, at: Instant) {
        if self.next_full.map_or(true, |t| at < t) {
            self.next_full = Some(at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timing() -> Timing {
        Timing {
            gate: Duration::from_secs(15),
            debounce: Duration::from_secs(2),
            remote_delay: Duration::from_secs(2),
            debounce_max: Duration::from_secs(10),
            active: Duration::from_secs(10),
            periodic: Duration::from_secs(60),
            backoff_min: Duration::from_secs(5),
            backoff_max: Duration::from_secs(40),
            follow_up: Duration::from_secs(1),
        }
    }

    fn at(base: Instant, secs: u64) -> Instant {
        base + Duration::from_secs(secs)
    }

    #[test]
    fn nothing_runs_before_the_frontend_arrives_except_the_gate_fallback() {
        let t0 = Instant::now();
        let mut s = Scheduler::new(timing(), t0);
        // 启动后本机改了东西：也不能跑（落地事件会丢）
        s.on_local_change(t0);
        assert_eq!(s.next_wake(), Some(at(t0, 15)), "只等兜底计时");
        assert_eq!(s.take_due(at(t0, 5)), None);
        assert_eq!(s.take_due(at(t0, 14)), None);
        // 兜底到点：自己上，跑完整一轮
        assert_eq!(s.take_due(at(t0, 15)), Some(RoundKind::Full));
        assert!(s.is_ready());
    }

    #[test]
    fn frontend_arrival_opens_the_gate_and_a_full_round_follows_every_period() {
        let t0 = Instant::now();
        let mut s = Scheduler::new(timing(), t0);
        s.mark_ready();
        assert_eq!(
            s.next_wake(),
            None,
            "ready 之后还没排过完整一轮：由调用方的 sync_now 先跑"
        );
        s.after_round(RoundKind::Full, true, at(t0, 1));
        assert_eq!(s.next_wake(), Some(at(t0, 61)));
        assert_eq!(s.take_due(at(t0, 30)), None);
        assert_eq!(s.take_due(at(t0, 61)), Some(RoundKind::Full));
    }

    #[test]
    fn local_changes_debounce_but_cannot_be_postponed_forever() {
        let t0 = Instant::now();
        let mut s = Scheduler::new(timing(), t0);
        s.mark_ready();
        s.after_round(RoundKind::Full, true, t0);

        s.on_local_change(at(t0, 10));
        assert_eq!(s.next_wake(), Some(at(t0, 12)), "2 秒防抖");
        // 又改了：往后推
        s.on_local_change(at(t0, 11));
        assert_eq!(s.next_wake(), Some(at(t0, 13)));
        // 一直在改（拖滑块）：从第一次改动起最多推迟 10 秒
        for secs in 12..=25 {
            s.on_local_change(at(t0, secs));
        }
        assert_eq!(s.next_wake(), Some(at(t0, 20)));
        assert_eq!(s.take_due(at(t0, 19)), None);
        assert_eq!(s.take_due(at(t0, 20)), Some(RoundKind::Local));
        assert_eq!(s.take_due(at(t0, 20)), None, "取走后待办清空");
    }

    #[test]
    fn remote_hints_coalesce_without_bypassing_gate_or_retry() {
        let t = Instant::now();
        let mut s = Scheduler::new(timing(), t);
        s.on_remote_change(t);
        assert_eq!(s.next_wake(), Some(at(t, 15)));
        s.reset(true, t);
        s.on_remote_change(at(t, 1));
        s.on_remote_change(at(t, 2));
        assert_eq!(s.take_due(at(t, 3)), Some(RoundKind::Remote));
        s.after_round(RoundKind::Remote, false, at(t, 3));
        s.on_remote_change(at(t, 4));
        assert_eq!(s.next_wake(), Some(at(t, 8)));
        assert_eq!(s.take_due(at(t, 7)), None);
        assert_eq!(s.take_due(at(t, 8)), Some(RoundKind::Full));
        s.after_round(RoundKind::Full, true, at(t, 8));
        assert_eq!(s.next_wake(), Some(at(t, 68)));
    }

    #[test]
    fn remote_bursts_do_not_move_the_full_check_or_consume_local_uploads_early() {
        let t = Instant::now();
        let mut s = Scheduler::new(Timing::default(), t);
        s.reset(true, t);
        s.on_remote_change(t);
        s.on_remote_change(t + Duration::from_millis(40));
        let due = t + Duration::from_millis(50);
        assert_eq!(s.next_wake(), Some(due));
        assert_eq!(s.take_due(due), Some(RoundKind::Remote));
        s.after_round(RoundKind::Remote, true, due);
        assert_eq!(s.next_wake(), Some(at(t, 60)));

        s.on_local_change(at(t, 1));
        s.on_remote_change(at(t, 1) + Duration::from_millis(120));
        let upload = at(t, 1) + Duration::from_millis(150);
        assert_eq!(s.take_due(upload), Some(RoundKind::Local));
        s.after_round(RoundKind::Local, true, upload);
        assert_eq!(s.take_due(at(t, 2)), Some(RoundKind::Remote));
        s.after_round(RoundKind::Remote, true, at(t, 2));
        s.on_remote_change(at(t, 60));
        assert_eq!(s.take_due(at(t, 60)), Some(RoundKind::Full));
        s.after_round(RoundKind::Full, true, at(t, 60));
        assert_eq!(s.next_wake(), Some(at(t, 120)));
    }

    #[test]
    fn defaults_upload_promptly_then_slow_down_after_idle_rounds() {
        let t = Instant::now();
        let mut s = Scheduler::new(Timing::default(), t);
        s.reset(true, t);
        s.on_local_change(t);
        assert_eq!(s.next_wake(), Some(t + Duration::from_millis(150)));
        for second in 1..=5 {
            s.on_local_change(at(t, second));
        }
        assert_eq!(s.take_due(at(t, 5)), Some(RoundKind::Local));
        s.after_round(RoundKind::Local, true, at(t, 5));
        assert_eq!(s.next_wake(), Some(at(t, 60)), "空跑不应加快检查");
        s.after_transfer(at(t, 5));
        s.after_transfer(at(t, 9));
        assert_eq!(s.next_wake(), Some(at(t, 15)), "连续上传不能推后拉取");
        for (now, next) in [(15, 35), (35, 75), (75, 135), (135, 195)] {
            assert_eq!(s.take_due(at(t, now)), Some(RoundKind::Full));
            s.after_round(RoundKind::Full, true, at(t, now));
            assert_eq!(s.next_wake(), Some(at(t, next)));
        }
        s.after_transfer(at(t, 135));
        s.follow_up_soon(at(t, 135));
        assert_eq!(s.next_wake(), Some(at(t, 136)), "有积压仍优先追平");
        s.after_round(RoundKind::Full, false, at(t, 136));
        assert_eq!(s.next_wake(), Some(at(t, 141)));
        s.after_round(RoundKind::Full, true, at(t, 141));
        assert_eq!(s.next_wake(), Some(at(t, 201)));
    }

    #[test]
    fn failures_back_off_exponentially_and_success_resets() {
        let t0 = Instant::now();
        let mut s = Scheduler::new(timing(), t0);
        s.mark_ready();

        s.after_round(RoundKind::Full, false, at(t0, 0));
        assert_eq!(s.next_wake(), Some(at(t0, 5)));
        assert_eq!(s.take_due(at(t0, 4)), None);
        assert_eq!(s.take_due(at(t0, 5)), Some(RoundKind::Full));

        s.after_round(RoundKind::Full, false, at(t0, 5));
        assert_eq!(s.next_wake(), Some(at(t0, 15)), "5 → 10 秒");
        s.after_round(RoundKind::Full, false, at(t0, 15));
        assert_eq!(s.next_wake(), Some(at(t0, 35)), "→ 20 秒");
        s.after_round(RoundKind::Full, false, at(t0, 35));
        assert_eq!(s.next_wake(), Some(at(t0, 75)), "→ 40 秒（封顶）");
        s.after_round(RoundKind::Full, false, at(t0, 75));
        assert_eq!(s.next_wake(), Some(at(t0, 115)), "封顶后不再增长");

        // 退避期间本机又改了东西：也要等退避结束
        s.on_local_change(at(t0, 76));
        assert!(s.next_wake().unwrap() >= at(t0, 115));

        s.after_round(RoundKind::Full, true, at(t0, 115));
        assert_eq!(s.next_wake(), Some(at(t0, 175)), "成功：回到 60 秒周期");
        s.after_round(RoundKind::Full, false, at(t0, 120));
        assert_eq!(s.next_wake(), Some(at(t0, 125)), "退避从头开始");
    }

    #[test]
    fn enabling_starts_the_clock_and_disabling_clears_it() {
        let t0 = Instant::now();
        let mut s = Scheduler::new(timing(), t0);
        s.reset(true, at(t0, 100));
        assert!(s.is_ready());
        assert_eq!(s.next_wake(), Some(at(t0, 160)));
        s.on_local_change(at(t0, 101));
        s.reset(false, at(t0, 200));
        assert_eq!(s.next_wake(), None, "停止同步后没有任何计划中的轮次");
    }

    #[test]
    fn a_full_slice_pulls_the_next_round_forward_and_never_pushes_it_back() {
        let t0 = Instant::now();
        let mut s = Scheduler::new(timing(), t0);
        s.mark_ready();
        s.after_round(RoundKind::Full, true, t0);
        assert_eq!(s.next_wake(), Some(at(t0, 60)));

        // 这一轮把增量段读满了、对端还有剩余：1 秒后接着读，不等 60 秒周期
        s.follow_up_soon(at(t0, 20));
        assert_eq!(s.next_wake(), Some(at(t0, 21)));
        assert_eq!(s.take_due(at(t0, 20)), None);
        assert_eq!(s.take_due(at(t0, 21)), Some(RoundKind::Full));
        // 再排一次只会更早，不会把已经排好的轮次推后
        s.after_round(RoundKind::Full, true, at(t0, 22));
        s.follow_up_soon(at(t0, 22));
        s.follow_up_soon(at(t0, 30));
        assert_eq!(s.next_wake(), Some(at(t0, 23)));
        // 留的间隔比周期短得多，否则等于没排
        let d = Timing::default();
        assert!(d.follow_up < d.periodic);
    }

    #[test]
    fn a_follow_up_never_cuts_a_failure_backoff_short() {
        let t0 = Instant::now();
        let mut s = Scheduler::new(timing(), t0);
        s.mark_ready();
        s.after_round(RoundKind::Full, false, t0);
        s.follow_up_soon(at(t0, 1));
        assert_eq!(s.next_wake(), Some(at(t0, 5)), "退避结束之前不跑");
        assert_eq!(s.take_due(at(t0, 4)), None);
        assert_eq!(s.take_due(at(t0, 5)), Some(RoundKind::Full));
    }
}
