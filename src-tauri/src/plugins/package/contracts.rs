//! 插件间按能力、事件标识和版本匹配。导入只声明需求，不在清单里指定接收方。
use std::collections::HashSet;

use semver::{Version, VersionReq};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::{identifier, invalid, label, parameters, Permissions, Result, Services, FILES_READ};

pub const FILES_SHARE: &str = "files.share";
pub(super) const PROVIDE_ALL: &str = "provide:*";
pub(super) const REQUIRE_ALL: &str = "require:*";
pub(super) const PUBLISH_ALL: &str = "publish:*";
pub(super) const SUBSCRIBE_ALL: &str = "subscribe:*";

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
}

impl EventExport {
    pub fn permission(&self) -> String {
        format!("publish:{}", self.id)
    }

    pub fn validate_arguments(&self, value: &Value) -> std::result::Result<(), String> {
        parameters::validate(self.parameters.as_ref(), value, "插件事件参数")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventImport {
    pub id: String,
    pub name: String,
    pub version: String,
    pub op: u32,
}

impl EventImport {
    pub fn permission(&self) -> String {
        format!("subscribe:{}", self.id)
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

    pub(super) fn contract_fields_named(json: &Value) -> bool {
        Self::CONTRACT_FIELDS.into_iter().all(|key| {
            json.get(key).is_none_or(|v| {
                v.as_array()
                    .is_some_and(|list| list.iter().all(Value::is_object))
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
        let mut declared: HashSet<&str> = permissions
            .required
            .iter()
            .chain(&permissions.optional)
            .map(String::as_str)
            .filter(|key| permission_group(key).is_some())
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
        for p in &self.publishes {
            entry(&p.id, &p.name, p.permission(), None)?;
            check_export(&p.version, p.parameters.as_ref())?;
        }
        for s in &self.subscribes {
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
