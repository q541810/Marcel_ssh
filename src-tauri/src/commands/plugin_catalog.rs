use crate::error::AppError;
use crate::plugins::{CatalogPreview, Installed, PluginManager};
use tauri::State;

#[tauri::command]
pub async fn plugin_catalog_preview(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    reset: bool,
    request_id: String,
) -> Result<CatalogPreview, AppError> {
    Ok(manager
        .catalog_preview(id, revision, reset, request_id)
        .await?)
}

#[tauri::command]
pub async fn plugin_catalog_apply(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    token: String,
    grants: Vec<String>,
    request_id: String,
) -> Result<Installed, AppError> {
    Ok(manager
        .catalog_apply(id, revision, token, grants, request_id)
        .await?)
}

#[tauri::command]
pub fn plugin_catalog_discard(manager: State<'_, PluginManager>, token: String) {
    manager.catalog_discard(&token);
}
