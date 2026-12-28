//! 同一会话按模型复用连接。只在签出/归还时持锁，网络 IO 和预热都在锁外。
use std::{collections::HashMap, future::Future, sync::LazyLock, time::Duration};

use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use tokio::{sync::oneshot, time::Instant};
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};

use super::responses_ws_frame::{Key, Previous};

pub(super) const MAX_CONNECTIONS: usize = 16;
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
    Model,
    Lite,
    Prewarm,
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub(super) struct ConnectionKey {
    pub lane: Key,  // 会话和用途
    pub route: Key, // 含 lane、地址、凭据和渠道选项
    pub model: Key, // 含 route 和最终请求模型
}

type Pickup = oneshot::Sender<Connection>;

enum Slot {
    Busy {
        retired: bool,
    },
    Parked {
        since: Instant,
        pickup: oneshot::Sender<Pickup>,
    },
}

#[derive(Default)]
struct Pool {
    slots: HashMap<ConnectionKey, Slot>,
    cooldowns: HashMap<(Feature, Key), Instant>,
}

static POOL: LazyLock<Mutex<Pool>> = LazyLock::new(Default::default);

pub(super) fn cooling(feature: Feature, key: Key) -> bool {
    POOL.lock().cooling(feature, key)
}

pub(super) fn defer(feature: Feature, key: Key) {
    let mut pool = POOL.lock();
    // 等 HTTP 响应头时，同模型可能已经重新握手。检查和写入必须在同一把锁里。
    if feature == Feature::Model
        && (pool.slots.keys().any(|id| id.model == key) || pool.cooling(feature, key))
    {
        return;
    }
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

impl Pool {
    fn cooling(&self, feature: Feature, key: Key) -> bool {
        self.cooldowns
            .get(&(feature, key))
            .is_some_and(|until| *until > Instant::now())
    }

    fn checkout(&mut self, key: ConnectionKey) -> Option<(Lease, Option<Slot>)> {
        // 同一路由的模型互不抢占。身份变更时清掉整组旧连接，包括尚未就绪的预热。
        let mut busy = false;
        self.slots.retain(|id, slot| {
            let changed = id.lane == key.lane && id.route != key.route;
            match slot {
                Slot::Parked { pickup, .. } => !changed && !pickup.is_closed(),
                Slot::Busy { retired } => {
                    // 旧请求可正常收尾，但不允许把旧凭据下的连接再放回来。
                    *retired |= changed;
                    busy |= changed || *id == key;
                    true
                }
            }
        });
        if busy
            || self.cooling(Feature::Model, key.model)
            || self.cooling(Feature::Upgrade, key.model)
        {
            return None;
        }
        if !self.slots.contains_key(&key) && self.slots.len() >= MAX_CONNECTIONS {
            let oldest = self
                .slots
                .iter()
                .filter_map(|(id, slot)| match slot {
                    Slot::Parked { since, .. } => Some((*id, *since)),
                    Slot::Busy { .. } => None,
                })
                .min_by_key(|(_, since)| *since)?
                .0;
            self.slots.remove(&oldest);
        }
        let parked = self.slots.insert(key, Slot::Busy { retired: false });
        Some((Lease { key, held: true }, parked))
    }
}

/// 前台独占连接。manager 取消会直接 drop 请求 future，未完成的连接和基线不会归还。
pub(super) struct Lease {
    key: ConnectionKey,
    held: bool,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.held {
            POOL.lock().slots.remove(&self.key);
        }
    }
}

impl Lease {
    pub async fn acquire(key: ConnectionKey) -> Option<(Self, Option<Connection>)> {
        let (lease, parked) = POOL.lock().checkout(key)?;
        let mut conn = None;
        if let Some(Slot::Parked { pickup, since }) = parked {
            if since.elapsed() < IDLE {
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
        {
            let mut pool = POOL.lock();
            let Some(slot @ Slot::Busy { retired: false }) = pool.slots.get_mut(&self.key) else {
                return;
            };
            *slot = Slot::Parked {
                since: Instant::now(),
                pickup,
            };
            self.held = false;
        }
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
