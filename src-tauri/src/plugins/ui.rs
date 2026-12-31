//! UI 入口由宿主按修订授权。界面刷新只取当前声明，点击后再检查一次。
use std::future::Future;

use serde::Serialize;

use super::execution::{Target, Ticket};
use super::manager::blocking;
use super::package::{Device, UiContribution};
use super::{registry, Installed, PluginError, PluginManager, Result, ServiceState};

/// 发给渲染器的最小快照。不要附带服务设置、账号信息、旧版清单或其他入口。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiRegistration {
    pub plugin_id: String,
    pub plugin_name: String,
    pub revision: String,
    pub contribution: UiContribution,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub host_operations: Vec<String>,
}

/// 长任务仅持有本次授权和取消信号，不占插件运行名额。部分命令需要收到取消后
/// 先关闭子资源，再结束 Future，因此保留能独立等待信号的请求形式。
pub(crate) struct UiHostRequest {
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

impl Installed {
    pub(super) fn granted_ui(&self) -> impl Iterator<Item = &UiContribution> {
        self.manifest.ui.iter().filter(|entry| {
            self.enabled
                && !self.needs_regrant
                && self.problem.is_none()
                && entry.supports(Device::CURRENT.platform)
                && self.grants.contains(&entry.permission())
        })
    }

    pub(super) fn ui_registrations(&self) -> impl Iterator<Item = UiRegistration> + '_ {
        self.granted_ui().map(|entry| UiRegistration {
            plugin_id: self.manifest.id.clone(),
            plugin_name: self.manifest.name.clone(),
            revision: self.revision.clone(),
            contribution: entry.clone(),
            host_operations: entry
                .granted_host_operations(&self.grants)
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

impl PluginManager {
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
        blocking(move || {
            db.with_db(|conn| {
                let tx = conn.transaction()?;
                let item = registry::current(&tx, &id)?
                    .filter(|p| p.revision == revision)
                    .ok_or(PluginError::Conflict)?;
                let allowed = item.granted_ui().any(|ui| {
                    ui.id == entry
                        && ui
                            .granted_host_operations(&item.grants)
                            .any(|op| op == operation)
                });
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
        let request = UiHostRequest {
            manager: self.clone(),
            ticket: self.execution.start(request_id, Some(target.clone()))?,
            target,
            entry,
            operation,
        };
        request.verify().await?;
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
        let result = request.ticket.wait(run).await?;
        request.finish().await?;
        Ok(result)
    }

    /// 设置区在界面操作结束后单独刷新本修订的服务摘要。只读取本机数据库，
    /// 不解包、不调用插件，不探测模型密钥或账号凭据。
    pub async fn ui_service_state(&self, id: String, revision: String) -> Result<ServiceState> {
        let db = self.registry.clone();
        blocking(move || {
            db.current(&id)?
                .filter(|p| p.revision == revision && p.granted_ui().next().is_some())
                .and_then(|p| p.services)
                .ok_or(PluginError::Conflict)
        })
        .await
    }
}
