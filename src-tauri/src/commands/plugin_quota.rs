use tauri::State;

use crate::error::AppError;
use crate::plugins::{PluginManager, PluginQuota};

/// 用户只提交页面上核对过的账号标识，不传操作码、请求地址或凭据。
#[tauri::command]
pub async fn plugin_query_quota(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    account_id: String,
    request_id: String,
) -> Result<PluginQuota, AppError> {
    Ok(manager
        .query_quota(id, revision, account_id, request_id)
        .await?)
}
