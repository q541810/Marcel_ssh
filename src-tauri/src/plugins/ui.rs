//! UI 入口由宿主按修订授权。界面刷新只取当前声明，点击后再检查一次。
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::execution::{Target, Ticket};
use super::manager::blocking;
use super::package::{Device, UiContribution};
use super::{registry, Installed, PluginError, PluginManager, Result, ServiceState};

/// 只发送可用的选择；失效时不下发旧提供方，也不向渲染器暴露候选列表。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiComponentBinding {
    pub id: String,
    pub plugin_id: String,
    pub revision: String,
    pub selection: String,
    pub required: bool,
}

/// 发给渲染器的最小快照。不要附带服务设置、账号信息、旧版清单或其他入口。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiRegistration {
    pub plugin_id: String,
    pub plugin_name: String,
    pub revision: String,
    pub contribution: UiContribution,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<UiComponentBinding>,
    /// 只下发本入口缺失的必需标识，不暴露上一次的选择或其他候选包。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing_components: Vec<String>,
    /// 仅用于匹配本机已授权的历史卡片，清单不能填写此字段。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_renderer: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub host_operations: Vec<String>,
    /// 只供宿主在用户点击对应按钮时询问，永不计入已授权列表或 WASM grants。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub requestable_operations: Vec<String>,
}

/// 临时权限只覆盖一次可信按钮点击。会话内记住的是用户的选择，每次提交仍独立验包。
/// 同个令牌可以多次预检、复核，但最多发起一次后端操作。UI 消失而没有释放时会过期。
pub(super) struct Permit {
    plugin: Target,
    entry: String,
    operation: String,
    scope: String,
    phase: parking_lot::Mutex<Phase>,
}

const IDLE_LIFETIME: Duration = Duration::from_secs(600);

#[derive(Clone, Copy)]
enum Phase {
    Ready(Instant),
    Running,
    Delivered(Instant),
    Released,
}

impl Phase {
    fn live(self, now: Instant) -> bool {
        match self {
            Self::Ready(end) | Self::Delivered(end) => now < end,
            Self::Running => true,
            Self::Released => false,
        }
    }
}

impl Permit {
    fn live(&self) -> bool {
        self.phase.lock().live(Instant::now())
    }

    fn consume(self: &Arc<Self>) -> Result<PermitUse> {
        let mut phase = self.phase.lock();
        if !matches!(*phase, Phase::Ready(end) if Instant::now() < end) {
            return Err(expired());
        }
        *phase = Phase::Running;
        Ok(PermitUse(self.clone()))
    }

    fn release(&self) {
        *self.phase.lock() = Phase::Released;
    }
}

/// 十分钟只清理未使用或前端已消失的令牌。长请求由票据、撤权和修订控制，
/// 完成后留出前端复核时间，不能因为模型生成耗时而丢弃已经计费的结果。
struct PermitUse(Arc<Permit>);

impl Drop for PermitUse {
    fn drop(&mut self) {
        let mut phase = self.0.phase.lock();
        if matches!(*phase, Phase::Running) {
            *phase = Phase::Delivered(Instant::now() + IDLE_LIFETIME);
        }
    }
}

#[derive(Default)]
pub(super) struct Permits(parking_lot::Mutex<HashMap<String, Arc<Permit>>>);

impl Permits {
    pub(super) fn live(&self, key: &str) -> bool {
        self.0.lock().get(key).is_some_and(|permit| permit.live())
    }

    pub(super) fn release(&self, key: &str) {
        if let Some(grant) = self.0.lock().remove(key) {
            grant.release();
        }
    }

    pub(super) fn clear(&self) {
        for permit in self.0.lock().drain().map(|(_, p)| p) {
            permit.release();
        }
    }
}

/// 长任务仅持有本次授权和取消信号，不占插件运行名额。部分命令需要收到取消后
/// 先关闭子资源，再结束 Future，因此保留能独立等待信号的请求形式。
pub(crate) struct UiHostRequest {
    permit: Option<PermitUse>,
    manager: PluginManager,
    ticket: Ticket,
    target: Target,
    entry: String,
    operation: String,
}

