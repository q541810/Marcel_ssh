//! 清单描述固定服务、可申请的资源、鉴权方式和非敏感设置。清单本身不含凭据。
use std::collections::{BTreeMap, HashSet};

use reqwest::header::HeaderName;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{
    identifier, invalid, label, valid_model_endpoint, CapabilityExport, CapabilityImport,
    EventExport, EventImport, HookSpec, Manifest, ModelAuth, PluginError, PluginTool, Result,
    ServiceProvider, ACCOUNT_USE, CREDENTIALS_LOCAL, NETWORK_PREFIX, NETWORK_REQUEST,
    NETWORK_RESPONSE_HEADERS,
};

// 清单校验与宿主发现共用资源和依赖。可选权限本身不构成资源声明。
pub(in crate::plugins) struct ResourceSpec {
    pub name: &'static str,
    pub permission: &'static str,
    pub usage: ResourceUsage,
    minor: u64,
}

pub(in crate::plugins) enum ResourceUsage {
    Network,
    Credential,
    ResponseHeaders(&'static ResourceSpec),
}

const NETWORK: ResourceSpec = ResourceSpec {
    name: "network",
    permission: NETWORK_REQUEST,
    usage: ResourceUsage::Network,
    minor: 14,
};

pub(in crate::plugins) const RESOURCES: [ResourceSpec; 3] = [
    NETWORK,
    ResourceSpec {
        name: "credentials",
        permission: CREDENTIALS_LOCAL,
        usage: ResourceUsage::Credential,
        minor: 16,
    },
    ResourceSpec {
        name: "responseHeaders",
        permission: NETWORK_RESPONSE_HEADERS,
        usage: ResourceUsage::ResponseHeaders(&NETWORK),
        minor: 16,
    },
];

/// 换包时仅把列出的旧全局文本和设置交给新包，不能用通配符选择整个命名空间。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationSpec {
    pub from: String,
    pub op: u32,
    #[serde(default)]
    pub keys: Vec<String>,
    #[serde(default)]
    pub settings: Vec<String>,
}

