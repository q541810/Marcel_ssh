//! 长任务的持久化和执行分别由 storage.local 和逐项授权控制。
use std::collections::HashSet;

use semver::Version;
use serde::de::Error as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    identifier, invalid, label, AutomationEvent, Device, Manifest, PluginError, Result,
    STORAGE_LOCAL,
};

pub(super) const JOB_PREFIX: &str = "job:";
pub(super) const JOB_ALL: &str = "job:*";

/// 仅有这些唤醒原因。通知不附带地址、命令、文件名或会话标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JobWait {
    Input,
    Connected,
    Disconnected,
    FilesChanged,
}

impl JobWait {
    // serde 的枚举还接受 {"input":null}；对外只开放事件名字符串。
    pub(in crate::plugins) fn parse(value: Value) -> Option<Self> {
        if !value.is_string() {
            return None;
        }
        serde_json::from_value(value).ok()
    }

    pub(in crate::plugins) fn from_event(event: AutomationEvent) -> Option<Self> {
        match event {
            AutomationEvent::Connected => Some(Self::Connected),
            AutomationEvent::Disconnected => Some(Self::Disconnected),
            AutomationEvent::FilesChanged => Some(Self::FilesChanged),
            AutomationEvent::Timer => None,
        }
    }

    pub(in crate::plugins) fn wake(self, text: Option<String>) -> Result<Value> {
        match (self, text) {
            (Self::Input, Some(text)) if !text.trim().is_empty() => {
                Ok(json!({"event":self,"text":text}))
            }
            (Self::Input, _) => Err(PluginError::Invalid("请输入继续任务所需的内容".into())),
            (_, None) => Ok(json!({"event":self})),
            _ => Err(PluginError::Conflict),
        }
    }
}

// 旧版反序列化会拒绝不认识的声明。没有等待需求时必须省略字段，不能借空数组
// 绕过最低版本检查。
fn read_waits<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> std::result::Result<Vec<JobWait>, D::Error> {
    let list = Vec::<Value>::deserialize(decoder)?
        .into_iter()
        .map(JobWait::parse)
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| D::Error::custom("长任务等待事件名无效"))?;
    if list.is_empty() || list.iter().collect::<HashSet<_>>().len() != list.len() {
        return Err(D::Error::custom("等待事件不能为空或重复"));
    }
    Ok(list)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobSpec {
    pub id: String,
    pub name: String,
    pub op: u32,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "read_waits"
    )]
    pub wait_for: Vec<JobWait>,
}

impl JobSpec {
    pub fn permission(&self) -> String {
        format!("{JOB_PREFIX}{}", self.id)
    }

    pub(in crate::plugins) fn input(&self, checkpoint: Value) -> Value {
        let mut input = json!({"jobId": self.id});
        input["checkpoint"] = checkpoint;
        input
    }

    pub(in crate::plugins) fn valid_input(&self, value: &Value) -> bool {
        let Some(body) = value.as_object() else {
            return false;
        };
        if value["jobId"] != self.id
            || !body
                .get("checkpoint")
                .is_some_and(|v| v.is_null() || v.is_object())
        {
            return false;
        }
        let Some(wake) = body.get("wake") else {
            return body.len() == 2;
        };
        if body.len() != 3 || !value["checkpoint"].is_object() {
            return false;
        }
        let Some(event) = JobWait::parse(wake["event"].clone()) else {
            return false;
        };
        self.wait_for.contains(&event)
            && wake.as_object().is_some_and(|obj| match event {
                JobWait::Input => {
                    obj.len() == 2
                        && wake["text"]
                            .as_str()
                            .is_some_and(|text| !text.trim().is_empty())
                }
                _ => obj.len() == 1,
            })
    }
}

impl Manifest {
    pub(super) fn check_jobs(&self, ops: &mut HashSet<u32>) -> Result<()> {
        let Some(services) = self.services.as_ref().filter(|s| !s.jobs.is_empty()) else {
            // 旧包可能提前列出宿主不认识的可选权限。没有声明就不能授予。
            return Ok(());
        };
        let required = &self.permissions.required;
        let mut permissions = required.iter().chain(&self.permissions.optional);
        let mut declared: HashSet<_> = permissions
            .clone()
            .filter_map(|p| p.strip_prefix(JOB_PREFIX))
            .collect();
        if !permissions.any(|p| p == STORAGE_LOCAL)
            || (required.iter().any(|p| p.starts_with(JOB_PREFIX))
                && !required.iter().any(|p| p == STORAGE_LOCAL))
        {
            return Err(invalid(
                "长任务须声明 storage.local，必需的长任务须同时要求该权限",
            ));
        }
        for job in &services.jobs {
            if !identifier(&job.id)
                || !label(&job.name)
                || !declared.remove(job.id.as_str())
                || job.op == 0
                || !ops.insert(job.op)
            {
                return Err(invalid(
                    "长任务须有名称、唯一标识、独立操作编号和对应的 job:<id> 权限",
                ));
            }
        }
        if !declared.is_empty() {
            return Err(invalid("长任务权限缺少对应的任务声明"));
        }
        Ok(())
    }

    pub(super) fn check_job_grants(&self, grants: &[String]) -> Result<()> {
        if grants.iter().any(|p| p.starts_with(JOB_PREFIX))
            && !grants.iter().any(|p| p == STORAGE_LOCAL)
        {
            return Err(PluginError::Denied("运行长任务还须允许本机存储".into()));
        }
        Ok(())
    }
}

impl Device<'_> {
    pub(super) fn supports_job_permission(self, key: &str, manifest: &Manifest) -> bool {
        Version::parse(self.api).is_ok_and(|v| v >= Version::new(2, 7, 0))
            && self.permissions.contains(&STORAGE_LOCAL)
            && (self.permissions.contains(&key) || self.permissions.contains(&JOB_ALL))
            && key.strip_prefix(JOB_PREFIX).is_some_and(|id| {
                manifest
                    .services
                    .as_ref()
                    .is_some_and(|s| s.jobs.iter().any(|job| job.id == id))
            })
    }
}
