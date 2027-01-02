//! 安装、重启和更新共用同一份清单约束。包解析不执行插件，实际 WASM
//! 的导入、导出和资源需求还须由 runtime 复核。
mod archive;
mod catalog;
mod contracts;
mod extensions;
mod formats;
mod invocation;
mod jobs;
mod parameters;
mod providers;
mod services;
mod stores;
mod ui;
mod ui_nodes;

#[cfg(test)]
mod compatibility214_tests;
#[cfg(test)]
mod compatibility216_tests;
#[cfg(test)]
mod compatibility29_tests;
#[cfg(test)]
mod contract_tests;
#[cfg(test)]
mod extension_tests;
#[cfg(test)]
mod provider_tests;
#[cfg(test)]
mod service_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod ui_archive_tests;
#[cfg(test)]
mod ui_tests;

use std::collections::HashSet;

use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};

use crate::plugins::{PluginError, Result};

pub use archive::{digest, parse, Package, MAX_PACKAGE_BYTES};
pub(super) use archive::{
    js_digest, js_segment, js_sources, open_zip, read_ui_manifest, JS_MAIN, MAX_MANIFEST_BYTES,
};
pub(super) use catalog::Contributions;
pub use catalog::{CatalogSpec, CATALOG_PUBLISH};
pub use contracts::{
    CapabilityExport, CapabilityImport, EventDispatch, EventExport, EventImport, FILES_SHARE,
};
pub use extensions::{
    HookEvent, HookSpec, PluginTool, ProviderKind, ServiceProvider, ENGINE_REPLY_TEXT,
    ENGINE_USER_TEXT, FILES_READ, FILES_WRITE, MEMORY_EXTERNAL, MEMORY_MANAGE, MEMORY_REFLECT,
};
pub use formats::{Imported, Importer};
pub(super) use invocation::query_tools;
pub(super) use invocation::{conversation_operation, OUTPUT_SHARE};
pub use jobs::JobSpec;
pub(super) use jobs::JobWait;
pub(super) use parameters::read as read_unique_value;
pub(crate) use parameters::validate_builtin_arguments;
pub use providers::{
    AutomationEvent, AutomationSpec, ModelStreamFormat, NamedModelProvider, ACCOUNT_QUOTA,
};
pub(crate) use services::valid_account_header;
pub use services::{
    AccountSpec, MigrationSpec, OAuthSpec, ServiceRoute, Services, SettingField, SettingKind,
};
pub(super) use services::{ResourceUsage, RESOURCES};
pub use stores::StoreSpec;
pub use ui::{UiContribution, UiWebPage};

pub const API_VERSION: &str = "2.17.0";
pub const HOST_INFO: &str = "host.info";
pub const MODEL_PROVIDER: &str = "model.provider";
pub(super) const PROVIDER_CHANNEL_PREFIX: &str = "marcel-model-v26-";
pub const ACCOUNT_USE: &str = "account.use";
pub const STORAGE_LOCAL: &str = "storage.local";
pub(super) const CODE_EXECUTE: &str = "code.execute";
pub(super) const NETWORK_REQUEST: &str = "network.request";
pub(super) const CREDENTIALS_LOCAL: &str = "credentials.local";
pub(super) const NETWORK_RESPONSE_HEADERS: &str = "network.responseHeaders";
pub(super) const ENGINE_TOOL_RESULTS: &str = "engine.toolResults";
const NETWORK_PREFIX: &str = "network:";
// 只描述宿主支持按路由授权。插件必须逐条声明，不能申请通配符。
const NETWORK_ALL: &str = "network:*";
pub const MAX_BUFFER_BYTES: usize = 1024 * 1024;

