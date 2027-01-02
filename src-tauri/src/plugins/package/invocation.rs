//! 模块主动请求与界面按钮使用独立授权。允许在旧版清单中预留未知可选权限，
//! 但只有清单同时声明操作时才可选，安装记录里的旧开关无法自动扩大能力。
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use semver::Version;
use serde::Deserialize;

use super::{
    identifier, invalid, Device, HookEvent, Manifest, Result, ServiceRoute, Services,
    ENGINE_TOOL_RESULTS,
};

pub(super) const INVOKE_PREFIX: &str = "invoke:";
pub(super) const INVOKE_ALL: &str = "invoke:*";
pub(in crate::plugins) const OUTPUT_SHARE: &str = "output.share";
const CALL_PREFIX: &str = "invoke:tool.";

#[derive(Deserialize)]
struct Query {
    chain: bool,
}

// 授权、审批、安装和能力查询共用唯一清单。真正执行时还会按本轮注册表收窄。
static QUERIES: LazyLock<std::collections::BTreeMap<String, Query>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../src/lib/pluginCallTools.json"))
        .expect("plugin query tools")
});

pub(in crate::plugins) fn query_tools(chain: bool) -> Vec<&'static str> {
    QUERIES
        .iter()
        .filter(|(_, query)| !chain || query.chain)
        .map(|(name, _)| name.as_str())
        .collect()
}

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

pub(super) fn operation_needs_216(name: &str) -> bool {
    matches!(
        name,
        "objects.current" | "objects.list" | "objects.open" | "objects.create" | "task.context"
    )
}

pub(in crate::plugins) fn conversation_operation(name: &str) -> bool {
    OPERATIONS
        .get(name)
        .is_some_and(|op| op.target == "conversation")
}

impl Services {
    pub(super) fn needs_211(&self) -> bool {
        !self.call_tools.is_empty()
            || !self.chain_tools.is_empty()
            || self.hooks.iter().any(|h| h.event == HookEvent::ToolChain)
            || !self.stores.is_empty()
            || !self.store_imports.is_empty()
    }

    pub(in crate::plugins) fn caller(&self, op: u32) -> bool {
        self.tools.iter().any(|t| t.op == op)
            || self
                .providers
                .iter()
                .any(|p| p.op == op && p.kind.replaced_tool().is_some())
    }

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

fn distinct_tool_names(tools: &[String]) -> bool {
    let mut names = HashSet::new();
    tools
        .iter()
        .all(|name| tool_name(name) && names.insert(name))
}

impl Manifest {
    fn check_call_tools(&self, services: &Services) -> Result<()> {
        let mut names = HashSet::new();
        let has_chain = services
            .hooks
            .iter()
            .any(|h| h.event == HookEvent::ToolChain);
        if has_chain == services.chain_tools.is_empty()
            || services.chain_tools.iter().any(|name| {
                !QUERIES.get(name).is_some_and(|query| query.chain) || !names.insert(name)
            })
        {
            return Err(invalid(
                "按序处理工具须同时声明 toolChain 和不重复的可处理查询 chainTools",
            ));
        }
        if services.call_tools.is_empty() {
            return Ok(());
        }
        if services.tools.is_empty()
            && services.catalog.is_none()
            && !services
                .providers
                .iter()
                .any(|p| p.kind.replaced_tool().is_some())
        {
            return Err(invalid("只有对话工具和替换内置查询的提供方能发起工具调用"));
        }
        names.clear();
        let keys = self
            .permissions
            .required
            .iter()
            .chain(&self.permissions.optional);
        for name in &services.call_tools {
            let other_plugin = name
                .strip_prefix("plugin:")
                .and_then(|spec| spec.split_once(':'))
                .is_some_and(|(plugin, tool)| {
                    plugin != self.id && identifier(plugin) && identifier(tool)
                });
            if !(other_plugin || QUERIES.contains_key(name))
                || !names.insert(name)
                || !keys
                    .clone()
                    .any(|key| key.strip_prefix(CALL_PREFIX) == Some(name.as_str()))
            {
                return Err(invalid("请逐项声明 callTools 和对应的 invoke:tool.<名称> 权限，不能调用自身或使用通配符"));
            }
        }
        Ok(())
    }

    pub(super) fn check_invocations(&self) -> Result<()> {
        let Some(services) = &self.services else {
            return Ok(());
        };
        self.check_call_tools(services)?;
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
        if (services.independent_engine || !services.engine_tools.is_empty())
            && self.engine_hook().is_none()
        {
            return Err(invalid(
                "independentEngine 和 engineTools 仅可由声明了 agentEngine 的插件使用",
            ));
        }
        if !services.engine_tools.is_empty()
            && (!permissions.clone().any(|key| key == ENGINE_TOOL_RESULTS)
                || !distinct_tool_names(&services.engine_tools))
        {
            return Err(invalid(
                "engineTools 须逐项指定不同的工具并声明 engine.toolResults 权限，不能使用通配符",
            ));
        }
        if services
            .hooks
            .iter()
            .any(|hook| hook.event == HookEvent::ToolOutput)
            == services.output_tools.is_empty()
            || !distinct_tool_names(&services.output_tools)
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
        let Ok(version) = Version::parse(self.api) else {
            return false;
        };
        if version < Version::new(2, 8, 0) {
            return false;
        }
        let Some(services) = &manifest.services else {
            return false;
        };
        if let Some(name) = key.strip_prefix(CALL_PREFIX) {
            return version >= Version::new(2, 11, 0)
                && (self.permissions.contains(&key) || self.permissions.contains(&INVOKE_ALL))
                && services.call_tools.iter().any(|item| item == name);
        }
        if key == OUTPUT_SHARE {
            return self.permissions.contains(&key)
                && services.share_output
                && !services.tools.is_empty();
        }
        (self.permissions.contains(&key) || self.permissions.contains(&INVOKE_ALL))
            && key.strip_prefix(INVOKE_PREFIX).is_some_and(|name| {
                OPERATIONS.contains_key(name)
                    && (!operation_needs_216(name) || version >= Version::new(2, 16, 0))
                    && services.host_operations.iter().any(|op| op == name)
            })
    }
}
