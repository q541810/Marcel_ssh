//! 单个界面入口、授权与操作的绑定。安装预览、当前设备和版本索引共用检查。
//! 子位置由另一插件在渲染时发布，安装不依赖对方存在或启用。
#[path = "components.rs"]
mod components;

pub(super) use components::ComponentTree;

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
pub(super) const STATE_PREFIX: &str = "state:";
pub(super) const STATE_ALL: &str = "state:*";

#[derive(Deserialize)]
struct UiAssets {
    icons: HashMap<String, String>,
    states: HashMap<String, String>,
}

static ASSETS: LazyLock<UiAssets> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../src/lib/pluginUiAssets.json"))
        .expect("内置插件图标和状态目录格式有误")
});

pub(super) fn known_state(signal: &str) -> bool {
    ASSETS.states.contains_key(signal)
}

/// 位置种类及是否支持按类型匹配和宿主视图取自同一份目录。
#[derive(Deserialize)]
struct Slot {
    kind: String,
    keyed: bool,
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    targets: Vec<String>,
    #[serde(default)]
    parts: Vec<String>,
    #[serde(default, rename = "partsSince")]
    parts_since: Option<String>,
    #[serde(default, rename = "paneSlots")]
    pane_slots: Vec<String>,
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

pub(super) fn host_operation_target(operation: &str) -> Option<&'static str> {
    HOST_OPERATIONS
        .get(operation)
        .map(|spec| spec.target.as_str())
}

pub(super) fn known_native_part(slot: &str, id: &str) -> bool {
    SLOTS
        .get(slot)
        .is_some_and(|s| s.parts.iter().any(|part| part == id))
}

pub(super) fn supports_pane(slot: &str, target: &str) -> bool {
    SLOTS
        .get(slot)
        .is_some_and(|s| s.pane_slots.iter().any(|panel| panel == target))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiContribution {
    pub id: String,
    pub slot: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<UiTheme>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(
        default,
        deserialize_with = "read_node",
        skip_serializing_if = "Option::is_none"
    )]
    pub parameters: Option<Value>,
    #[serde(
        default,
        deserialize_with = "read_node",
        skip_serializing_if = "Option::is_none"
    )]
    pub events: Option<Value>,
    #[serde(
        default,
        deserialize_with = "read_node",
        skip_serializing_if = "Option::is_none"
    )]
    pub narrow: Option<Value>,
}

/// 只接收四个颜色锚点，统一由宿主推导界面和终端的色阶。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiTheme {
    bg: String,
    card: String,
    text_heading: String,
    accent: String,
}

