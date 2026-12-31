//! UI 入口由宿主按修订授权。界面刷新只取当前声明，点击后再检查一次。
use serde::Serialize;

use super::manager::blocking;
use super::package::{Device, UiContribution};
use super::{Installed, PluginError, PluginManager, Result, ServiceState};

/// 发给渲染器的最小快照。不要附带服务设置、账号信息、旧版清单或其他入口。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiRegistration {
    pub plugin_id: String,
    pub plugin_name: String,
    pub revision: String,
    pub contribution: UiContribution,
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
