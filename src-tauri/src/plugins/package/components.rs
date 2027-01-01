//! 组件是独立授权的静态声明。引用不展开目标树；向下只有显式参数，向上只有
//! 声明过的事件。状态和宿主原文不能经表单回填再进入另一组件或它的脚本。
use std::collections::{HashMap, HashSet};

use semver::{Version, VersionReq};
use serde_json::Value;

use super::{identifier, invalid, ui_nodes, Device, Manifest, Result, UiContribution};
use crate::plugins::package::{parameters, valid_pointer};

impl UiContribution {
    pub(in crate::plugins) fn is_component(&self) -> bool {
        self.slot == "ui.component"
    }

    pub(in crate::plugins) fn uses_components(&self) -> bool {
        self.is_component() || self.component_refs().next().is_some()
    }

    fn roots(&self) -> impl Iterator<Item = &Value> {
        self.inline.iter().chain(&self.view).chain(&self.narrow)
    }

    fn component_refs(&self) -> impl Iterator<Item = &Value> {
        self.roots().flat_map(ui_nodes::component_nodes)
    }

    /// 不按照任意 JSON 键搜索。表格、参数和模板里的同名对象都不能登记依赖。
    pub(in crate::plugins) fn component_imports(&self) -> impl Iterator<Item = (&str, &str)> {
        self.component_refs()
            .filter_map(|node| Some((node["id"].as_str()?, node["version"].as_str()?)))
    }

    pub(in crate::plugins) fn component_dependencies(&self) -> impl Iterator<Item = (&str, bool)> {
        self.component_refs()
            .filter_map(|node| Some((node["id"].as_str()?, node.get("version").is_some())))
    }

    pub(in crate::plugins) fn component_share_permission(&self) -> String {
        format!("component.share:{}", self.id)
    }

    fn declares_event(&self, name: &str) -> bool {
        self.events
            .as_ref()
            .and_then(|events| events.get(name))
            .is_some()
    }

    pub(super) fn check_component(&self, manifest: &Manifest) -> Result<()> {
        if self.inline.is_some()
            || self.mode.is_some()
            || self.icon.is_some()
            || self.theme.is_some()
            || self.order.is_some()
            || self.key.is_some()
            || self.shortcut.is_some()
            || self.presentation.is_some()
            || self.view.is_some() == self.web.is_some()
            || self.narrow.is_some() && self.view.is_none()
        {
            return Err(invalid(
                "组件须提供 view 或 web 之一，只有 view 能另配 narrow，组件不能作为普通页面入口",
            ));
        }
        if self
            .version
            .as_deref()
            .is_none_or(|v| Version::parse(v).is_err())
        {
            return Err(invalid("组件须用 version 声明完整语义版本号"));
        }
        if let Some(schema) = &self.parameters {
            parameters::check(schema)?;
        }
        if let Some(events) = &self.events {
            for (event, schema) in events
                .as_object()
                .ok_or_else(|| invalid("组件 events 须为对象"))?
            {
                if !identifier(event) {
                    return Err(invalid("请检查组件事件标识"));
                }
                parameters::check(schema)?;
            }
        }
        if let Some(web) = &self.web {
            web.check(&[])?;
        }
        ui_nodes::check_nodes(self, "component", manifest)
    }
}

impl Manifest {
    pub(in crate::plugins) fn needs_ui_212(&self) -> bool {
        self.ui.iter().any(UiContribution::uses_components)
    }

