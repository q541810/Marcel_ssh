//! 长任务的持久化和执行分别由 storage.local 和逐项授权控制。
use std::collections::HashSet;

use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{identifier, invalid, label, Device, Manifest, PluginError, Result, STORAGE_LOCAL};

pub(super) const JOB_PREFIX: &str = "job:";
pub(super) const JOB_ALL: &str = "job:*";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobSpec {
    pub id: String,
    pub name: String,
    pub op: u32,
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
