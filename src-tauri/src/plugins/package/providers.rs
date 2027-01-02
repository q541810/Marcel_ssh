//! 独立模型、额度和自动任务入口与包内其他服务共用操作编号。
use std::collections::HashSet;

use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    identifier, invalid, label, Device, Manifest, ModelAuth, ModelProvider, Result, ServiceRoute,
    Services, NETWORK_REQUEST,
};

pub const ACCOUNT_QUOTA: &str = "account.quota";
pub(super) const AUTOMATION_PREFIX: &str = "automation:";
pub(super) const AUTOMATION_ALL: &str = "automation:*";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ModelStreamFormat {
    #[default]
    Sse,
    Ndjson,
    Json,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NamedModelProvider {
    pub id: String,
    pub name: String,
    pub route: String,
    pub models_op: u32,
    pub request_op: u32,
    pub event_op: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_format: Option<ModelStreamFormat>,
}

impl NamedModelProvider {
    pub(in crate::plugins) fn route<'a>(&self, services: &'a Services) -> Option<&'a ServiceRoute> {
        services
            .routes
            .iter()
            .find(|r| r.id == self.route && r.model_route())
    }

    pub(in crate::plugins) fn uses_network(&self) -> bool {
        self.route == "$network"
    }

    /// 按需申请的目标只由本次模型请求提供，不能从同包的固定路由继承地址或账号。
    pub(in crate::plugins) fn network_provider(&self) -> ModelProvider {
        self.provider(String::new(), ModelAuth::None)
    }

    pub(in crate::plugins) fn resolve(&self, route: &ServiceRoute) -> ModelProvider {
        let auth = if route.use_account {
            ModelAuth::Account
        } else {
            ModelAuth::None
        };
        self.provider(route.endpoint.clone(), auth)
    }

    fn provider(&self, endpoint: String, auth: ModelAuth) -> ModelProvider {
        ModelProvider {
            endpoint,
            auth,
            models_op: self.models_op,
            request_op: self.request_op,
            event_op: self.event_op,
            stream_format: self.stream_format,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AutomationEvent {
    Timer,
    Connected,
    Disconnected,
    FilesChanged,
    AppStarted,
    AppStopping,
    Foreground,
    Background,
    NetworkOnline,
    NetworkOffline,
    Reconnected,
    Activated,
    Deactivated,
    Updated,
    AccountChanged,
    DependencyChanged,
}

impl AutomationEvent {
    pub(crate) const ALL: [Self; 16] = [
        Self::Timer,
        Self::Connected,
        Self::Disconnected,
        Self::FilesChanged,
        Self::AppStarted,
        Self::AppStopping,
        Self::Foreground,
        Self::Background,
        Self::NetworkOnline,
        Self::NetworkOffline,
        Self::Reconnected,
        Self::Activated,
        Self::Deactivated,
        Self::Updated,
        Self::AccountChanged,
        Self::DependencyChanged,
    ];
}

impl Manifest {
    pub(super) fn needs_lifecycle_213(&self) -> bool {
        self.services.as_ref().is_some_and(|s| {
            s.automations.iter().any(|spec| {
                !matches!(
                    spec.event,
                    AutomationEvent::Timer
                        | AutomationEvent::Connected
                        | AutomationEvent::Disconnected
                        | AutomationEvent::FilesChanged
                )
            })
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AutomationSpec {
    pub id: String,
    pub name: String,
    pub event: AutomationEvent,
    pub op: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_seconds: Option<u32>,
}

impl AutomationSpec {
    pub fn permission(&self) -> String {
        format!("{AUTOMATION_PREFIX}{}", self.id)
    }
}

impl Services {
    pub(super) fn provider_fields_named(json: &Value) -> bool {
        json.get("quotaOp").is_none_or(Value::is_u64)
            && json.get("modelProviders").is_none_or(|v| {
                v.as_array().is_some_and(|items| {
                    items.iter().all(|e| {
                        e.is_object() && e.get("streamFormat").is_none_or(Value::is_string)
                    })
                })
            })
            && json.get("automations").is_none_or(|v| {
                v.as_array().is_some_and(|items| {
                    items.iter().all(|e| {
                        e.is_object()
                            && e["event"].is_string()
                            && e.get("intervalSeconds").is_none_or(Value::is_u64)
                    })
                })
            })
    }
}

impl Manifest {
    pub(super) fn has_models(&self) -> bool {
        self.model_provider.is_some()
            || self
                .services
                .as_ref()
                .is_some_and(|s| !s.model_providers.is_empty())
    }

    pub(super) fn needs_providers_26(&self) -> bool {
        self.model_provider
            .as_ref()
            .is_some_and(|p| p.stream_format.is_some())
            || self.services.as_ref().is_some_and(|s| {
                !s.model_providers.is_empty()
                    || !s.automations.is_empty()
                    || s.quota_op.is_some()
                    || s.routes.iter().any(|r| !r.query_keys.is_empty())
            })
    }

    pub(super) fn allows_network_models(&self) -> bool {
        self.services
            .as_ref()
            .is_some_and(Services::requests_network)
            && self
                .permissions
                .required
                .iter()
                .any(|p| p == NETWORK_REQUEST)
    }

    pub(super) fn check_provider_services(&self, ops: &mut HashSet<u32>) -> Result<()> {
        let Some(s) = self.services.as_ref() else {
            return Ok(());
        };
        let mut ids = HashSet::new();
        for provider in &s.model_providers {
            if !identifier(&provider.id)
                || provider.id.starts_with(super::PROVIDER_CHANNEL_PREFIX)
                || !label(&provider.name)
                || !ids.insert(&provider.id)
                || (!provider.uses_network() && provider.route(s).is_none())
            {
                return Err(invalid(
                    "模型供应商须有唯一标识、名称和已声明的 POST 路由或 $network",
                ));
            }
            if provider.uses_network() && !self.allows_network_models() {
                return Err(invalid(
                    "模型使用 $network 须声明 network 资源和必需权限 network.request",
                ));
            }
            if [provider.models_op, provider.request_op, provider.event_op]
                .into_iter()
                .any(|op| op == 0 || !ops.insert(op))
            {
                return Err(invalid("额外模型操作编号须非零且不能与包内其他操作重复"));
            }
        }
        let permissions = self
            .permissions
            .required
            .iter()
            .chain(&self.permissions.optional);
        if let Some(op) = s.quota_op {
            if s.accounts.is_none()
                || !permissions.clone().any(|v| v == ACCOUNT_QUOTA)
                || op == 0
                || !ops.insert(op)
            {
                return Err(invalid(
                    "查询额度须声明插件账号、account.quota 权限和独立的操作编号",
                ));
            }
        }
        let mut declared: HashSet<_> = permissions
            .filter_map(|v| v.strip_prefix(AUTOMATION_PREFIX))
            .collect();
        for trigger in &s.automations {
            if !identifier(&trigger.id)
                || !label(&trigger.name)
                || !declared.remove(trigger.id.as_str())
                || trigger.op == 0
                || !ops.insert(trigger.op)
            {
                return Err(invalid(
                    "自动化须有名称、唯一标识、独立操作编号和对应的 automation:<id> 权限",
                ));
            }
            if (trigger.event == AutomationEvent::Timer) != trigger.interval_seconds.is_some()
                || trigger.interval_seconds == Some(0)
            {
                return Err(invalid(
                    "定时任务须声明正整数秒数，其他自动化请省略 intervalSeconds",
                ));
            }
        }
        if !s.automations.is_empty() && !declared.is_empty() {
            return Err(invalid("自动化权限缺少对应的任务"));
        }
        Ok(())
    }
}

impl Device<'_> {
    pub(super) fn supports_provider_permission(self, key: &str, manifest: &Manifest) -> bool {
        let Some(s) = manifest.services.as_ref() else {
            return false;
        };
        if !Version::parse(self.api).is_ok_and(|v| v >= Version::new(2, 6, 0)) {
            return false;
        }
        if key == ACCOUNT_QUOTA {
            return s.quota_op.is_some() && self.permissions.contains(&key);
        }
        (self.permissions.contains(&key) || self.permissions.contains(&AUTOMATION_ALL))
            && key
                .strip_prefix(AUTOMATION_PREFIX)
                .is_some_and(|id| s.automations.iter().any(|t| t.id == id))
    }
}
