//! 单个界面入口、授权与操作的绑定。安装预览、当前设备和版本索引共用检查。
//! 子位置由另一插件在渲染时发布，安装不依赖对方存在或启用。
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::{
    identifier, invalid, label, read_unique_value, ui_nodes, Action, Device, Manifest, Result,
};

pub(super) const UI_PREFIX: &str = "ui:";
pub(super) const UI_ALL: &str = "ui:*";
pub(super) const HOST_PREFIX: &str = "host:";
pub(super) const HOST_ALL: &str = "host:*";

/// 位置种类及是否支持按类型匹配和宿主视图取自同一份目录。
#[derive(Deserialize)]
struct Slot {
    kind: String,
    keyed: bool,
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    targets: Vec<String>,
}

static SLOTS: LazyLock<HashMap<String, Slot>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../src/lib/pluginUiSlots.json"))
        .expect("内置插件界面位置目录格式有误")
});

#[derive(Deserialize)]
struct HostOperation {
    target: String,
    #[serde(default)]
    since: Option<String>,
}

static HOST_OPERATIONS: LazyLock<HashMap<String, HostOperation>> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../src/lib/pluginHostOperations.json"
    ))
    .expect("内置插件宿主操作目录格式有误")
});

pub(super) fn known_host_operation(operation: &str) -> bool {
    HOST_OPERATIONS.contains_key(operation)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiContribution {
    pub id: String,
    pub slot: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platforms: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<String>,
    #[serde(
        default,
        deserialize_with = "read_node",
        skip_serializing_if = "Option::is_none"
    )]
    pub inline: Option<Value>,
    #[serde(
        default,
        deserialize_with = "read_node",
        skip_serializing_if = "Option::is_none"
    )]
    pub view: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web: Option<UiWebPage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiWebPage {
    pub html: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub css: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
}

fn read_node<'de, D: Deserializer<'de>>(de: D) -> std::result::Result<Option<Value>, D::Error> {
    read_unique_value(de).map(Some)
}

// serde 默认接受结构体的位置数组和可选字段的 null。插件清单只接受命名字段。
pub(super) fn named_fields(json: &Value) -> bool {
    fn object(value: &Value) -> bool {
        value
            .as_object()
            .is_some_and(|fields| fields.values().all(|v| !v.is_null()))
    }
    json.as_array().is_some_and(|entries| {
        entries
            .iter()
            .all(|entry| object(entry) && entry.get("web").is_none_or(object))
    })
}

/// 插件发布的子位置和插件工具的稳定名称均为「plugin:插件标识:局部标识」。
fn plugin_key(name: &str) -> Option<(&str, &str)> {
    name.strip_prefix("plugin:")
        .and_then(|key| key.split_once(':'))
        .filter(|(owner, local)| identifier(owner) && identifier(local))
}

fn shortcut_valid(shortcut: &str) -> bool {
    let mut rest = shortcut;
    let mut modified = false;
    for prefix in ["Mod+", "Alt+", "Shift+"] {
        if let Some(tail) = rest.strip_prefix(prefix) {
            modified |= prefix != "Shift+";
            rest = tail;
        }
    }
    modified
        && rest.len() == 1
        && (rest.as_bytes()[0].is_ascii_uppercase() || rest.as_bytes()[0].is_ascii_digit())
}

impl UiContribution {
    pub fn permission(&self) -> String {
        format!("{UI_PREFIX}{}", self.id)
    }

    /// Agent 将稳定的工具引用映射成它向模型公布的工具名称。
    pub(crate) fn plugin_tool_key(&self) -> Option<(&str, &str)> {
        if matches!(self.slot.as_str(), "agent.tool.after" | "agent.tool.body") {
            plugin_key(self.key.as_deref()?)
        } else {
            None
        }
    }

    /// 包级平台先由 Manifest 检查。入口可进一步限制在哪些平台可见。
    pub fn supports(&self, platform: &str) -> bool {
        self.platforms
            .as_ref()
            .is_none_or(|list| list.iter().any(|p| p == platform))
    }

