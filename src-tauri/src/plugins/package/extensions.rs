//! 扩展入口、权限与操作编号由清单一一绑定，校验后才可被宿主发现。
use std::collections::HashSet;

use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    has_visible_text, identifier, invalid, label, parameters, safe_text, Device, Manifest,
    Permissions, Result, Services, ENGINE_TOOL_RESULTS,
};

pub const FILES_READ: &str = "files.read";
pub const FILES_WRITE: &str = "files.write";
pub const MEMORY_MANAGE: &str = "memory.manage";
pub const MEMORY_REFLECT: &str = "memory.reflect";
pub const MEMORY_EXTERNAL: &str = "memory.external";
pub const ENGINE_USER_TEXT: &str = "engine.userText";
pub const ENGINE_REPLY_TEXT: &str = "engine.replyText";
pub(super) const TOOL_ALL: &str = "tool:*";
pub(super) const PROVIDER_ALL: &str = "provider:*";
pub(super) const HOOK_ALL: &str = "hook:*";

pub(super) fn memory_permission(key: &str) -> bool {
    matches!(key, MEMORY_MANAGE | MEMORY_REFLECT | MEMORY_EXTERNAL)
}

pub(super) fn engine_read_permission(key: &str) -> bool {
    matches!(
        key,
        ENGINE_USER_TEXT | ENGINE_REPLY_TEXT | ENGINE_TOOL_RESULTS
    )
}

/// 通配符仅用于描述宿主能力。清单和实际授权都必须点名具体入口。
pub(super) fn permission_group(key: &str) -> Option<&'static str> {
    match key {
        FILES_READ => Some(FILES_READ),
        FILES_WRITE => Some(FILES_WRITE),
        _ if key.starts_with("tool:") => Some(TOOL_ALL),
        _ if key.starts_with("provider:") => Some(PROVIDER_ALL),
        _ if key.starts_with("hook:") => Some(HOOK_ALL),
        _ => None,
    }
}

macro_rules! extension_keys {
    ($name:ident { $($variant:ident => $key:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $key)] $variant,)+
        }

        impl $name {
            pub const ALL: [Self; [$($key),+].len()] = [$(Self::$variant,)+];

            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $key,)+ }
            }
        }
    }
}

extension_keys!(ProviderKind {
    Memory => "memory",
    WebSearch => "webSearch",
    WebFetch => "webFetch",
    ImageGeneration => "imageGeneration",
    ConversationTitle => "conversationTitle",
    HistorySummary => "historySummary",
    HistorySearch => "historySearch",
    FilePreview => "filePreview",
    FileEdit => "fileEdit",
    FileTransfer => "fileTransfer",
    ModelRouting => "modelRouting",
    Notification => "notification",
    TaskPolicy => "taskPolicy",
    ToolSearchFiles => "tool.search_files",
    ToolReadFile => "tool.read_file",
    ToolListDirectory => "tool.list_directory",
    ToolSystemInfo => "tool.system_info",
    ToolConnectionInfo => "tool.connection_info",
});

impl ProviderKind {
    /// 只在宿主已注册该工具时使用。禁止将插件自定义名称解释成新目标。
    pub const TOOL_REPLACEMENTS: &'static [Self] = &[
        Self::ToolSearchFiles,
        Self::ToolReadFile,
        Self::ToolListDirectory,
        Self::ToolSystemInfo,
        Self::ToolConnectionInfo,
    ];

    pub fn replaced_tool(self) -> Option<&'static str> {
        self.as_str().strip_prefix("tool.")
    }

    pub(in crate::plugins) fn needs_27(self) -> bool {
        !matches!(
            self,
            Self::Memory | Self::WebSearch | Self::WebFetch | Self::ImageGeneration
        )
    }
}

extension_keys!(HookEvent {
    UserMessage => "userMessage",
    BeforeModel => "beforeModel",
    BeforeTool => "beforeTool",
    AfterTool => "afterTool",
    TaskFinished => "taskFinished",
    ConversationEnd => "conversationEnd",
    AgentMode => "agentMode",
    AgentContext => "agentContext",
    Workflow => "workflow",
    PromptSections => "promptSections",
    HistoryText => "historyText",
    RequestTransform => "requestTransform",
    ReplyTransform => "replyTransform",
    ToolPlan => "toolPlan",
    ToolResult => "toolResult",
    AgentDriver => "agentDriver",
    ModelRequest => "modelRequest",
    ReplyStream => "replyStream",
    ToolPolicy => "toolPolicy",
    ToolOutput => "toolOutput",
    AgentTeam => "agentTeam",
    AgentEngine => "agentEngine",
    HistoryView => "historyView",
    ContextAssembly => "contextAssembly",
    ToolRegistry => "toolRegistry",
    ToolChain => "toolChain",
});

