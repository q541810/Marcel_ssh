use semver::Version;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{OnceCell, Semaphore};

use super::diagnostics::{Diagnostics, Kind, Outcome, Peak};
use super::dispatch::Dispatch;
use super::execution::{Execution, Idle, Slot, Target, Ticket};
use super::model::GuestSession;
use super::package::{self, Package, MAX_BUFFER_BYTES};
use super::registry::{Registry, Update};
use super::runtime::{self, Guest};
use super::{importing, Change, ImportTarget, Installed, PluginError, Preview, Result, RunResult};

/// 一个应用一个管理器。安装包仅本机保存。列表和预检不运行待安装包，
/// 用户显式选择的已授权导入器只做离线转换。确认启用后才试启动新模块。
#[derive(Clone)]
pub struct PluginManager {
    pub(super) registry: Arc<Registry>,
    pub(super) execution: Arc<Execution>,
    pub(super) diagnostics: Arc<Diagnostics>,
    pub(super) artifacts_dir: Arc<std::path::PathBuf>,
    pub(super) artifact_work: Arc<super::artifacts::ArtifactWork>,
    /// Agent 持有本轮的不可变视图。手动操作和独立请求则仅在需要时取一次。
    pub(super) exchange: Option<Arc<OnceCell<super::exchange::ExchangeSnapshot>>>,
    pub(super) profile_targets: Option<Arc<std::collections::HashSet<Target>>>,
    /// 对话工具主动申请时仍使用本轮选择。仅宿主持有，不传给插件。
    pub(super) invocation_conversation: Option<Arc<super::invocation::InvocationContext>>,
    pub(super) ui_permits: Arc<super::ui::Permits>,
    pub(super) ui_permit: Option<Arc<super::ui::Permit>>,
    reader: Arc<Semaphore>,
}

impl PluginManager {
    pub fn new(config_dir: &Path) -> Self {
        Self {
            registry: Arc::new(Registry::new(config_dir)),
            execution: Execution::new(),
            diagnostics: Arc::default(),
            artifact_work: Arc::default(),
            exchange: None,
            profile_targets: None,
            invocation_conversation: None,
            ui_permits: Arc::default(),
            ui_permit: None,
            artifacts_dir: Arc::new(crate::data::DataSourceId::PluginArtifacts.path(config_dir)),
            reader: Arc::new(Semaphore::new(1)),
        }
    }

    pub fn cancel(&self, request_id: &str) -> bool {
        self.execution.cancel(request_id)
    }

