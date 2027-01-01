//! 双端共用。预览不运行插件，确认只接收原始目标和快照指纹。
use tauri::State;

use crate::error::AppError;
use crate::plugins::{DependencyPlan, ExchangeBinding, PluginManager};

#[tauri::command]
pub async fn plugin_dependency_plan(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
) -> Result<DependencyPlan, AppError> {
    Ok(manager.dependency_plan(id, revision).await?)
}

#[tauri::command]
pub async fn plugin_dependency_apply(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    fingerprint: String,
) -> Result<Vec<ExchangeBinding>, AppError> {
    Ok(manager
        .apply_dependencies(id, revision, fingerprint)
        .await?)
}
