//! 同步引擎：把账本（`ledger`）、各条流（`streams`）和存储后端（`backends`）编排成「一轮同步」。
//!
//! 引擎本身**不是并发的**：它被 `manager.rs` 的 actor 独占（同一时刻只有一个任务在动它），所以
//! 里面用 `&mut self`，没有任何锁。一台设备的远端目录分成几条互相独立的**流**：
//!
//! - 配置流（一期）：`devices/<id>/seg-…`，驱动是 [`ConfigStreamDriver`]，恒为开；
//! - 对话与记忆流（二期）：`devices/<id>/conv/…`，驱动由 T2 注册；
//! - 机密流（三期）：`devices/<id>/sec/…`，驱动由 T6 注册。
//!
//! 一轮同步（[`SyncEngine::run_round`]）= 对每条**开着的**流依次：
//!
//! 1. **捕获**本机改动；2. **上传**；3. **拉取**对端的段 / 快照；4. **落地**到本机；
//! 5. 落地时锁内再捕获一次，可能产生新 op，**再上传**；6. **压缩**（本机段攒够就写快照）。
//!
//! 一条流出错不影响别的流：错误记进该流的 `lastError`（`SyncStatus.streams`），循环继续；
//! 整轮最后仍返回错误，让调度器退避重试。**关着的流在捕获阶段就整条跳过**——关着时绝不产生
//! 任何远端写入，也不拉取。
//!
//! 「先捕获、再落地」这个顺序是配置流正确性的根：落地用 `affected_vs_doc`（文档现状 vs 镜像）
//! 把文档对齐到镜像，没有被捕获进镜像的本机修改会被当成「文档偏离镜像」而被旧值盖回去。

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use futures::{StreamExt, TryStreamExt};
use parking_lot::{Mutex, RwLock};
use zeroize::Zeroizing;

use super::backends::{Backend, BackendFactory, ConnectionControl, RemoteUpdates};
use super::core::crypto::{self, DataKey, FileKind, RecoveryKey};
use super::core::format::{
    self, decode_sync_code, encode_snapshot, encode_sync_code, file_path, is_valid_device_id,
    new_device_id, SyncCodePayload, SyncMeta, DEVICES_DIR, META_FILE,
};
use super::core::{DeviceInfo, Platform};
use super::history::HistoryStore;
use super::join::{HostKeyBundle, SftpBundle};
use super::ledger::Ledger;
use super::pull::{list_round, PeerFiles, PeerListings, PullReport, RemotePull};
use super::rows::AliasMap;
use super::secrets::SyncSecretStore;
use super::sources::SourceAdapter;
use super::storage::{StorageConfig, StorageError};
use super::store::{ConvUpload, Cursor, LedgerFiles, StreamName};
use super::streams::{
    seal_stream_file, BackendStreamRemote, ConfigStreamDriver, SnapshotApplied, StreamApplied,
    StreamDriver, StreamDriverContext, StreamDriverFactory, StreamFileKind, StreamProgress,
    StreamReporter, StreamSnapshotLayout, StreamUpdate,
};
use super::types::{
    HeldSummary, JoinStrategy, StreamStatus, SyncActivity, SyncCreateResult, SyncDevice, SyncPhase,
    SyncState, SyncStatus,
};
use crate::config::connections::ConnectionStore;
use crate::config::keychain::SecretSlot;
use crate::config::settings::AppSettings;
use crate::data::{DataSourceId, JsonStore, SyncTier};
use crate::error::AppError;
use crate::ssh::known_hosts::KnownHostsStore;

/// 本机增量段攒到这么多就压缩成快照。
pub const COMPACT_AFTER_SEGS: u32 = 50;
/// 一轮里每路并发读最多带多少段：一轮吸收的增量段数 = 并发数 × 这个值（SFTP 开 16 路 = 1024 段）。
///
/// 为什么要留「段数」这道切片，而不是只按字节封顶：停止同步能打断等待建连，但已开始的写入
/// 和本轮进度记账仍须收尾，排队的命令才能执行，所以一轮必须有界。按「每路 64 段」折算，
/// 无论后端开几路，一轮都有 64 个「并发读」轮次，墙钟时间不超过旧实现（256 段、2 路）的一半。
/// 拉满这一片之后对端还有剩余时，下一轮紧接着来，不等周期计时（[`SyncEngine::take_follow_up`]）。
pub(super) const SEGMENTS_PER_READ_SLOT: usize = 64;
/// 一轮每台对端吸收的密文字节上限。
const MAX_SEGMENT_BYTES_PER_PEER_ROUND: u64 = 64 * 1024 * 1024;
/// 拉增量段的进度至多发这么多次（最后一段必发）。
const PROGRESS_REPORTS_PER_PEER: usize = 100;

/// 前端事件的出口。
pub trait SyncEvents: Send + Sync {
    fn status(&self, status: &SyncStatus);
    fn data_applied(&self, source: &str);
    /// 带「哪些会话变了」的落地事件（对话流用）。
    fn data_applied_ids(&self, source: &str, _ids: &[String]) {
        self.data_applied(source);
    }
}

/// 引擎的外部依赖。
pub struct SyncDeps {
    pub config_dir: PathBuf,
    /// 六个同步源（顺序固定）。
    pub adapters: Vec<Arc<dyn SourceAdapter>>,
    /// 加入同步（带 SFTP 服务器）/ 创建同步（加受保护路径）要直接写这两份配置。
    pub settings: JsonStore<AppSettings>,
    pub connections: JsonStore<ConnectionStore>,
    pub known_hosts: Arc<KnownHostsStore>,
    pub secrets: Arc<dyn SyncSecretStore>,
    pub backends: Arc<dyn BackendFactory>,
    pub events: Arc<dyn SyncEvents>,
    /// 当前时间（Unix 毫秒）。测试可注入，生产用 `wall_clock_ms`。
    pub now_ms: Arc<dyn Fn() -> u64 + Send + Sync>,
    pub app_version: String,
    pub platform: Platform,
    pub default_device_name: String,
    /// 启动加载时碰到损坏、被迫改用默认值的配置（需要从镜像恢复）。
    pub load_failures: Vec<DataSourceId>,
    /// 二、三期的流驱动构造器（T2 / T6 注册）。T0 为空：没有驱动的流整条跳过。
    pub stream_drivers: Vec<Arc<dyn StreamDriverFactory>>,
    /// 「这段对话有任务在跑或在压缩吗」（T2 的延迟落地用）。
    ///
    /// 为什么放在 `SyncDeps` 而不是让驱动自己看 `AppState`：`sync/` 是纯逻辑层，不该认识
    /// `AppState`；`lib.rs` 注入一个捕获 `AppState.client` 的闭包，测试注入 `|_| false`。
    /// 这是对 T0 接口的一处扩展（T4 的记忆流不需要它）。
    pub running_conversations: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    /// 对话档的规模估算（会话数 / 图片数 / 大致字节数），`sync_tier_estimate` 用。
    /// 同样由 `lib.rs` 注入（包住对话库的那把锁），`sync/` 不直接认识 `ConversationDb`。
    pub conv_estimate: Arc<dyn Fn() -> Result<(usize, usize, u64), AppError> + Send + Sync>,
}

/// 命令层 / 界面读得到的共享视图（不用等引擎空闲）。
pub struct SharedView {
    pub(super) connections: Arc<ConnectionControl>,
    pub status: RwLock<SyncStatus>,
    pub devices: RwLock<Vec<SyncDevice>>,
    pub history: Mutex<HistoryStore>,
    /// 当前生效的存储配置（生成同步码用）。
    pub storage: RwLock<Option<StorageConfig>>,
}