    pub fn allows_action(&self, action: &str) -> bool {
        self.inline
            .iter()
            .chain(&self.view)
            .any(|node| ui_nodes::has_action(node, action))
            || self
                .web
                .as_ref()
                .is_some_and(|web| web.actions.iter().any(|id| id == action))
    }

    /// 自定义页面的脚本、普通按钮及子位置均不能自行发出宿主操作。
    fn host_operations(&self) -> impl Iterator<Item = &str> {
        self.inline
            .iter()
            .chain(&self.view)
            .flat_map(ui_nodes::host_operations)
    }

    /// 同名按钮可能在不同入口重复出现。子位置不继承发布者的对话、终端或文件。
    fn available_host_operations(&self) -> impl Iterator<Item = &str> {
        let slot = SLOTS.get(&self.slot);
        self.host_operations().filter(move |operation| {
            HOST_OPERATIONS.get(*operation).is_some_and(|spec| {
                spec.target == "local" || slot.is_some_and(|s| s.targets.contains(&spec.target))
            })
        })
    }

    pub(in crate::plugins) fn granted_host_operations<'a>(
        &'a self,
        grants: &'a [String],
    ) -> impl Iterator<Item = &'a str> {
        let mut seen = HashSet::new();
        self.available_host_operations().filter(move |operation| {
            seen.insert(*operation)
                && grants
                    .iter()
                    .any(|key| key.strip_prefix(HOST_PREFIX) == Some(*operation))
        })
    }

    fn check(&self, manifest: &Manifest) -> Result<()> {
        if !identifier(&self.id) || !label(&self.label) {
            return Err(invalid("请检查界面入口的标识和名称"));
        }
        if let Some(platforms) = &self.platforms {
            let mut seen = HashSet::new();
            if platforms.is_empty()
                || platforms
                    .iter()
                    .any(|p| !manifest.platforms.contains(p) || !seen.insert(p))
            {
                return Err(invalid("界面入口须指定插件已支持的平台，不能重复或留空"));
            }
        }
        let (kind, keyed) = match SLOTS.get(&self.slot) {
            Some(slot) => (slot.kind.as_str(), slot.keyed),
            None if plugin_key(&self.slot).is_some() => ("list", false),
            None => {
                return Err(invalid(
                    "请使用已支持的界面位置或 plugin:插件标识:子位置标识",
                ))
            }
        };
        let mode = self.mode.as_deref().unwrap_or("add");
        if self.slot == "app.workspace.tab" && self.presentation.is_some() {
            return Err(invalid("工作区标签使用固定展示方式，请省略 presentation"));
        }
        if !matches!(
            (kind, mode),
            ("entry" | "list", "add") | ("label" | "content", "wrap" | "replace")
        ) {
            return Err(invalid("此界面位置不支持指定的添加、包裹或替换方式"));
        }
        if let Some(key) = &self.key {
            if !keyed || !label(key) || !self.valid_key(key) {
                return Err(invalid(
                    "此界面位置不支持指定的消息角色、工具名称或文件类型",
                ));
            }
        }
        if self.view.is_some() && self.web.is_some() {
            return Err(invalid("同一界面入口的 view 和 web 只能选择一种"));
        }
        if (self.shortcut.is_some() || self.presentation.is_some())
            && self.view.is_none()
            && self.web.is_none()
        {
            return Err(invalid(
                "只有提供独立页面的入口可以使用快捷键或指定打开方式",
            ));
        }
        if self.shortcut.is_some() && !self.slot.starts_with("app.") {
            return Err(invalid(
                "快捷键需要使用 app.* 全局入口，不能跳过文件或对话的上下文",
            ));
        }
        if self
            .shortcut
            .as_deref()
            .is_some_and(|key| !shortcut_valid(key))
        {
            return Err(invalid(
                "快捷键请按 Mod、Alt、Shift 顺序组合大写字母或数字，至少使用 Mod 或 Alt",
            ));
        }
        if self
            .presentation
            .as_deref()
            .is_some_and(|mode| !matches!(mode, "dialog" | "panel" | "page" | "float"))
        {
            return Err(invalid(
                "请检查界面打开方式，支持 dialog、panel、page 或 float",
            ));
        }
        if let Some(web) = &self.web {
            web.check(&manifest.actions)?;
        }
        ui_nodes::check_nodes(self, kind, &manifest.actions)
    }

    fn valid_key(&self, key: &str) -> bool {
        if key.starts_with("plugin:") {
            return self.plugin_tool_key().is_some();
        }
        match self.slot.as_str() {
            "agent.message.after" | "agent.message.body" => matches!(key, "assistant" | "user"),
            "files.menu" | "files.preview" => {
                !key.contains(['.', '/', '\\']) && key.to_lowercase() == key
            }
            _ => true,
        }
    }
}

