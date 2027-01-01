use tauri::State;

use crate::error::AppError;
use crate::plugins::{PluginDiagnostics, PluginManager};

/// 仅返回用户在本机管理页选中的当前安装修订。清除不修改插件数据或授权。
#[tauri::command]
pub async fn plugin_diagnostics(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    clear: Option<bool>,
) -> Result<PluginDiagnostics, AppError> {
    Ok(manager
        .diagnostics(id, revision, clear.unwrap_or(false))
        .await?)
}