impl SharedView {
    pub fn new(history: HistoryStore) -> Self {
        Self {
            connections: Arc::default(),
            status: RwLock::new(SyncStatus::off()),
            devices: RwLock::new(Vec::new()),
            history: Mutex::new(history),
            storage: RwLock::new(None),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoundKind {
    /// 完整一轮：捕获 → 上传 → 拉取 → 落地 → 压缩。
    Full,
    /// 通知触发：地址明确时只查询相关目录，保留原定完整检查。
    Remote,
    /// 本机改动触发：只捕获并上传，不碰网络上别人的数据。
    Local,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyMode {
    /// 常规落地：锁内先捕获本机改动。
    Normal,
    /// 同常规落地，但关联的机密尚未追平，已有渠道暂不改址。
    DeferEndpoints,
    /// 配置损坏恢复：不捕获（捕获到的只是「全变成默认值」），直接用镜像整份恢复。
    Restore,
    /// 加入同步：本机数据按 [`JoinStrategy`] 并入镜像（默认以 `Hlc::zero_for` 并入、云端赢），再整份落地。
    Join(JoinStrategy),
}

pub enum JoinSpec {
    Code(Zeroizing<String>),
    Manual {
        storage: StorageConfig,
        secret: Option<Zeroizing<String>>,
        recovery_key: Zeroizing<String>,
    },
}

/// 给人看的错误文案（不带 `Config error:` 之类的英文前缀）。
pub fn plain_error(e: &AppError) -> String {
    match e {
        AppError::Other(m)
        | AppError::Config(m)
        | AppError::Network(m)
        | AppError::Ssh(m)
        | AppError::Cancelled(m) => m.clone(),
        other => other.to_string(),
    }
}

pub(crate) fn storage_err(e: StorageError) -> AppError {
    AppError::from(e)
}

/// 一条流的中文名（错误文案 / 日志用）。
pub fn stream_label(name: StreamName) -> &'static str {
    match name {
        StreamName::Config => "普通配置",
        StreamName::Conv => "对话与记忆",
        StreamName::Sec => "机密",
    }
}

/// 一条流的中文名（`tier` 字段的字符串，同时是 `sync_set_tier` 的参数）。
pub fn tier_key(tier: SyncTier) -> &'static str {
    match tier {
        SyncTier::Config => "config",
        SyncTier::Conversation => "conversation",
        SyncTier::Secret => "secret",
        SyncTier::Local => "local",
    }
}

fn remote_stream_of(name: StreamName) -> format::RemoteStream {
    match name {
        StreamName::Config => format::RemoteStream::Config,
        StreamName::Conv => format::RemoteStream::Conv,
        StreamName::Sec => format::RemoteStream::Sec,
    }
}

/// 这一轮要读的段：按序号升序、最多 `max_segments` 段，密文合计不超过
/// [`MAX_SEGMENT_BYTES_PER_PEER_ROUND`]。第一段无条件算进来（否则一个超大文件会让游标永远
/// 卡在它前面），之后遇到装不下的就停，它和后面的都留给下一轮。纯函数，单测直接钉。
pub(super) fn select_round(pending: &[(u64, u64)], max_segments: usize) -> &[(u64, u64)] {
    let mut budget = 0u64;
    let mut count = 0;
    for &(_, size) in pending.iter().take(max_segments) {
        budget = budget.saturating_add(size);
        if count > 0 && budget > MAX_SEGMENT_BYTES_PER_PEER_ROUND {
            break;
        }
        count += 1;
    }
    &pending[..count]
}

/// 拉增量段的进度：「正在补齐 …」，以及已接收 / 全部待接收的密文字节。
fn segment_progress(
    name: StreamName,
    done: usize,
    total: usize,
    bytes: (u64, u64),
) -> StreamProgress {
    let label = match name {
        StreamName::Conv => "正在补齐对话与记忆",
        StreamName::Sec => "正在补齐机密",
        StreamName::Config => "正在补齐配置",
    };
    StreamProgress::parts(done, total, label, Some(bytes))
}

pub struct SyncEngine {
    deps: Arc<SyncDeps>,
    view: Arc<SharedView>,
    files: LedgerFiles,
    pub(crate) ledger: Ledger,
    backend: Option<(StorageConfig, Arc<dyn Backend>)>,
    remote: Option<tokio::sync::watch::Receiver<RemoteUpdates>>,
    observed: RemoteUpdates,
    remote_pull: RemotePull,
    dk: Option<DataKey>,
    needs_upgrade: bool,
    last_error: Option<String>,
    /// 上一次发布给前端的状态（没变就不再发）。
    last_published: Option<SyncStatus>,
    /// 加入同步时连接去重产生的 id 改写表（本机 id → 云端 id）。
    join_remap: BTreeMap<String, String>,
    /// 本轮各条流的错误（`SyncStatus.streams[].lastError`）。
    stream_errors: BTreeMap<StreamName, String>,
    /// 各条流的进度（首次加入时「已同步 N / 共 M 段对话」）。
    stream_progress: BTreeMap<StreamName, StreamProgress>,
    /// conv / sec 的驱动（每轮开始时按账本状态构造，结束时状态写回账本）。
    drivers: BTreeMap<StreamName, Box<dyn StreamDriver>>,
    /// 本轮捕获出来、还没上传的明文段（conv / sec 用；配置流走账本里的 outbox）。
    pending_segments: BTreeMap<StreamName, Zeroizing<Vec<Vec<u8>>>>,
    /// 刚跑完的这一轮拉满了、对端还有剩余（见 [`SyncEngine::take_follow_up`]）。
    follow_up: bool,
    /// 只有成功传过数据才需要提早复查。仅在本轮有效，不写入账本。
    transferred: bool,
}

impl SyncEngine {
    // ═══════════════════════════════════════════════════════════════════
    // 构造与基础设施
    // ═══════════════════════════════════════════════════════════════════

    pub fn new(deps: Arc<SyncDeps>, view: Arc<SharedView>) -> Self {
        let files = LedgerFiles::new(&deps.config_dir);
        let loaded = files.load();
        let mut ledger = Ledger::from_loaded(loaded);

        if ledger.enabled() {
            super::streams::hold_legacy_removals(&mut ledger);
            // 版本升级：每个源的第一次捕获不发 Remove
            if ledger.st.last_app_version != deps.app_version {
                for a in &deps.adapters {
                    ledger.suppress_pending.insert(a.key().to_string());
                }
            }
            // 配置损坏被迫用默认值：不要把「全变成默认值」当成用户的删除推出去，改从镜像恢复
            for failed in &deps.load_failures {
                if let Some(key) = failed.sync_key() {
                    ledger.set_needs_restore(key, true);
                }
            }
        }

        let engine = SyncEngine {
            deps,
            view,
            files,
            ledger,
            backend: None,
            remote: None,
            observed: RemoteUpdates::default(),
            remote_pull: RemotePull::default(),
            dk: None,
            needs_upgrade: false,
            last_error: None,
            last_published: None,
            join_remap: BTreeMap::new(),
            stream_errors: BTreeMap::new(),
            stream_progress: BTreeMap::new(),
            drivers: BTreeMap::new(),
            pending_segments: BTreeMap::new(),
            follow_up: false,
            transferred: false,
        };
        engine.refresh_view(engine.status());
        engine
    }

    pub fn enabled(&self) -> bool {
        self.ledger.enabled()
    }

    /// 上一轮是否「把这一片增量段读满了、对端还有剩余」。取走即清零：actor 据此决定下一轮
    /// 要不要紧接着排，不等周期计时。只有成功的一轮才该问它（失败走退避重试）。
    pub fn take_follow_up(&mut self) -> bool {
        std::mem::take(&mut self.follow_up)
    }

    pub fn take_transferred(&mut self) -> bool {
        std::mem::take(&mut self.transferred)
    }

    fn now_ms(&self) -> u64 {
        (self.deps.now_ms)()
    }

    fn rfc3339(&self, ms: u64) -> String {
        rfc3339_from_ms(ms)
    }

    fn now_rfc3339(&self) -> String {
        self.rfc3339(self.now_ms())
    }

    fn device_info(&self) -> DeviceInfo {
        DeviceInfo {
            id: self.ledger.st.device_id.clone(),
            name: self.ledger.st.device_name.clone(),
            platform: self.deps.platform.as_str().to_string(),
            app_version: self.deps.app_version.clone(),
        }
    }

    // 长操作由驱动直接更新共享视图。引擎也从这里取阶段，避免回调和轮次各计时一次。
    fn activity(&self) -> Option<SyncActivity> {
        self.view.status.read().activity
    }

    pub fn status(&self) -> SyncStatus {
        self.status_with_activity(self.activity())
    }

    fn status_with_activity(&self, activity: Option<SyncActivity>) -> SyncStatus {
        let l = &self.ledger;
        if !l.enabled() {
            return SyncStatus::off();
        }
        let held = self.held_summary();
        let state = if activity.is_some() {
            SyncState::Syncing
        } else if !held.is_empty() {
            SyncState::NeedsConfirm
        } else if self.needs_upgrade {
            SyncState::NeedsUpgrade
        } else if self.last_error.is_some() {
            SyncState::Error
        } else {
            SyncState::Idle
        };
        // pending 会查对话库。每次推送只读一遍，合计和各档共用同一份结果。
        let mut pending_count = held.iter().map(|h| h.count).sum::<usize>();
        let streams = StreamName::ALL
            .iter()
            .copied()
            .map(|name| {
                let pending = self.stream_pending(name);
                if l.st.stream_enabled(name) {
                    pending_count += pending;
                }
                StreamStatus {
                    key: name.as_str().to_string(),
                    tier: tier_key(name.tier()).to_string(),
                    pending,
                    last_error: self.stream_errors.get(&name).cloned(),
                    progress: self.stream_progress.get(&name).cloned(),
                }
            })
            .collect();
        SyncStatus {
            enabled: true,
            state,
            activity,
            last_sync_at: l.st.last_sync_at.clone(),
            last_error: self.last_error.clone(),
            pending_count,
            device_id: Some(l.st.device_id.clone()),
            device_name: Some(l.st.device_name.clone()),
            storage: l.st.storage.clone(),
            remote_listening: self.observed.listening,
            held: if held.is_empty() { None } else { Some(held) },
            tiers: l.st.tiers,
            streams,
        }
    }

    /// 某条流有多少待上传内容（状态展示用）。
    fn stream_pending(&self, name: StreamName) -> usize {
        if name == StreamName::Config {
            return self.ledger.outbox.len();
        }
        // 二、三期的待上传量在驱动自己的磁盘状态里（changelog / 基线差），引擎数不到：
        // 优先问工厂。工厂说 0（没实现 `pending`）时退回本轮的段数。
        if let Some(factory) = self.deps.stream_drivers.iter().find(|f| f.name() == name) {
            let n = factory.pending();
            if n > 0 {
                return n;
            }
        }
        let segments = self.pending_segments.get(&name).map_or(0, |s| s.len());
        segments.max(usize::from(
            name == StreamName::Conv && self.ledger.st.stream(name).conv_upload.is_some(),
        ))
    }

    /// 各条流扣住等确认的大量删除。配置流在账本里，二、三期的流在各自工厂里。
    fn held_summary(&self) -> Vec<HeldSummary> {
        let mut out = self.ledger.held_summary();
        for factory in &self.deps.stream_drivers {
            out.extend(factory.held());
        }
        out
    }

    /// 把状态 / 设备 / 存储配置同步给共享视图并（有变化时）通知前端。
    fn publish(&mut self) {
        self.publish_activity(self.activity());
    }

    fn publish_activity(&mut self, activity: Option<SyncActivity>) {
        let status = self.status_with_activity(activity);
        // 纯图片上传可能只经回调发过忙碌状态，结束时也必须通知界面收起。
        let changed =
            self.last_published.as_ref() != Some(&status) || *self.view.status.read() != status;
        self.refresh_view(status.clone());
        if changed {
            self.deps.events.status(&status);
            self.last_published = Some(status);
        }
    }

    fn refresh_view(&self, status: SyncStatus) {
        *self.view.status.write() = status;
        *self.view.storage.write() = self.ledger.st.storage.clone();
        *self.view.devices.write() = self.device_list();
    }

    fn device_list(&self) -> Vec<SyncDevice> {
        let l = &self.ledger;
        if !l.enabled() {
            return Vec::new();
        }
        let mut out = vec![SyncDevice {
            id: l.st.device_id.clone(),
            name: l.st.device_name.clone(),
            platform: self.deps.platform.as_str().to_string(),
            app_version: self.deps.app_version.clone(),
            last_seen_at: l
                .st
                .last_sync_at
                .clone()
                .unwrap_or_else(|| self.now_rfc3339()),
            is_self: true,
            tiers: l.st.tiers,
        }];
        for (id, rec) in &l.st.devices {
            if *id == l.st.device_id {
                continue;
            }
            out.push(SyncDevice {
                id: id.clone(),
                name: if rec.name.is_empty() {
                    "未命名设备".to_string()
                } else {
                    rec.name.clone()
                },
                platform: rec.platform.clone(),
                app_version: rec.app_version.clone(),
                last_seen_at: rec.last_seen_at.clone().unwrap_or_default(),
                is_self: false,
                tiers: rec.tiers,
            });
        }
        out
    }

    fn flush(&mut self) -> Result<(), AppError> {
        self.ledger.flush(&self.files)
    }

    fn set_phase(&mut self, phase: SyncPhase) {
        if self.activity().map(|a| a.phase) != Some(phase) {
            self.stream_progress.clear();
            self.publish_activity(Some(SyncActivity {
                phase,
                started_at_ms: self.now_ms(),
            }));
        }
    }

    fn ensure_backend(&mut self) -> Result<Arc<dyn Backend>, AppError> {
        let Some(storage) = self.ledger.st.storage.clone() else {
            return Err(AppError::Other("还没有配置同步存储位置".into()));
        };
        if let Some((cfg, backend)) = &self.backend {
            if *cfg == storage {
                return Ok(backend.clone());
            }
        }
        let secret = self.storage_secret()?;
        let backend = self
            .deps
            .backends
            .build(&storage, secret.as_deref().map(|s| s.as_str()))
            .map_err(storage_err)?;
        self.attach_backend(storage, backend.clone());
        Ok(backend)
    }

    fn attach_backend(&mut self, storage: StorageConfig, backend: Arc<dyn Backend>) {
        backend.set_connection_control(self.view.connections.clone());
        self.remote = backend.subscribe(&self.ledger.st.device_id);
        self.observed = RemoteUpdates::default();
        self.remote_pull = RemotePull::default();
        self.backend = Some((storage, backend));
    }

    /// 与命令、定时器并列等待。只把启用档位的变化交给调度器，监听上下线不算同步错误。
    pub(super) async fn next_remote_change(&mut self) -> bool {
        let Some(rx) = &mut self.remote else {
            return std::future::pending().await;
        };
        let updates = if rx.changed().await.is_ok() {
            rx.borrow_and_update().clone()
        } else {
            self.remote = None;
            RemoteUpdates::default()
        };
        let changed = self
            .remote_pull
            .observe(&self.ledger.st, &self.observed, &updates);
        let transition = updates.listening != self.observed.listening;
        self.observed = updates;
        if transition {
            self.publish();
        }
        changed
    }

    /// WebDAV 的应用密码（SFTP 存储没有）。
    fn storage_secret(&self) -> Result<Option<Zeroizing<String>>, AppError> {
        if !matches!(self.ledger.st.storage, Some(StorageConfig::WebDav { .. })) {
            return Ok(None);
        }
        Ok(self
            .deps
            .secrets
            .get(&SecretSlot::SyncStoragePassword)?
            .map(Zeroizing::new))
    }

    fn data_key(&mut self) -> Result<DataKey, AppError> {
        if let Some(dk) = &self.dk {
            return Ok(dk.clone());
        }
        let Some(b64) = self
            .deps
            .secrets
            .get(&SecretSlot::SyncDataKey)?
            .map(Zeroizing::new)
        else {
            return Err(AppError::Other(
                "找不到同步的加密密钥（可能被系统清理了）。请先停止同步，再用恢复密钥重新加入。"
                    .into(),
            ));
        };
        let dk = DataKey::from_b64(&b64)?;
        self.dk = Some(dk.clone());
        Ok(dk)
    }

    /// 转发到账本的连接 id 别名换算（唯一实现在 `PersistedState::resolve_connection_id`）。
    pub fn resolve_connection_id(&self, id: &str) -> String {
        self.ledger.st.resolve_connection_id(id)
    }

    // ═══════════════════════════════════════════════════════════════════
    // 一轮同步
    // ═══════════════════════════════════════════════════════════════════

    pub async fn run_round(&mut self, kind: RoundKind) -> Result<(), AppError> {
        if !self.ledger.enabled() {
            return Ok(());
        }
        let _round = self.view.connections.begin_round();
        let result = self.round_inner(kind).await;
        self.stream_progress.clear();
        match &result {
            Ok(()) => {
                self.last_error = None;
                if kind != RoundKind::Local {
                    self.ledger.st.last_sync_at = Some(self.now_rfc3339());
                    self.ledger.dirty.state = true;
                }
            }
            Err(e) => self.last_error = Some(plain_error(e)),
        }
        let flushed = self.flush();
        self.publish_activity(None);
        match (result, flushed) {
            (Err(e), _) => Err(e),
            (Ok(()), Err(e)) => Err(e),
            (Ok(()), Ok(())) => Ok(()),
        }
    }

    async fn round_inner(&mut self, kind: RoundKind) -> Result<(), AppError> {
        // 本机上传不消费远端通知。异常、升级和首次机密合并必须让所有设备参与检查。
        let mut targets = match kind {
            RoundKind::Local => None,
            RoundKind::Remote if !self.needs_upgrade && self.last_error.is_none() => {
                std::mem::take(&mut self.remote_pull).targets(&self.ledger.st)
            }
            _ => {
                self.remote_pull = RemotePull::default();
                None
            }
        };
        // 每一轮重新算每条流的错误：上一轮的错误不该跟着下一轮。
        self.stream_errors.clear();
        self.pending_segments.clear();
        self.follow_up = false;
        self.transferred = false;
        // 纯本机轮次可能根本不碰网络，等有待传数据再通知界面。
        if kind != RoundKind::Local {
            self.set_phase(SyncPhase::Preparing);
        }
        self.build_drivers(None);

        let enabled: Vec<StreamName> = StreamName::ALL
            .iter()
            .copied()
            .filter(|n| self.ledger.st.stream_enabled(*n))
            .collect();
        // 这一轮里已经失败的流：后面的阶段直接跳过它（网络断了没必要再试三次），
        // 但别的流照常走——「一条流失败不影响别的流」。
        let mut failed: BTreeSet<StreamName> = BTreeSet::new();
        let mut soft_errors: Vec<String> = Vec::new();
        let mut needs_upgrade = false;

        // 1. 捕获：每条开着的流各自捕获本机改动。
        //    配置流恒为开；conv / sec 关着时**整条流跳过**——关着的流绝不能产生任何上传。
        for name in &enabled {
            if let Err(e) = self.capture_stream(*name).await {
                self.note_stream_error(*name, &e);
                failed.insert(*name);
            }
        }
        self.ledger.flush(&self.files)?;
        if !failed.is_empty() && kind == RoundKind::Local {
            return Err(self.round_error(&enabled, &failed, &soft_errors));
        }

        if kind == RoundKind::Local && !self.has_pending_work() {
            return Ok(()); // 本机改动被扣下了 / 根本没有：不碰网络
        }

        if self.has_pending_work() {
            self.set_phase(SyncPhase::Uploading);
        }
        let backend = self.ensure_backend()?;
        let dk = self.data_key()?;
        // 关闭时网络可能不可用。后续整轮只代为清理本机未提交的目录，不捕获或上传对话。
        if kind == RoundKind::Full && !self.ledger.st.tiers.conversation {
            self.retry_discard_checkpoint().await;
        }
        // 驱动是在拿到 DK / 后端之前构造的（`build_drivers`），这里补齐：不然需要 DK 的活
        // （私钥落地、图片下载）在重启后的第一轮会被静默跳过。
        for driver in self.drivers.values_mut() {
            driver.set_data_key(&dk);
            driver.set_backend(backend.clone());
        }

        // 2. 上传：每条开着的流把自己的待上传队列写成段。
        for name in &enabled {
            if failed.contains(name) {
                continue;
            }
            if let Err(e) = self.upload_stream(*name, &backend, &dk).await {
                self.note_stream_error(*name, &e);
                failed.insert(*name);
            }
        }
        if kind == RoundKind::Local {
            return if failed.is_empty() {
                Ok(())
            } else {
                Err(self.round_error(&enabled, &failed, &[]))
            };
        }

        let mut config_complete = false;
        let mut secrets_complete = false;
        let mut conversations_complete = false;
        // 3. 各条流共用一次设备发现，目录并发读，吸收和记账仍按原顺序逐条进行。
        let pulling: Vec<_> = enabled
            .iter()
            .copied()
            .filter(|n| {
                !failed.contains(n) && (*n == StreamName::Config || self.drivers.contains_key(n))
            })
            .collect();
        self.set_phase(SyncPhase::Checking);
        if let Some(pull) = &mut targets {
            // 两条通知可能分开到达。只查其中一边，会把新地址和旧凭据（或反过来）配在一起。
            if self.drivers.contains_key(&StreamName::Sec)
                && (pull.config_or_secret_changed() || self.ledger.needs_apply("settings"))
            {
                let settings = self.deps.settings.read().await;
                pull.check_channels = !settings.llm_registry.channels.is_empty();
            }
        }
        let mut dirs = list_round(&backend, &self.ledger.st, &pulling, targets.as_ref()).await;
        for name in &pulling {
            let listings = dirs.remove(name).expect("拉取前已登记");
            if listings
                .iter()
                .flatten()
                .any(|files| files.snapshot.is_some() || !files.segments.is_empty())
            {
                self.set_phase(SyncPhase::Downloading);
            }
            match self.pull_stream(*name, &backend, &dk, listings).await {
                Ok(report) => {
                    self.transferred |= report.received;
                    if *name == StreamName::Config {
                        config_complete = targets.as_ref().is_none_or(|t| t.check_channels)
                            && report.is_complete();
                    } else if *name == StreamName::Sec {
                        secrets_complete = report.is_complete();
                    } else if *name == StreamName::Conv {
                        conversations_complete = targets.is_none() && report.is_complete();
                    }
                    needs_upgrade |= report.needs_upgrade;
                    self.follow_up |= report.follow_up;
                    if !report.soft_errors.is_empty() {
                        // 软错误（某个对端文件坏了 / 读不懂）只影响那台设备，不拖累别的流；
                        // 但要记进这条流的 lastError，界面上才看得见。
                        self.stream_errors
                            .insert(*name, report.soft_errors.join("；"));
                    }
                    soft_errors.extend(
                        report
                            .soft_errors
                            .into_iter()
                            .map(|m| format!("{}：{}", stream_label(*name), m)),
                    );
                }
                Err(e) => {
                    self.note_stream_error(*name, &e);
                    failed.insert(*name);
                }
            }
        }
        self.needs_upgrade = needs_upgrade;
        self.stream_progress.clear();
        if self
            .activity()
            .is_some_and(|a| a.phase == SyncPhase::Downloading)
            || self
                .deps
                .adapters
                .iter()
                .any(|a| self.ledger.needs_apply(a.key()))
        {
            self.set_phase(SyncPhase::Applying);
        }

        // 4. 落地：把已吸收的远端改动写进本机（配置流在自己的写者锁内先捕获再对齐）。
        //
        // 配置流的「某个源落地失败」是**软错误**：与一期一致，这一轮照样把锁内捕获到的新 op
        // 传上去、照样压缩（否则失败的那个源会拖住其它源的新改动）。只有网络 / 存储层那样
        // 连拉都拉不下来的错误才算这条流这一轮失败。
        for name in &enabled {
            if failed.contains(name) {
                continue;
            }
            if *name == StreamName::Sec
                && !secrets_complete
                && self.ledger.st.stream(*name).merge_pending
            {
                continue;
            }
            let channels_ready = !self.drivers.contains_key(&StreamName::Sec)
                || (config_complete && secrets_complete && !failed.contains(&StreamName::Config));
            match self
                .land_stream(*name, channels_ready, conversations_complete)
                .await
            {
                Ok(apply_errors) => {
                    if !apply_errors.is_empty() {
                        self.stream_errors.insert(*name, apply_errors.join("；"));
                        soft_errors.extend(
                            apply_errors
                                .into_iter()
                                .map(|m| format!("{}：{}", stream_label(*name), m)),
                        );
                    }
                }
                Err(e) => {
                    self.note_stream_error(*name, &e);
                    failed.insert(*name);
                }
            }
        }

        // 5. 落地时锁内的再次捕获可能产生了新 op：配置流在 `apply_pending` 的写者锁里已经
        //    捕获进 outbox（直接上传即可）；conv / sec 的驱动没有「写者锁内捕获」这一步，
        //    所以再捕获一次再上传。与首次上传一样，先发布地址，再发布渠道凭据。
        for name in &enabled {
            if failed.contains(name) {
                continue;
            }
            if *name != StreamName::Config {
                if let Err(e) = self.capture_stream(*name).await {
                    self.note_stream_error(*name, &e);
                    failed.insert(*name);
                    continue;
                }
            }
            if let Err(e) = self.upload_stream(*name, &backend, &dk).await {
                self.note_stream_error(*name, &e);
                failed.insert(*name);
            }
        }

        // 6. 压缩（失败不影响这一轮的结论）。
        for name in &enabled {
            if failed.contains(name) {
                continue;
            }
            if let Err(e) = self.compact_stream(*name, &backend, &dk, false).await {
                log::warn!(
                    "同步：压缩{}失败（下一轮再试）: {}",
                    stream_label(*name),
                    plain_error(&e)
                );
            }
        }

        if failed.is_empty() && soft_errors.is_empty() {
            Ok(())
        } else {
            Err(self.round_error(&enabled, &failed, &soft_errors))
        }
    }

    /// 记一条流这一轮的错误（`SyncStatus.streams[].lastError` 与整轮错误都用它）。
    fn note_stream_error(&mut self, name: StreamName, e: &AppError) {
        self.stream_errors.insert(name, plain_error(e));
    }

    /// 整轮的错误文案。
    ///
    /// 只开着一条流时（= 一期的「只开配置档」）**原样返回那条流的错误**，不带「上传普通配置：」
    /// 之类的前缀：一期的错误文案与测试都按这个形状钉着，别让多流的包装改变它。
    fn round_error(
        &self,
        enabled: &[StreamName],
        failed: &BTreeSet<StreamName>,
        soft_errors: &[String],
    ) -> AppError {
        if enabled.len() == 1 && failed.len() <= 1 && soft_errors.is_empty() {
            if let Some(text) = self.stream_errors.get(&enabled[0]) {
                return AppError::Other(text.clone());
            }
        }
        let mut parts: Vec<String> = failed
            .iter()
            .filter_map(|n| {
                self.stream_errors
                    .get(n)
                    .map(|t| format!("{}：{t}", stream_label(*n)))
            })
            .collect();
        parts.extend(soft_errors.iter().cloned());
        parts.sort();
        AppError::Other(parts.join("；"))
    }

    /// 有没有待上传的东西（`RoundKind::Local` 据此决定要不要碰网络）。
    fn has_pending_work(&self) -> bool {
        !self.ledger.outbox.is_empty()
            || self
                .pending_segments
                .values()
                .any(|segments| !segments.is_empty())
    }

    /// 每轮开始时按账本里的 `StreamState` 构造 conv / sec 的驱动（没有工厂的流不构造）。
    ///
    /// 构造失败只记该流的错误、跳过它：一条流的驱动坏了不该让配置流也同步不了。
    fn build_drivers(&mut self, joining: Option<StreamName>) {
        self.drivers.clear();
        let context = StreamDriverContext {
            device: self.ledger.st.device_id.clone(),
            aliases: AliasMap::new(self.ledger.st.connection_aliases.clone()),
            running: self.deps.running_conversations.clone(),
            now_ms: self.deps.now_ms.clone(),
            progress: Some(self.progress_reporter()),
        };
        for factory in self.deps.stream_drivers.clone() {
            let name = factory.name();
            if name == StreamName::Config {
                continue; // 配置流用内建驱动，不接受外部替换
            }
            if joining != Some(name) && !self.ledger.st.stream_enabled(name) {
                continue; // 关着的流不构造驱动：连初始化错误都不该出现在状态里
            }
            factory.set_context(&context);
            // 有后端就顺便注入（图片 / 私钥 blob 上传要用）。捕获阶段不一定有。
            if let Some((_, backend)) = &self.backend {
                factory.set_backend(backend.clone());
            }
            let state = self.ledger.st.stream(name);
            match factory.create(state, self.dk.clone()) {
                Ok(mut driver) => {
                    driver.set_channel_context(&self.deps.settings, &self.ledger);
                    self.drivers.insert(name, driver);
                }
                Err(e) => {
                    self.stream_errors.insert(
                        name,
                        format!("初始化{}：{}", stream_label(name), plain_error(&e)),
                    );
                }
            }
        }
    }

    // ── 每条流的阶段 ─────────────────────────────────────────────────────

    /// 长操作（分包快照）中途报告进度的出口：直接写共享视图并发状态事件。
    ///
    /// 为什么不走 `self.stream_progress`：一轮同步可能跑几分钟，等轮末 `publish()` 才更新的话
    /// 界面上的「正在同步对话 N / M」会一直停在 0，直到全部落完才跳到 N/N。
    fn progress_reporter(&self) -> StreamReporter {
        let view = self.view.clone();
        let events = self.deps.events.clone();
        let now_ms = self.deps.now_ms.clone();
        Arc::new(move |update| {
            let (phase, progress) = match update {
                StreamUpdate::SecretsChanged => {
                    events.data_applied("secrets");
                    return;
                }
                StreamUpdate::Phase(phase) => (phase, None),
                StreamUpdate::Progress(name, phase, p) => (phase, Some((name, p))),
            };
            let status = {
                let mut status = view.status.write();
                if status.activity.map(|a| a.phase) != Some(phase) {
                    status.state = SyncState::Syncing;
                    status.activity = Some(SyncActivity {
                        phase,
                        started_at_ms: now_ms(),
                    });
                    for stream in &mut status.streams {
                        stream.progress = None;
                    }
                } else if progress.is_none() {
                    return;
                }
                if let Some((name, p)) = progress {
                    if let Some(stream) = status.streams.iter_mut().find(|s| s.key == name.as_str())
                    {
                        stream.progress = Some(p);
                    } else {
                        status.streams.push(StreamStatus {
                            key: name.as_str().to_string(),
                            tier: tier_key(name.tier()).to_string(),
                            pending: 0,
                            last_error: None,
                            progress: Some(p),
                        });
                    }
                }
                status.clone()
            };
            events.status(&status);
        })
    }

    fn report_progress(&mut self, name: StreamName, progress: StreamProgress) {
        self.stream_progress.insert(name, progress.clone());
        (self.progress_reporter())(StreamUpdate::Progress(
            name,
            SyncPhase::Downloading,
            progress,
        ));
    }

    fn config_driver(&mut self, dk: Option<DataKey>) -> ConfigStreamDriver<'_> {
        ConfigStreamDriver::new(
            &mut self.ledger,
            &self.deps,
            &self.view,
            &mut self.join_remap,
            self.files.clone(),
            dk,
        )
    }

    /// 只撤回本机没有提交的半包。清单发布后即使确认丢失也不能删除，读端可能正在使用。
    async fn discard_unpublished_checkpoint(&mut self, seq: u64) -> Result<(), AppError> {
        let backend = self.ensure_backend()?;
        let dir = format::committed_snapshot_dir(&self.ledger.st.device_id, seq);
        if backend
            .get(&format!("{dir}/manifest.msync"))
            .await
            .map_err(storage_err)?
            .is_none()
        {
            let entries = backend.list(&dir).await.map_err(storage_err)?;
            // 首包写入失败后可能只剩空目录或隐藏的临时文件。目录不存在也算删除成功。
            if !entries.iter().any(|entry| entry.name == "manifest.msync") {
                backend.delete(&dir).await.map_err(storage_err)?;
            }
        }
        let mut st = self.ledger.st.stream(StreamName::Conv);
        st.abandoned_checkpoint = None;
        self.ledger.st.set_stream(StreamName::Conv, st);
        self.ledger.dirty.state = true;
        self.flush()
    }

    async fn retry_discard_checkpoint(&mut self) {
        if let Some(seq) = self.ledger.st.stream(StreamName::Conv).abandoned_checkpoint {
            if let Err(error) = self.discard_unpublished_checkpoint(seq).await {
                log::warn!(
                    "同步：清理未提交的对话检查点失败，稍后重试：{}",
                    plain_error(&error)
                );
            }
        }
    }

    /// 全量导出不在增量队列里。断线后先补完用户要求的首次上传，再按常规捕获期间的改动。
    async fn resume_conv_upload(&mut self, stage: ConvUpload) -> Result<(), AppError> {
        let name = StreamName::Conv;
        self.set_phase(SyncPhase::Uploading);
        let backend = self.ensure_backend()?;
        let dk = self.data_key()?;
        let driver = self
            .drivers
            .get_mut(&name)
            .ok_or_else(|| AppError::Other("无法初始化对话同步".into()))?;
        driver.set_data_key(&dk);
        driver.set_backend(backend.clone());
        if stage == ConvUpload::Segments {
            let segments = driver.export_full_for_join(JoinStrategy::Merge).await?;
            self.pending_segments.insert(name, Zeroizing::new(segments));
            self.upload_stream(name, &backend, &dk).await?;
            self.set_conv_upload(Some(ConvUpload::Checkpoint))?;
        }
        self.compact_stream(name, &backend, &dk, true).await?;
        self.set_conv_upload(None)
    }

    fn set_conv_upload(&mut self, stage: Option<ConvUpload>) -> Result<(), AppError> {
        let name = StreamName::Conv;
        let mut st = self.ledger.st.stream(name);
        st.conv_upload = stage;
        if let Some(driver) = self.drivers.get_mut(&name) {
            driver.set_state(st.clone());
        }
        self.ledger.st.set_stream(name, st);
        self.ledger.dirty.state = true;
        self.flush()
    }

    async fn capture_stream(&mut self, name: StreamName) -> Result<(), AppError> {
        if name == StreamName::Config {
            // 捕获不需要数据密钥：密钥链一时不可用也要先把本机改动记进账本。
            let mut driver = self.config_driver(None);
            driver.phase_capture().await?;
            return Ok(());
        }
        if name == StreamName::Conv {
            if let Some(seq) = self.ledger.st.stream(name).abandoned_checkpoint {
                self.discard_unpublished_checkpoint(seq).await?;
            }
            // 续聊会更新整行会话，云端版本尚未确认时不能把关闭期间的标题传回去。
            if self.ledger.st.stream(name).merge_pending {
                return Ok(());
            }
            if let Some(stage) = self.ledger.st.stream(name).conv_upload {
                self.resume_conv_upload(stage).await?;
            }
        }
        // 重启后第一轮也必须先解锁机密镜像，否则上传成功后旧镜像会把新值写回去。
        if name == StreamName::Sec {
            let dk = self.data_key()?;
            let backend = self.ensure_backend()?;
            if let Some(driver) = self.drivers.get_mut(&name) {
                driver.set_channel_context(&self.deps.settings, &self.ledger);
                driver.set_data_key(&dk);
                driver.set_backend(backend);
            }
        }
        let Some(driver) = self.drivers.get_mut(&name) else {
            return Ok(()); // 还没有驱动（T2 / T6 之前）：不产生任何远端写入
        };
        let segments = driver.capture().await?;
        self.pending_segments.insert(name, Zeroizing::new(segments));
        Ok(())
    }

    /// 上传一条流的待上传内容。
    ///
    /// 配置流的队列在账本里（一期的 outbox）；conv / sec 的段是驱动在 `capture` 里给的明文，
    /// 由引擎分配序号、封装、上传，最后 `ack_capture`。
    async fn upload_stream(
        &mut self,
        name: StreamName,
        backend: &Arc<dyn Backend>,
        dk: &DataKey,
    ) -> Result<(), AppError> {
        // 落地过程中也可能产生需要补传的本机改动。
        if self.activity().is_some() && self.has_pending_work() {
            self.set_phase(SyncPhase::Uploading);
        }
        if name == StreamName::Config {
            let mut driver = self.config_driver(Some(dk.clone()));
            let pending = driver.has_pending();
            driver.upload_outbox(backend).await?;
            self.transferred |= pending;
            return Ok(());
        }
        let Some(mut segments) = self.pending_segments.remove(&name) else {
            return Ok(());
        };
        if name == StreamName::Sec && !segments.is_empty() {
            if let Some(driver) = self.drivers.get_mut(&name) {
                driver
                    .defer_unpublished_channels(&self.ledger.outbox, &mut segments)
                    .await?;
            }
        }
        if segments.is_empty() {
            return Ok(());
        }
        // 先把驱动从表里取出来，避免「持着 `&mut self.drivers` 又去调 `&mut self`」的借用冲突；
        // 无论成败都放回去（它的状态还要写回账本）。
        let Some(mut driver) = self.drivers.remove(&name) else {
            return Ok(());
        };
        let outcome = self
            .upload_segments_with(name, &mut driver, &segments, backend, dk)
            .await;
        self.drivers.insert(name, driver);
        self.transferred |= outcome.is_ok();
        outcome
    }

    async fn upload_segments_with(
        &mut self,
        name: StreamName,
        driver: &mut Box<dyn StreamDriver>,
        segments: &[Vec<u8>],
        backend: &Arc<dyn Backend>,
        dk: &DataKey,
    ) -> Result<(), AppError> {
        // 只封装当前窗口的密文。单行可超过通常的段大小，这时仍允许单独传输。
        const WINDOW_BYTES: usize = 8 * 1024 * 1024;
        let mut pending = segments;
        while !pending.is_empty() {
            let device = &self.ledger.st.device_id;
            let mut seq = self.ledger.st.stream(name).seq;
            let mut files = Vec::new();
            let mut size = 0usize;
            for plain in pending.iter().take(backend.parallel_writes().max(1)) {
                size = size.saturating_add(plain.len());
                if !files.is_empty() && size > WINDOW_BYTES {
                    break;
                }
                seq = seq
                    .checked_add(1)
                    .ok_or_else(|| AppError::Other("同步序号已用尽。".into()))?;
                let bytes =
                    seal_stream_file(dk, name, StreamFileKind::Segment, device, seq, None, plain)?;
                let path = format::stream_segment_path(device, remote_stream_of(name), seq);
                files.push((path, bytes));
            }
            pending = &pending[files.len()..];
            // 暂存不占用序号。每次只在发布前落盘一个，避免重用可能已经发布的序号，
            // 也避免一次网络故障把整个窗口尚未发布的序号都跳过。
            let mut before_publish = || {
                let mut st = self.ledger.st.stream(name);
                st.seq += 1;
                st.segs_since_snapshot = st.segs_since_snapshot.saturating_add(1);
                self.ledger.st.set_stream(name, st.clone());
                driver.set_state(st);
                self.ledger.dirty.state = true;
                self.ledger.flush(&self.files)
            };
            backend.put_ordered(files, &mut before_publish).await?;
        }
        // 首次导出只有存活行，不可确认之前捕获失败的增量（可能含删除）。
        if self.ledger.st.stream(name).conv_upload.is_none() {
            driver.ack_capture().await?;
        }
        self.ledger.flush(&self.files)
    }

    async fn pull_stream(
        &mut self,
        name: StreamName,
        backend: &Arc<dyn Backend>,
        dk: &DataKey,
        listings: PeerListings,
    ) -> Result<PullReport, AppError> {
        if name == StreamName::Config {
            let mut driver = self.config_driver(Some(dk.clone()));
            return driver.pull_listed(backend, listings).await;
        }

        let mut report = PullReport::default();
        for listing in listings {
            let PeerFiles {
                device,
                mut cursor,
                snapshot,
                segments,
            } = listing.map_err(storage_err)?;

            if let Some(latest) = snapshot {
                self.set_phase(SyncPhase::Downloading);
                let remote =
                    BackendStreamRemote::new(backend.clone(), dk.clone(), device.clone(), name);
                let outcome = self
                    .drivers
                    .get_mut(&name)
                    .expect("上面查过")
                    .apply_snapshot(&remote, latest)
                    .await;
                match outcome {
                    Ok(SnapshotApplied::Complete(applied)) => {
                        report.received = true;
                        self.record_stream_applied(name, &applied);
                        cursor = Cursor::snapshot(latest);
                        self.set_stream_cursor(name, &device, cursor.clone());
                        // 游标落盘后才允许驱动清理已校验的密文暂存。
                        self.ledger.flush(&self.files)?;
                        if let Some(driver) = self.drivers.get_mut(&name) {
                            driver.ack_snapshot(&device, latest).await?;
                        }
                    }
                    Ok(SnapshotApplied::Incomplete | SnapshotApplied::Unsupported) => {
                        report.soft_errors.push(format!(
                            "读取「{device}」的快照失败：快照尚未完整发布，请等待对端完成上传"
                        ));
                        continue;
                    }
                    Err(e) => {
                        let text = plain_error(&e);
                        if text.contains("升级") {
                            report.needs_upgrade = true;
                        } else {
                            report
                                .soft_errors
                                .push(format!("读取「{device}」的快照失败：{text}"));
                        }
                        continue;
                    }
                }
            }

            let total = segments.len();
            // 读多少路由存储适配器说了算；一片 = 每路 SEGMENTS_PER_READ_SLOT 段。
            let parallel = backend.parallel_reads().max(1);
            let selected = select_round(&segments, parallel * SEGMENTS_PER_READ_SLOT);
            let selected_len = selected.len();
            let total_bytes = segments
                .iter()
                .fold(0u64, |n, (_, size)| n.saturating_add(*size));
            if selected_len > 0 {
                self.report_progress(name, segment_progress(name, 0, total, (0, total_bytes)));
            }
            let remote =
                BackendStreamRemote::new(backend.clone(), dk.clone(), device.clone(), name);
            let inputs = super::pull::segment_inputs(backend, name, &device, selected).await;
            let downloads = futures::stream::iter(inputs.map(|(seq, size, prefetched)| {
                let device = &device;
                let remote = &remote;
                async move {
                    let path = format::stream_segment_path(device, remote_stream_of(name), seq);
                    let result =
                        super::pull::read_segment(backend, &path, size, prefetched, |bytes| {
                            super::streams::StreamRemote::open(
                                remote,
                                StreamFileKind::Segment,
                                seq,
                                None,
                                bytes,
                            )
                        })
                        .await
                        .map_err(storage_err)?;
                    let Some((bytes, plain)) = result else {
                        return Ok::<_, AppError>(None);
                    };
                    Ok(Some((seq, bytes, Zeroizing::new(plain?))))
                }
            }))
            .buffered(parallel);
            futures::pin_mut!(downloads);
            let mut processed = 0usize;
            let mut received_bytes = 0u64;
            // 进度不必每段都发：并发一上来，一段一个事件只是让界面排着队重绘。至多发约
            // `PROGRESS_REPORTS_PER_PEER` 次，最后一段必发。
            let stride = (selected_len / PROGRESS_REPORTS_PER_PEER).max(1);
            let mut last_reported = 0usize;
            while let Some(item) = downloads.try_next().await? {
                let Some((seq, bytes, plain)) = item else {
                    report.missing_file = true;
                    if self.ledger.st.stream(name).merge_pending {
                        report.soft_errors.push(format!(
                            "等待「{device}」的{}数据写入完成",
                            stream_label(name)
                        ));
                    }
                    break; // 列出来又读不到（对方正在写）：下一轮重新列
                };
                let outcome = self
                    .drivers
                    .get_mut(&name)
                    .expect("上面查过")
                    .apply_remote_segment(&plain)
                    .await;
                if let Err(e) = outcome {
                    // 驱动在落地前已验版本。仅失败时复核是否需要升级，不能靠错误文案判断。
                    if format::check_format(&plain).is_err_and(|err| err.is_too_new()) {
                        report.needs_upgrade = true;
                    } else {
                        report.soft_errors.push(format!(
                            "读取「{device}」的同步数据失败：{}",
                            plain_error(&e)
                        ));
                    }
                    break;
                }
                cursor.seg = seq;
                cursor.initialized = true;
                processed += 1;
                received_bytes += bytes;
                self.set_stream_cursor(name, &device, cursor.clone());
                if processed % stride == 0 || processed == selected_len {
                    self.report_progress(
                        name,
                        segment_progress(name, processed, total, (received_bytes, total_bytes)),
                    );
                    last_reported = processed;
                }
            }
            // 中途断了（对方正在写 / 坏段）：把最后的真实进度补上，别让界面停在旧数字。
            if last_reported != processed {
                self.report_progress(
                    name,
                    segment_progress(name, processed, total, (received_bytes, total_bytes)),
                );
            }
            // 这一片全部读完、对方目录里还有更新的段：告诉 actor 下一轮紧接着来，不等周期计时。
            if processed > 0 && processed == selected_len && selected_len < total {
                report.follow_up = true;
            }
            report.received |= processed > 0;
            if name == StreamName::Conv && device == self.ledger.st.device_id && processed == total
            {
                let mut st = self.ledger.st.stream(name);
                st.cursors.remove(&device);
                self.ledger.st.set_stream(name, st);
                self.ledger.dirty.state = true;
            } else if total == 0 && !cursor.initialized {
                // 第一次看到空目录也算建立了基线。临时空列表或只剩快照不能把旧游标退回 0。
                self.set_stream_cursor(name, &device, Cursor::at(0));
            }
            self.ledger.flush(&self.files)?;
        }
        Ok(report)
    }

    /// 把已吸收的远端改动落地。返回「软错误」清单（配置流里某个源落地失败但其它源照常）。
    async fn land_stream(
        &mut self,
        name: StreamName,
        channels_ready: bool,
        conversations_complete: bool,
    ) -> Result<Vec<String>, AppError> {
        if name == StreamName::Config {
            let dk = self.data_key()?;
            let mut driver = self.config_driver(Some(dk));
            return Ok(driver.apply_pending(channels_ready).await);
        }
        let Some(driver) = self.drivers.get_mut(&name) else {
            return Ok(Vec::new());
        };
        // 配置先落地。只看 settings 的提交结果，其他源写入失败不影响渠道。
        let settings_ready = channels_ready && !self.ledger.needs_apply("settings");
        driver.set_channel_context(&self.deps.settings, &self.ledger);
        let applied: StreamApplied = driver.land(settings_ready).await?;
        let mut st = self.ledger.st.stream(name);
        if st.applied
            || (name == StreamName::Conv
                && st.merge_pending
                && (!conversations_complete || driver.has_deferred_rows()))
        {
            self.record_stream_applied(name, &applied);
            return Ok(Vec::new());
        }
        st.applied = true;
        st.merge_pending = false;
        self.ledger.st.set_stream(name, st.clone());
        driver.set_state(st);
        self.ledger.dirty.state = true;
        self.record_stream_applied(name, &applied);
        Ok(Vec::new())
    }

    async fn compact_stream(
        &mut self,
        name: StreamName,
        backend: &Arc<dyn Backend>,
        dk: &DataKey,
        requested_checkpoint: bool,
    ) -> Result<(), AppError> {
        if name == StreamName::Config {
            let mut driver = self.config_driver(Some(dk.clone()));
            return driver.maybe_compact(backend).await;
        }
        // 对话 / 机密的日常轮次永远保留连续增量。只有首次开启对话档等显式入口
        // 才发布完整检查点，不能每 50 段重扫一次全库。
        if !requested_checkpoint || name != StreamName::Conv {
            return Ok(());
        }
        let Some(driver) = self.drivers.get_mut(&name) else {
            return Ok(());
        };
        let st = self.ledger.st.stream(name);
        let Some(snapshot) = driver.make_snapshot().await? else {
            // 上次已经开始发布，重试前用户删光了本机记录，此时也不能留下半包。
            if st.conv_upload == Some(ConvUpload::Checkpoint) && st.seq > 0 {
                self.discard_unpublished_checkpoint(st.seq).await?;
            }
            return Ok(());
        };
        let seq = st.seq;
        let device = self.ledger.st.device_id.clone();
        // 已提交的目录是只读发布物：同一 seq 不再重写（否则读端可能拿到与清单不符的包）。
        if backend
            .get(&format!(
                "{}/manifest.msync",
                format::committed_snapshot_dir(&device, seq)
            ))
            .await
            .map_err(storage_err)?
            .is_some()
        {
            log::debug!("同步：对话检查点 {seq} 已提交，跳过重复发布");
            return Ok(());
        }
        match driver.snapshot_layout() {
            StreamSnapshotLayout::SingleFile => {
                for (name_in_dir, plain) in &snapshot.files {
                    let path = format!("{}/{}", name.remote_dir(&device), name_in_dir);
                    let bytes = seal_stream_file(
                        dk,
                        name,
                        StreamFileKind::Snapshot,
                        &device,
                        seq,
                        None,
                        plain,
                    )?;
                    backend.put(&path, &bytes).await.map_err(storage_err)?;
                }
            }
            StreamSnapshotLayout::Directory => {
                super::checkpoint_upload::publish(backend.as_ref(), dk, &device, seq, snapshot)
                    .await?;
            }
        }
        let mut st = self.ledger.st.stream(name);
        st.segs_since_snapshot = 0;
        self.ledger.st.set_stream(name, st.clone());
        driver.set_state(st);
        self.ledger.dirty.state = true;
        self.ledger.flush(&self.files)?;
        // 只有整份新检查点已提交、账本已落盘之后才允许考虑回收。
        if name == StreamName::Conv {
            if let Err(error) = self.publish_conv_retention(backend, dk).await {
                log::warn!("同步：发布对话保留声明失败（不影响已提交检查点）: {}", plain_error(&error));
            }
            if let Err(error) = self.reclaim_conv_checkpoints(backend, dk).await {
                log::warn!("同步：回收旧对话检查点失败（保留文件，下一次再试）: {}", plain_error(&error));
            }
        }
        Ok(())
    }

    /// 记录一次落地结果：进度进 `sync_status`，变化的会话 id 发给前端。
    fn record_stream_applied(&mut self, name: StreamName, applied: &StreamApplied) {
        if !applied.conversation_ids.is_empty() {
            self.deps
                .events
                .data_applied_ids("conversations", &applied.conversation_ids);
        }
        if let Some(p) = &applied.progress {
            self.stream_progress.insert(name, p.clone());
        } else if applied.changed {
            // 这一轮落地完成且没有新进度：清掉「正在同步」的旧进度，别让界面停在 N/M。
            self.stream_progress.remove(&name);
        }
    }

    /// 发布本机对话流的保留声明（只写本设备目录）。
    async fn publish_conv_retention(
        &mut self,
        backend: &Arc<dyn Backend>,
        dk: &DataKey,
    ) -> Result<(), AppError> {
        let st = self.ledger.st.stream(StreamName::Conv);
        let device = self.ledger.st.device_id.clone();
        let retention = super::streams::ConvRetention {
            format: 1,
            needs: st
                .cursors
                .iter()
                .map(|(source, cursor)| (source.clone(), cursor.snap.max(1)))
                .collect(),
        };
        let plain = serde_json::to_vec(&retention)
            .map_err(|e| AppError::Other(format!("序列化保留声明失败：{e}")))?;
        let sealed = seal_stream_file(
            dk,
            StreamName::Conv,
            StreamFileKind::Retention,
            &device,
            0,
            None,
            &plain,
        )?;
        backend
            .put(&format::conv_retention_path(&device), &sealed)
            .await
            .map_err(storage_err)?;
        Ok(())
    }

    /// 回收本机已发布的旧检查点。调用方必须先保证新检查点已完整提交。
    async fn reclaim_conv_checkpoints(
        &mut self,
        backend: &Arc<dyn Backend>,
        dk: &DataKey,
    ) -> Result<(), AppError> {
        let device = self.ledger.st.device_id.clone();
        let own = backend.list(&StreamName::Conv.remote_dir(&device)).await.map_err(storage_err)?;
        let mut published = Vec::new();
        for entry in own.iter().filter(|e| e.is_dir) {
            if let Some(num) = entry.name.strip_prefix("checkpoint-") {
                if let Ok(seq) = num.parse::<u64>() {
                    if backend
                        .get(&format!("{}/manifest.msync", format::committed_snapshot_dir(&device, seq)))
                        .await
                        .map_err(storage_err)?
                        .is_some()
                    {
                        published.push(seq);
                    }
                }
            }
        }
        published.sort_unstable();
        if published.len() <= 1 {
            return Ok(());
        }
        let mut peers = Vec::new();
        for peer in self
            .ledger
            .st
            .cursors
            .keys()
            .filter(|p| *p != &device)
        {
            let remote = BackendStreamRemote::new(
                backend.clone(),
                dk.clone(),
                peer.clone(),
                StreamName::Conv,
            );
            peers.push(super::streams::read_peer_retention(&remote).await?);
        }
        let reclaim = super::streams::reclaimable_checkpoints(&device, &published, &peers);
        for seq in reclaim {
            backend
                .delete(&format::committed_snapshot_dir(&device, seq))
                .await
                .map_err(storage_err)?;
        }
        Ok(())
    }

    fn set_stream_cursor(&mut self, name: StreamName, device: &str, cursor: Cursor) {
        let mut st = self.ledger.st.stream(name);
        if st.cursors.get(device) == Some(&cursor) {
            return;
        }
        st.cursors.insert(device.to_string(), cursor);
        self.ledger.st.set_stream(name, st);
        self.ledger.dirty.state = true;
    }

    /// 按需拉一块同步来的图片（懒加载）。
    ///
    /// 只在对话档和同步都开着时工作。另一台设备离线分叉后，分支里的图片
    /// 可能来自本机此前上传的文件。图片和私钥共用 blob 目录，必须核对图片格式。
    pub async fn fetch_blob(
        &mut self,
        device: &str,
        name: &str,
    ) -> Result<Option<Vec<u8>>, AppError> {
        if !self.ledger.enabled() || !self.ledger.st.tier_enabled(SyncTier::Conversation) {
            return Ok(None);
        }
        if !is_valid_device_id(device) {
            return Ok(None);
        }
        let backend = self.ensure_backend()?;
        let dk = self.data_key()?;
        let Some(mut bytes) = crate::sync::blob::download_blob(&backend, &dk, device, name).await?
        else {
            return Ok(None);
        };
        let valid = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format()
            .ok()
            .and_then(|reader| reader.into_dimensions().ok())
            .is_some_and(|(w, h)| w > 0 && h > 0);
        if !valid {
            zeroize::Zeroize::zeroize(&mut bytes);
            return Err(AppError::Other("同步图片格式无效。".into()));
        }
        Ok(Some(bytes))
    }

    /// 测试专用：跳过「捕获」，直接拉取并落地——模拟「防抖窗口里本机刚改了东西、还没被捕获，
    /// 远端落地就来了」。落地步骤自己会在写者锁内先捕获一次，这里验证它没有把本机改动吞掉。
    #[cfg(test)]
    pub(crate) async fn test_pull_and_apply_without_capture(&mut self) -> Vec<String> {
        let backend = self.ensure_backend().expect("backend");
        let dk = self.data_key().expect("dk");
        let report = {
            let mut driver = self.config_driver(Some(dk.clone()));
            driver.pull(&backend).await.expect("pull")
        };
        let errors = {
            let mut driver = self.config_driver(Some(dk));
            driver.apply_pending(true).await
        };
        self.needs_upgrade = report.needs_upgrade;
        self.flush().expect("flush");
        self.publish();
        errors
    }

    // ═══════════════════════════════════════════════════════════════════
    // 三档开关
    // ═══════════════════════════════════════════════════════════════════

    /// 打开 / 关闭某一档。
    ///
    /// 打开：按加入策略准备本机数据，再跑一轮完整同步。Cloud 保留本机已有内容但不上传，
    /// 机密 Merge 要等远端拉取完成才能判断哪些是本机独有的内容。
    /// 关闭：**不删**远端文件、不删本机数据，只是之后不再上传 / 拉取（关着的流在捕获阶段就跳过）。
    pub async fn enable_tier(
        &mut self,
        tier: &str,
        enabled: bool,
        strategy: JoinStrategy,
    ) -> Result<(), AppError> {
        if !self.ledger.enabled() {
            return Err(AppError::Other("还没有开启同步。".into()));
        }
        let tier = match tier {
            "conversation" => SyncTier::Conversation,
            "secret" => SyncTier::Secret,
            // 配置档恒为开：一期行为，不允许关掉它（否则这套同步就没有任何意义）
            "config" => {
                return Err(AppError::Other(
                    "「普通配置」这一档是同步的基础，不能关闭。".into(),
                ))
            }
            other => return Err(AppError::Other(format!("未知的同步档位：{other}"))),
        };
        let name = match tier {
            SyncTier::Conversation => StreamName::Conv,
            SyncTier::Secret => StreamName::Sec,
            _ => unreachable!(),
        };
        if name == StreamName::Conv && self.ledger.st.stream(name).conv_upload.is_some() {
            if enabled && strategy != JoinStrategy::Cloud {
                return self.run_round(RoundKind::Full).await;
            }
            // 上传中断后可以直接改选云端优先。即使新的准备步骤失败，也不能再自动上传。
            let mut st = self.ledger.st.stream(name);
            if st.conv_upload == Some(ConvUpload::Checkpoint) {
                st.abandoned_checkpoint = Some(st.seq);
                self.ledger.st.set_stream(name, st);
            }
            self.ledger.st.tiers.conversation = false;
            self.set_conv_upload(None)?;
            self.publish();
            if !enabled {
                self.retry_discard_checkpoint().await;
                return Ok(());
            }
        }
        let joining = enabled && !self.ledger.st.tier_enabled(tier);
        if enabled && !joining && name == StreamName::Conv && !self.ledger.st.stream(name).applied {
            return self.run_round(RoundKind::Full).await;
        }
        // 本机排队的旧改动处理完，才能打开开关。准备失败时后续轮次仍然跳过这条流。
        let prepared = if joining {
            let backend = self.ensure_backend()?;
            let dk = self.data_key()?;
            self.build_drivers(Some(name));
            let driver = self
                .drivers
                .get_mut(&name)
                .ok_or_else(|| AppError::Other(format!("无法初始化{}同步", stream_label(name))))?;
            let upload_conv = name == StreamName::Conv && strategy != JoinStrategy::Cloud;
            let segments = if upload_conv {
                // 和断线重试共用捕获前的上传入口，先让开关和未完成标记一起落盘。
                Vec::new()
            } else {
                driver.export_full_for_join(strategy).await?
            };
            let mut st = driver.state();
            st.applied = false;
            if name == StreamName::Sec {
                st.merge_pending = strategy == JoinStrategy::Merge;
            } else if upload_conv {
                st.merge_pending = false;
            }
            st.conv_upload = upload_conv.then_some(ConvUpload::Segments);
            self.ledger.st.set_stream(name, st);
            Some((backend, dk, segments))
        } else {
            None
        };
        match tier {
            SyncTier::Conversation => self.ledger.st.tiers.conversation = enabled,
            SyncTier::Secret => self.ledger.st.tiers.secret = enabled,
            _ => unreachable!(),
        }
        self.ledger.dirty.state = true;
        self.flush()?;
        self.publish();
        let Some((backend, dk, segments)) = prepared else {
            return Ok(());
        };
        if !segments.is_empty() {
            self.pending_segments.insert(name, Zeroizing::new(segments));
            self.upload_stream(name, &backend, &dk).await?;
            self.flush()?;
        }
        // 再跑一轮完整同步：拉取别人的数据并落地。
        self.run_round(RoundKind::Full).await
    }

    /// 某一档是否开着（命令层 / 界面用）。
    pub fn tier_enabled(&self, tier: SyncTier) -> bool {
        self.ledger.st.tier_enabled(tier)
    }

    // ═══════════════════════════════════════════════════════════════════
    // 开启 / 加入 / 停止
    // ═══════════════════════════════════════════════════════════════════

    /// 连通性 + 权限自检。`secret` 为空且当前已开启同一份 WebDAV 存储时用已保存的密码。
    pub async fn test_storage(
        &self,
        storage: &StorageConfig,
        secret: Option<Zeroizing<String>>,
    ) -> Result<(), AppError> {
        let secret = match secret.filter(|s| !s.is_empty()) {
            Some(s) => Some(s),
            None if self.ledger.st.storage.as_ref() == Some(storage) => self.storage_secret()?,
            None => None,
        };
        let backend = self
            .deps
            .backends
            .build(storage, secret.as_deref().map(|s| s.as_str()))
            .map_err(storage_err)?;
        let result = backend.probe().await.map_err(storage_err);
        backend.close().await;
        result
    }

    /// 开启同步（第一台设备）。
    pub async fn create(
        &mut self,
        storage: StorageConfig,
        secret: Option<Zeroizing<String>>,
    ) -> Result<SyncCreateResult, AppError> {
        if self.ledger.enabled() {
            return Err(AppError::Other("同步已经开启了。".into()));
        }
        let secret = secret.filter(|s| !s.is_empty());
        let backend = self
            .deps
            .backends
            .build(&storage, secret.as_deref().map(|s| s.as_str()))
            .map_err(storage_err)?;
        backend.probe().await.map_err(storage_err)?;
        if backend.get(META_FILE).await.map_err(storage_err)?.is_some() {
            backend.close().await;
            return Err(AppError::Other(
                "该位置已有同步数据，请用「加入已有同步」。".into(),
            ));
        }

        let (rk, dk, wrapped) = crypto::generate_vault()?;
        let device_id = new_device_id();

        // SFTP 存储：把同步目录加进受保护路径，免得 Agent 把它删了
        let mut protected = None;
        if let Some(root) = backend.protected_root().await {
            self.add_protected_path(&root).await;
            protected = Some(root);
        }

        // 全新账本：每个源全量导出为 Set op（当前时钟）
        let previous = std::mem::replace(&mut self.ledger, Ledger::fresh());
        self.ledger.set_identity(&device_id);
        self.ledger.st.device_name = self.deps.default_device_name.clone();
        self.ledger.st.storage = Some(storage.clone());
        self.ledger.st.last_app_version = self.deps.app_version.clone();
        self.ledger.st.protected_path = protected;
        let built = self
            .create_inner(
                &backend,
                &dk,
                &wrapped,
                secret.as_deref().map(|s| s.as_str()),
                &rk,
            )
            .await;
        match built {
            Ok(result) => {
                // 创建完成后复用刚通过校验的连接，不必等第一轮定时检查才开始监听。
                self.attach_backend(storage, backend);
                self.dk = Some(dk);
                self.publish();
                Ok(result)
            }
            Err(e) => {
                // 回滚：远端只可能留下本机的设备目录与 meta（尽力清理），本机账本放回去
                let _ = backend.delete(&format::device_dir(&device_id)).await;
                let _ = backend.delete(META_FILE).await;
                backend.close().await;
                self.ledger = previous;
                let _ = self.files.wipe();
                for slot in SecretSlot::sync_slots() {
                    let _ = self.deps.secrets.delete(&slot);
                }
                self.publish();
                Err(e)
            }
        }
    }

    async fn create_inner(
        &mut self,
        backend: &Arc<dyn Backend>,
        dk: &DataKey,
        wrapped: &crypto::WrappedKey,
        storage_secret: Option<&str>,
        rk: &RecoveryKey,
    ) -> Result<SyncCreateResult, AppError> {
        let wall = self.now_ms();
        let platform = self.deps.platform;
        for adapter in self.deps.adapters.clone() {
            let key = adapter.key();
            let doc = adapter.read_json().await?;
            let ledger = &mut self.ledger;
            let idmaps = ledger.st.idmaps.entry(key.to_string()).or_default();
            let ops = {
                let mut ctx = super::core::DiffCtx {
                    rules: adapter.rules(),
                    platform,
                    idmaps,
                    clock: &mut ledger.clock,
                    wall_ms: wall,
                    suppress_removes: false,
                };
                super::core::export_all(key, &doc, &mut ctx)
            };
            let mirror = ledger.mirrors.entry(key.to_string()).or_default();
            for op in &ops {
                mirror.merge(op);
            }
            ledger.set_baseline(key, doc);
            ledger.set_applied(key, true);
        }

        // 快照先于 meta：meta 是「这份同步已经存在」的标记，放最后写
        let _ = self.files.wipe();
        self.view.history.lock().clear();
        self.ledger.st.seq = 1;
        let (mirrors, idmaps) = self.ledger.snapshot_parts();
        let snap = encode_snapshot(
            dk,
            &self.device_info(),
            1,
            &mirrors,
            &idmaps,
            self.ledger.st.tiers,
        )?;
        let device = self.ledger.st.device_id.clone();
        backend
            .put(&file_path(&device, FileKind::Snapshot, 1), &snap)
            .await
            .map_err(storage_err)?;
        let meta = SyncMeta::new(wrapped.clone(), self.now_rfc3339());
        backend
            .put(META_FILE, &meta.to_bytes())
            .await
            .map_err(storage_err)?;

        // 本机存密钥、落账本
        self.deps
            .secrets
            .set(&SecretSlot::SyncDataKey, &dk.to_b64())?;
        self.deps
            .secrets
            .set(&SecretSlot::SyncRecoveryKey, rk.canonical())?;
        if let (Some(StorageConfig::WebDav { .. }), Some(pw)) =
            (&self.ledger.st.storage, storage_secret)
        {
            self.deps
                .secrets
                .set(&SecretSlot::SyncStoragePassword, pw)?;
        }
        self.ledger.st.enabled = true;
        self.ledger.mark_all_dirty();
        self.flush()?;

        let storage = self.ledger.st.storage.clone().expect("刚设置过");
        let code = self
            .build_sync_code(&storage, storage_secret, rk.canonical())
            .await?;
        Ok(SyncCreateResult {
            recovery_key: rk.display().to_string(),
            sync_code: code.to_string(),
        })
    }

    /// 把同步目录（SFTP 服务器上的绝对路径）加进受保护路径。失败只记日志，不拦开启。
    async fn add_protected_path(&self, root: &str) {
        let root = root.to_string();
        let r = self
            .deps
            .settings
            .mutate(move |s| {
                if !s.custom_protected_paths.iter().any(|p| p == &root) {
                    s.custom_protected_paths.push(root);
                }
                Ok(())
            })
            .await;
        if let Err(e) = r {
            log::warn!("同步：把同步目录加入受保护路径失败: {e}");
        }
    }

    /// 生成同步码（加新设备用）。**本身就是机密**：含恢复密钥与存储密码。
    pub async fn build_sync_code(
        &self,
        storage: &StorageConfig,
        storage_secret: Option<&str>,
        rk_canonical: &str,
    ) -> Result<Zeroizing<String>, AppError> {
        build_sync_code(&self.deps, storage, storage_secret, rk_canonical).await
    }

    /// 加入已有同步。
    pub async fn join(&mut self, spec: JoinSpec, strategy: JoinStrategy) -> Result<(), AppError> {
        if self.ledger.enabled() {
            return Err(AppError::Other("同步已经开启了。".into()));
        }

        // ── 解析参数；同步码里的 SFTP 服务器先装进本机（失败要回滚） ──
        let mut installed = InstalledBundle::default();
        let (storage, secret, rk) = match spec {
            JoinSpec::Manual {
                storage,
                secret,
                recovery_key,
            } => (
                storage,
                secret.filter(|s| !s.is_empty()),
                RecoveryKey::parse(&recovery_key)?,
            ),
            JoinSpec::Code(code) => {
                let payload: SyncCodePayload<StorageConfig> = decode_sync_code(&code)?;
                let rk = RecoveryKey::parse(&payload.rk)?;
                let secret = Some(Zeroizing::new(payload.secret.clone())).filter(|s| !s.is_empty());
                let storage = payload.storage.clone();
                if matches!(storage, StorageConfig::Sftp { .. }) {
                    let bundle = payload
                        .sftp_connection
                        .clone()
                        .and_then(|v| serde_json::from_value::<SftpBundle>(v).ok())
                        .ok_or_else(|| {
                            AppError::Other(
                                "同步码里缺少 SFTP 服务器的信息，请在另一台设备上重新生成同步码。"
                                    .into(),
                            )
                        })?;
                    check_bundle_supported(&bundle)?;
                    installed = self
                        .install_bundle(&bundle, secret.as_deref().map(|s| s.as_str()))
                        .await?;
                }
                (storage, secret, rk)
            }
        };

        let result = self.join_inner(storage, secret, rk, strategy).await;
        if result.is_err() {
            self.rollback_bundle(installed).await;
        }
        result
    }

    async fn join_inner(
        &mut self,
        storage: StorageConfig,
        secret: Option<Zeroizing<String>>,
        rk: RecoveryKey,
        strategy: JoinStrategy,
    ) -> Result<(), AppError> {
        let backend = self
            .deps
            .backends
            .build(&storage, secret.as_deref().map(|s| s.as_str()))
            .map_err(storage_err)?;

        // 加入时尚未正式挂载后端，但首次拉取也要遵守同一轮的重连规则。
        backend.set_connection_control(self.view.connections.clone());
        let _round = self.view.connections.begin_round();
        // ── 读 meta、解出数据密钥 ──
        let Some(meta_bytes) = backend.get(META_FILE).await.map_err(storage_err)? else {
            backend.close().await;
            return Err(AppError::Other(
                "在这个位置没有找到同步数据。请确认存储位置（地址 / 目录）和另一台设备上的一致。"
                    .into(),
            ));
        };
        let meta = SyncMeta::from_bytes(&meta_bytes)?;
        let dk = meta.unwrap_data_key(&rk)?;
        // 到这里才确定要加入了：清掉上一次残留的账本与记录，之后落地产生的同步记录才不会被误删
        let _ = self.files.wipe();
        self.view.history.lock().clear();

        // ── 换新身份，拉取全部设备的数据 ──
        let previous = std::mem::replace(&mut self.ledger, Ledger::fresh());
        self.join_remap.clear();
        self.ledger.set_identity(&new_device_id());
        self.ledger.st.device_name = self.deps.default_device_name.clone();
        self.ledger.st.storage = Some(storage.clone());
        self.ledger.st.last_app_version = self.deps.app_version.clone();

        let outcome = self.join_pull_and_merge(&backend, &dk, strategy).await;
        let outcome = match outcome {
            Ok(()) => self.finish_join(&storage, secret.as_deref().map(|s| s.as_str()), &dk, &rk),
            Err(e) => Err(e),
        };
        match outcome {
            Ok(()) => {
                self.attach_backend(storage, backend);
                self.dk = Some(dk);
                self.last_error = None;
                self.needs_upgrade = false;
                self.publish();
                Ok(())
            }
            Err(e) => {
                backend.close().await;
                self.ledger = previous;
                self.join_remap.clear();
                let _ = self.files.wipe();
                for slot in SecretSlot::sync_slots() {
                    let _ = self.deps.secrets.delete(&slot);
                }
                self.publish();
                Err(e)
            }
        }
    }

    async fn join_pull_and_merge(
        &mut self,
        backend: &Arc<dyn Backend>,
        dk: &DataKey,
        strategy: JoinStrategy,
    ) -> Result<(), AppError> {
        let report = {
            let mut driver = self.config_driver(Some(dk.clone()));
            driver.pull(backend).await?
        };
        if report.needs_upgrade {
            return Err(AppError::Other(
                "云端的数据来自更新版本的应用，请先把本机升级到最新版本再加入。".into(),
            ));
        }
        if let Some(first) = report.soft_errors.first() {
            return Err(AppError::Other(first.clone()));
        }
        if !report.is_complete() {
            return Err(AppError::Other(
                "云端配置尚未读全，已保留本机配置和凭据。请稍后重新加入同步。".into(),
            ));
        }

        // 连接先于其它源：去重产生的 id 改写表要在处理设置 / 快捷指令之前就位
        let adapters = self.deps.adapters.clone();
        let mut ordered: Vec<&Arc<dyn SourceAdapter>> = Vec::with_capacity(adapters.len());
        ordered.extend(adapters.iter().filter(|a| a.key() == "connections"));
        ordered.extend(adapters.iter().filter(|a| a.key() != "connections"));
        for adapter in ordered {
            let adapter = adapter.clone();
            let mut driver = self.config_driver(Some(dk.clone()));
            driver
                .merge_into_doc(&adapter, ApplyMode::Join(strategy))
                .await?;
        }
        // 加入同步时连接去重产生的别名要**落盘**：以后任何一次上传（对话、记忆、凭据）
        // 和在其它设备上落地时都要按它换算。
        let pairs: Vec<(String, String)> = self
            .join_remap
            .iter()
            .map(|(a, b)| (a.clone(), b.clone()))
            .collect();
        super::join::record_connection_aliases(&mut self.ledger.st, &pairs);
        self.ledger.dirty.state = true;
        Ok(())
    }

    fn finish_join(
        &mut self,
        storage: &StorageConfig,
        storage_secret: Option<&str>,
        dk: &DataKey,
        rk: &RecoveryKey,
    ) -> Result<(), AppError> {
        self.deps
            .secrets
            .set(&SecretSlot::SyncDataKey, &dk.to_b64())?;
        self.deps
            .secrets
            .set(&SecretSlot::SyncRecoveryKey, rk.canonical())?;
        if let (StorageConfig::WebDav { .. }, Some(pw)) = (storage, storage_secret) {
            self.deps
                .secrets
                .set(&SecretSlot::SyncStoragePassword, pw)?;
        }
        self.ledger.st.enabled = true;
        // 所有源都已经在加入时对齐过镜像
        for adapter in &self.deps.adapters {
            self.ledger.set_applied(adapter.key(), true);
        }
        self.ledger.mark_all_dirty();
        self.flush()
    }

    async fn install_bundle(
        &self,
        bundle: &SftpBundle,
        password: Option<&str>,
    ) -> Result<InstalledBundle, AppError> {
        let mut installed = InstalledBundle::default();
        let conn = bundle.connection.clone();
        let id = conn.id.clone();

        // 连接：本机已有同 id 的就沿用（用户可能改过）
        let existed = self.deps.connections.read().await.get_by_id(&id).is_some();
        if !existed {
            let to_add = conn.clone();
            self.deps
                .connections
                .mutate(move |store| {
                    store.add(to_add);
                    Ok(())
                })
                .await?;
            installed.connection_added = Some(id.clone());
        }
        if let Some(pw) = password.filter(|p| !p.is_empty()) {
            let slot = SecretSlot::SshPassword(id.clone());
            if self.deps.secrets.get(&slot)?.is_none() {
                self.deps.secrets.set(&slot, pw)?;
                installed.password_set = Some(id.clone());
            }
        }
        // 主机指纹：同步码里带的等于用户在旧设备上确认过了
        if let Some(hk) = &bundle.host_key {
            match self
                .deps
                .known_hosts
                .record(&hk.host, hk.port, hk.entry.clone())
                .await
            {
                Ok(()) => installed.host_key = Some((hk.host.clone(), hk.port)),
                Err(_) => {
                    // 本机已有这台主机、指纹不同：不覆盖（安全边界），让用户自己去确认
                    self.rollback_bundle(installed).await;
                    return Err(AppError::Other(format!(
                        "本机已经记录了 {}:{} 的另一个主机指纹，和同步码里的不一致。请先在终端里连接这台服务器并确认指纹，再重新加入。",
                        hk.host, hk.port
                    )));
                }
            }
        }
        Ok(installed)
    }

    async fn rollback_bundle(&self, installed: InstalledBundle) {
        if let Some(id) = installed.connection_added {
            let _ = self
                .deps
                .connections
                .mutate(move |store| {
                    store.remove(&id);
                    Ok(())
                })
                .await;
        }
        if let Some(id) = installed.password_set {
            let _ = self.deps.secrets.delete(&SecretSlot::SshPassword(id));
        }
        if let Some((host, port)) = installed.host_key {
            let _ = self.deps.known_hosts.forget(&host, port).await;
        }
    }

    /// 停止同步：本机配置数据不动。`wipe_remote` 同时删掉云端本应用的同步文件。
    pub async fn disable(&mut self, wipe_remote: bool) -> Result<(), AppError> {
        if self.ledger.enabled() && wipe_remote {
            let backend = self.ensure_backend()?;
            backend.delete(DEVICES_DIR).await.map_err(storage_err)?;
            backend.delete(META_FILE).await.map_err(storage_err)?;
        }
        self.remote = None;
        self.observed = RemoteUpdates::default();
        self.remote_pull = RemotePull::default();
        if let Some((_, backend)) = self.backend.take() {
            backend.close().await;
        }
        for slot in SecretSlot::sync_slots() {
            if let Err(e) = self.deps.secrets.delete(&slot) {
                log::warn!("同步：清理{}失败: {}", slot.describe(), e);
            }
        }
        self.files.wipe()?;
        self.ledger = Ledger::fresh();
        self.dk = None;
        self.needs_upgrade = false;
        self.last_error = None;
        self.join_remap.clear();
        self.drivers.clear();
        self.pending_segments.clear();
        self.stream_errors.clear();
        self.stream_progress.clear();
        self.view.history.lock().clear();
        self.publish();
        Ok(())
    }

    // ═══════════════════════════════════════════════════════════════════
    // 其它命令
    // ═══════════════════════════════════════════════════════════════════

    pub fn set_device_name(&mut self, name: &str) -> Result<(), AppError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::Other("设备名称不能为空。".into()));
        }
        if name.chars().count() > 64 {
            return Err(AppError::Other("设备名称太长了（最多 64 个字）。".into()));
        }
        if !self.ledger.enabled() {
            return Err(AppError::Other("还没有开启同步。".into()));
        }
        self.ledger.st.device_name = name.to_string();
        self.ledger.dirty.state = true;
        self.flush()?;
        self.publish();
        Ok(())
    }

    /// 处理「大量删除」的确认：`accept` 放行并同步给其它设备，否则撤销本机删除。
    pub async fn confirm_held(&mut self, accept: bool) -> Result<(), AppError> {
        if !self.ledger.enabled() {
            return Err(AppError::Other("还没有开启同步。".into()));
        }
        // 配置流的扣留项在账本里；对话流的在驱动工厂里（它跨轮存活）。
        let mut acted = false;
        if !self.ledger.held.is_empty() {
            if accept {
                super::streams::check_held_channels(&self.ledger, &self.deps.settings).await?;
                self.ledger.release_held();
            } else {
                super::streams::withdraw_held_channels(
                    &self.ledger,
                    &self.deps.settings,
                    &self.deps.config_dir,
                )
                .await?;
                self.ledger.discard_held();
            }
            self.flush()?;
            acted = true;
        }
        for factory in self.deps.stream_drivers.clone() {
            if !factory.held().is_empty() {
                factory.confirm_held(accept);
                acted = true;
            }
        }
        if !acted {
            return Ok(());
        }
        self.publish();
        // 放行 → 上传；撤销 → 把被删的元素从镜像写回本机。两种都跑一轮完整同步。
        self.run_round(RoundKind::Full).await
    }
}

