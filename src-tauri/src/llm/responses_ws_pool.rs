//! 会话跨任务复用同一条连接。只在签出/归还时持锁，网络 IO 和预热都在锁外。
use std::{collections::HashMap, future::Future, sync::LazyLock, time::Duration};

use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use tokio::{sync::oneshot, time::Instant};
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};

use super::responses_ws_frame::{Key, Previous};

const MAX_CONNECTIONS: usize = 16;
const IDLE: Duration = Duration::from_secs(300);
const COOLDOWN: Duration = Duration::from_secs(300);

pub(super) struct Connection {
    pub socket: WebSocketStream<reqwest::Upgraded>,
    pub started: Instant,
    pub max_bytes: Option<usize>,
    pub previous: Option<Previous>,
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub(super) enum Feature {
    Upgrade,
    Lite,
    Prewarm,
}

type Pickup = oneshot::Sender<Connection>;

enum Slot {
    Busy,
    Parked {
        route: Key,
        since: Instant,
        pickup: oneshot::Sender<Pickup>,
    },
}

#[derive(Default)]
struct Pool {
    slots: HashMap<Key, Slot>,
    cooldowns: HashMap<(Feature, Key), Instant>,
}

static POOL: LazyLock<Mutex<Pool>> = LazyLock::new(Default::default);

pub(super) fn cooling(feature: Feature, key: Key) -> bool {
    POOL.lock()
        .cooldowns
        .get(&(feature, key))
        .is_some_and(|until| *until > Instant::now())
}

pub(super) fn defer(feature: Feature, key: Key) {
    let mut pool = POOL.lock();
    pool.cooldowns.retain(|_, until| *until > Instant::now());
    if pool.cooldowns.len() >= MAX_CONNECTIONS * 4 {
        let oldest = pool
            .cooldowns
            .iter()
            .min_by_key(|(_, t)| **t)
            .map(|(k, _)| *k);
        if let Some(k) = oldest {
            pool.cooldowns.remove(&k);
        }
    }
    pool.cooldowns
        .insert((feature, key), Instant::now() + COOLDOWN);
}

/// 前台独占连接。manager 取消会直接 drop 请求 future，未完成的连接和基线不会归还。
pub(super) struct Lease {
    lane: Key,
    route: Key,
    held: bool,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.held {
            POOL.lock().slots.remove(&self.lane);
        }
    }
}

impl Lease {
    pub async fn acquire(lane: Key, route: Key) -> Option<(Self, Option<Connection>)> {
        let parked = {
            let mut pool = POOL.lock();
            let slots = &mut pool.slots;
            if matches!(slots.get(&lane), Some(Slot::Busy)) {
                return None;
            }
            slots.retain(
                |_, slot| !matches!(slot, Slot::Parked { pickup, .. } if pickup.is_closed()),
            );
            if !slots.contains_key(&lane) && slots.len() >= MAX_CONNECTIONS {
                let oldest = slots
                    .iter()
                    .filter_map(|(key, slot)| match slot {
                        Slot::Parked { since, .. } => Some((*key, *since)),
                        Slot::Busy => None,
                    })
                    .min_by_key(|(_, since)| *since)?
                    .0;
                slots.remove(&oldest);
            }
            slots.insert(lane, Slot::Busy)
        };
        let lease = Self {
            lane,
            route,
            held: true,
        };
        let mut conn = None;
        // 切换密钥、模型或地址后，旧任务的后台连接随发送端释放而终止。
        if let Some(Slot::Parked {
            route: old,
            pickup,
            since,
        }) = parked
        {
            if old == route && since.elapsed() < IDLE {
                let (tx, rx) = oneshot::channel();
                if pickup.send(tx).is_ok() {
                    conn = rx.await.ok();
                }
            }
        }
        Some((lease, conn))
    }

    /// 预热未就绪时前台取走名额，新请求不等待预热。旧任务没有写回连接池的权限。
    pub fn park(mut self, prepare: impl Future<Output = Option<Connection>> + Send + 'static) {
        let (pickup, mut requested) = oneshot::channel::<Pickup>();
        POOL.lock().slots.insert(
            self.lane,
            Slot::Parked {
                route: self.route,
                since: Instant::now(),
                pickup,
            },
        );
        self.held = false;
        tokio::spawn(async move {
            let mut conn = tokio::select! {
                biased;
                ready = prepare => match ready {Some(c) => c, None => return},
                _ = &mut requested => return,
            };
            let expiry = tokio::time::sleep(IDLE);
            tokio::pin!(expiry);
            loop {
                tokio::select! {
                    _ = &mut expiry => return,
                    request = &mut requested => {
                        if let Ok(send) = request { let _ = send.send(conn); }
                        return;
                    }
                    // 空闲期间处理心跳和关闭帧。迟到的业务帧不能交给下一次请求。
                    frame = conn.socket.next() => match frame {
                        Some(Ok(Message::Ping(_))) => {
                            tokio::select! {
                                _ = &mut requested => return,
                                _ = &mut expiry => return,
                                result = conn.socket.flush() => if result.is_err() {return;}
                            }
                        }
                        Some(Ok(Message::Pong(_))) => (),
                        _ => return,
                    }
                }
            }
        });
    }
}