impl MigrationSpec {
    pub(crate) fn accepts(&self, from: &str) -> bool {
        semver::VersionReq::parse(&self.from)
            .is_ok_and(|range| semver::Version::parse(from).is_ok_and(|v| range.matches(&v)))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Services {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub importers: Vec<super::Importer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_operations: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub call_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chain_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stores: Vec<super::StoreSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub store_imports: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub share_output: bool,
    /// 只在本轮组合实际启用该任务引擎时，才允许不依赖宿主模型启动。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub independent_engine: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub engine_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<super::CatalogSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration: Option<MigrationSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounts: Option<AccountSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_op: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_providers: Vec<super::NamedModelProvider>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub automations: Vec<super::AutomationSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<super::JobSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<String>,
    #[serde(default)]
    pub routes: Vec<ServiceRoute>,
    #[serde(default)]
    pub settings: Vec<SettingField>,
    // 空数组不写回旧版的本机清单，否则 2.2 回读时会因未知字段停用原包。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<PluginTool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<ServiceProvider>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HookSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provides: Vec<CapabilityExport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<CapabilityImport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub publishes: Vec<EventExport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscribes: Vec<EventImport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountSpec {
    #[serde(default = "authorization")]
    pub header: String,
    #[serde(default = "bearer")]
    pub prefix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<OAuthSpec>,
}

fn authorization() -> String {
    "Authorization".into()
}

fn bearer() -> String {
    "Bearer ".into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OAuthSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub client_id: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(
        default,
        deserialize_with = "oauth_params",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub authorization_params: BTreeMap<String, String>,
    #[serde(
        default,
        deserialize_with = "oauth_params",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub token_params: BTreeMap<String, String>,
}

// 不能让后一个同名参数覆盖前一个。没有扩展时应省略字段，避免降级时丢失声明。
fn oauth_params<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> std::result::Result<BTreeMap<String, String>, D::Error> {
    use serde::de::Error as _;
    let value = super::read_unique_value(de)?;
    let params: BTreeMap<String, String> = serde_json::from_value(value)
        .map_err(|_| D::Error::custom("expected OAuth string parameters"))?;
    if params.is_empty() {
        return Err(D::Error::custom("empty OAuth parameters"));
    }
    Ok(params)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServiceRoute {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    pub method: String,
    #[serde(default)]
    pub use_account: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub query_keys: Vec<String>,
    // Option 区分旧清单与显式声明的 2.8 字段，避免降级时把新路由当作普通 JSON。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_keys: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_keys: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookies: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
}

impl ServiceRoute {
    pub fn permission(&self) -> String {
        format!("{NETWORK_PREFIX}{}", self.id)
    }

    pub(in crate::plugins) fn model_route(&self) -> bool {
        self.method == "POST" && !self.needs_28()
    }

    pub(in crate::plugins) fn needs_28(&self) -> bool {
        self.path_keys.is_some()
            || self.header_keys.is_some()
            || self.body_format.is_some()
            || self.cookies.is_some()
            || self.stream.is_some()
    }

    fn named_fields(route: &Value) -> bool {
        route.is_object()
            && route.get("pathKeys").is_none_or(Value::is_array)
            && route.get("headerKeys").is_none_or(Value::is_array)
            && route.get("bodyFormat").is_none_or(Value::is_string)
            && route.get("cookies").is_none_or(Value::is_boolean)
            && route.get("stream").is_none_or(Value::is_string)
    }

    // 只允许非敏感元数据。路由配置与实际发包共用这份判断，鉴权、转发、Cookie、
    // 代理、报文分帧、Upgrade 等字段均由宿主设置。拒绝下划线，避免不同网关转写。
    pub(in crate::plugins) fn metadata_header(
        name: &str,
        account: Option<&AccountSpec>,
    ) -> Option<HeaderName> {
        let header = HeaderName::from_bytes(name.as_bytes()).ok()?;
        let key = header.as_str();
        if !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || account.is_some_and(|a| a.header.replace('_', "-").eq_ignore_ascii_case(key))
        {
            return None;
        }
        let standard = matches!(
            key,
            "accept-language"
                | "idempotency-key"
                | "traceparent"
                | "x-request-id"
                | "x-correlation-id"
                | "x-trace-id"
                | "x-client-id"
                | "x-client-name"
                | "x-client-platform"
        );
        // 支持自定义插件元数据和厂商版本、项目声明，不根据具体厂商放行。
        let metadata = (key.strip_prefix("x-plugin-").is_some_and(|v| !v.is_empty())
            || ["-version", "-beta", "-project", "-organization"]
                .iter()
                .any(|suffix| key.ends_with(suffix)))
            && valid_account_header(key, "")
            && ![
                "key",
                "token",
                "auth",
                "pass",
                "cookie",
                "session",
                "credential",
                "secret",
                "signature",
                "proxy",
                "host",
                "forward",
                "override",
                "rewrite",
                "original",
                "redirect",
            ]
            .iter()
            .any(|word| key.contains(word));
        (standard || metadata).then_some(header)
    }

    fn check_options(&self, services: &Services) -> Result<()> {
        let mut names = HashSet::new();
        if self
            .path_keys
            .iter()
            .flatten()
            .any(|k| !identifier(k) || !names.insert(k))
        {
            return Err(invalid("请为每个路径段指定唯一的路径参数标识"));
        }
        let mut headers = HashSet::new();
        for key in self.header_keys.iter().flatten() {
            if !Self::metadata_header(key, services.accounts.as_ref())
                .is_some_and(|name| headers.insert(name))
            {
                return Err(invalid(
                    "网络请求头必须是互不重复的非敏感元数据，不能与账号头重名",
                ));
            }
        }
        if self
            .body_format
            .as_deref()
            .is_some_and(|format| self.method != "POST" || !matches!(format, "form" | "binary"))
        {
            return Err(invalid("只有 POST 路由可指定表单或二进制请求体"));
        }
        if let Some(stream) = self.stream.as_deref() {
            if self.cookies == Some(true)
                || !(stream == "http" || stream == "websocket" && self.method == "GET")
            {
                return Err(invalid(
                    "请检查流式传输类型，WebSocket 须为 GET，流式传输不能启用 Cookie",
                ));
            }
        }
        if self.needs_28()
            && services
                .model_providers
                .iter()
                .any(|model| model.route == self.id)
        {
            return Err(invalid(
                "模型请求须单独声明固定的 JSON 路由，不能使用扩展网络路由",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettingField {
    pub id: String,
    pub label: String,
    pub kind: SettingKind,
    #[serde(default)]
    pub options: Vec<String>,
    pub default: Value,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SettingKind {
    Text,
    Toggle,
    Select,
}

impl SettingField {
    fn accepts(&self, value: &Value) -> bool {
        match self.kind {
            SettingKind::Text => value.is_string(),
            SettingKind::Toggle => value.is_boolean(),
            SettingKind::Select => value
                .as_str()
                .is_some_and(|v| self.options.iter().any(|s| s == v)),
        }
    }

    fn valid(&self) -> bool {
        let mut seen = HashSet::new();
        identifier(&self.id)
            && label(&self.label)
            && (self.kind == SettingKind::Select) != self.options.is_empty()
            && self.options.iter().all(|s| label(s) && seen.insert(s))
            && self.accepts(&self.default)
    }
}

impl Services {
    /// 声明网络资源只允许申请目标，不能据此直接访问目标或读取响应头。
    pub(in crate::plugins) fn requests_network(&self) -> bool {
        self.resources.iter().any(|name| name == NETWORK.name)
    }

    pub(super) fn needs_216(&self) -> bool {
        self.independent_engine
            || !self.engine_tools.is_empty()
            || self
                .host_operations
                .iter()
                .any(|op| super::invocation::operation_needs_216(op))
            || RESOURCES
                .into_iter()
                .any(|spec| spec.minor == 16 && self.resources.iter().any(|r| r == spec.name))
    }

    fn check_resources(&self, permissions: &super::Permissions) -> Result<()> {
        let mut seen = HashSet::new();
        for resource in &self.resources {
            let Some(spec) = RESOURCES.into_iter().find(|spec| resource == spec.name) else {
                return Err(invalid("services.resources 含有不支持的资源"));
            };
            let key = spec.permission;
            if !seen.insert(key)
                || !permissions
                    .required
                    .iter()
                    .chain(&permissions.optional)
                    .any(|p| p == key)
            {
                return Err(invalid(&format!(
                    "资源 {resource} 不能重复，并须同时声明 {key} 权限"
                )));
            }
            if let ResourceUsage::ResponseHeaders(required) = spec.usage {
                if !self.resources.iter().any(|name| name == required.name) {
                    return Err(invalid(&format!(
                        "申请 {resource} 须同时声明 {} 资源",
                        required.name
                    )));
                }
            }
        }
        Ok(())
    }

    /// serde 也接受按声明顺序排列的数组和用对象表示的枚举。与顶层相同，
    /// 原始清单中的嵌套字段也必须有名字，缺省值只能由省略该字段触发。
    pub(super) fn named_fields(json: &Value) -> bool {
        json.is_object()
            && json.get("stores").is_none_or(|v| {
                v.as_array()
                    .is_some_and(|items| items.iter().all(Value::is_object))
            })
            && json.get("importers").is_none_or(|v| {
                v.as_array()
                    .is_some_and(|items| items.iter().all(Value::is_object))
            })
            && json.get("catalog").is_none_or(Value::is_object)
            && json.get("migration").is_none_or(Value::is_object)
            && json.get("jobs").is_none_or(|v| {
                v.as_array()
                    .is_some_and(|jobs| jobs.iter().all(Value::is_object))
            })
            && Self::provider_fields_named(json)
            && Self::extension_fields_named(json)
            && Self::contract_fields_named(json)
            && json
                .get("accounts")
                .is_none_or(|a| a.is_object() && a.get("oauth").is_none_or(Value::is_object))
            && json["accounts"]["oauth"]
                .get("issuer")
                .is_none_or(Value::is_string)
            && json.get("routes").is_none_or(|r| {
                r.as_array()
                    .is_some_and(|v| v.iter().all(ServiceRoute::named_fields))
            })
            && json.get("settings").is_none_or(|s| {
                s.as_array().is_some_and(|v| {
                    v.iter()
                        .all(|field| field.is_object() && field["kind"].is_string())
                })
            })
    }

    /// 用户保存与重启恢复共用。只补缺失项，错误的类型或选项不能静默替换。
    pub fn resolve_settings(&self, supplied: &Map<String, Value>) -> Result<Map<String, Value>> {
        let mut resolved = Map::new();
        for field in &self.settings {
            let value = supplied.get(&field.id).unwrap_or(&field.default);
            if !field.accepts(value) {
                return Err(invalid("插件设置类型或选项无效，请检查后再保存"));
            }
            resolved.insert(field.id.clone(), value.clone());
        }
        if supplied.keys().any(|k| !resolved.contains_key(k)) {
            return Err(invalid("插件未声明这项设置，请重新打开设置页"));
        }
        Ok(resolved)
    }
}

impl super::Device<'_> {
    pub(super) fn supports_resource(self, key: &str, manifest: &Manifest) -> Option<bool> {
        let spec = RESOURCES.into_iter().find(|spec| spec.permission == key)?;
        Some(
            self.permissions.contains(&key)
                && semver::Version::parse(self.api)
                    .is_ok_and(|v| v >= semver::Version::new(2, spec.minor, 0))
                && manifest
                    .services
                    .as_ref()
                    .is_some_and(|s| s.resources.iter().any(|r| r == spec.name)),
        )
    }
}

impl Manifest {
    pub(super) fn check_migration(&self, ops: &mut HashSet<u32>) -> Result<()> {
        let Some(spec) = self.services.as_ref().and_then(|s| s.migration.as_ref()) else {
            return Ok(());
        };
        if self.imported.is_some()
            || !self
                .permissions
                .required
                .iter()
                .any(|p| p == super::STORAGE_LOCAL)
            || semver::VersionReq::parse(&spec.from).is_err()
            || !label(&spec.from)
            || spec.op == 0
            || !ops.insert(spec.op)
        {
            return Err(invalid(
                "换包迁移须由原生包声明旧版本范围、必需的 storage.local 和独立操作编号",
            ));
        }
        let mut keys = HashSet::new();
        let mut fields = HashSet::new();
        if (spec.keys.is_empty() && spec.settings.is_empty())
            || spec
                .keys
                .iter()
                .any(|key| !crate::plugins::migration::valid_key(key) || !keys.insert(key))
            || spec
                .settings
                .iter()
                .any(|key| !identifier(key) || !fields.insert(key))
        {
            return Err(invalid(
                "请逐项列出要迁移的全局文本键或设置名，不可为空、重复或包含无效名称",
            ));
        }
        Ok(())
    }

    pub(super) fn check_services(&self) -> Result<()> {
        let auth = self.model_provider.as_ref().map(|m| m.auth);
        let Some(services) = &self.services else {
            if auth == Some(ModelAuth::Account) {
                return Err(invalid("模型使用账号时须声明 services.accounts"));
            }
            return Ok(());
        };
        services.check_resources(&self.permissions)?;
        let accounts = services.accounts.as_ref();
        if !self
            .permissions
            .matches_declaration(ACCOUNT_USE, accounts.is_some())
        {
            return Err(invalid(
                "使用账号须同时声明 services.accounts 和必需权限 account.use",
            ));
        }
        if auth == Some(ModelAuth::Bearer) {
            return Err(invalid("声明 services 后模型鉴权请使用 account 或 none"));
        }
        let uses_account =
            auth == Some(ModelAuth::Account) || services.routes.iter().any(|r| r.use_account);
        if uses_account != accounts.is_some() {
            return Err(invalid(
                "只有需要账号的模型或网络路由才能声明账号，且必须与账号声明匹配",
            ));
        }
        if let Some(accounts) = accounts {
            if !valid_account_header(&accounts.header, &accounts.prefix) {
                return Err(invalid(
                    "请使用 Authorization 或自定义鉴权请求头，前缀只允许可打印 ASCII 字符",
                ));
            }
            if let Some(oauth) = &accounts.oauth {
                if !oauth.valid_params() {
                    return Err(invalid(
                        "请检查 OAuth 的公开附加参数，只能填写支持的固定值，不能覆盖登录字段或填写凭据",
                    ));
                }
                if !oauth.valid() {
                    return Err(invalid(
                        "请检查 OAuth 授权地址、令牌地址、客户端标识和授权范围。issuer 须与授权地址同源",
                    ));
                }
            }
        }
        let mut routes: HashSet<&str> = self
            .permissions
            .required
            .iter()
            .chain(&self.permissions.optional)
            .map(String::as_str)
            .filter(|p| p.starts_with(NETWORK_PREFIX))
            .collect();
        for route in &services.routes {
            let mut query_names = HashSet::new();
            if route
                .query_keys
                .iter()
                .any(|k| !label(k) || !query_names.insert(k))
            {
                return Err(invalid("请使用可见且不重复的查询参数名"));
            }
            if !identifier(&route.id)
                || !label(&route.name)
                || !matches!(route.method.as_str(), "GET" | "POST")
            {
                return Err(invalid(
                    "请检查网络路由标识、名称和请求方法，支持 GET 或 POST",
                ));
            }
            if !valid_model_endpoint(&route.endpoint) {
                return Err(invalid(
                    "请填写规范的 HTTPS 路由地址，不含账号、查询或片段。仅本机回环 IP 可使用 HTTP",
                ));
            }
            route.check_options(services)?;
            if !routes.remove(route.permission().as_str()) {
                return Err(invalid(
                    "每个网络路由须有唯一标识和对应的 network:<id> 权限",
                ));
            }
        }
        if !routes.is_empty() {
            return Err(invalid("插件声明的 network:<id> 权限缺少对应的网络路由"));
        }
        let mut ids = HashSet::new();
        if services
            .settings
            .iter()
            .any(|f| !ids.insert(&f.id) || !f.valid())
        {
            return Err(invalid(
                "请检查插件设置的标识、标签、默认值和选项，不能有重复标识或选项",
            ));
        }
        self.check_settings_size(
            &services.resolve_settings(&Map::new())?,
            &self.permissions.required,
        )
    }

    /// 下载前检查默认设置和必需授权，保存和启用时再核对用户实际选择。
    /// 有账号时须能装下一个本机 UUID。工具调用还必须有 arguments 对象。
    pub(in crate::plugins) fn check_settings_size(
        &self,
        settings: &Map<String, Value>,
        grants: &[String],
    ) -> Result<()> {
        let Some(services) = &self.services else {
            return Ok(());
        };
        let account_id = services
            .accounts
            .as_ref()
            .map(|_| uuid::Uuid::nil().to_string());
        // 预留所有已授权依赖就绪时的空间，避免新增提供方后挤占原有缓冲区。
        let available = (!services.requires.is_empty()).then(|| {
            services
                .requires
                .iter()
                .filter(|r| grants.contains(&r.permission()))
                .map(|r| r.id.clone())
                .collect::<Vec<_>>()
        });
        // 参数为空时以最长的已授权入口标识预检。实际参数和附件由运行时复核。
        let longest_id = services
            .provides
            .iter()
            .filter(|p| grants.contains(&p.permission()))
            .map(|p| &p.id)
            .chain(
                services
                    .subscribes
                    .iter()
                    .filter(|s| grants.contains(&s.permission()))
                    .map(|s| &s.id),
            )
            .max_by_key(|id| id.len());
        let body = if let Some(id) = longest_id {
            serde_json::json!({"id":id,"arguments": {}})
        } else if services
            .tools
            .iter()
            .any(|tool| grants.contains(&tool.permission()))
        {
            serde_json::json!({"arguments": {}})
        } else {
            Value::Object(Map::new())
        };
        // 自动化输入由宿主完整确定，授权时即能预检最长事件，避免定时任务反复失败。
        let body = services
            .automations
            .iter()
            .filter(|task| grants.contains(&task.permission()))
            .map(|task| task.event.input())
            .chain(
                services
                    .jobs
                    .iter()
                    .filter(|job| grants.contains(&job.permission()))
                    .map(|job| job.input(Value::Null)),
            )
            .chain(std::iter::once(body))
            .max_by_key(|value| value.to_string().len())
            .unwrap_or_default();
        let input = crate::plugins::workflow::initial_input(
            settings,
            account_id.as_deref(),
            grants,
            body,
            available.as_deref(),
        )?;
        if input.len() > self.buffer_bytes as usize {
            return Err(PluginError::Limit(format!(
                "插件缓冲区过小，当前设置和授权至少需要 {} 字节",
                input.len()
            )));
        }
        Ok(())
    }
}

impl OAuthSpec {
    pub(super) fn needs_28(&self) -> bool {
        !self.authorization_params.is_empty() || !self.token_params.is_empty()
    }

    // 只接受公开的资源或组织标识和登录选项。禁止转向、替代请求对象、认证方式、
    // 令牌和其他宿主管理的字段。安装与实际发包前都检查，值只按原文编码一次。
    pub(in crate::plugins) fn valid_params(&self) -> bool {
        let public_id = |key: &str, value: &str| {
            matches!(key, "resource" | "audience" | "tenant" | "organization")
                && label(value)
                && value
                    .chars()
                    .all(|c| c.is_alphanumeric() || "-._~:/+".contains(c))
        };
        self.token_params.iter().all(|(k, v)| public_id(k, v))
            && self
                .authorization_params
                .iter()
                .all(|(k, v)| match k.as_str() {
                    "access_type" => matches!(v.as_str(), "online" | "offline"),
                    "include_granted_scopes" => matches!(v.as_str(), "true" | "false"),
                    "prompt" | "ui_locales" => v.split(' ').all(|word| {
                        !word.is_empty()
                            && word
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    }),
                    _ => public_id(k, v),
                })
    }

    fn valid(&self) -> bool {
        let mut scopes = HashSet::new();
        valid_model_endpoint(&self.authorization_endpoint)
            && valid_model_endpoint(&self.token_endpoint)
            && self.issuer.as_deref().is_none_or(|issuer| {
                let (Ok(url), Ok(authorization)) = (
                    url::Url::parse(issuer),
                    url::Url::parse(&self.authorization_endpoint),
                ) else {
                    return false;
                };
                valid_model_endpoint(issuer) && url.origin() == authorization.origin()
            })
            && !self.client_id.trim().is_empty()
            && printable(&self.client_id)
            // RFC 6749 §3.3。每个 scope 都是单独的一项，不能夹入第二项。
            && self.scopes.iter().all(|s| {
                !s.is_empty()
                    && s.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\'))
                    && scopes.insert(s)
            })
    }
}

fn printable(value: &str) -> bool {
    value.bytes().all(|b| b == b' ' || b.is_ascii_graphic())
}

/// 发包前也复用这里的校验。禁止把鉴权配置用作主机、代理、转发、请求控制
/// 或报文分帧字段。部分网关会把下划线与连字符当成同一个名字。
pub(crate) fn valid_account_header(name: &str, prefix: &str) -> bool {
    let Ok(header) = HeaderName::from_bytes(name.as_bytes()) else {
        return false;
    };
    let normalized = header.as_str().replace('_', "-");
    let field = normalized.as_str();
    printable(prefix)
        && ![
            "accept-",
            "content-",
            "if-",
            "proxy-",
            "sec-",
            "x-forwarded",
            "x-original-",
            "x-rewrite-",
            "x-http-method",
            "x-proxy-",
        ]
        .iter()
        .any(|p| field.starts_with(p))
        && !matches!(
            field,
            "accept"
                | "cache-control"
                | "connection"
                | "cookie"
                | "cookie2"
                | "date"
                | "expect"
                | "forwarded"
                | "from"
                | "host"
                | "http2-settings"
                | "keep-alive"
                | "max-forwards"
                | "origin"
                | "pragma"
                | "proxy"
                | "range"
                | "referer"
                | "set-cookie"
                | "set-cookie2"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "user-agent"
                | "via"
                | "x-client-ip"
                | "x-host"
                | "x-method-override"
                | "x-originating-ip"
                | "x-real-ip"
                | "x-url-scheme"
        )
}
