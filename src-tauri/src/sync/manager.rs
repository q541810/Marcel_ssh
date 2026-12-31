//! `SyncManager`：同步的 manager。
//!
//! 它**协调**一堆东西——数据变更总线、定时器、前端命令、引擎的一轮同步、前端事件——所以是
//! manager 而不是纯功能。结构是一个 tokio 任务 + 命令通道的 actor：
//!
//! - 引擎 [`SyncEngine`] 被 actor **独占**，同一时刻只跑一轮同步（命令 / 定时 / 本机改动都排队）；
//! - 命令层不碰引擎：「读」（状态、设备、同步记录）直接读 [`SharedView`]，不用等一轮同步跑完；
//!   「写」（开启 / 加入 / 立即同步 / 停止……）发命令给 actor 并等回执；
//! - 触发：前端第一次 `sync_now`（或 15 秒兜底）后首轮；有数据往来时提前复查，空闲后逐步放缓；
//!   本机改动（订阅 `DataChangeBus`）防抖后捕获并上传；失败按 5 秒 → 5 分钟指数退避；
//!   一轮把对端的增量段读满了、还有剩余时，1 秒后紧接着下一轮（落后几千段不用一分多钟一批地追）。
//!
//! **启动后不立刻落地**：首轮要等前端订阅好 `sync-data-applied` 之后（前端 `initSync` 订阅完会调
//! `sync_now`），否则启动期落地发出的事件前端收不到，界面就停在旧数据上，下一次保存还会把旧数据
//! 整份存回去。15 秒兜底是给「前端迟迟不来」（比如窗口没打开）的情形。

use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::time::Instant;
use zeroize::Zeroizing;

use super::backends::{ProductionBackends, StopRequest};
use super::core::path::{split_platform_prefix, PrefixKind};
use super::core::{wall_clock_ms, Platform, RecoveryKey, Seg};
use super::docedit;
use super::engine::{
    build_sync_code, plain_error, JoinSpec, RoundKind, SharedView, SyncDeps, SyncEngine, SyncEvents,
};
use super::history::{HistoryStore, UndoAction};
use super::scheduler::{Scheduler, Timing};
use super::secrets::{KeychainSecrets, SyncSecretStore};
use super::sources::{build_adapters, SourceStores};
use super::storage::StorageConfig;
use super::store::LedgerFiles;
use super::types::{
    JoinStrategy, SecretGroupEstimate, SyncCreateResult, SyncDataApplied, SyncDevice,
    SyncHistoryEntry, SyncStatus, TierEstimate,
};
use crate::config::keychain::SecretSlot;
use crate::data::{DataChange, DataChangeBus, DataSourceId};
use crate::error::AppError;
use crate::ssh::connection::SshManager;

// ═══════════════════════════════════════════════════════════════════════
// 命令
// ═══════════════════════════════════════════════════════════════════════

type Reply<T> = oneshot::Sender<Result<T, AppError>>;

enum Cmd {
    SyncNow(Reply<()>),
    Create {
        storage: StorageConfig,
        secret: Option<Zeroizing<String>>,
        reply: Reply<SyncCreateResult>,
    },
    Join {
        spec: JoinSpec,
        strategy: JoinStrategy,
        reply: Reply<()>,
    },
    SetDeviceName {
        name: String,
        reply: Reply<()>,
    },
    ConfirmHeld {
        accept: bool,
        reply: Reply<()>,
    },
    /// 按需拉一块同步来的图片（懒加载）：本机没有时才调。
    FetchBlob {
        device: String,
        name: String,
        reply: Reply<Option<Vec<u8>>>,
    },
    SetTier {
        tier: String,
        enabled: bool,
        strategy: JoinStrategy,
        reply: Reply<()>,
    },
    Disable {
        wipe_remote: bool,
        stop: StopRequest,
        reply: Reply<()>,
    },
}

// ═══════════════════════════════════════════════════════════════════════
// Tauri 事件
// ═══════════════════════════════════════════════════════════════════════