    pub(super) fn check_components(&self) -> Result<()> {
        // 无组件的旧后端包允许预留未知可选权限，但不能据此获准使用或分享组件。
        if !self.is_ui_only() && !self.needs_ui_212() {
            return Ok(());
        }
        let definitions: HashMap<_, _> = self
            .ui
            .iter()
            .filter(|entry| entry.is_component())
            .map(|entry| (entry.id.as_str(), entry))
            .collect();
        let mut imports = HashMap::new();
        let mut parents: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut counts: HashMap<_, usize> = definitions.keys().map(|&id| (id, 0)).collect();
        for entry in &self.ui {
            for node in entry.component_refs() {
                let id = node["id"]
                    .as_str()
                    .ok_or_else(|| invalid("请检查组件标识"))?;
                if let Some(version) = node["version"].as_str() {
                    let range = VersionReq::parse(version)
                        .map_err(|_| invalid("导入组件的版本范围无效"))?;
                    if imports.get(id).is_some_and(|prior| *prior != range) {
                        return Err(invalid("同一插件导入同名组件时须使用相同的版本范围"));
                    }
                    imports.insert(id, range);
                    continue;
                }
                let target = definitions
                    .get(id)
                    .ok_or_else(|| invalid("不带版本的组件引用须指向本包的 ui.component"))?;
                if node["on"]
                    .as_object()
                    .is_some_and(|events| events.keys().any(|event| !target.declares_event(event)))
                {
                    return Err(invalid("on 只能绑定本包组件已声明的事件"));
                }
                if let Some(count) = counts.get_mut(entry.id.as_str()) {
                    *count += 1;
                    parents.entry(id).or_default().push(&entry.id);
                }
            }
        }
        for key in self
            .permissions
            .required
            .iter()
            .chain(&self.permissions.optional)
        {
            if let Some(id) = key.strip_prefix("component.use:") {
                if imports.remove(id).is_none() {
                    return Err(invalid("component.use 权限须对应带版本的外部组件引用"));
                }
            } else if let Some(id) = key.strip_prefix("component.share:") {
                if !definitions.contains_key(id) {
                    return Err(invalid("component.share 权限须对应本插件的组件定义"));
                }
            }
        }
        if !imports.is_empty() {
            return Err(invalid(
                "引用其他插件的组件须声明对应的 component.use:<id> 权限",
            ));
        }
        // 独立处理每个定义，避免多个调用方重复展开同一子树。替代布局也不能递归。
        let mut leaves: Vec<_> = counts
            .iter()
            .filter_map(|(&id, &n)| (n == 0).then_some(id))
            .collect();
        while let Some(id) = leaves.pop() {
            counts.remove(id);
            for parent in parents.remove(id).into_iter().flatten() {
                if let Some(count) = counts.get_mut(parent) {
                    *count -= 1;
                    if *count == 0 {
                        leaves.push(parent);
                    }
                }
            }
        }
        if !counts.is_empty() {
            return Err(invalid("同一插件的组件不能循环引用"));
        }
        Ok(())
    }
}

impl Device<'_> {
    pub(in crate::plugins::package) fn supports_component(
        self,
        key: &str,
        manifest: &Manifest,
    ) -> Option<bool> {
        let (group, declared) = if let Some(id) = key.strip_prefix("component.use:") {
            (
                "component.use:*",
                manifest.ui.iter().any(|entry| {
                    self.supports_ui_entry(entry)
                        && entry.component_imports().any(|(name, _)| name == id)
                }),
            )
        } else if let Some(id) = key.strip_prefix("component.share:") {
            (
                "component.share:*",
                manifest.ui.iter().any(|entry| {
                    self.supports_ui_entry(entry) && entry.is_component() && entry.id == id
                }),
            )
        } else {
            return None;
        };
        Some(
            declared
                && manifest
                    .permissions
                    .required
                    .iter()
                    .chain(&manifest.permissions.optional)
                    .any(|k| k == key)
                && (self.permissions.contains(&group) || self.permissions.contains(&key))
                && Version::parse(self.api).is_ok_and(|v| v >= Version::new(2, 12, 0)),
        )
    }
}

/// 一棵表单内先收集所有来源、引用和目标，避免节点先后顺序影响校验。
pub(in crate::plugins::package) struct ComponentTree<'a> {
    definition: Option<&'a UiContribution>,
    inputs: HashSet<&'a str>,
    private: HashSet<&'a str>,
    reads: HashSet<&'a str>,
    writes: HashSet<&'a str>,
    outlets: HashSet<&'a str>,
}

impl<'a> ComponentTree<'a> {
    pub(in crate::plugins::package) fn new(definition: Option<&'a UiContribution>) -> Self {
        Self {
            definition,
            inputs: HashSet::new(),
            private: HashSet::new(),
            reads: HashSet::new(),
            writes: HashSet::new(),
            outlets: HashSet::new(),
        }
    }

