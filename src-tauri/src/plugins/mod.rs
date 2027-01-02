//! 本机插件。只有在用户确认包与权限之后才初始化 WASM，插件不获得 Tauri、
//! SSH、文件系统或应用状态的句柄。每次调用都绑定具体安装修订，不能由同名新包接手。
mod accounts;
mod activity;
mod artifacts;
mod automation;
mod bindings;
mod catalog;
mod configure;
mod conversion;
mod credentials;
mod credentials_local;
mod diagnostics;
mod discovery;
mod dispatch;
mod exchange;
mod execution;
mod extensions;
mod file_picker;
mod file_services;
mod importing;
mod installed_package;
mod invocation;
mod jobs;
mod manager;
mod media;
mod migration;
mod model;
mod native;
mod oauth;
mod package;
mod profiles;
mod quota;
mod registry;
mod resources;
mod runtime;
#[cfg(test)]
pub(crate) mod simulation;
mod storage;
mod stores;
mod task_context;
mod ui;

pub(crate) use task_context::TaskContextSnapshot;
mod workflow;

pub(crate) use activity::{CompletionNotice, TaskOrder, TaskView};
pub use artifacts::{PluginArtifact, PluginFile, MAX_PLUGIN_FILE_BYTES};
pub use bindings::ProviderBinding;
pub use catalog::CatalogPreview;
pub use configure::ServiceChange;
pub(crate) use credentials::model_key;
pub(crate) use diagnostics::Outcome as PluginRunOutcome;
pub use diagnostics::PluginDiagnostics;
pub use discovery::capability_catalog;
pub(crate) use dispatch::ExchangeReceipt;
pub use exchange::{
    DependencyPlan, ExchangeBinding, ExchangeCandidate, ExchangeChange, ExchangeKind,
};
pub(crate) use extensions::ToolInvoker;
pub use extensions::{
    ExtensionCall, ExtensionContext, ExtensionOutput, ExtensionTarget, FilePicker, Progress,
};
pub(crate) use file_picker::{pick_artifact_destination, pick_file, FileRecipient, PluginHandoff};
pub use importing::ImportTarget;
pub use invocation::ServiceRequest;
pub use jobs::{JobAction, PluginJob};
pub use manager::PluginManager;
pub(crate) use model::{model_channel_parts, ModelSession};
pub(crate) use package::{
    identifier as valid_plugin_id, label as valid_label, valid_model_endpoint,
    validate_builtin_arguments, MAX_BUFFER_BYTES,
};
pub use package::{
    AccountSpec, Action, AutomationEvent, AutomationSpec, CapabilityExport, CapabilityImport,
    CatalogSpec, Device, EventExport, EventImport, HookEvent, HookSpec, JobSpec, Manifest,
    ModelAuth, ModelProvider, ModelStreamFormat, NamedModelProvider, OAuthSpec, Permissions,
    PluginTool, ProviderKind, Release, ServiceProvider, ServiceRoute, Services, SettingField,
    SettingKind, UiContribution, UiWebPage, ACCOUNT_QUOTA, ACCOUNT_USE, CATALOG_PUBLISH,
    ENGINE_REPLY_TEXT, ENGINE_USER_TEXT, FILES_READ, FILES_SHARE, FILES_WRITE, MAX_PACKAGE_BYTES,
    MEMORY_EXTERNAL, MEMORY_MANAGE, MEMORY_REFLECT, MODEL_PROVIDER, STORAGE_LOCAL,
};
pub use profiles::{ProfileChange, ProfileState};
pub use quota::PluginQuota;
pub use resources::{ResourceGrant, ResourceRequest};
pub use stores::StoreValue;
pub use ui::UiRegistration;
pub(crate) use workflow::plugin_http_client;

use serde::{Deserialize, Serialize};

pub type Result<T> = std::result::Result<T, PluginError>;

/// 按真实 JSON 编码后的字节数记账，试算文件内容和恢复状态时不再分配副本。
fn json_size<T: Serialize + ?Sized>(value: &T) -> serde_json::Result<usize> {
    struct Size(usize);
    impl std::io::Write for Size {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut size = Size(0);
    serde_json::to_writer(&mut size, value)?;
    Ok(size.0)
}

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
    // 仅标记最终模型发送，普通服务步骤可能有副作用，不能触发模型管理器重试。
    #[error("无法连接模型插件指定的服务")]
    ModelNetwork,
    #[error("等待模型插件服务响应超时")]
    ModelTimeout,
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
    /// 仅表示本机是否有当前授权的专属凭据，绝不返回原值或占位串。
    pub has_model_key: bool,
    /// 有本机凭据记录，但系统密钥链暂时无法确认。仍允许撤销该修订。
    pub model_key_unavailable: bool,
    /// 当前由用户核对过的运行时贡献。它不修改原始安装包，也不能引入新网关。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dynamic_permissions: Vec<String>,
    pub has_catalog: bool,
    /// 仅本机已启用、授权有效的服务插件提供。绝不包含密钥、令牌或系统槽位。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub services: Option<ServiceState>,
    pub previous: Option<Manifest>,
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceState {
    pub settings: serde_json::Map<String, serde_json::Value>,
    pub accounts: Vec<AccountInfo>,
    pub active_account: Option<String>,
    pub has_data: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountInfo {
    pub id: String,
    pub label: String,
    pub needs_login: bool,
}

/// 只允许宿主在发送已授权的 HTTP 请求时使用，不参与日志或序列化。
pub(crate) struct AccountCredential {
    pub header: String,
    pub prefix: String,
    pub secret: zeroize::Zeroizing<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub manifest: Manifest,
    pub digest: String,
    pub current: Option<Installed>,
    pub downgrade: bool,
    pub migration_compatible: bool,
    pub native_provides: Vec<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Change {
    Disable,
    Enable,
    /// 只允许调整当前正常启用包的授权，不能自动切换为修复或重置。
    Permissions,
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

#[cfg(test)]
pub(crate) use tests::{
    bundle_with as test_plugin_bundle, javascript_bundle as test_javascript_bundle,
};
