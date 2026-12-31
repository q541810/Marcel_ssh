use semver::Version;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

use super::execution::{Execution, Idle, Slot, Target, Ticket};
use super::model::GuestSession;
use super::package::{self, Package, MAX_BUFFER_BYTES};
use super::registry::{Registry, Update};
use super::runtime::{self, Guest};
use super::{Change, Installed, PluginError, Preview, Result, RunResult};

/// 一个应用一个管理器。安装包仅本机保存。列表和预检不运行任何插件，
/// 带 WASM 的包经用户确认启用时才试启动，纯界面包不初始化任何模块。
#[derive(Clone)]
pub struct PluginManager {
    pub(super) registry: Arc<Registry>,
    pub(super) execution: Arc<Execution>,
    pub(super) artifacts_dir: Arc<std::path::PathBuf>,
    pub(super) artifact_work: Arc<super::artifacts::ArtifactWork>,
    reader: Arc<Semaphore>,
}

impl PluginManager {
    pub fn new(config_dir: &Path) -> Self {
        Self {
            registry: Arc::new(Registry::new(config_dir)),
            execution: Execution::new(),
            artifact_work: Arc::default(),
            artifacts_dir: Arc::new(crate::data::DataSourceId::PluginArtifacts.path(config_dir)),
            reader: Arc::new(Semaphore::new(1)),
        }
    }

    pub fn cancel(&self, request_id: &str) -> bool {
        self.execution.cancel(request_id)
    }

    pub fn shutdown(&self) {
        self.execution.close();
        self.reader.close();
    }

    pub async fn list(&self) -> Result<Vec<Installed>> {
        let db = self.registry.clone();
        blocking(move || db.list()).await
    }

    // Android 文件选择器可以返回云端文件。慢读取不占 WASM 实例名额，
    // 也不能在内存里堆积等待校验的压缩包。退出页面与主动取消都会唤醒等待者。
    async fn read_archive(
        &self,
        ticket: &Ticket,
        read: impl Future<Output = Result<Vec<u8>>>,
    ) -> Result<(Slot, Vec<u8>)> {
        ticket
            .wait(async {
                let _reader = self
                    .reader
                    .acquire()
                    .await
                    .map_err(|_| PluginError::Cancelled)?;
                let bytes = tokio::time::timeout(Duration::from_secs(60), read)
                    .await
                    .map_err(|_| {
                        PluginError::Runtime("读取插件文件超时，请先保存到本机再重试".into())
                    })??;
                let slot = self.execution.reserve(None).await?;
                Ok((slot, bytes))
            })
            .await
    }

    /// 这里不进行任何写入、试启动或授权。
    pub async fn inspect(
        &self,
        read: impl Future<Output = Result<Vec<u8>>>,
        request_id: String,
    ) -> Result<Preview> {
        let mut ticket = self.execution.start(request_id, None)?;
        let (slot, bytes) = self.read_archive(&ticket, read).await?;
        let db = self.registry.clone();
        blocking(move || {
            let _slot = slot;
            ticket.check()?;
            let pkg = package::parse(&bytes)?;
            ticket.check()?;
            if !pkg.manifest.is_ui_only() {
                runtime::validate(&pkg.wasm, &pkg.manifest)?;
            }
            let current = db.inspect_current(&pkg.manifest.id)?;
            let downgrade = current.as_ref().is_some_and(|old| {
                match (
                    Version::parse(&pkg.manifest.version),
                    Version::parse(&old.manifest.version),
                ) {
                    (Ok(to), Ok(from)) => to.cmp_precedence(&from).is_lt(),
                    _ => false,
                }
            });
            ticket.before_commit()?;
            Ok(Preview {
                manifest: pkg.manifest,
                digest: pkg.digest,
                current,
                downgrade,
            })
        })
        .await
    }

    pub async fn install(
        &self,
        read: impl Future<Output = Result<Vec<u8>>>,
        digest: String,
        expected_revision: Option<String>,
        grants: Vec<String>,
        request_id: String,
    ) -> Result<Installed> {
        let ticket = self.execution.start(request_id, None)?;
        let (slot, bytes) = self.read_archive(&ticket, read).await?;
        let db = self.registry.clone();
        blocking(move || {
            let _slot = slot;
            ticket.check()?;
            if package::digest(&bytes) != digest {
                return Err(PluginError::Conflict);
            }
            let pkg = package::parse(&bytes)?;
            let id = &pkg.manifest.id;
            if db.current(id)?.map(|p| p.revision) != expected_revision {
                return Err(PluginError::Conflict);
            }
            check_activation(&pkg, &grants, &ticket)?;
            db.publish(
                id,
                expected_revision.as_deref(),
                Update::Install {
                    package: &pkg,
                    archive: &bytes,
                },
                &grants,
                ticket,
            )?
            .ok_or(PluginError::Storage)
        })
        .await
    }

    pub async fn change(
        &self,
        id: String,
        revision: String,
        change: Change,
        grants: Vec<String>,
        request_id: String,
    ) -> Result<Option<Installed>> {
        let ticket = self.execution.start(request_id, None)?;
        // 即便所有运行名额都被占用，停用、卸载照样能撤销旧调用。
        let slot = match change {
            Change::Enable | Change::Rollback => {
                Some(ticket.wait(self.execution.reserve(None)).await?)
            }
            Change::Disable | Change::Remove if grants.is_empty() => None,
            _ => return Err(PluginError::Denied("停用或卸载插件时不能保留授权".into())),
        };
        let db = self.registry.clone();
        blocking(move || {
            ticket.check()?;
            if let Some(_slot) = slot {
                let pkg = db.package(&id, &revision, change == Change::Rollback)?;
                check_activation(&pkg, &grants, &ticket)?;
            }
            db.publish(
                &id,
                Some(&revision),
                Update::Change(change),
                &grants,
                ticket,
            )
        })
        .await
    }