/// `AppHandle` 要到 `setup` 才有，所以先造一个空壳，`start` 时再装上。
#[derive(Default)]
pub struct TauriEvents {
    app: RwLock<Option<tauri::AppHandle>>,
}

impl TauriEvents {
    fn attach(&self, app: tauri::AppHandle) {
        *self.app.write() = Some(app);
    }
}

impl SyncEvents for TauriEvents {
    fn status(&self, status: &SyncStatus) {
        use tauri::Emitter;
        if let Some(app) = self.app.read().as_ref() {
            let _ = app.emit("sync-status", status);
        }
    }

    fn data_applied(&self, source: &str) {
        self.data_applied_ids(source, &[]);
    }

    fn data_applied_ids(&self, source: &str, ids: &[String]) {
        use tauri::Emitter;
        if let Some(app) = self.app.read().as_ref() {
            let _ = app.emit(
                "sync-data-applied",
                SyncDataApplied {
                    source: source.to_string(),
                    conversation_ids: ids.to_vec(),
                },
            );
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════
// SyncManager
// ═══════════════════════════════════════════════════════════════════════

/// 构造 `SyncManager` 需要的东西（都来自 `AppState`）。
pub struct SyncWiring {
    pub config_dir: PathBuf,
    pub stores: SourceStores,
    pub ssh_manager: SshManager,
    pub data_changes: DataChangeBus,
    /// 启动加载时碰到损坏、被迫改用默认值的配置。
    pub load_failures: Vec<DataSourceId>,
    /// 本机有哪些连接 / 渠道 / MCP 服务器（机密流算「可枚举槽位」用）。
    ///
    /// 不用 `stores` 里的句柄现取：`JsonStore::read()` 是 async，而驱动工厂的
    /// `create` 是同步的；这里给一个已经装好的同步取数口（`AppState` 侧用
    /// `blocking_read` 的快照缓存，或由调用方每次刷新）。
    pub secret_catalog:
        Option<Arc<dyn Fn() -> crate::config::keychain::SecretSlotCatalog + Send + Sync>>,
    /// 对话库（T2）：对话流的行同步必须走它自己的连接与锁。接线在 `lib.rs`，
    /// 这里只收已经包好的句柄、库名与体量估算，不认识会话库的具体类型。
    pub conv_handle: Arc<dyn crate::sync::streams::ConvDbHandle>,
    pub conv_db_name: &'static str,
    pub conv_estimate: Arc<dyn Fn() -> Result<(usize, usize, u64), crate::error::AppError> + Send + Sync>,
    /// 记忆库（T4）：与对话同一条流，按 `db` 字段分流。
    pub memory_store: Arc<crate::memory::MemoryStore>,
    /// 「这段对话有任务在跑或在压缩吗」：对话流延迟落地用。由 `lib.rs` 捕获
    /// `AppState` 的两张表注入——`sync/` 不认识 `AppState`。
    pub running_conversations: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

struct Inner {
    tx: mpsc::UnboundedSender<Cmd>,
    rx: Mutex<Option<mpsc::UnboundedReceiver<Cmd>>>,
    engine: Mutex<Option<SyncEngine>>,
    view: Arc<SharedView>,
    deps: Arc<SyncDeps>,
    bus: DataChangeBus,
    events: Option<Arc<TauriEvents>>,
}

#[derive(Clone)]
pub struct SyncManager {
    inner: Arc<Inner>,
}

impl SyncManager {
    /// 生产构造：系统密钥链 + 真实存储后端 + Tauri 事件。不起任何任务，等 [`Self::start`]。
    pub fn new(wiring: SyncWiring) -> Self {
        let secrets: Arc<dyn SyncSecretStore> = Arc::new(KeychainSecrets);
        let adapters = build_adapters(&wiring.stores, secrets.clone());
        let events = Arc::new(TauriEvents::default());
        // 先算好驱动工厂：它们要借 `wiring`，而下面构造 `SyncDeps` 会把 `wiring` 的字段移走。
        // 对话流（T2）：T4 加记忆库时在 `databases` 里再 push 一项，驱动代码不用改。
        // T4：记忆库也走同一条「对话与记忆」流（驱动按 `db` 字段分流）。
        let conv_factory = {
            let mut f = crate::sync::streams::ConvStreamFactory::new(
                vec![crate::sync::streams::ConvDatabase {
                    name: wiring.conv_db_name,
                    tables: crate::sync::streams::CONV_TABLES,
                    handle: wiring.conv_handle.clone(),
                }],
                wiring.config_dir.clone(),
            );
            f.push_database(crate::sync::streams::memory::memory_database(
                wiring.memory_store.clone(),
            ));
            Arc::new(f)
        };
        let mut stream_drivers: Vec<Arc<dyn crate::sync::streams::StreamDriverFactory>> =
            vec![conv_factory];
        stream_drivers.extend(secret_factories(&wiring, &secrets));
        let deps = Arc::new(SyncDeps {
            config_dir: wiring.config_dir,
            adapters,
            settings: wiring.stores.settings.clone(),
            connections: wiring.stores.connections.clone(),
            known_hosts: wiring.stores.known_hosts.clone(),
            secrets,
            backends: Arc::new(ProductionBackends::new(
                wiring.ssh_manager,
                wiring.stores.connections.clone(),
            )),
            events: events.clone(),
            now_ms: Arc::new(wall_clock_ms),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            platform: Platform::current(),
            default_device_name: default_device_name(),
            load_failures: wiring.load_failures,
            stream_drivers,
            running_conversations: wiring.running_conversations,
            conv_estimate: wiring.conv_estimate.clone(),
        });
        Self::with_deps(deps, wiring.data_changes, Some(events))
    }

    /// 用现成的依赖构造（测试）。
    pub(crate) fn with_deps(
        deps: Arc<SyncDeps>,
        bus: DataChangeBus,
        events: Option<Arc<TauriEvents>>,
    ) -> Self {
        let files = LedgerFiles::new(&deps.config_dir);
        let view = Arc::new(SharedView::new(HistoryStore::load(files.history_file())));
        Self::with_deps_and_view(deps, bus, events, view)
    }

    /// 同上，并指定共享视图（测试里想让 manager 与另一个引擎共用同一份同步记录时用）。
    pub(crate) fn with_deps_and_view(
        deps: Arc<SyncDeps>,
        bus: DataChangeBus,
        events: Option<Arc<TauriEvents>>,
        view: Arc<SharedView>,
    ) -> Self {
        let engine = SyncEngine::new(deps.clone(), view.clone());
        let (tx, rx) = mpsc::unbounded_channel();
        SyncManager {
            inner: Arc::new(Inner {
                tx,
                rx: Mutex::new(Some(rx)),
                engine: Mutex::new(Some(engine)),
                view,
                deps,
                bus,
                events,
            }),
        }
    }

    /// 在 `setup` 里调用：装上 `AppHandle`、清理旧版残留、起 actor。重复调用无效。
    pub fn start(&self, app: tauri::AppHandle) {
        if let Some(events) = &self.inner.events {
            events.attach(app);
        }
        let Some(actor) = self.take_actor(Timing::default()) else {
            return;
        };
        let config_dir = self.inner.deps.config_dir.clone();
        let secrets = self.inner.deps.secrets.clone();
        tauri::async_runtime::spawn(async move {
            // 旧版同步残留：不管开没开同步每次启动都清（几个 remove_file + 四次密钥链删除）
            let _ = tokio::task::spawn_blocking(move || {
                cleanup_legacy_sync(&config_dir, secrets.as_ref())
            })
            .await;
        });
        tauri::async_runtime::spawn(actor);
    }

    /// 取出 actor 的运行体（只能取一次）。
    pub(crate) fn take_actor(
        &self,
        timing: Timing,
    ) -> Option<impl std::future::Future<Output = ()> + Send + 'static> {
        let engine = self.inner.engine.lock().take()?;
        let rx = self.inner.rx.lock().take()?;
        let changes = self.inner.bus.subscribe();
        Some(actor_loop(engine, rx, changes, timing))
    }

    // ── 读（不等引擎） ──

    pub fn status(&self) -> SyncStatus {
        self.inner.view.status.read().clone()
    }

    pub fn list_devices(&self) -> Vec<SyncDevice> {
        self.inner.view.devices.read().clone()
    }

    pub fn list_history(&self, limit: usize) -> Vec<SyncHistoryEntry> {
        self.inner.view.history.lock().list(limit)
    }

    pub fn get_recovery_key(&self) -> Result<String, AppError> {
        if !self.status().enabled {
            return Err(AppError::Other("还没有开启同步。".into()));
        }
        let rk = self
            .inner
            .deps
            .secrets
            .get(&SecretSlot::SyncRecoveryKey)?
            .map(Zeroizing::new)
            .ok_or_else(|| AppError::Other("本机没有保存恢复密钥。".into()))?;
        Ok(RecoveryKey::parse(&rk)?.display().to_string())
    }

    pub async fn get_sync_code(&self) -> Result<String, AppError> {
        let deps = &self.inner.deps;
        let Some(storage) = self.inner.view.storage.read().clone() else {
            return Err(AppError::Other("还没有开启同步。".into()));
        };
        let rk = deps
            .secrets
            .get(&SecretSlot::SyncRecoveryKey)?
            .map(Zeroizing::new)
            .ok_or_else(|| AppError::Other("本机没有保存恢复密钥。".into()))?;
        let storage_secret = match storage {
            StorageConfig::WebDav { .. } => deps
                .secrets
                .get(&SecretSlot::SyncStoragePassword)?
                .map(Zeroizing::new),
            StorageConfig::Sftp { .. } => None,
        };
        let code = build_sync_code(
            deps,
            &storage,
            storage_secret.as_deref().map(|s| s.as_str()),
            &rk,
        )
        .await?;
        Ok(code.to_string())
    }

    /// 连通性 + 权限自检。不经 actor：开启向导里「测试连接」不该排在一轮同步后面。
    pub async fn test_storage(
        &self,
        storage: StorageConfig,
        secret: Option<String>,
    ) -> Result<(), AppError> {
        let deps = &self.inner.deps;
        let secret = secret.map(Zeroizing::new).filter(|s| !s.is_empty());
        let secret = match secret {
            Some(s) => Some(s),
            // 已开启同一份 WebDAV 存储时用已保存的密码（设置页里不会再要用户输一遍）
            None if self.inner.view.storage.read().as_ref() == Some(&storage) => deps
                .secrets
                .get(&SecretSlot::SyncStoragePassword)?
                .map(Zeroizing::new),
            None => None,
        };
        let backend = deps
            .backends
            .build(&storage, secret.as_deref().map(|s| s.as_str()))
            .map_err(AppError::from)?;
        let result = backend.probe().await.map_err(AppError::from);
        backend.close().await;
        result
    }

    // ── 写（经 actor） ──

    async fn request<R>(&self, make: impl FnOnce(Reply<R>) -> Cmd) -> Result<R, AppError> {
        let (tx, rx) = oneshot::channel();
        self.inner
            .tx
            .send(make(tx))
            .map_err(|_| AppError::Other("同步服务没有在运行。".into()))?;
        rx.await
            .map_err(|_| AppError::Other("同步服务已经停止。".into()))?
    }

    /// 立即同步一次（前端窗口获得焦点 / 手机回到前台 / 用户点按钮都走这里）。
    /// 没开同步时什么都不做；**第一次调用**同时解除启动后的「等前端」闸门。
    /// 按需拉一块同步来的图片（懒加载）。没开同步 / 不在对话档时返回 `None`。
    pub async fn fetch_blob(
        &self,
        device: String,
        name: String,
    ) -> Result<Option<Vec<u8>>, AppError> {
        self.request(|reply| Cmd::FetchBlob {
            device,
            name,
            reply,
        })
        .await
    }

    pub async fn sync_now(&self) -> Result<(), AppError> {
        self.request(Cmd::SyncNow).await
    }

    pub async fn create(
        &self,
        storage: StorageConfig,
        secret: Option<String>,
    ) -> Result<SyncCreateResult, AppError> {
        let secret = secret.map(Zeroizing::new);
        self.request(|reply| Cmd::Create {
            storage,
            secret,
            reply,
        })
        .await
    }

    pub async fn join_code(&self, code: String, strategy: JoinStrategy) -> Result<(), AppError> {
        let spec = JoinSpec::Code(Zeroizing::new(code));
        self.request(|reply| Cmd::Join {
            spec,
            strategy,
            reply,
        })
        .await
    }

    pub async fn join_manual(
        &self,
        storage: StorageConfig,
        secret: Option<String>,
        recovery_key: String,
        strategy: JoinStrategy,
    ) -> Result<(), AppError> {
        let spec = JoinSpec::Manual {
            storage,
            secret: secret.map(Zeroizing::new),
            recovery_key: Zeroizing::new(recovery_key),
        };
        self.request(|reply| Cmd::Join {
            spec,
            strategy,
            reply,
        })
        .await
    }

    pub async fn set_device_name(&self, name: String) -> Result<(), AppError> {
        self.request(|reply| Cmd::SetDeviceName { name, reply })
            .await
    }

    pub async fn confirm_held(&self, accept: bool) -> Result<(), AppError> {
        self.request(|reply| Cmd::ConfirmHeld { accept, reply })
            .await
    }

    /// 打开 / 关闭某一档（`"conversation"` / `"secret"`）。
    pub async fn set_tier(
        &self,
        tier: String,
        enabled: bool,
        strategy: JoinStrategy,
    ) -> Result<(), AppError> {
        self.request(|reply| Cmd::SetTier {
            tier,
            enabled,
            strategy,
            reply,
        })
        .await
    }

    /// 某一档的规模估算。**只有数量与名称，绝无值。**
    ///
    /// 对话档的数字来自对话库（会话数 / 消息里的图片条目数 / 库文件字节数）；机密档要等
    /// T6 把密钥链枚举接进来，现在返回空分组。
    pub fn tier_estimate(&self, tier: String) -> Result<TierEstimate, AppError> {
        if !self.status().enabled {
            return Err(AppError::Other("还没有开启同步。".into()));
        }
        if tier == "config" {
            return Ok(TierEstimate {
                tier,
                ..Default::default()
            });
        }
        if tier != "conversation" && tier != "secret" {
            return Err(AppError::Other(format!("未知的同步档位：{tier}")));
        }
        if tier == "conversation" {
            let (conversations, images, total_bytes) = (self.inner.deps.conv_estimate)()?;
            return Ok(TierEstimate {
                tier,
                conversations,
                images,
                total_bytes,
                secret_groups: Vec::new(),
            });
        }
        Ok(TierEstimate {
            tier,
            conversations: 0,
            images: 0,
            total_bytes: 0,
            secret_groups: Vec::<SecretGroupEstimate>::new(),
        })
    }

    pub async fn disable(&self, wipe_remote: bool) -> Result<(), AppError> {
        self.request(|reply| Cmd::Disable {
            wipe_remote,
            stop: self.inner.view.connections.request_stop(),
            reply,
        })
        .await
    }

    /// 撤销一条同步记录：把该处改回旧值。**走一次本机写入**——成功落盘后经总线广播，同步引擎
    /// 照常把它捕获成一条新的本机改动再同步给其它设备，没有任何特殊通道。
    pub async fn undo(&self, entry_id: &str) -> Result<(), AppError> {
        let deps = &self.inner.deps;
        let record = self
            .inner
            .view
            .history
            .lock()
            .get(entry_id)
            .cloned()
            .ok_or_else(|| AppError::Other("找不到这条同步记录（可能已经被清理）。".into()))?;
        if record.undone {
            return Err(AppError::Other("这条改动已经撤销过了。".into()));
        }
        let Some(action) = record.undo.clone() else {
            return Err(AppError::Other("这条记录无法撤销。".into()));
        };
        let adapter = deps
            .adapters
            .iter()
            .find(|a| a.key() == record.source)
            .cloned()
            .ok_or_else(|| AppError::Other("这条记录对应的数据已不再同步。".into()))?;
        let platform = deps.platform;
        let update = adapter
            .update_for_sync(
                Box::new(move |current: &Value| {
                    let mut doc = current.clone();
                    let changed = apply_undo(&mut doc, &action, platform)?;
                    Ok(changed.then_some(doc))
                }),
                super::sources::history_channel_guard(),
            )
            .await?;
        if update.committed {
            adapter.after_apply(&update.before, &update.json).await;
            deps.events.data_applied(adapter.key());
        }
        self.inner.view.history.lock().mark_undone(entry_id);
        Ok(())
    }
}

/// 对文档 JSON 执行撤销。返回文档是否真的变了。
fn apply_undo(doc: &mut Value, action: &UndoAction, platform: Platform) -> Result<bool, AppError> {
    fn own_path(path: &[Seg], platform: Platform) -> Result<Vec<Seg>, AppError> {
        match split_platform_prefix(path, platform) {
            (PrefixKind::Other, _) => Err(AppError::Other(
                "这条改动属于另一类设备（桌面 / 手机）的设置，无法在这台设备上撤销。".into(),
            )),
            (_, rest) => Ok(rest.to_vec()),
        }
    }
    match action {
        UndoAction::Leaf { path, old } => {
            let p = own_path(path, platform)?;
            Ok(match old {
                Some(v) => {
                    if docedit::get_leaf(doc, &p) == Some(v) {
                        false
                    } else {
                        docedit::set_leaf(doc, &p, v.clone())
                    }
                }
                None => docedit::remove_leaf(doc, &p),
            })
        }
        UndoAction::RemoveElement { path } => {
            Ok(docedit::remove_element(doc, &own_path(path, platform)?))
        }
        UndoAction::RestoreElement { path, element } => Ok(docedit::restore_element(
            doc,
            &own_path(path, platform)?,
            element.clone(),
        )),
    }
}

/// 旧版同步遗留：文件 + 密钥链条目。
pub(crate) fn cleanup_legacy_sync(config_dir: &std::path::Path, secrets: &dyn SyncSecretStore) {
    let removed = crate::data::legacy::cleanup_legacy_sync_files(config_dir);
    if !removed.is_empty() {
        log::info!("已清理旧版同步遗留文件: {}", removed.join("、"));
    }
    for slot in SecretSlot::legacy_sync_slots() {
        if let Err(e) = secrets.delete(&slot) {
            log::warn!("清理旧版同步遗留的{}失败: {}", slot.describe(), e);
        }
    }
}

/// 二三期的流驱动工厂（目前只有机密流）。
fn secret_factories(
    wiring: &SyncWiring,
    secrets: &Arc<dyn SyncSecretStore>,
) -> Vec<Arc<dyn crate::sync::streams::StreamDriverFactory>> {
    let Some(catalog) = wiring.secret_catalog.clone() else {
        return Vec::new(); // 测试 / 无头模式没注入：机密流整条跳过
    };
    let factory: Arc<dyn crate::sync::streams::StreamDriverFactory> =
        Arc::new(crate::sync::streams::sec::SecretStreamFactory::new(
            crate::sync::streams::sec::SecretFactoryDeps {
                config_dir: wiring.config_dir.clone(),
                secrets: secrets.clone(),
                key_store: Arc::new(crate::ssh::key_store::SystemKeyStore),
                catalog,
                // 设备 id 写在账本 `state.json` 里，由引擎经 `StreamState` 交给驱动；
                // 工厂这一层拿不到，也不需要——驱动把它用在 op 的 HLC 上，构造时再问。
                device: Arc::new(String::new),
                pending: Arc::new(|| 0),
            },
        ));
    vec![factory]
}

/// 默认的设备名：主机名 / 机型。取不到就给一个通用名——用户可以随时改。
pub fn default_device_name() -> String {
    fn clean(s: String) -> Option<String> {
        let s = s.trim().to_string();
        (!s.is_empty()).then(|| s.chars().take(64).collect())
    }
    #[cfg(target_os = "android")]
    {
        let model = std::process::Command::new("getprop")
            .arg("ro.product.model")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(clean);
        model.unwrap_or_else(|| "我的手机".to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        std::env::var("COMPUTERNAME")
            .ok()
            .and_then(clean)
            .or_else(|| std::env::var("HOSTNAME").ok().and_then(clean))
            .or_else(|| {
                std::process::Command::new("hostname")
                    .output()
                    .ok()
                    .and_then(|o| String::from_utf8(o.stdout).ok())
                    .and_then(clean)
            })
            .unwrap_or_else(|| "我的电脑".to_string())
    }
}

// ═══════════════════════════════════════════════════════════════════════
// actor
// ═══════════════════════════════════════════════════════════════════════

async fn actor_loop(
    mut engine: SyncEngine,
    mut rx: mpsc::UnboundedReceiver<Cmd>,
    mut changes: broadcast::Receiver<DataChange>,
    timing: Timing,
) {
    let mut sched = Scheduler::new(timing, Instant::now());
    let mut changes_open = true;
    loop {
        let wake = if engine.enabled() {
            sched.next_wake()
        } else {
            None
        };
        tokio::select! {
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { break };
                handle_cmd(&mut engine, &mut sched, cmd).await;
            }
            changed = engine.next_remote_change() => {
                if changed {
                    sched.on_remote_change(Instant::now());
                }
            }
            change = changes.recv(), if changes_open => {
                match change {
                    Ok(c) => {
                        if c.source.sync_trigger() && engine.enabled() && engine.tier_enabled(c.source.tier()) {
                            sched.on_local_change(Instant::now());
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // 漏了几条：不知道是哪份变了，当成都变了
                        if engine.enabled() {
                            sched.on_local_change(Instant::now());
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => changes_open = false,
                }
            }
            _ = sleep_until_opt(wake), if wake.is_some() => {
                if let Some(kind) = sched.take_due(Instant::now()) {
                    let result = engine.run_round(kind).await;
                    if let Err(e) = &result {
                        log::warn!("同步失败（稍后退避重试）: {}", plain_error(e));
                    }
                    finish_round(&mut engine, &mut sched, kind, result.is_ok());
                }
            }
        }
    }
}

async fn sleep_until_opt(t: Option<Instant>) {
    match t {
        Some(t) => tokio::time::sleep_until(t).await,
        None => std::future::pending::<()>().await,
    }
}

/// 一轮跑完后的记账：成功重排周期、失败退避。这一轮把增量段读满了、对端还有剩余时，紧接着
/// 排下一轮——只在成功时；失败走退避，退避结束那一轮自然会接着读。
fn finish_round(engine: &mut SyncEngine, sched: &mut Scheduler, kind: RoundKind, ok: bool) {
    let now = Instant::now();
    sched.after_round(kind, ok, now);
    if ok {
        if engine.take_transferred() {
            sched.after_transfer(now);
        }
        if engine.take_follow_up() {
            sched.follow_up_soon(now);
        }
    }
}

async fn handle_cmd(engine: &mut SyncEngine, sched: &mut Scheduler, cmd: Cmd) {
    match cmd {
        Cmd::FetchBlob {
            device,
            name,
            reply,
        } => {
            // 取图可能排在整轮同步后。续聊已经停止或超时就不再发请求。
            if !reply.is_closed() {
                let _ = reply.send(engine.fetch_blob(&device, &name).await);
            }
        }
        Cmd::SyncNow(reply) => {
            sched.mark_ready();
            let result = if engine.enabled() {
                let r = engine.run_round(RoundKind::Full).await;
                finish_round(engine, sched, RoundKind::Full, r.is_ok());
                r
            } else {
                Ok(())
            };
            let _ = reply.send(result);
        }
        Cmd::Create {
            storage,
            secret,
            reply,
        } => {
            let result = engine.create(storage, secret).await;
            sched.reset(engine.enabled(), Instant::now());
            let _ = reply.send(result);
        }
        Cmd::Join {
            spec,
            strategy,
            reply,
        } => {
            let result = engine.join(spec, strategy).await;
            sched.reset(engine.enabled(), Instant::now());
            if result.is_ok() {
                // 本机独有的数据（ZERO 并入的）在队列里，马上传上去；失败了由退避重试，不影响「加入成功」
                let r = engine.run_round(RoundKind::Full).await;
                finish_round(engine, sched, RoundKind::Full, r.is_ok());
            }
            let _ = reply.send(result);
        }
        Cmd::SetDeviceName { name, reply } => {
            let _ = reply.send(engine.set_device_name(&name));
        }
        Cmd::ConfirmHeld { accept, reply } => {
            let result = engine.confirm_held(accept).await;
            finish_round(engine, sched, RoundKind::Full, result.is_ok());
            let _ = reply.send(result);
        }
        Cmd::SetTier {
            tier,
            enabled,
            strategy,
            reply,
        } => {
            let result = engine.enable_tier(&tier, enabled, strategy).await;
            // 打开某一档会顺带跑一轮完整同步：按「刚跑完一轮」记时（成功重排周期、失败退避）。
            // 关闭不跑同步，不必动调度器。
            if enabled {
                finish_round(engine, sched, RoundKind::Full, result.is_ok());
            }
            let _ = reply.send(result);
        }
        Cmd::Disable {
            wipe_remote,
            stop,
            reply,
        } => {
            // 本轮已落盘，解除本次停止信号。明确勾选删除云端时允许为删除操作单独建连。
            drop(stop);
            let result = engine.disable(wipe_remote).await;
            sched.reset(engine.enabled(), Instant::now());
            let _ = reply.send(result);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_actions_edit_the_document() {
        use serde_json::json;
        let k = |s: &str| Seg::key(s);
        let mut doc = json!({"fontSize": 18, "list": [{"id": "a", "n": 1}]});

        // 叶子改回旧值（平台前缀被剥掉）
        let own = if Platform::current() == Platform::Desktop {
            "@desktop"
        } else {
            "@android"
        };
        let changed = apply_undo(
            &mut doc,
            &UndoAction::Leaf {
                path: vec![k(own), k("fontSize")],
                old: Some(json!(14)),
            },
            Platform::current(),
        )
        .unwrap();
        assert!(changed);
        assert_eq!(doc["fontSize"], json!(14));
        // 已经是旧值：不算改动
        assert!(!apply_undo(
            &mut doc,
            &UndoAction::Leaf {
                path: vec![k(own), k("fontSize")],
                old: Some(json!(14))
            },
            Platform::current(),
        )
        .unwrap());
        // 本来没有 → 删掉
        assert!(apply_undo(
            &mut doc,
            &UndoAction::Leaf {
                path: vec![k("fontSize")],
                old: None
            },
            Platform::current(),
        )
        .unwrap());
        assert!(doc.get("fontSize").is_none());

        // 元素：删 / 放回
        assert!(apply_undo(
            &mut doc,
            &UndoAction::RemoveElement {
                path: vec![k("list"), Seg::id("a")]
            },
            Platform::current()
        )
        .unwrap());
        assert_eq!(doc["list"], json!([]));
        assert!(apply_undo(
            &mut doc,
            &UndoAction::RestoreElement {
                path: vec![k("list"), Seg::id("a")],
                element: json!({"id": "a", "n": 1})
            },
            Platform::current(),
        )
        .unwrap());
        assert_eq!(doc["list"], json!([{"id": "a", "n": 1}]));

        // 另一类设备的叶子：拒绝
        let other = if Platform::current() == Platform::Desktop {
            "@android"
        } else {
            "@desktop"
        };
        assert!(apply_undo(
            &mut doc,
            &UndoAction::Leaf {
                path: vec![k(other), k("fontSize")],
                old: Some(json!(1))
            },
            Platform::current(),
        )
        .is_err());
    }
}