impl UiHostRequest {
    pub(crate) fn cancel_receiver(&self) -> tokio::sync::watch::Receiver<bool> {
        self.ticket.receiver()
    }

    async fn verify(&self) -> Result<()> {
        self.ticket
            .wait(self.manager.check_ui_host(
                self.target.id.clone(),
                self.target.revision.clone(),
                self.entry.clone(),
                self.operation.clone(),
            ))
            .await
    }

    pub(crate) async fn finish(mut self) -> Result<()> {
        self.verify().await?;
        self.ticket.before_commit()
    }
}

impl super::ExtensionTarget {
    /// 历史保留不透明的显示键，不保留账号、安装修订或调用票据。刷新、换包、
    /// 切换账号后同名入口不能操作旧卡片，另一台设备也只显示静态内容。
    pub(crate) fn card_renderer(&self, kind: &str) -> String {
        let hash = Sha256::new()
            .chain_update(b"marcel-card-v1\0")
            .chain_update(&self.id)
            .chain_update([0])
            .chain_update(&self.revision)
            .chain_update([0])
            .chain_update(kind)
            .finalize();
        format!("{hash:x}")
    }
}

impl Installed {
    fn has_catalog_summary(&self) -> bool {
        self.services_available()
            && self
                .manifest
                .services
                .as_ref()
                .is_some_and(|spec| spec.catalog.is_some())
            && self.grants.iter().any(|g| g == super::CATALOG_PUBLISH)
    }

    pub(super) fn granted_ui(&self) -> impl Iterator<Item = &UiContribution> {
        self.manifest.ui.iter().filter(|entry| {
            self.enabled
                && !self.needs_regrant
                && self.problem.is_none()
                && entry.supports(Device::CURRENT.platform)
                && self.grants.contains(&entry.permission())
        })
    }

    fn ui_registrations<'a>(
        &'a self,
        components: Option<&'a HashMap<String, UiComponentBinding>>,
    ) -> impl Iterator<Item = UiRegistration> + 'a {
        self.granted_ui().map(move |entry| UiRegistration {
            plugin_id: self.manifest.id.clone(),
            plugin_name: self.manifest.name.clone(),
            revision: self.revision.clone(),
            contribution: entry.clone(),
            // 选择按包共享，但仅下发本入口实际引用的绑定，避免条目与依赖相乘。
            components: components.map_or_else(Vec::new, |links| {
                let mut seen = HashSet::new();
                entry
                    .component_imports()
                    .filter(|&(id, _)| seen.insert(id))
                    .filter_map(|(id, _)| links.get(id).cloned())
                    .collect()
            }),
            missing_components: entry
                .component_imports()
                .map(|(id, _)| id)
                .filter(|id| {
                    !components.is_some_and(|links| links.contains_key(*id))
                        && self
                            .manifest
                            .permissions
                            .required
                            .contains(&format!("component.use:{id}"))
                })
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            card_renderer: entry
                .key
                .as_deref()
                .filter(|_| entry.slot == "agent.card")
                .map(|kind| super::ExtensionTarget::from(self).card_renderer(kind)),
            states: entry
                .granted_states(&self.grants)
                .map(str::to_owned)
                .collect(),
            host_operations: entry
                .granted_host_operations(&self.grants)
                .map(str::to_owned)
                .collect(),
            requestable_operations: entry
                .granted_host_operations(&self.manifest.permissions.optional)
                .filter(|op| {
                    !self
                        .grants
                        .iter()
                        .any(|g| g.strip_prefix("host:") == Some(*op))
                })
                .map(str::to_owned)
                .collect(),
        })
    }

    pub(super) fn check_ui_action(&self, id: &str, action: &str) -> Result<()> {
        if self
            .granted_ui()
            .any(|entry| entry.id == id && entry.allows_action(action))
        {
            Ok(())
        } else {
            Err(PluginError::Denied(
                "当前界面入口未获授权或不能运行这项操作，请检查插件权限".into(),
            ))
        }
    }
}

