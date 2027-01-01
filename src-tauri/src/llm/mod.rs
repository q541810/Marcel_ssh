pub mod error;
pub mod jev;
pub mod manager;
pub mod openai;
pub(crate) mod plugin;
pub mod provider;
pub mod registry;
pub mod responses;
pub mod responses_replay;
pub mod responses_stream;
mod responses_ws;
mod responses_ws_frame;
mod responses_ws_pool;
mod routing_choices;
pub mod session_models;
pub mod stream_common;
pub mod streaming;
pub mod transport;

use crate::plugins::PluginManager;

// 进程只有一个 GUI 宿主。模型管理器也服务于独立的 MCP 进程和评测台，
// 它们不应为了读取配置而自行打开本机插件库、绕过 GUI 中的授权撤销。
static PLUGIN_HOST: parking_lot::RwLock<Option<PluginManager>> = parking_lot::RwLock::new(None);

pub(crate) fn bind_plugin_host(host: Option<PluginManager>) {
    *PLUGIN_HOST.write() = host;
}

fn plugin_host() -> Option<PluginManager> {
    PLUGIN_HOST.read().clone()
}

/// 模型选择器绑定打开时用户看到的插件修订。请求编号仅供本机取消。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginListRequest {
    revision: String,
    request_id: String,
}

pub(crate) async fn list_plugin_models_at(
    config: provider::LlmConfig,
    request: PluginListRequest,
) -> Result<Vec<transport::ModelInfo>, crate::error::AppError> {
    if config.provider_type != provider::ProviderType::Plugin
        || !config.api_key.is_empty()
        || !config.extra_headers.is_empty()
    {
        return Err(crate::error::AppError::Config(
            "本机插件模型列表不能使用普通渠道或其凭据".into(),
        ));
    }
    Ok(plugin::PluginProvider::new(config)
        .list_models_for(Some(request))
        .await?)
}

#[cfg(test)]
mod plugin_integration_tests;