impl UiTheme {
    fn check(&self) -> Result<()> {
        fn luminance(hex: &str) -> Result<f64> {
            if hex.len() != 7
                || !hex.starts_with('#')
                || !hex[1..].bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(invalid("应用配色只接受 #RRGGBB 格式的颜色"));
            }
            let channel = |i: usize| {
                let v = f64::from(u8::from_str_radix(&hex[i..i + 2], 16).unwrap()) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            Ok(0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5))
        }
        let bg = luminance(&self.bg)?;
        let card = luminance(&self.card)?;
        let text = luminance(&self.text_heading)?;
        luminance(&self.accent)?;
        // 文字须在两种底色的同一侧，避免中间插值后的画布与文字同色、无法操作恢复。
        if (text < bg) != (text < card)
            || [bg, card]
                .iter()
                .any(|&v| (v.max(text) + 0.05) / (v.min(text) + 0.05) < 4.5)
        {
            return Err(invalid(
                "标题色须同时比外框和卡片更亮或更暗，与两者的对比度都须达到 4.5:1",
            ));
        }
        Ok(())
    }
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
        entries.iter().all(|entry| {
            object(entry)
                && entry.get("web").is_none_or(object)
                && entry.get("theme").is_none_or(object)
        })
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

    pub(in crate::plugins) fn uses_shared_state(&self) -> bool {
        self.inline
            .iter()
            .chain(&self.view)
            .any(|root| ui_nodes::shared_nodes(root).next().is_some())
    }

    pub(in crate::plugins) fn store_keys(&self) -> impl Iterator<Item = &str> {
        let mut seen = HashSet::new();
        self.inline
            .iter()
            .chain(&self.view)
            .flat_map(ui_nodes::store_keys)
            .filter(move |key| seen.insert(*key))
    }

    fn states(&self) -> impl Iterator<Item = &str> {
        self.inline
            .iter()
            .chain(&self.view)
            .flat_map(ui_nodes::states)
    }

    pub(in crate::plugins) fn granted_states<'a>(
        &'a self,
        grants: &'a [String],
    ) -> impl Iterator<Item = &'a str> {
        let mut seen = HashSet::new();
        self.states().filter(move |signal| {
            seen.insert(*signal)
                && grants
                    .iter()
                    .any(|key| key.strip_prefix(STATE_PREFIX) == Some(*signal))
        })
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

    /// 旧目录可复用包内宿主按钮。实时目录可装配组件，但不能引入宿主按钮或代码。
    /// 组件自身、narrow 和局部替换的隔离继续由 ComponentTree 统一校验。
    pub(super) fn check_catalog_ui(&self, live: bool) -> Result<()> {
        if self.web.as_ref().is_some_and(|web| web.script.is_some()) {
            return Err(invalid("界面脚本须随安装包提供，不能动态注册"));
        }
        if !live && self.uses_components() {
            return Err(invalid("界面组件和引用须随安装包提供，不能动态注册"));
        }
        if live && self.host_operations().next().is_some() {
            return Err(invalid("实时目录不能动态注册宿主操作按钮"));
        }
        if self.uses_shared_state() {
            return Err(invalid("共享选项须随安装包提供，不能动态注册"));
        }
        if self.store_keys().next().is_some() {
            return Err(invalid("结构化状态控件须随安装包提供，不能动态注册"));
        }
        Ok(())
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
        if self.is_component() {
            return self.check_component(manifest);
        }
        if self.version.is_some()
            || self.parameters.is_some()
            || self.events.is_some()
            || self.narrow.is_some()
        {
            return Err(invalid(
                "只有 ui.component 可声明组件版本、参数、事件和窄屏布局",
            ));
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
        if self
            .icon
            .as_ref()
            .is_some_and(|name| !ASSETS.icons.contains_key(name))
        {
            return Err(invalid("界面图标须使用应用支持的内置图标名"));
        }
        if kind == "theme" {
            if self.inline.is_some()
                || self.view.is_some()
                || self.web.is_some()
                || self.presentation.is_some()
                || self.shortcut.is_some()
                || self.key.is_some()
                || mode != "add"
            {
                return Err(invalid(
                    "应用配色入口只提供主题，不能声明页面、替换或快捷键",
                ));
            }
            return self
                .theme
                .as_ref()
                .ok_or_else(|| invalid("请声明 theme 配色"))?
                .check();
        }
        if self.theme.is_some() {
            return Err(invalid("只有 app.theme 入口能提供 theme 配色"));
        }
        if matches!(
            self.slot.as_str(),
            "app.workspace.tab" | "app.panel.right" | "app.panel.bottom" | "settings.category"
        ) && self.presentation.is_some()
        {
            return Err(invalid(
                "工作区标签、面板和设置分类使用固定展示方式，请省略 presentation",
            ));
        }
        if !matches!(
            (kind, mode),
            ("entry" | "list", "add") | ("label" | "content", "wrap" | "replace")
        ) {
            return Err(invalid("此界面位置不支持指定的添加、包裹或替换方式"));
        }
        if self.slot == "agent.card" {
            if !self.key.as_deref().is_some_and(identifier) {
                return Err(invalid("会话卡片须以 key 声明本插件的卡片类型"));
            }
            if manifest
                .services
                .as_ref()
                .is_none_or(|s| s.tools.is_empty() && s.catalog.is_none())
            {
                return Err(invalid(
                    "会话卡片须由本插件的工具返回，请先声明工具或动态目录",
                ));
            }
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
        ui_nodes::check_nodes(self, kind, manifest)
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

/// 在每个节点均已通过校验后合并声明。用实际默认值比较，避免首个打开的页面决定初值。
fn check_shared_state(entries: &[UiContribution]) -> Result<()> {
    #[derive(PartialEq)]
    enum Choice<'a> {
        Text {
            multiline: bool,
            initial: &'a str,
        },
        Toggle(bool),
        Select {
            options: &'a Value,
            initial: &'a Value,
        },
    }
    let mut choices = HashMap::new();
    let mut displays = HashSet::new();
    for node in entries
        .iter()
        .flat_map(|entry| entry.inline.iter().chain(&entry.view))
        .flat_map(ui_nodes::shared_nodes)
    {
        if node["kind"] == "shared" {
            displays.insert(
                node["key"]
                    .as_str()
                    .filter(|key| identifier(key))
                    .ok_or_else(|| invalid("请在 shared 节点的 key 中填写共享选项标识"))?,
            );
            continue;
        }
        let key = node["shared"]
            .as_str()
            .filter(|key| identifier(key))
            .ok_or_else(|| invalid("请在 shared 中填写共享选项标识"))?;
        let choice = match node["kind"].as_str() {
            Some("input") => {
                let multiline = node["multiline"].as_bool().unwrap_or(false);
                let initial = node["initial"].as_str().unwrap_or("");
                // 单行控件不显示换行，避免实际提交的内容与用户看到的不一致。
                if !multiline && initial.contains(['\r', '\n']) {
                    return Err(invalid("共享单行输入框的初值不能含换行，请改用 multiline"));
                }
                Choice::Text { multiline, initial }
            }
            Some("toggle") => Choice::Toggle(node["initial"].as_bool().unwrap_or(false)),
            Some("select") => Choice::Select {
                options: &node["options"],
                initial: node.get("initial").unwrap_or(&node["options"][0]),
            },
            _ => return Err(invalid("只有输入框、开关和下拉框可以声明共享选项")),
        };
        if choices.get(key).is_some_and(|previous| previous != &choice) {
            return Err(invalid(
                "同名共享选项的控件类型、单行或多行、选项顺序和默认值须一致",
            ));
        }
        choices.insert(key, choice);
    }
    if displays.iter().any(|key| !choices.contains_key(key)) {
        return Err(invalid(
            "shared 节点的 key 须指向本插件声明的共享输入框、开关或下拉框",
        ));
    }
    Ok(())
}

impl Manifest {
    pub(super) fn needs_ui_211(&self) -> bool {
        self.ui
            .iter()
            .any(|entry| entry.store_keys().next().is_some())
    }

    pub(super) fn needs_ui_210(&self) -> bool {
        self.ui.iter().any(UiContribution::uses_shared_state)
    }

    pub(super) fn needs_ui_29(&self) -> bool {
        self.needs_ui_since("2.9")
            || self.ui.iter().any(|entry| {
                let new_parts = SLOTS
                    .get(&entry.slot)
                    .and_then(|s| s.parts_since.as_deref())
                    == Some("2.9");
                entry
                    .inline
                    .iter()
                    .chain(&entry.view)
                    .any(|node| ui_nodes::needs_29(node, new_parts))
            })
    }

    pub(super) fn needs_ui_28(&self) -> bool {
        self.needs_ui_since("2.8")
            || self.ui.iter().any(|entry| {
                entry
                    .inline
                    .iter()
                    .chain(&entry.view)
                    .any(ui_nodes::needs_28)
            })
    }

    fn needs_ui_27_theme_or_state(&self) -> bool {
        self.ui.iter().any(|entry| {
            entry.theme.is_some() || entry.icon.is_some() || entry.states().next().is_some()
        })
    }

    pub(super) fn supports_ui_state(&self, signal: &str, device: Device<'_>) -> bool {
        known_state(signal)
            && self.ui.iter().any(|entry| {
                device.supports_ui_entry(entry) && entry.states().any(|state| state == signal)
            })
    }

    pub(super) fn needs_ui_27(&self) -> bool {
        self.needs_ui_since("2.7") || self.needs_ui_27_theme_or_state()
    }

    pub(super) fn needs_ui_26(&self) -> bool {
        self.needs_ui_since("2.6")
    }

    pub(super) fn needs_ui_since(&self, since: &str) -> bool {
        self.ui.iter().any(|entry| {
            SLOTS
                .get(&entry.slot)
                .is_some_and(|s| s.since.as_deref() == Some(since))
                || entry.host_operations().any(|op| {
                    HOST_OPERATIONS
                        .get(op)
                        .is_some_and(|s| s.since.as_deref() == Some(since))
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
        let mut states = HashSet::new();
        let store_keys: HashSet<_> = self
            .services
            .iter()
            .flat_map(|s| {
                s.stores
                    .iter()
                    .map(|spec| spec.id.as_str())
                    .chain(s.store_imports.iter().map(String::as_str))
            })
            .collect();
        for entry in &self.ui {
            if !declared.remove(entry.id.as_str()) {
                return Err(invalid("每个界面入口须有唯一标识和对应的 ui:<id> 权限"));
            }
            entry.check(self)?;
            if entry.store_keys().any(|key| !store_keys.contains(key)) {
                return Err(invalid(
                    "请先在 services.stores 或 services.storeImports 中声明界面要显示的状态",
                ));
            }
            operations.extend(entry.host_operations());
            states.extend(entry.states());
        }
        if !declared.is_empty() {
            return Err(invalid("插件声明的 ui:<id> 权限缺少对应的界面入口"));
        }
        self.check_components()?;
        check_shared_state(&self.ui)?;
        if self.is_ui_only() || !states.is_empty() {
            let grants: HashSet<_> = permissions
                .clone()
                .filter_map(|key| key.strip_prefix(STATE_PREFIX))
                .collect();
            if grants != states {
                return Err(invalid("状态节点与 state:<signal> 权限须逐项对应"));
            }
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