    pub(in crate::plugins::package) fn check_node(
        &mut self,
        node: &'a Value,
        kind: &str,
        display_only: bool,
    ) -> Result<()> {
        let isolated = self.definition.is_some() || display_only;
        if isolated {
            let allowed = match kind {
                "stack" | "row" | "text" | "title" | "badge" | "code" | "progress"
                | "component" => true,
                "list" | "table" | "tree" | "chart" => {
                    node.get("from").is_none()
                        && node.get("channel").is_none()
                        && node.get("field").is_none()
                        && (self.definition.is_some() || node.get("data").is_some())
                }
                "input" | "toggle" | "select" | "reset" | "emit" | "outlet" => !display_only,
                _ => false,
            };
            if !allowed
                || node.get("shared").is_some()
                || (self.definition.is_some() && node.get("store").is_some())
            {
                return Err(invalid(
                    "组件和局部替换不能借用宿主内容、操作、共享字段或其他数据来源",
                ));
            }
            for field in ["text", "label", "placeholder", "value"] {
                if let Some(text) = node[field].as_str() {
                    self.template(text)?;
                }
            }
        }
        match kind {
            "component" => self.reference(node)?,
            "outlet" => {
                if !node["id"].as_str().is_some_and(|id| {
                    self.definition.is_some() && identifier(id) && self.outlets.insert(id)
                }) {
                    return Err(invalid("outlet 只用于组件内部，每个局部位置须有唯一标识"));
                }
            }
            "emit" => {
                self.event(&node["event"])?;
                if let Some(value) = node.get("value") {
                    self.payload(value)?;
                }
            }
            "input" | "toggle" | "select" => {
                if let Some(event) = node.get("emit") {
                    self.event(event)?;
                }
                if let Some(id) = node["id"].as_str().filter(|_| node.get("shared").is_none()) {
                    self.inputs.insert(id);
                }
            }
            // 宿主按钮可直接回填，也可先把结果交给列表，随后由用户填入输入框。
            "host" | "list" | "tree" | "table" if node.get("data").is_none() => {
                if let Some(field) = node["field"].as_str() {
                    self.private.insert(field);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn reference(&mut self, node: &'a Value) -> Result<()> {
        if !node["id"].as_str().is_some_and(identifier)
            || !node.get("version").is_none_or(Value::is_string)
            || !node
                .get("store")
                .is_none_or(|key| key.as_str().is_some_and(identifier))
            || !node.get("path").is_none_or(|p| {
                node.get("store").is_some() && p.as_str().is_some_and(valid_pointer)
            })
        {
            return Err(invalid(
                "请检查组件标识、版本和状态绑定，指定 path 时须同时指定 store",
            ));
        }
        if let Some(props) = node.get("props") {
            self.payload(props)?;
        }
        if let Some(slots) = node.get("slots") {
            if !slots
                .as_object()
                .is_some_and(|map| map.keys().all(|name| identifier(name)))
            {
                return Err(invalid("slots 须为以局部位置标识为键的对象"));
            }
        }
        if let Some(on) = node.get("on") {
            for (event, binding) in on
                .as_object()
                .ok_or_else(|| invalid("组件 on 须为事件绑定对象"))?
            {
                if !identifier(event)
                    || !binding.as_object().is_some_and(|map| {
                        map.keys().all(|k| matches!(k.as_str(), "field" | "path"))
                    })
                    || !binding
                        .get("path")
                        .is_none_or(|p| p.as_str().is_some_and(valid_pointer))
                {
                    return Err(invalid("请检查组件事件标识、回填字段和 JSON Pointer"));
                }
                self.writes.insert(
                    binding["field"]
                        .as_str()
                        .ok_or_else(|| invalid("组件事件须指定 field"))?,
                );
            }
        }
        Ok(())
    }

    fn event(&self, event: &Value) -> Result<()> {
        if !event
            .as_str()
            .is_some_and(|id| self.definition.is_some_and(|d| d.declares_event(id)))
        {
            return Err(invalid("emit 只能发送本组件已声明的事件"));
        }
        Ok(())
    }

    fn payload(&mut self, value: &'a Value) -> Result<()> {
        if !value.is_object() {
            return Err(invalid("组件的 props 和事件 value 须为 JSON 对象"));
        }
        let mut pending = vec![value];
        while let Some(value) = pending.pop() {
            match value {
                Value::Array(list) => pending.extend(list),
                Value::Object(map) => pending.extend(map.values()),
                Value::String(text) => self.template(text)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn template(&mut self, mut text: &'a str) -> Result<()> {
        while let Some((_, tail)) = text.split_once("{{") {
            let Some((expr, rest)) = tail.split_once("}}") else {
                return Err(invalid("组件模板缺少结束标记"));
            };
            let expr = expr.trim();
            if let Some(field) = expr.strip_prefix("values.") {
                self.reads.insert(field);
            } else if self.definition.is_none()
                || !expr.strip_prefix("props.").is_some_and(|path| {
                    !path.is_empty()
                        && !path.contains(['{', '}'])
                        && !path.contains(char::is_whitespace)
                })
            {
                return Err(invalid(
                    "组件模板只能引用本表单的 values.字段或组件的 props.参数",
                ));
            }
            text = rest;
        }
        Ok(())
    }

    pub(in crate::plugins::package) fn finish(self) -> Result<()> {
        if !self.writes.is_subset(&self.inputs) {
            return Err(invalid(
                "事件的 field 须指向同一表单内未共享的输入框、开关或下拉框",
            ));
        }
        if !self.reads.is_subset(&self.inputs) || !self.reads.is_disjoint(&self.private) {
            return Err(invalid(
                "组件不能读取其他表单、共享选项、宿主操作或结果回填的字段",
            ));
        }
        Ok(())
    }
}