    /// 设置页的试运行只接收用户输入的文本，不能指定 WASM 操作码或覆盖授权。
    pub async fn run(
        &self,
        id: String,
        revision: String,
        action: String,
        input: String,
        request_id: String,
    ) -> Result<RunResult> {
        self.run_action(Target { id, revision }, None, action, input, request_id)
            .await
    }

    /// 由宿主界面选中一个入口。它可以引用公开动作，但不能借机调用同包的其他动作。
    pub async fn run_ui(
        &self,
        id: String,
        revision: String,
        contribution_id: String,
        action: String,
        input: String,
        request_id: String,
    ) -> Result<RunResult> {
        self.run_action(
            Target { id, revision },
            Some(contribution_id),
            action,
            input,
            request_id,
        )
        .await
    }

    // 两个入口共用同一串行队列、取消信号、实例和运行预算。必须在登记请求和
    // 等待空位后检查这次授权，不能先用渲染时的快照验权再另开一次请求。
    async fn run_action(
        &self,
        key: Target,
        contribution_id: Option<String>,
        action: String,
        input: String,
        request_id: String,
    ) -> Result<RunResult> {
        if input.len() > MAX_BUFFER_BYTES {
            return Err(PluginError::Limit("输入超过插件接口的最大缓冲区".into()));
        }
        let mut ticket = self.execution.start(request_id, Some(key.clone()))?;
        let lane = ticket.serialize().await?;
        let mut slot = ticket.wait(self.execution.reserve(Some(&key))).await?;
        let db = self.registry.clone();
        let target = key.clone();
        let start = Instant::now();
        let current = ticket.wait(blocking(move || enabled(&db, &target))).await?;
        if let Some(id) = contribution_id {
            current.check_ui_action(&id, &action)?;
        }
        let op = current
            .manifest
            .actions
            .iter()
            .find(|a| a.id == action)
            .ok_or_else(|| PluginError::Denied("插件未声明这项操作".into()))?
            .op;
        let db = self.registry.clone();
        if current.manifest.services.is_some() {
            // 允许操作间持久化的只有显式授权的存储。跨账号不能复用 WASM 内存。
            let session = GuestSession::load(db, current, ticket, slot).await?;
            let (output, memory_bytes) = session.manual(op, &input).await?;
            return Ok(RunResult {
                output,
                memory_bytes,
                elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
            });
        }
        blocking(move || {
            let _lane = lane;
            ticket.check()?;
            let mut guest = match slot.cached.take() {
                Some(Idle::Manual(guest)) => *guest,
                Some(Idle::Program(_)) => return Err(PluginError::Conflict),
                None => {
                    // 等待读库时可能刚好停用或换包。本进程已撤销的请求应当显示
                    // 已取消，只有从未收到撤销信号的旧修订才提示用户重新确认。
                    let pkg = db.package(&key.id, &key.revision, false);
                    ticket.check()?;
                    let pkg = pkg?;
                    if pkg.manifest != current.manifest || pkg.digest != current.digest {
                        return Err(PluginError::Conflict);
                    }
                    Guest::load(&pkg.wasm, &pkg.manifest, &current.grants, &|| {
                        ticket.cancelled()
                    })?
                }
            };
            let output = guest.call(op, &input, &|| ticket.cancelled())?;
            let memory_bytes = guest.memory_bytes();
            ticket.complete(slot, Idle::Manual(Box::new(guest)))?;
            Ok(RunResult {
                output,
                memory_bytes,
                elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
            })
        })
        .await
    }

    #[cfg(test)]
    pub(super) fn counts(&self) -> (usize, usize) {
        self.execution.counts()
    }
}

/// 安装、重新授权与回退共用。纯界面包同样要校验设备和权限，只有声明了
/// WASM 运行时才试启动，避免漏掉缺少模块或空模块的损坏包。
fn check_activation(pkg: &Package, grants: &[String], ticket: &Ticket) -> Result<()> {
    pkg.manifest.check_grants(grants)?;
    ticket.check()?;
    if !pkg.manifest.is_ui_only() {
        Guest::load(&pkg.wasm, &pkg.manifest, grants, &|| ticket.cancelled())?;
    }
    Ok(())
}

/// 登记撤销目标之后复查，不能让在途请求套用新修订的权限或清单。
pub(super) fn enabled(db: &Registry, key: &Target) -> Result<Installed> {
    let current = db
        .current(&key.id)?
        .filter(|p| p.revision == key.revision)
        .ok_or(PluginError::Conflict)?;
    if !current.enabled {
        return Err(PluginError::Denied("插件已停用，请先启用".into()));
    }
    if let Some(reason) = &current.problem {
        return Err(PluginError::Incompatible(reason.clone()));
    }
    Ok(current)
}

// 解析、编译、运行和 SQLite 都不占用异步工作线程。阻塞任务异常退出时
// 让票据与实例随栈释放，不能将用户输入或插件异常原文带到 WebView。
pub(super) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| PluginError::Runtime("插件任务意外结束，请重试".into()))?
}