    pub fn shutdown(&self) {
        self.registry.invocations.close();
        self.registry.resources.close();
        self.registry.automations.stop();
        self.execution.close();
        self.ui_permits.clear();
        self.registry.catalog_previews.clear();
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

    pub async fn inspect(
        &self,
        read: impl Future<Output = Result<Vec<u8>>>,
        request_id: String,
    ) -> Result<Preview> {
        self.inspect_with(read, request_id, None).await
    }

    pub async fn inspect_with(
        &self,
        read: impl Future<Output = Result<Vec<u8>>>,
        request_id: String,
        importer: Option<ImportTarget>,
    ) -> Result<Preview> {
        let mut ticket = self
            .execution
            .start(request_id, importer.as_ref().map(ImportTarget::target))?;
        let (slot, bytes) = self.read_archive(&ticket, read).await?;
        let db = self.registry.clone();
        blocking(move || {
            let _slot = slot;
            let bytes = importing::prepare(&db, importer.as_ref(), bytes, &ticket)?;
            let pkg = importing::parse(&bytes, importer.as_ref())?;
            ticket.check()?;
            if !pkg.manifest.is_ui_only() {
                runtime::validate_with_cancel(&pkg.wasm, &pkg.manifest, ticket.cancel_probe())?;
            }
            let current = db.inspect_current(&pkg.manifest.id)?;
            importing::check_replacement(&pkg, current.as_ref())?;
            if let Some(target) = &importer {
                db.with_db(|conn| target.check_current(conn))?;
            }
            let downgrade = current.as_ref().is_some_and(|old| {
                match (
                    Version::parse(&pkg.manifest.version),
                    Version::parse(&old.manifest.version),
                ) {
                    (Ok(to), Ok(from)) => to.cmp_precedence(&from).is_lt(),
                    _ => false,
                }
            });
            let services = pkg.manifest.services.as_ref();
            let migration_compatible = services
                .and_then(|s| s.migration.as_ref())
                .zip(current.as_ref())
                .is_some_and(|(spec, old)| spec.accepts(&old.manifest.version));
            let native_provides = services
                .into_iter()
                .flat_map(|s| &s.requires)
                .filter(|d| super::native::provides(&d.id, &d.version))
                .map(|d| d.id.clone())
                .collect();
            ticket.before_commit()?;
            Ok(Preview {
                migration_compatible,
                native_provides,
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
        self.install_with(read, digest, expected_revision, grants, request_id, None)
            .await
    }

    pub async fn install_with(
        &self,
        read: impl Future<Output = Result<Vec<u8>>>,
        digest: String,
        expected_revision: Option<String>,
        grants: Vec<String>,
        request_id: String,
        importer: Option<ImportTarget>,
    ) -> Result<Installed> {
        self.install_selected(
            read,
            digest,
            expected_revision,
            grants,
            request_id,
            importer,
            false,
        )
        .await
    }

    /// 迁移仅来自本次手动换包的单独确认，不能从既有授权或转换器推断。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn install_selected(
        &self,
        read: impl Future<Output = Result<Vec<u8>>>,
        digest: String,
        expected_revision: Option<String>,
        grants: Vec<String>,
        request_id: String,
        importer: Option<ImportTarget>,
        migrate: bool,
    ) -> Result<Installed> {
        if migrate && (importer.is_some() || expected_revision.is_none()) {
            return Err(PluginError::Denied(
                "只能在手动替换原生插件包时迁移数据".into(),
            ));
        }
        let ticket = self
            .execution
            .start(request_id, importer.as_ref().map(ImportTarget::target))?;
        let (slot, bytes) = self.read_archive(&ticket, read).await?;
        let db = self.registry.clone();
        blocking(move || {
            let _slot = slot;
            let bytes = importing::prepare(&db, importer.as_ref(), bytes, &ticket)?;
            if package::digest(&bytes) != digest {
                return Err(PluginError::Conflict);
            }
            let pkg = importing::parse(&bytes, importer.as_ref())?;
            let id = &pkg.manifest.id;
            let current = db.current(id)?;
            importing::check_replacement(&pkg, current.as_ref())?;
            if current.as_ref().map(|p| &p.revision) != expected_revision.as_ref() {
                return Err(PluginError::Conflict);
            }
            check_activation(&pkg, &grants, &ticket)?;
            let migration = if migrate {
                let previous = current.as_ref().ok_or(PluginError::Conflict)?;
                Some(super::migration::prepare(
                    &db, previous, &pkg, &grants, &ticket,
                )?)
            } else {
                None
            };
            db.publish(
                id,
                expected_revision.as_deref(),
                Update::Install {
                    package: &pkg,
                    archive: &bytes,
                    importer: importer.as_ref(),
                    migration: migration.as_ref(),
                },
                &grants,
                ticket,
            )?
            .ok_or(PluginError::Storage)
        })
        .await
    }

    /// 仅同一文件可热重载。先试启动，再一起切换账号、组合和服务的修订。
    /// 文件改变时由原安装流程展示差异，绝不按插件 ID 继承已授权的数据。
    pub async fn reload(
        &self,
        read: impl Future<Output = Result<Vec<u8>>>,
        id: String,
        revision: String,
        digest: String,
        grants: Vec<String>,
        request_id: String,
    ) -> Result<Installed> {
        let ticket = self.execution.start(request_id, None)?;
        let (slot, bytes) = self.read_archive(&ticket, read).await?;
        let db = self.registry.clone();
        blocking(move || {
            let _slot = slot;
            ticket.check()?;
            let item = enabled(&db, &Target { id, revision })?;
            if item.digest != digest || item.grants != grants || package::digest(&bytes) != digest {
                return Err(PluginError::Conflict);
            }
            let mut pkg = importing::parse(&bytes, None)?;
            if pkg.manifest.id != item.manifest.id {
                return Err(PluginError::Conflict);
            }
            db.with_db(|db| super::registry::check_permission_owner(db, &item.manifest.id, &item))?;
            pkg.manifest = item.manifest.clone();
            check_activation(&pkg, &grants, &ticket)?;
            db.save_permissions(&item, &grants, true, ticket)?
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
        let db = self.registry.clone();
        let update = match change {
            Change::Permissions | Change::Enable => {
                let reader = db.clone();
                let target = Target {
                    id: id.clone(),
                    revision: revision.clone(),
                };
                let item = ticket
                    .wait(blocking(move || {
                        reader
                            .current(&target.id)?
                            .filter(|item| item.revision == target.revision)
                            .ok_or(PluginError::Conflict)
                    }))
                    .await?;
                // 兼容原先用 enable 保存权限的调用者。已核验过的原包改权只复查包和授权，
                // 不等运行名额，不让插件用挂起任务或初始化失败阻止用户撤权。
                if item.enabled && item.problem.is_none() && !item.needs_regrant {
                    return blocking(move || db.save_permissions(&item, &grants, false, ticket))
                        .await;
                }
                if change == Change::Permissions {
                    return Err(PluginError::Conflict);
                }
                Update::Enable {
                    repair: item.needs_regrant,
                }
            }
            Change::Rollback => Update::Rollback,
            Change::Disable if grants.is_empty() => Update::Disable,
            Change::Remove if grants.is_empty() => Update::Remove,
            _ => return Err(PluginError::Denied("停用或卸载插件时不能保留授权".into())),
        };
        // 即便所有运行名额都被占用，停用、卸载照样能撤销旧调用。
        let slot = if matches!(change, Change::Enable | Change::Rollback) {
            Some(ticket.wait(self.execution.reserve(None)).await?)
        } else {
            None
        };
        blocking(move || {
            ticket.check()?;
            if let Some(_slot) = slot {
                let pkg = db.load_package(&id, &revision, change == Change::Rollback, false)?;
                check_activation(&pkg, &grants, &ticket)?;
            }
            db.publish(&id, Some(&revision), update, &grants, ticket)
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

    // 两个入口共用同一串行队列、取消信号、实例和运行预算。提交时先冻结接收者，
    // 排队结束仍会复核授权，不能把队列里的旧输入交给刚选中的插件。
    async fn run_action(
        &self,
        key: Target,
        contribution_id: Option<String>,
        action: String,
        input: String,
        request_id: String,
    ) -> Result<RunResult> {
        let kind = if contribution_id.is_some() {
            Kind::UI
        } else {
            Kind::MANUAL
        };
        let trace = self.diagnostics.start(&key.id, &key.revision, kind);
        let peak = trace.peak.clone();
        // 手动和界面入口不应把整个工作流的状态内联到外层调用者的 Future。
        let action = self.execute_action(key, contribution_id, action, input, request_id, peak);
        trace.record(Box::pin(action), Outcome::Success).await
    }

    async fn execute_action(
        &self,
        key: Target,
        contribution_id: Option<String>,
        action: String,
        input: String,
        request_id: String,
        peak: Peak,
    ) -> Result<RunResult> {
        if input.len() > MAX_BUFFER_BYTES {
            return Err(PluginError::Limit("输入超过插件接口的最大缓冲区".into()));
        }
        let mut ticket = self.execution.start(request_id, Some(key.clone()))?;
        let start = Instant::now();
        let (current, host) = ticket.wait(self.at_submission(&key)).await?;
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
        let plan = Dispatch::plan(&host, &current, &ticket, true).await?;
        if current.has_demand_service() {
            self.demand_services(&key.id, &key.revision).await;
        }
        let lane = ticket.serialize().await?;
        if current.manifest.services.is_some() {
            // 允许操作间持久化的只有显式授权的存储。跨账号不能复用 WASM 内存。
            let session = GuestSession::prepared(self, current, ticket, false, plan, peak).await?;
            let (output, memory_bytes) = session.manual(op, &input).await?;
            return Ok(RunResult {
                output,
                memory_bytes,
                elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
            });
        }
        let mut slot = ticket.wait(self.execution.reserve(Some(&key))).await?;
        blocking(move || {
            let _lane = lane;
            ticket.check()?;
            let mut guest = match slot.cached.take() {
                Some(Idle::Manual(guest)) => {
                    // 旧版实例仍按原规则只复查本机修订和授权。排队期间不能换包，
                    // 也无需在热操作里再读取整个压缩包。
                    enabled(&db, &key)?;
                    ticket.check()?;
                    *guest
                }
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
                    Guest::load(
                        &pkg.wasm,
                        &pkg.manifest,
                        &current.grants,
                        ticket.cancel_probe(),
                    )?
                }
            };
            peak.sample(guest.memory_bytes());
            let output = guest.call(op, &input, ticket.cancel_probe());
            let memory_bytes = guest.memory_bytes();
            peak.sample(memory_bytes);
            let output = output?;
            ticket.complete(slot, Idle::Manual(Box::new(guest)))?;
            Ok(RunResult {
                output,
                memory_bytes,
                elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
            })
        })
        .await
    }

    /// 手动入口的首次核验与服务接收者、订阅清单必须在同一笔读事务内完成。
    /// 普通旧包只读自己的一行，不因排队或并发操作增加全库扫描。
    async fn at_submission(&self, key: &Target) -> Result<(Installed, Self)> {
        let mut host = self.clone();
        let db = self.registry.clone();
        let target = key.clone();
        blocking(move || {
            db.with_db(|db| {
                let tx = db.transaction()?;
                let current = enabled_item(super::registry::current(&tx, &target.id)?, &target)?;
                if host.exchange.is_none()
                    && current
                        .manifest
                        .services
                        .as_ref()
                        .is_some_and(|s| s.has_contracts())
                {
                    let snapshot = super::exchange::snapshot(&tx, None)?;
                    host.exchange = Some(Arc::new(OnceCell::new_with(Some(snapshot))));
                }
                tx.commit()?;
                Ok((current, host))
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
/// 后端运行时才试启动，避免漏掉缺少模块或空模块的损坏包。
fn check_activation(pkg: &Package, grants: &[String], ticket: &Ticket) -> Result<()> {
    pkg.manifest.check_grants(grants)?;
    ticket.check()?;
    // 加载只解析入口可达的模块。直接安装、重新启用和回退也须检查包内其余源码。
    if pkg.manifest.runtime == package::RUNTIME_JS {
        runtime::validate_with_cancel(&pkg.wasm, &pkg.manifest, ticket.cancel_probe())?;
    }
    if !pkg.manifest.is_ui_only() {
        Guest::load(&pkg.wasm, &pkg.manifest, grants, ticket.cancel_probe())?;
    }
    Ok(())
}

/// 登记撤销目标之后复查，不能让在途请求套用新修订的权限或清单。
pub(super) fn enabled(db: &Registry, key: &Target) -> Result<Installed> {
    enabled_item(db.current(&key.id)?, key)
}

fn enabled_item(current: Option<Installed>, key: &Target) -> Result<Installed> {
    let current = current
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