impl UiWebPage {
    fn check(&self, actions: &[Action]) -> Result<()> {
        if self.html.trim().is_empty() && self.script.as_ref().is_none_or(|s| s.trim().is_empty()) {
            return Err(invalid("自定义页面需要 HTML 内容或渲染脚本"));
        }
        let mut seen = HashSet::new();
        if self
            .actions
            .iter()
            .any(|id| !seen.insert(id) || !actions.iter().any(|a| &a.id == id))
        {
            return Err(invalid(
                "自定义页面仅可使用本插件已声明的手动操作，不能重复",
            ));
        }
        Ok(())
    }
}

impl Manifest {
    pub(super) fn needs_ui_26(&self) -> bool {
        self.ui.iter().any(|entry| {
            SLOTS
                .get(&entry.slot)
                .is_some_and(|s| s.since.as_deref() == Some("2.6"))
                || entry.host_operations().any(|op| {
                    HOST_OPERATIONS
                        .get(op)
                        .is_some_and(|s| s.since.as_deref() == Some("2.6"))
                })
        })
    }

    pub(super) fn has_host_operations(&self) -> bool {
        self.ui
            .iter()
            .any(|entry| entry.host_operations().next().is_some())
    }

    pub(super) fn supports_host_operation(&self, operation: &str, device: Device<'_>) -> bool {
        self.ui.iter().any(|entry| {
            device.supports_ui_entry(entry)
                && entry.available_host_operations().any(|op| op == operation)
        })
    }

    pub(super) fn check_ui(&self) -> Result<()> {
        // 旧清单可能预留未知的可选权限。没有界面声明，授权时仍不支持这些权限。
        if self.ui.is_empty() {
            return Ok(());
        }
        let permissions = self
            .permissions
            .required
            .iter()
            .chain(&self.permissions.optional);
        let mut declared: HashSet<_> = permissions
            .clone()
            .filter_map(|key| key.strip_prefix(UI_PREFIX))
            .collect();
        let mut operations = HashSet::new();
        for entry in &self.ui {
            if !declared.remove(entry.id.as_str()) {
                return Err(invalid("每个界面入口须有唯一标识和对应的 ui:<id> 权限"));
            }
            entry.check(self)?;
            operations.extend(entry.host_operations());
        }
        if !declared.is_empty() {
            return Err(invalid("插件声明的 ui:<id> 权限缺少对应的界面入口"));
        }
        // 多个按钮可复用同一权限。无宿主按钮的旧 WASM 插件仍可保留未知的
        // 可选权限，设备在 supports_host_operation 中拒绝授予这些预留项。
        if self.is_ui_only() || !operations.is_empty() {
            let grants: HashSet<_> = permissions
                .filter_map(|key| key.strip_prefix(HOST_PREFIX))
                .collect();
            if grants != operations {
                return Err(invalid(
                    "宿主按钮的 operation 与 host:<operation> 权限须逐项对应",
                ));
            }
        }
        Ok(())
    }
}