#[derive(Default)]
struct InstalledBundle {
    connection_added: Option<String>,
    password_set: Option<String>,
    host_key: Option<(String, u16)>,
}

/// 同步码带不过去的服务器：用私钥登录、或者要经过跳板机。
fn check_bundle_supported(bundle: &SftpBundle) -> Result<(), AppError> {
    let c = &bundle.connection;
    if c.auth_method != "Password" {
        return Err(AppError::Other(
            "这台服务器用私钥登录，同步码带不过去私钥。请先在本机添加这台服务器并导入私钥，再用「手动加入」输入恢复密钥。".into(),
        ));
    }
    if c.use_jump {
        return Err(AppError::Other(
            "这台服务器要经过跳板机登录，同步码带不过去跳板机的凭据。请先在本机添加这台服务器，再用「手动加入」输入恢复密钥。".into(),
        ));
    }
    Ok(())
}

/// 生成同步码。
pub async fn build_sync_code(
    deps: &SyncDeps,
    storage: &StorageConfig,
    storage_secret: Option<&str>,
    rk_canonical: &str,
) -> Result<Zeroizing<String>, AppError> {
    let mut secret = Zeroizing::new(storage_secret.unwrap_or("").to_string());
    let mut sftp_connection = None;
    if let StorageConfig::Sftp { connection_id, .. } = storage {
        let connection = deps
            .connections
            .read()
            .await
            .get_by_id(connection_id)
            .cloned()
            .ok_or_else(|| AppError::Other("同步用的服务器连接已经被删除了。".into()))?;
        if connection.auth_method == "Password" {
            if let Some(pw) = deps
                .secrets
                .get(&SecretSlot::SshPassword(connection_id.clone()))?
            {
                secret = Zeroizing::new(pw);
            }
        }
        let host_key = deps
            .known_hosts
            .list()
            .await
            .into_iter()
            .find(|(k, _)| *k == format!("{}:{}", connection.host.to_lowercase(), connection.port))
            .map(|(_, entry)| HostKeyBundle {
                host: connection.host.clone(),
                port: connection.port,
                entry,
            });
        let bundle = SftpBundle {
            connection,
            host_key,
        };
        sftp_connection = Some(
            serde_json::to_value(&bundle)
                .map_err(|e| AppError::Other(format!("生成同步码失败: {e}")))?,
        );
    }
    let payload = SyncCodePayload {
        storage: storage.clone(),
        secret: std::mem::take(&mut *secret),
        rk: rk_canonical.to_string(),
        sftp_connection,
    };
    Ok(encode_sync_code(&payload)?)
}

