//! 模块主动请求与界面按钮使用独立授权。允许在旧版清单中预留未知可选权限，
//! 但只有清单同时声明操作时才可选，安装记录里的旧开关无法自动扩大能力。
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use semver::Version;
use serde::Deserialize;

use super::{identifier, invalid, Device, HookEvent, Manifest, Result, ServiceRoute, Services};

pub(super) const INVOKE_PREFIX: &str = "invoke:";
pub(super) const INVOKE_ALL: &str = "invoke:*";
pub(in crate::plugins) const OUTPUT_SHARE: &str = "output.share";

#[derive(Deserialize)]
struct Operation {
    target: String,
}

static OPERATIONS: LazyLock<HashMap<String, Operation>> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../src/lib/pluginServiceOperations.json"
    ))
    .expect("plugin service operations")
});

pub(in crate::plugins) fn conversation_operation(name: &str) -> bool {
    OPERATIONS
        .get(name)
        .is_some_and(|op| op.target == "conversation")
}

impl Services {
    pub(super) fn needs_28(&self) -> bool {
        !self.host_operations.is_empty()
            || self
                .accounts
                .as_ref()
                .and_then(|a| a.oauth.as_ref())
                .is_some_and(|oauth| oauth.needs_28())
            || self.share_output
            || !self.output_tools.is_empty()
            || self.hooks.iter().any(|h| h.event.needs_28())
            || self.jobs.iter().any(|job| !job.wait_for.is_empty())
            || self.routes.iter().any(ServiceRoute::needs_28)
    }
}

fn tool_name(name: &str) -> bool {
    if let Some(stable) = name.strip_prefix("plugin:") {
        return stable
            .split_once(':')
            .is_some_and(|(id, tool)| identifier(id) && identifier(tool));
    }
    !name.is_empty()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

impl Manifest {
    pub(super) fn check_invocations(&self) -> Result<()> {
        let Some(services) = &self.services else {
            return Ok(());
        };
        let permissions = self
            .permissions
            .required
            .iter()
            .chain(&self.permissions.optional);
        let mut operations = HashSet::new();
        for name in &services.host_operations {
            if !OPERATIONS.contains_key(name)
                || !operations.insert(name)
                || !permissions
                    .clone()
                    .any(|key| key.strip_prefix(INVOKE_PREFIX) == Some(name.as_str()))
            {
                return Err(invalid(
                    "主动调用须使用已知、唯一的操作，并逐项声明 invoke:<操作> 权限",
                ));
            }
        }
        if services.share_output
            && (services.tools.is_empty() || !permissions.clone().any(|key| key == OUTPUT_SHARE))
        {
            return Err(invalid("分享工具结果须声明工具和 output.share 权限"));
        }
        let mut names = HashSet::new();
        if services
            .hooks
            .iter()
            .any(|hook| hook.event == HookEvent::ToolOutput)
            == services.output_tools.is_empty()
            || services
                .output_tools
                .iter()
                .any(|t| !tool_name(t) || !names.insert(t))
        {
            return Err(invalid(
                "仅处理工具结果时须用 outputTools 逐个指定不同的工具，不能使用通配符",
            ));
        }
        Ok(())
    }
}

impl Device<'_> {
    pub(super) fn supports_invocation(self, key: &str, manifest: &Manifest) -> bool {
        if !Version::parse(self.api).is_ok_and(|v| v >= Version::new(2, 8, 0)) {
            return false;
        }
        let Some(services) = &manifest.services else {
            return false;
        };
        if key == OUTPUT_SHARE {
            return self.permissions.contains(&key)
                && services.share_output
                && !services.tools.is_empty();
        }
        (self.permissions.contains(&key) || self.permissions.contains(&INVOKE_ALL))
            && key.strip_prefix(INVOKE_PREFIX).is_some_and(|name| {
                OPERATIONS.contains_key(name)
                    && services.host_operations.iter().any(|op| op == name)
            })
    }
}
