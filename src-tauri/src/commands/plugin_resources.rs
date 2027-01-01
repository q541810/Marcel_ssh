//! 仅由宿主界面审批，不把票据、会话标识或操作入口交给插件。
use tauri::State;

use crate::error::AppError;
use crate::plugins::{PluginManager, ResourceGrant, ResourceRequest};

#[tauri::command]
pub fn plugin_resource_requests(manager: State<'_, PluginManager>) -> Vec<ResourceRequest> {
    manager.resource_requests()
}

#[tauri::command]
pub async fn plugin_resource_reply(
    manager: State<'_, PluginManager>,
    ticket: String,
    decision: String,
) -> Result<(), AppError> {
    Ok(manager.resource_reply(&ticket, &decision).await?)
}

#[tauri::command]
pub async fn plugin_resource_grants(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
) -> Result<Vec<ResourceGrant>, AppError> {
    let manager = manager.inner().clone();
    Ok(
        tokio::task::spawn_blocking(move || manager.resource_grants(&id, &revision))
            .await
            .map_err(|_| AppError::Other("无法读取插件资源授权".into()))??,
    )
}

#[tauri::command]
pub fn plugin_resource_revoke(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    token: String,
) -> Result<(), AppError> {
    Ok(manager.resource_revoke(&id, &revision, &token)?)
}
