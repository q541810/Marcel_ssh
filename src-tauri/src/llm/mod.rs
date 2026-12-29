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

#[cfg(test)]
mod plugin_integration_tests;
