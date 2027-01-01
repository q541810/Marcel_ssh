//! 只有宿主审批界面持有票据。变更事件不携带请求正文，实际执行沿用原有命令。
use crate::error::AppError;
use crate::plugins::{PluginManager, ServiceRequest};
use tauri::State;

#[tauri::command]
pub fn plugin_service_requests(manager: State<'_, PluginManager>) -> Vec<ServiceRequest> {
    manager.service_requests()
}

#[tauri::command]
pub async fn plugin_service_permit(
    manager: State<'_, PluginManager>,
    ticket: String,
    scope: String,
) -> Result<String, AppError> {
    Ok(manager.service_permit(ticket, scope).await?)
}

#[tauri::command]
pub fn plugin_service_model_budget(
    manager: State<'_, PluginManager>,
    ticket: String,
    selection: String,
    limit: Option<usize>,
) -> Result<bool, AppError> {
    Ok(manager.service_model_budget(&ticket, selection, limit)?)
}

#[tauri::command]
pub fn plugin_service_reply(
    manager: State<'_, PluginManager>,
    ticket: String,
    result: Option<String>,
) -> Result<(), AppError> {
    Ok(manager.service_reply(&ticket, result)?)
}