pub(super) const FORMAT_VERSION: u32 = 1;
pub(super) const RUNTIME_UI: &str = "ui";
pub(super) const RUNTIME_WASM: &str = "wasm32-wasip1";
pub(super) const RUNTIME_JS: &str = "javascript";
pub(super) const JS_COMPAT: &str = "js.compat";
pub(super) const JS_EXTERNAL: &str = "js.external";
pub(super) const PLATFORMS: &[&str] = &["windows", "android", "macos", "linux", "ios"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    pub format_version: u32,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub version: String,
    pub api: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    pub runtime: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runtime_features: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported: Option<Imported>,
    pub platforms: Vec<String>,
    pub permissions: Permissions,
    #[serde(default)]
    pub actions: Vec<Action>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<ModelProvider>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub services: Option<Services>,
    // 不把新字段写进旧包的本机清单，保证回退应用后仍能识别。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ui: Vec<UiContribution>,
    // 轻量界面包没有 WASM。归一化后的本机记录保留零和空串，外部清单在
    // archive::read_manifest 中按 runtime 区分字段的缺省和显式填写。
    #[serde(default)]
    pub buffer_bytes: u32,
    #[serde(default)]
    pub module_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Permissions {
    pub required: Vec<String>,
    pub optional: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Action {
    pub id: String,
    pub name: String,
    pub op: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelProvider {
    pub endpoint: String,
    pub auth: ModelAuth,
    pub models_op: u32,
    pub request_op: u32,
    pub event_op: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_format: Option<ModelStreamFormat>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelAuth {
    None,
    Bearer,
    Account,
}

fn invalid(message: &str) -> PluginError {
    PluginError::Invalid(message.into())
}

fn incompatible(message: &str) -> PluginError {
    PluginError::Incompatible(message.into())
}

pub(crate) fn identifier(id: &str) -> bool {
    id.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && id.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

// 预览原文和媒体提取共用 RFC 6901，校验路径本身，不假设字段或下标存在。
pub(in crate::plugins) fn valid_pointer(path: &str) -> bool {
    if !path.is_empty() && !path.starts_with('/') {
        return false;
    }
    let mut bytes = path.bytes();
    while let Some(ch) = bytes.next() {
        if ch == b'~' && !matches!(bytes.next(), Some(b'0' | b'1')) {
            return false;
        }
    }
    true
}

/// 清单、版本索引和实际发包共用。地址按授权时的原文展示，不能容许 URL
/// 解析器静默改写主机或路径。允许域名大小写、显式默认端口和省略根路径。
pub(crate) fn valid_model_endpoint(endpoint: &str) -> bool {
    let Ok(url) = url::Url::parse(endpoint) else {
        return false;
    };
    let Some((scheme, rest)) = endpoint.split_once("://") else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if !scheme.eq_ignore_ascii_case(url.scheme())
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || !(authority.eq_ignore_ascii_case(host)
            || url
                .port_or_known_default()
                .is_some_and(|port| authority.eq_ignore_ascii_case(&format!("{host}:{port}"))))
        || url.path().strip_prefix('/') != Some(path)
        || !percent_encoding::percent_decode_str(path)
            .decode_utf8()
            .is_ok_and(|text| safe_text(&text, false))
    {
        return false;
    }
    match url.scheme() {
        "https" => true,
        "http" => match url.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        },
        _ => false,
    }
}

// 授权页要能辨认名称，禁止用控制字符把版本号、权限等文字倒排或另起一行。
// 保留普通的 RTL 文字、表情符号、组合字符，说明文字允许分段。
fn safe_text(text: &str, multiline: bool) -> bool {
    text.chars().all(|c| {
        if multiline && matches!(c, '\r' | '\n' | '\t') {
            return true;
        }
        !c.is_control()
            && !matches!(c, '\u{061c}' | '\u{200b}' | '\u{200e}' | '\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    })
}

pub(crate) fn label(text: &str) -> bool {
    safe_text(text, false) && has_visible_text(text)
}

fn has_visible_text(text: &str) -> bool {
    text.chars().any(|c| {
        !c.is_whitespace() && !matches!(c, '\u{200c}' | '\u{200d}' | '\u{fe00}'..='\u{fe0f}')
    })
}

impl Manifest {
    pub fn is_ui_only(&self) -> bool {
        self.runtime == RUNTIME_UI
    }

    // 预留的可选权限不代表包使用新接口，也不能使旧包在升级后获得新能力。
    pub(in crate::plugins) fn needs_modules_214(&self) -> bool {
        self.js_external()
            || self.services.as_ref().is_some_and(|s| {
                !s.resources.is_empty()
                    || s.model_providers
                        .iter()
                        .any(NamedModelProvider::uses_network)
                    || s.publishes
                        .iter()
                        .any(|p| p.dispatch == Some(EventDispatch::Around))
                    || s.subscribes
                        .iter()
                        .any(|p| p.dispatch == Some(EventDispatch::Around))
            })
    }

    fn check_runtime(&self) -> Result<()> {
        if self.is_ui_only() {
            if self.ui.is_empty()
                || !self.actions.is_empty()
                || self.services.is_some()
                || self.model_provider.is_some()
                || self.buffer_bytes != 0
                || !self.module_sha256.is_empty()
                || self
                    .permissions
                    .required
                    .iter()
                    .chain(&self.permissions.optional)
                    .any(|key| {
                        !key.starts_with(ui::UI_PREFIX)
                            && !key.starts_with(ui::HOST_PREFIX)
                            && !key.starts_with(ui::STATE_PREFIX)
                            && !key.starts_with("component.share:")
                            && !key.starts_with("component.use:")
                    })
            {
                return Err(invalid(
                    "纯界面插件须提供界面入口或组件，只能申请对应的界面、组件、状态和宿主操作权限，不能包含后端模块",
                ));
            }
            return Ok(());
        }
        if !matches!(self.runtime.as_str(), RUNTIME_WASM | RUNTIME_JS) {
            return Err(incompatible(
                "此插件需要的运行环境不受支持，请选择 wasm32-wasip1、javascript 或 ui 包",
            ));
        }
        if self.module_sha256.len() != 64
            || !self
                .module_sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        {
            return Err(invalid("插件模块的 SHA-256 需要 64 位小写十六进制摘要"));
        }
        if !(1..=MAX_BUFFER_BYTES as u32).contains(&self.buffer_bytes) {
            return Err(PluginError::Limit(format!(
                "插件缓冲区必须为 1 至 {MAX_BUFFER_BYTES} 字节"
            )));
        }
        Ok(())
    }

    /// 已安装的包每次也按当前平台和版本检查。不能把保存的可用状态当成授权。
    pub fn check(&self) -> Result<()> {
        self.check_for(Device::CURRENT).map(|_| ())
    }

    pub fn check_grants(&self, grants: &[String]) -> Result<()> {
        self.check()?;
        self.check_job_grants(grants)?;
        self.check_engine_read_grants(grants)?;
        self.check_store_grants(grants)?;
        let mut granted = HashSet::new();
        for key in grants {
            if !granted.insert(key) {
                return Err(PluginError::Denied("同一项权限不能重复授予".into()));
            }
            if !Device::CURRENT.supports_permission(key, self) {
                return Err(PluginError::Denied("当前设备不支持此项权限".into()));
            }
            if !self.permissions.required.contains(key) && !self.permissions.optional.contains(key)
            {
                return Err(PluginError::Denied("插件未声明此项权限".into()));
            }
        }
        if self
            .permissions
            .required
            .iter()
            .any(|permission| !granted.contains(permission))
        {
            return Err(PluginError::Denied("尚未同意插件运行所需的权限".into()));
        }
        if grants.iter().any(|key| key == FILES_SHARE)
            && !grants.iter().any(|key| key == FILES_READ)
        {
            return Err(PluginError::Denied("转交文件还须授予读取文件权限".into()));
        }
        if grants.iter().any(|key| extensions::memory_permission(key))
            && !self
                .memory_provider()
                .is_some_and(|p| grants.contains(&p.permission()))
        {
            return Err(PluginError::Denied(
                "记忆扩展还须授予长期记忆服务权限".into(),
            ));
        }
        Ok(())
    }

    fn check_for(&self, target: Device<'_>) -> Result<Version> {
        if self.format_version != FORMAT_VERSION {
            return Err(incompatible("当前应用不支持这种插件清单格式"));
        }
        if !identifier(&self.id) || !label(&self.name) || !safe_text(&self.description, true) {
            return Err(invalid("请检查插件标识、名称和说明"));
        }
        if self.id.starts_with(PROVIDER_CHANNEL_PREFIX) {
            return Err(invalid(
                "marcel-model-v26- 是多供应商渠道的保留前缀，请更换插件标识",
            ));
        }
        let version =
            Version::parse(&self.version).map_err(|_| invalid("插件版本须使用完整的语义版本号"))?;
        // 索引中的 api 可能宽至 ^2，仍需按实际声明筛掉缺少相应能力的宿主。
        let extensions = self.services.as_ref().filter(|s| s.has_extensions());
        let needs_ui_217 = self.needs_ui_since("2.17");
        let minimum = if needs_ui_217 {
            Version::new(2, 17, 0)
        } else if self.services.as_ref().is_some_and(Services::needs_216) {
            Version::new(2, 16, 0)
        } else if self.services.as_ref().is_some_and(|s| {
            s.migration.is_some() || s.catalog.as_ref().is_some_and(|catalog| catalog.live)
        }) {
            Version::new(2, 15, 0)
        } else if self.needs_modules_214() {
            Version::new(2, 14, 0)
        } else if self.needs_jobs_213() || self.needs_lifecycle_213() {
            Version::new(2, 13, 0)
        } else if self.needs_ui_212() {
            Version::new(2, 12, 0)
        } else if self.needs_ui_211() || self.services.as_ref().is_some_and(Services::needs_211) {
            Version::new(2, 11, 0)
        } else if self.needs_ui_210()
            || self
                .services
                .as_ref()
                .is_some_and(|s| s.providers.iter().any(|p| p.kind.replaced_tool().is_some()))
        {
            Version::new(2, 10, 0)
        } else if self.needs_29() || self.needs_ui_29() {
            Version::new(2, 9, 0)
        } else if self.needs_ui_28() || self.services.as_ref().is_some_and(Services::needs_28) {
            Version::new(2, 8, 0)
        } else if self.needs_ui_27()
            || self.runtime == RUNTIME_JS
            || self.services.as_ref().is_some_and(|s| {
                s.catalog.is_some()
                    || !s.jobs.is_empty()
                    || s.hooks.iter().any(|h| h.event.needs_27())
                    || s.providers.iter().any(|p| p.kind.needs_27())
            })
        {
            Version::new(2, 7, 0)
        } else if extensions.is_some_and(|s| s.hooks.iter().any(|h| h.event.profile_only()))
            || self.needs_ui_26()
            || self.needs_providers_26()
        {
            Version::new(2, 6, 0)
        } else if extensions.is_some_and(Services::has_contracts)
            || self.has_host_operations()
            || self
                .permissions
                .required
                .iter()
                .any(|key| extensions::memory_permission(key))
        {
            Version::new(2, 5, 0)
        } else if self.is_ui_only() || !self.ui.is_empty() {
            Version::new(2, 4, 0)
        } else if extensions.is_some() {
            Version::new(2, 3, 0)
        } else if self.services.is_some() {
            Version::new(2, 2, 0)
        } else if self.model_provider.is_some() {
            Version::new(2, 1, 0)
        } else {
            Version::new(2, 0, 0)
        };
        let api = target.check_versions(&self.api, self.app.as_deref(), minimum)?;
        // 动态目录沿用原包的 api，不能只检查当前宿主是否认识新位置。
        if needs_ui_217 && api.matches(&Version::new(2, 16, u64::MAX)) {
            return Err(invalid("使用主导航布局时，api 下限须为 2.17 或更高"));
        }
        self.check_runtime()?;
        self.check_format()?;
        let mut platforms = HashSet::new();
        if self.platforms.is_empty()
            || self
                .platforms
                .iter()
                .any(|p| !PLATFORMS.contains(&p.as_str()) || !platforms.insert(p.as_str()))
        {
            return Err(invalid("插件必须声明支持的平台，且不能有未知或重复的平台"));
        }
        let mut keys = HashSet::new();
        if self
            .permissions
            .required
            .iter()
            .chain(&self.permissions.optional)
            .any(|key| {
                key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) || !keys.insert(key)
            })
        {
            return Err(invalid("请检查插件权限名，必需和可选权限不能重复"));
        }
        if !self
            .permissions
            .matches_declaration(MODEL_PROVIDER, self.has_models() || self.catalog_models())
        {
            return Err(invalid(
                "提供模型服务须声明 modelProvider 或 services.modelProviders，并要求 model.provider 权限",
            ));
        }
        let (mut ids, mut ops) = (HashSet::new(), HashSet::new());
        let needs_ui_entry = self.actions.is_empty()
            && !self.has_models()
            && self.services.as_ref().is_none_or(|s| s.catalog.is_none())
            && !self
                .services
                .as_ref()
                .is_some_and(Services::has_service_entry);
        if needs_ui_entry && self.ui.is_empty() {
            return Err(invalid(
                "插件须提供手动操作、模型、工具、服务、订阅、钩子、额度、自动化、动态注册、导入格式、长任务或界面入口",
            ));
        }
        if self.actions.iter().any(|action| {
            !identifier(&action.id)
                || !label(&action.name)
                || !ids.insert(&action.id)
                || action.op == 0
                || !ops.insert(action.op)
        }) {
            return Err(invalid(
                "请检查手动操作的名称、标识和编号，标识和编号不能重复",
            ));
        }
        if let Some(model) = &self.model_provider {
            if !valid_model_endpoint(&model.endpoint) {
                return Err(invalid(
                    "请填写规范的 HTTPS 模型地址，不含账号、查询或片段。仅本机回环 IP 可使用 HTTP",
                ));
            }
            if [model.models_op, model.request_op, model.event_op]
                .into_iter()
                .any(|op| op == 0 || !ops.insert(op))
            {
                return Err(invalid(
                    "模型操作编号须非零、互不重复，且不能与手动操作重复",
                ));
            }
        }
        self.check_services()?;
        self.check_invocations()?;
        self.check_stores()?;
        self.check_provider_services(&mut ops)?;
        self.check_jobs(&mut ops)?;
        self.check_catalog(&mut ops)?;
        self.check_migration(&mut ops)?;
        self.check_importers(&mut ops)?;
        if let Some(services) = extensions {
            services.check_extensions(&self.permissions, &mut ops)?;
        }
        self.check_memory_permissions(&api, target)?;
        self.check_engine_read_grants(&self.permissions.required)?;
        self.check_ui()?;

        if !platforms.contains(target.platform) {
            return Err(incompatible(&format!(
                "此插件仅支持 {}，请选择适合本机的版本",
                self.platforms.join("、")
            )));
        }
        if needs_ui_entry
            && !self
                .ui
                .iter()
                .any(|entry| target.supports_permission(&entry.permission(), self))
        {
            return Err(incompatible("此插件在当前设备上没有可用的界面入口"));
        }
        if self
            .permissions
            .required
            .iter()
            .any(|key| !target.supports_permission(key, self))
        {
            return Err(incompatible("当前设备不支持插件要求的必需权限"));
        }
        Ok(version)
    }
}

impl Permissions {
    /// 模型和账号权限只能出现在必需列表，缺少相应声明时不能申请。
    fn matches_declaration(&self, name: &str, declared: bool) -> bool {
        self.required.iter().any(|p| p == name) == declared
            && !self.optional.iter().any(|p| p == name)
    }
}

/// 下载前使用来自可信索引的清单和撤回状态，保留索引对应关系供调用方取包。
/// 下载完成后仍要核验来源、实际包摘要、清单及模块，不能用选择结果代替验包。
#[derive(Debug, Clone, Copy)]
pub struct Release<'a> {
    pub manifest: &'a Manifest,
    pub withdrawn: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Device<'a> {
    pub platform: &'a str,
    pub api: &'a str,
    pub app: &'a str,
    pub permissions: &'a [&'a str],
}

impl Device<'static> {
    pub const CURRENT: Self = Self {
        platform: std::env::consts::OS,
        api: API_VERSION,
        app: env!("CARGO_PKG_VERSION"),
        permissions: &[
            HOST_INFO,
            MODEL_PROVIDER,
            ACCOUNT_USE,
            ACCOUNT_QUOTA,
            providers::AUTOMATION_ALL,
            jobs::JOB_ALL,
            invocation::INVOKE_ALL,
            invocation::OUTPUT_SHARE,
            CATALOG_PUBLISH,
            STORAGE_LOCAL,
            stores::STORE_ALL,
            stores::STORE_SHARE_ALL,
            stores::STORE_READ_ALL,
            NETWORK_ALL,
            NETWORK_REQUEST,
            NETWORK_RESPONSE_HEADERS,
            CREDENTIALS_LOCAL,
            CODE_EXECUTE,
            extensions::TOOL_ALL,
            extensions::PROVIDER_ALL,
            extensions::HOOK_ALL,
            FILES_READ,
            FILES_WRITE,
            FILES_SHARE,
            MEMORY_MANAGE,
            MEMORY_REFLECT,
            MEMORY_EXTERNAL,
            ENGINE_USER_TEXT,
            ENGINE_REPLY_TEXT,
            ENGINE_TOOL_RESULTS,
            ui::UI_ALL,
            ui::HOST_ALL,
            ui::STATE_ALL,
            "component.use:*",
            "component.share:*",
            contracts::PROVIDE_ALL,
            contracts::REQUIRE_ALL,
            contracts::PUBLISH_ALL,
            contracts::SUBSCRIBE_ALL,
            contracts::POINT_ALL,
            contracts::RESPOND_ALL,
            formats::IMPORT_ALL,
        ],
    };
}

impl Device<'_> {
    fn supports_ui_entry(self, entry: &UiContribution) -> bool {
        entry.supports(self.platform)
            && (self.permissions.contains(&ui::UI_ALL)
                || self.permissions.contains(&entry.permission().as_str()))
    }

    fn has_memory_extensions_api(self) -> bool {
        Version::parse(self.api).is_ok_and(|v| v >= Version::new(2, 5, 0))
    }

    fn supports_permission(self, key: &str, manifest: &Manifest) -> bool {
        if key == CODE_EXECUTE {
            return self.permissions.contains(&key)
                && Version::parse(self.api).is_ok_and(|v| v >= Version::new(2, 14, 0))
                && manifest.services.is_some()
                && manifest.js_external();
        }
        if let Some(supported) = self.supports_resource(key, manifest) {
            return supported;
        }
        if let Some(supported) = self.supports_component(key, manifest) {
            return supported;
        }
        if let Some(supported) = self.supports_store(key, manifest) {
            return supported;
        }
        if extensions::engine_read_permission(key) {
            return self.supports_engine_read(key, manifest);
        }
        if let Some(supported) = self.supports_point(key, manifest) {
            return supported;
        }
        if let Some(id) = key.strip_prefix(formats::IMPORT_PREFIX) {
            return self.supports_importer(id, key, manifest);
        }
        if key.starts_with(invocation::INVOKE_PREFIX) || key == invocation::OUTPUT_SHARE {
            return self.supports_invocation(key, manifest);
        }
        if key.starts_with(jobs::JOB_PREFIX) {
            return self.supports_job_permission(key, manifest);
        }
        if key == CATALOG_PUBLISH {
            return self.permissions.contains(&key)
                && manifest
                    .services
                    .as_ref()
                    .is_some_and(|s| s.catalog.is_some())
                && Version::parse(self.api).is_ok_and(|v| v >= Version::new(2, 7, 0));
        }
        if key == ACCOUNT_QUOTA || key.starts_with(providers::AUTOMATION_PREFIX) {
            return self.supports_provider_permission(key, manifest);
        }
        // 旧包可提前列出未知可选权限。宿主升级后不能让它们自动变为可授予。
        if let Some(id) = key.strip_prefix(ui::UI_PREFIX) {
            return manifest
                .ui
                .iter()
                .any(|entry| entry.id == id && self.supports_ui_entry(entry));
        }
        if let Some(operation) = key.strip_prefix(ui::HOST_PREFIX) {
            return (self.permissions.contains(&key) || self.permissions.contains(&ui::HOST_ALL))
                && manifest.supports_host_operation(operation, self);
        }
        if let Some(signal) = key.strip_prefix(ui::STATE_PREFIX) {
            return (self.permissions.contains(&key) || self.permissions.contains(&ui::STATE_ALL))
                && manifest.supports_ui_state(signal, self);
        }
        if manifest.services.is_none()
            && (matches!(key, ACCOUNT_USE | STORAGE_LOCAL) || key.starts_with(NETWORK_PREFIX))
        {
            return false;
        }
        if let Some(group) = extensions::permission_group(key) {
            return manifest
                .services
                .as_ref()
                .is_some_and(Services::has_extensions)
                && (self.permissions.contains(&key) || self.permissions.contains(&group));
        }
        if let Some(group) = contracts::permission_group(key) {
            return manifest
                .services
                .as_ref()
                .is_some_and(Services::has_contracts)
                && (self.permissions.contains(&key) || self.permissions.contains(&group));
        }
        if extensions::memory_permission(key) {
            return manifest.memory_provider().is_some()
                && self.permissions.contains(&key)
                && self.has_memory_extensions_api();
        }
        self.permissions.contains(&key)
            || (key.starts_with(NETWORK_PREFIX) && self.permissions.contains(&NETWORK_ALL))
    }

    fn check_versions(self, api: &str, app: Option<&str>, minimum: Version) -> Result<VersionReq> {
        let api = VersionReq::parse(api).map_err(|_| invalid("插件接口版本范围无效"))?;
        let app = app
            .map(VersionReq::parse)
            .transpose()
            .map_err(|_| invalid("应用版本范围无效"))?;
        if !Version::parse(self.api).is_ok_and(|v| api.matches(&v) && v >= minimum) {
            return Err(incompatible(&format!(
                "插件与当前接口 {} 不兼容，请检查 Marcel 更新或选择兼容的插件版本",
                self.api
            )));
        }
        if app.is_some_and(|req| !Version::parse(self.app).is_ok_and(|v| req.matches(&v))) {
            return Err(incompatible(&format!(
                "插件不支持当前 Marcel {}，请检查应用更新或选择兼容的插件版本",
                self.app
            )));
        }
        Ok(api)
    }

    /// 自动选择稳定版。过滤后先按版本优先级，再倾向只为当前平台提供的包。
    /// 仅构建元数据不同视为同版。重装、降级、预发行版仅允许用户手动确认。
    pub fn select_compatible(
        self,
        id: &str,
        releases: &[Release<'_>],
        installed: Option<&Version>,
    ) -> Option<usize> {
        releases
            .iter()
            .enumerate()
            .filter_map(|(i, release)| {
                let m = release.manifest;
                if release.withdrawn || m.id != id {
                    return None;
                }
                let version = m.check_for(self).ok()?;
                if !version.pre.is_empty()
                    || installed.is_some_and(|v| !version.cmp_precedence(v).is_gt())
                {
                    return None;
                }
                Some((i, version, m.platforms.len() == 1))
            })
            .max_by(|(_, a, a_specific), (_, b, b_specific)| {
                a.cmp_precedence(b).then(a_specific.cmp(b_specific))
            })
            .map(|(i, _, _)| i)
    }
}