/// 所有项已在同一读事务核对原始包。被跳过的包不能通过协作选择重新出现。
pub(super) fn registrations(
    db: &rusqlite::Connection,
    items: &[Installed],
) -> Result<Vec<UiRegistration>> {
    let mut bindings = HashMap::<String, HashMap<String, UiComponentBinding>>::new();
    if items.iter().any(|item| {
        item.granted_ui()
            .any(|entry| entry.component_imports().next().is_some())
    }) {
        for row in super::exchange::component_bindings(db, items)? {
            let (Some(plugin_id), Some(revision)) = (row.plugin_id, row.revision) else {
                continue;
            };
            bindings.entry(row.consumer_id).or_default().insert(
                row.id.clone(),
                UiComponentBinding {
                    id: row.id,
                    plugin_id,
                    revision,
                    selection: row.selection,
                    required: row.required,
                },
            );
        }
    }
    Ok(items
        .iter()
        .flat_map(|item| item.ui_registrations(bindings.get(&item.manifest.id)))
        .collect())
}

impl PluginManager {
    /// 只由受信任的 Marcel 确认层调用。标识不会进入模板、脚本或插件输入。
    pub(crate) async fn grant_ui_once(
        &self,
        id: String,
        revision: String,
        entry: String,
        operation: String,
        scope: String,
    ) -> Result<String> {
        if entry.starts_with(super::invocation::ENTRY_PREFIX) {
            return Err(expired());
        }
        self.grant_host_once(id, revision, entry, operation, scope)
            .await
    }

    pub(super) async fn grant_host_once(
        &self,
        id: String,
        revision: String,
        entry: String,
        operation: String,
        scope: String,
    ) -> Result<String> {
        if scope.is_empty() {
            return Err(PluginError::Denied("请重新确认操作目标".into()));
        }
        let mut host = self.clone();
        let permit = Arc::new(Permit {
            plugin: Target {
                id: id.clone(),
                revision: revision.clone(),
            },
            entry: entry.clone(),
            operation: operation.clone(),
            scope,
            phase: parking_lot::Mutex::new(Phase::Ready(Instant::now() + IDLE_LIFETIME)),
        });
        host.ui_permit = Some(permit.clone());
        host.check_ui_host(id, revision, entry, operation).await?;
        let key = uuid::Uuid::new_v4().to_string();
        let mut permits = self.ui_permits.0.lock();
        permits.retain(|_, grant| grant.live());
        permits.insert(key.clone(), permit);
        Ok(key)
    }

    pub(crate) fn release_ui_permit(&self, key: &str) {
        self.ui_permits.release(key);
    }

    pub(crate) fn for_ui(&self, key: Option<&str>, scope: &str) -> Result<Self> {
        let mut host = self.clone();
        host.ui_permit = match key {
            None => None,
            Some(key) => Some(
                self.ui_permits
                    .0
                    .lock()
                    .get(key)
                    .filter(|permit| permit.scope == scope && permit.live())
                    .cloned()
                    .ok_or_else(expired)?,
            ),
        };
        Ok(host)
    }

    pub async fn ui_list(&self) -> Result<Vec<UiRegistration>> {
        let db = self.registry.clone();
        blocking(move || db.ui_snapshot()).await
    }

    /// 仅复核这一次用户操作，不产生供后续请求复用的授权。与 ui_snapshot 一样，
    /// 在同一读事务内校验实际包和当前入口，不为按钮解压 WASM 或启动实例。
    pub async fn check_ui_host(
        &self,
        id: String,
        revision: String,
        entry: String,
        operation: String,
    ) -> Result<()> {
        let db = self.registry.clone();
        let permit = self.ui_permit.clone();
        blocking(move || {
            db.with_db(|conn| {
                let tx = conn.transaction()?;
                let item = registry::current(&tx, &id)?
                    .filter(|p| p.revision == revision)
                    .ok_or(PluginError::Conflict)?;
                let grants = match &permit {
                    Some(grant)
                        if grant.live()
                            && grant.plugin.id == id
                            && grant.plugin.revision == revision
                            && grant.entry == entry
                            && grant.operation == operation =>
                    {
                        &item.manifest.permissions.optional
                    }
                    Some(_) => return Err(expired()),
                    None => &item.grants,
                };
                let allowed =
                    if let Some(ticket) = entry.strip_prefix(super::invocation::ENTRY_PREFIX) {
                        let permit = permit.as_ref().ok_or_else(expired)?;
                        db.invocations
                            .authorized(&tx, ticket, &item, &operation, &permit.scope)?
                    } else {
                        item.granted_ui().any(|ui| {
                            ui.id == entry
                                && ui.granted_host_operations(grants).any(|op| op == operation)
                        })
                    };
                if !allowed {
                    return Err(PluginError::Denied(
                        "当前入口不能执行此宿主操作，请检查插件权限".into(),
                    ));
                }
                if !registry::ui_archive_matches(&tx, &item)? {
                    return Err(PluginError::Conflict);
                }
                tx.commit()?;
                Ok(())
            })
        })
        .await
    }

