//! 本机插件。只有在用户确认包与权限之后才初始化 WASM，插件不获得 Tauri、
//! SSH、文件系统或应用状态的句柄。每次调用都绑定具体安装修订，不能由同名新包接手。
mod execution;
mod manager;
mod package;
mod registry;
mod runtime;

pub use manager::PluginManager;
pub use package::{Action, Device, Manifest, Permissions, Release, MAX_PACKAGE_BYTES};

use serde::{Deserialize, Serialize};

pub type Result<T> = std::result::Result<T, PluginError>;

#[derive(Debug, thiserror::Error)]
pub enum PluginError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Incompatible(String),
    #[error("{0}")]
    Denied(String),
    #[error("{0}")]
    Runtime(String),
    #[error("{0}")]
    Limit(String),
    #[error("操作已取消")]
    Cancelled,
    #[error("插件或文件已更改，请重新确认后再试")]
    Conflict,
    #[error("本机插件库读写失败，请检查可用空间和目录权限")]
    Storage,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Installed {
    pub manifest: Manifest,
    pub digest: String,
    /// 每次安装、切换或重新授权都更换，防止切回相同摘要时旧请求复活。
    pub revision: String,
    pub enabled: bool,
    pub grants: Vec<String>,
    /// 清单可用，只有本机授权需要重新确认。
    pub needs_regrant: bool,
    pub previous: Option<Manifest>,
    pub problem: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub manifest: Manifest,
    pub digest: String,
    pub current: Option<Installed>,
    pub downgrade: bool,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Change {
    Disable,
    Enable,
    Rollback,
    Remove,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunResult {
    pub output: String,
    pub elapsed_ms: f64,
    /// 仅 WASM 的当前线性内存，不含解释器或进程共享页。
    pub memory_bytes: usize,
}

#[cfg(test)]
mod tests;