impl HookEvent {
    pub(super) fn needs_29(self) -> bool {
        matches!(
            self,
            Self::AgentEngine | Self::HistoryView | Self::ContextAssembly | Self::ToolRegistry
        )
    }

    pub(super) fn needs_28(self) -> bool {
        matches!(
            self,
            Self::ModelRequest
                | Self::ReplyStream
                | Self::ToolPolicy
                | Self::ToolOutput
                | Self::AgentTeam
        )
    }

    pub(super) fn needs_27(self) -> bool {
        self != Self::ToolChain
            && !self.needs_29()
            && !self.needs_28()
            && !matches!(
                self,
                Self::UserMessage
                    | Self::BeforeModel
                    | Self::BeforeTool
                    | Self::AfterTool
                    | Self::TaskFinished
                    | Self::ConversationEnd
                    | Self::AgentMode
                    | Self::AgentContext
                    | Self::Workflow
            )
    }

    /// 影响模型行为的扩展必须由用户明确选入本轮对话组合。
    pub(crate) fn profile_only(self) -> bool {
        self == Self::ToolChain
            || self.needs_29()
            || self.needs_28()
            || self.needs_27()
            || matches!(self, Self::AgentMode | Self::AgentContext | Self::Workflow)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginTool {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(deserialize_with = "parameters::read")]
    pub parameters: Value,
    pub op: u32,
}

impl PluginTool {
    pub fn permission(&self) -> String {
        format!("tool:{}", self.id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServiceProvider {
    pub kind: ProviderKind,
    pub op: u32,
}

impl ServiceProvider {
    pub fn permission(&self) -> String {
        format!("provider:{}", self.kind.as_str())
    }
}

impl Manifest {
    pub(super) fn engine_hook(&self) -> Option<&HookSpec> {
        self.services
            .as_ref()?
            .hooks
            .iter()
            .find(|hook| hook.event == HookEvent::AgentEngine)
    }

    pub(super) fn check_engine_read_grants(&self, keys: &[String]) -> Result<()> {
        if keys.iter().any(|key| engine_read_permission(key))
            && !self
                .engine_hook()
                .is_some_and(|hook| keys.contains(&hook.permission()))
        {
            return Err(super::PluginError::Denied(
                "允许任务引擎读取正文或工具结果时，还须授权该插件接管任务流程".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn memory_provider(&self) -> Option<&ServiceProvider> {
        self.services
            .as_ref()?
            .providers
            .iter()
            .find(|p| p.kind == ProviderKind::Memory)
    }

    /// 2.3 可预留未知可选权限；升级后不补授。用户主动授权时仍需同时选中记忆服务。
    pub(super) fn check_memory_permissions(
        &self,
        api: &VersionReq,
        target: Device<'_>,
    ) -> Result<()> {
        let required = &self.permissions.required;
        if required.iter().any(|p| memory_permission(p))
            && !self
                .memory_provider()
                .is_some_and(|p| required.contains(&p.permission()))
        {
            return Err(invalid(
                "必需的记忆扩展权限须同时声明必需的 provider:memory 权限",
            ));
        }
        if self
            .permissions
            .optional
            .iter()
            .any(|p| memory_permission(p))
            && self.memory_provider().is_none()
            && target.has_memory_extensions_api()
            && !api.matches(&Version::new(2, 4, u64::MAX))
        {
            return Err(invalid("仅长期记忆服务可以申请记忆扩展权限"));
        }
        Ok(())
    }
}

impl Device<'_> {
    pub(super) fn supports_engine_read(self, key: &str, manifest: &Manifest) -> bool {
        let minor = if key == ENGINE_TOOL_RESULTS {
            if manifest
                .services
                .as_ref()
                .is_none_or(|s| s.engine_tools.is_empty())
            {
                return false;
            }
            16
        } else {
            9
        };
        self.permissions.contains(&key)
            && Version::parse(self.api).is_ok_and(|version| version >= Version::new(2, minor, 0))
            && manifest.engine_hook().is_some_and(|hook| {
                self.permissions.contains(&HOOK_ALL)
                    || self.permissions.contains(&hook.permission().as_str())
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HookSpec {
    pub event: HookEvent,
    pub op: u32,
}

impl HookSpec {
    pub fn permission(&self) -> String {
        format!("hook:{}", self.event.as_str())
    }
}

impl Services {
    const EXTENSION_FIELDS: [(&str, Option<&str>); 3] = [
        ("tools", None),
        ("providers", Some("kind")),
        ("hooks", Some("event")),
    ];

    pub(in crate::plugins) fn has_extensions(&self) -> bool {
        self.has_extension_entry() || !self.requires.is_empty() || !self.publishes.is_empty()
    }

    /// 额度、自动化与长任务可单独运行，不参与对话组合或 Agent 启动快照。
    pub(super) fn has_service_entry(&self) -> bool {
        self.has_extension_entry()
            || !self.importers.is_empty()
            || !self.automations.is_empty()
            || !self.jobs.is_empty()
            || self.quota_op.is_some()
    }

    /// 消费能力和发布事件只能从已有入口发起，单独声明不能让空包变成可运行包。
    fn has_extension_entry(&self) -> bool {
        !(self.tools.is_empty()
            && self.providers.is_empty()
            && self.hooks.is_empty()
            && self.provides.is_empty()
            && self.subscribes.is_empty())
    }

    pub(super) fn extension_fields_named(json: &Value) -> bool {
        Self::EXTENSION_FIELDS.into_iter().all(|(key, tag)| {
            json.get(key).is_none_or(|v| {
                v.as_array().is_some_and(|items| {
                    items.iter().all(|entry| {
                        entry.is_object() && tag.is_none_or(|name| entry[name].is_string())
                    })
                })
            })
        })
    }

    /// 三类列表若都没有实际内容，转成索引清单时显式空数组也会被省略。
    pub(super) fn only_empty_extension_fields(json: &Value) -> bool {
        let mut fields = Self::EXTENSION_FIELDS
            .into_iter()
            .filter_map(|(key, _)| json.get(key))
            .peekable();
        fields.peek().is_some() && fields.all(|v| v.as_array().is_some_and(Vec::is_empty))
    }

    pub(super) fn check_extensions(
        &self,
        permissions: &Permissions,
        ops: &mut HashSet<u32>,
    ) -> Result<()> {
        for t in &self.tools {
            if !identifier(&t.id)
                || !label(&t.name)
                || !safe_text(&t.description, true)
                || !has_visible_text(&t.description)
            {
                return Err(invalid("请检查插件工具的标识、名称和说明"));
            }
            parameters::check(&t.parameters)?;
        }

        let mut declared: HashSet<&str> = permissions
            .required
            .iter()
            .chain(&permissions.optional)
            .map(String::as_str)
            .filter(|key| permission_group(key).is_some())
            .collect();
        let entries = self
            .tools
            .iter()
            .map(|t| (t.op, t.permission()))
            .chain(self.providers.iter().map(|p| (p.op, p.permission())))
            .chain(self.hooks.iter().map(|h| (h.op, h.permission())));
        for (op, key) in entries {
            if op == 0 || !ops.insert(op) {
                return Err(invalid("扩展操作编号不能为零或与包内其他操作重复"));
            }
            if !declared.remove(key.as_str()) {
                return Err(invalid(
                    "每个工具、服务提供方和钩子都须有唯一声明和对应的权限",
                ));
            }
        }
        if self.has_contracts() {
            self.check_contracts(permissions, ops)?;
        }
        if self.has_contracts()
            || !self.tools.is_empty()
            || self
                .providers
                .iter()
                .any(|p| p.kind == ProviderKind::ImageGeneration)
        {
            declared.remove(FILES_READ);
            declared.remove(FILES_WRITE);
        }
        if !declared.is_empty() {
            return Err(invalid(
                "扩展权限缺少对应入口，工具、生图服务和插件互调才可申请文件权限",
            ));
        }
        Ok(())
    }
}
