//! 插件间按能力、事件标识和版本匹配。导入只声明需求，不在清单里指定接收方。
use std::collections::HashSet;

use semver::{Version, VersionReq};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::{
    identifier, invalid, label, parameters, Device, Manifest, Permissions, Result, Services,
    FILES_READ,
};

pub const FILES_SHARE: &str = "files.share";
pub(super) const PROVIDE_ALL: &str = "provide:*";
pub(super) const REQUIRE_ALL: &str = "require:*";
pub(super) const PUBLISH_ALL: &str = "publish:*";
pub(super) const SUBSCRIBE_ALL: &str = "subscribe:*";
pub(super) const POINT_ALL: &str = "point:*";
pub(super) const RESPOND_ALL: &str = "respond:*";

impl Device<'_> {
    /// 老包可以预留未知的可选权限。普通单向事件即便标识相同，也不能自动升级成双向扩展点。
    pub(super) fn supports_point(self, key: &str, manifest: &Manifest) -> Option<bool> {
        let services = manifest.services.as_ref();
        let (group, dispatch) = if let Some(id) = key.strip_prefix("point:") {
            (
                POINT_ALL,
                services.and_then(|s| s.publishes.iter().find(|p| p.id == id)?.dispatch),
            )
        } else if let Some(id) = key.strip_prefix("respond:") {
            (
                RESPOND_ALL,
                services.and_then(|s| s.subscribes.iter().find(|p| p.id == id)?.dispatch),
            )
        } else {
            return None;
        };
        let minimum = match dispatch {
            Some(EventDispatch::Around) => Version::new(2, 14, 0),
            Some(_) => Version::new(2, 9, 0),
            None => return Some(false),
        };
        Some(
            (self.permissions.contains(&group) || self.permissions.contains(&key))
                && Version::parse(self.api).is_ok_and(|v| v >= minimum),
        )
    }
}

pub(super) fn permission_group(key: &str) -> Option<&'static str> {
    match key {
        FILES_SHARE => Some(FILES_SHARE),
        _ if key.starts_with("provide:") => Some(PROVIDE_ALL),
        _ if key.starts_with("require:") => Some(REQUIRE_ALL),
        _ if key.starts_with("publish:") => Some(PUBLISH_ALL),
        _ if key.starts_with("subscribe:") => Some(SUBSCRIBE_ALL),
        _ => None,
    }
}

// 按原文检查重复键。省略表示接受任意对象，显式 null 不视作省略。
fn schema<'de, D: Deserializer<'de>>(de: D) -> std::result::Result<Option<Value>, D::Error> {
    parameters::read(de).map(Some)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CapabilityExport {
    pub id: String,
    pub name: String,
    pub version: String,
    pub op: u32,
    #[serde(
        default,
        deserialize_with = "schema",
        skip_serializing_if = "Option::is_none"
    )]
    pub parameters: Option<Value>,
    #[serde(
        default,
        deserialize_with = "schema",
        skip_serializing_if = "Option::is_none"
    )]
    pub returns: Option<Value>,
}

impl CapabilityExport {
    pub fn permission(&self) -> String {
        format!("provide:{}", self.id)
    }

    pub fn validate_arguments(&self, value: &Value) -> std::result::Result<(), String> {
        parameters::validate(self.parameters.as_ref(), value, "插件服务参数")
    }

    pub fn validate_result(&self, value: &Value) -> std::result::Result<(), String> {
        parameters::validate(self.returns.as_ref(), value, "插件服务返回值")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CapabilityImport {
    pub id: String,
    pub name: String,
    pub version: String,
}

impl CapabilityImport {
    pub fn permission(&self) -> String {
        format!("require:{}", self.id)
    }
}

/// 双向扩展点要求收发双方声明相同的分发方式，普通事件省略此字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EventDispatch {
    Collect,
    First,
    Around,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventExport {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(
        default,
        deserialize_with = "schema",
        skip_serializing_if = "Option::is_none"
    )]
    pub parameters: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<EventDispatch>,
    #[serde(
        default,
        deserialize_with = "schema",
        skip_serializing_if = "Option::is_none"
    )]
    pub returns: Option<Value>,
}

impl EventExport {
    pub fn permission(&self) -> String {
        let prefix = if self.dispatch.is_some() {
            "point"
        } else {
            "publish"
        };
        format!("{prefix}:{}", self.id)
    }

    pub fn validate_arguments(&self, value: &Value) -> std::result::Result<(), String> {
        parameters::validate(self.parameters.as_ref(), value, "插件事件参数")
    }

    /// 只有 first 把空对象当作放弃接管。collect 的每一项都要校验和交付。
    pub(in crate::plugins) fn declined(&self, value: &Value) -> bool {
        self.dispatch == Some(EventDispatch::First)
            && value.as_object().is_some_and(|v| v.is_empty())
    }

