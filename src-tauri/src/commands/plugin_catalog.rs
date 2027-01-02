use crate::error::AppError;
use crate::plugins::{CatalogPreview, Installed, PluginError, PluginManager};
use tauri::{Emitter, State};

pub(crate) fn observe_catalog(app: tauri::AppHandle, plugins: &PluginManager) {
    let plugins = plugins.clone();
    let mut changes = plugins.subscribe_catalog();
    tauri::async_runtime::spawn(async move {
        while plugins.next_catalog_change(&mut changes).await {
            let _ = app.emit_to("main", "plugin-catalog-changed", ());
        }
    });
}

#[derive(serde::Serialize)]
pub struct CatalogRequest {
    id: String,
    revision: String,
}

#[tauri::command]
pub async fn plugin_catalog_requests(
    manager: State<'_, PluginManager>,
) -> Result<Vec<CatalogRequest>, AppError> {
    Ok(manager
        .catalog_requests()
        .await?
        .into_iter()
        .map(|(id, revision)| CatalogRequest { id, revision })
        .collect())
}

#[tauri::command]
pub async fn plugin_catalog_preview(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    reset: bool,
    request_id: String,
    pending: Option<bool>,
) -> Result<CatalogPreview, AppError> {
    if pending.unwrap_or(false) {
        if reset {
            return Err(PluginError::Invalid("查看待审目录时不能同时清空目录".into()).into());
        }
        return Ok(manager
            .catalog_pending_preview(id, revision, request_id)
            .await?);
    }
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