pub fn rfc3339_from_ms(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .unwrap_or_default()
        .to_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::connections::SavedConnection;

    fn conn(auth: &str, use_jump: bool) -> SavedConnection {
        SavedConnection {
            id: "c1".into(),
            name: "服务器".into(),
            host: "example.com".into(),
            port: 22,
            username: "root".into(),
            auth_method: auth.into(),
            key_path: None,
            key_id: None,
            group: None,
            last_connected: None,
            use_jump,
            jump_host: None,
            jump_port: None,
            jump_username: None,
            jump_auth_method: None,
            jump_key_path: None,
            jump_key_id: None,
            remote_platform: None,
            port_forwards: Vec::new(),
        }
    }

    fn bundle(auth: &str, use_jump: bool) -> SftpBundle {
        SftpBundle {
            connection: conn(auth, use_jump),
            host_key: None,
        }
    }

    #[test]
    fn sync_codes_cannot_carry_private_keys_or_jump_hosts() {
        assert!(check_bundle_supported(&bundle("Password", false)).is_ok());

        let key = check_bundle_supported(&bundle("PrivateKey", false)).unwrap_err();
        let text = plain_error(&key);
        assert!(text.contains("私钥"), "{text}");
        assert!(
            text.contains("手动加入"),
            "要告诉用户下一步怎么办（手动加入 + 恢复密钥）: {text}"
        );

        let jump = check_bundle_supported(&bundle("Password", true)).unwrap_err();
        assert!(plain_error(&jump).contains("跳板机"));
    }

    #[test]
    fn tier_keys_match_the_frontend_contract() {
        assert_eq!(tier_key(SyncTier::Config), "config");
        assert_eq!(tier_key(SyncTier::Conversation), "conversation");
        assert_eq!(tier_key(SyncTier::Secret), "secret");
        assert_eq!(stream_label(StreamName::Conv), "对话与记忆");
    }
}