    pub(in crate::plugins) fn validate_result(
        &self,
        value: &Value,
    ) -> std::result::Result<(), String> {
        if self.declined(value) {
            return Ok(());
        }
        parameters::validate(self.returns.as_ref(), value, "插件扩展点返回值")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventImport {
    pub id: String,
    pub name: String,
    pub version: String,
    pub op: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<EventDispatch>,
}

impl EventImport {
    pub fn permission(&self) -> String {
        let prefix = if self.dispatch.is_some() {
            "respond"
        } else {
            "subscribe"
        };
        format!("{prefix}:{}", self.id)
    }
}

impl Services {
    const CONTRACT_FIELDS: [&str; 4] = ["provides", "requires", "publishes", "subscribes"];

    pub(in crate::plugins) fn has_contracts(&self) -> bool {
        !(self.provides.is_empty()
            && self.requires.is_empty()
            && self.publishes.is_empty()
            && self.subscribes.is_empty())
    }

    pub(super) fn needs_points_29(&self) -> bool {
        self.publishes.iter().any(|p| p.dispatch.is_some())
            || self.subscribes.iter().any(|s| s.dispatch.is_some())
    }

    pub(super) fn contract_fields_named(json: &Value) -> bool {
        Self::CONTRACT_FIELDS.into_iter().all(|key| {
            json.get(key).is_none_or(|v| {
                v.as_array().is_some_and(|list| {
                    list.iter().all(|entry| {
                        entry.is_object() && entry.get("dispatch").is_none_or(Value::is_string)
                    })
                })
            })
        })
    }

    /// 索引会省略空列表。没有任何实际声明时，不能让索引丢掉原包的接口下限。
    pub(super) fn only_empty_contract_fields(json: &Value) -> bool {
        let mut fields = Self::CONTRACT_FIELDS
            .into_iter()
            .filter_map(|key| json.get(key))
            .peekable();
        fields.peek().is_some() && fields.all(|v| v.as_array().is_some_and(Vec::is_empty))
    }

    pub(super) fn check_contracts(
        &self,
        permissions: &Permissions,
        ops: &mut HashSet<u32>,
    ) -> Result<()> {
        let points = self.needs_points_29();
        let mut declared: HashSet<&str> = permissions
            .required
            .iter()
            .chain(&permissions.optional)
            .map(String::as_str)
            .filter(|key| {
                permission_group(key).is_some()
                    || points && (key.starts_with("point:") || key.starts_with("respond:"))
            })
            .collect();
        let mut entry = |id: &str, name: &str, key: String, op: Option<u32>| {
            if !identifier(id) || !label(name) || !declared.remove(key.as_str()) {
                return Err(invalid(
                    "请检查插件互调的标识、名称和对应权限，每类标识须唯一",
                ));
            }
            if op.is_some_and(|code| code == 0 || !ops.insert(code)) {
                return Err(invalid("插件互调操作编号不能为零或与包内其他操作重复"));
            }
            Ok(())
        };
        for p in &self.provides {
            entry(&p.id, &p.name, p.permission(), Some(p.op))?;
            check_export(&p.version, p.parameters.as_ref())?;
            if let Some(schema) = &p.returns {
                parameters::check(schema)?;
            }
        }
        for r in &self.requires {
            entry(&r.id, &r.name, r.permission(), None)?;
            check_import(&r.version)?;
        }
        // 事件和扩展点共用按 id 查找的 emit 入口，同一方向的两个类型不能重名。
        let mut ids = HashSet::new();
        for p in &self.publishes {
            if !ids.insert(&p.id) {
                return Err(invalid("事件与扩展点的发布标识不能重复"));
            }
            entry(&p.id, &p.name, p.permission(), None)?;
            if p.dispatch == Some(EventDispatch::Around)
                && (p.parameters.is_none() || p.returns.is_none())
            {
                return Err(invalid(
                    "环绕扩展点须同时声明 parameters 和 returns 对象规则",
                ));
            }
            check_export(&p.version, p.parameters.as_ref())?;
            if let Some(schema) = &p.returns {
                if p.dispatch.is_none() {
                    return Err(invalid("只有带 dispatch 的扩展点才能声明返回规则"));
                }
                parameters::check(schema)?;
            }
        }
        ids.clear();
        for s in &self.subscribes {
            if !ids.insert(&s.id) {
                return Err(invalid("事件与扩展点的订阅标识不能重复"));
            }
            entry(&s.id, &s.name, s.permission(), Some(s.op))?;
            check_import(&s.version)?;
        }
        if declared.remove(FILES_SHARE) {
            let required = |key: &str| permissions.required.iter().any(|p| p == key);
            if self.requires.is_empty() && self.publishes.is_empty() {
                return Err(invalid("仅调用其他插件服务或发布事件时可申请转交文件"));
            }
            if !required(FILES_READ)
                && (required(FILES_SHARE) || !permissions.optional.iter().any(|p| p == FILES_READ))
            {
                return Err(invalid(
                    "转交文件须同时声明读取权限，必需转交时读取也须为必需",
                ));
            }
        }
        if !declared.is_empty() {
            return Err(invalid("插件互调权限缺少对应的服务或事件声明"));
        }
        Ok(())
    }
}

fn check_export(version: &str, schema: Option<&Value>) -> Result<()> {
    Version::parse(version).map_err(|_| invalid("提供服务和发布事件须声明完整语义版本号"))?;
    if let Some(schema) = schema {
        parameters::check(schema)?;
    }
    Ok(())
}

fn check_import(version: &str) -> Result<()> {
    VersionReq::parse(version).map_err(|_| invalid("所需服务或订阅事件的版本范围无效"))?;
    Ok(())
}