    pub(crate) async fn ui_host_request(
        &self,
        id: String,
        revision: String,
        entry: String,
        operation: String,
        request_id: String,
    ) -> Result<UiHostRequest> {
        let target = Target { id, revision };
        let mut request = UiHostRequest {
            permit: None,
            manager: self.clone(),
            ticket: self.execution.start(request_id, Some(target.clone()))?,
            target,
            entry,
            operation,
        };
        request.verify().await?;
        if let Some(permit) = &self.ui_permit {
            request.permit = Some(permit.consume()?);
            self.registry
                .invocations
                .track(&request.entry, &request.ticket)?;
        }
        Ok(request)
    }

    /// 耗时操作随停用、换包或取消中止。另一个桌面进程也可能在等待期间
    /// 更新授权，因此在交付之前仍需核验原修订。
    pub(crate) async fn with_ui_host<T>(
        &self,
        id: String,
        revision: String,
        entry: String,
        operation: String,
        request_id: String,
        run: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let request = self
            .ui_host_request(id, revision, entry, operation, request_id)
            .await?;
        let result =
            if let Some(ticket) = request.entry.strip_prefix(super::invocation::ENTRY_PREFIX) {
                let pool = self.registry.invocations.pool(ticket)?;
                super::execution::HOST_CALLBACK
                    .scope(Some(pool), request.ticket.wait(run))
                    .await?
            } else {
                request.ticket.wait(run).await?
            };
        request.finish().await?;
        Ok(result)
    }

    /// 设置区在界面操作、手动查询额度或刷新能力结束后单独刷新本修订的服务摘要。只读取本机数据库，
    /// 不解包、不调用插件，不探测模型密钥或账号凭据。
    pub async fn ui_service_state(&self, id: String, revision: String) -> Result<ServiceState> {
        let db = self.registry.clone();
        blocking(move || {
            db.current(&id)?
                .filter(|p| {
                    p.revision == revision
                        && (p.granted_ui().any(|entry| !entry.is_component())
                            || p.has_quota_summary()
                            || p.has_job_summary()
                            || p.has_catalog_summary())
                })
                .and_then(|p| p.services)
                .ok_or(PluginError::Conflict)
        })
        .await
    }
}

fn expired() -> PluginError {
    PluginError::Denied("临时授权已结束，请重新确认".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_expiry_does_not_discard_a_long_result_or_allow_a_second_request() {
        let permit = Arc::new(Permit {
            plugin: Target {
                id: "test".into(),
                revision: "1".into(),
            },
            entry: "panel".into(),
            operation: "model.ask".into(),
            scope: "session".into(),
            phase: parking_lot::Mutex::new(Phase::Ready(Instant::now() + IDLE_LIFETIME)),
        });
        let later = Instant::now() + IDLE_LIFETIME + Duration::from_secs(60);
        assert!(!permit.phase.lock().live(later));
        let active = permit.consume().unwrap();
        assert!(permit.phase.lock().live(later));
        assert!(permit.consume().is_err());
        drop(active);
        assert!(permit.live());
        assert!(!permit.phase.lock().live(later));
        assert!(permit.consume().is_err());
        permit.release();
        assert!(!permit.live());
        *permit.phase.lock() = Phase::Ready(Instant::now());
        assert!(permit.consume().is_err());
    }
}
