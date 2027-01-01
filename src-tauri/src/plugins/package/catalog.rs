//! 账号能力只补充入口。代码、网络目标、鉴权、宿主操作和后台触发均由原包限定。
use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    invalid, ui, CapabilityExport, Manifest, NamedModelProvider, PluginTool, Result, Services,
    UiContribution,
};

pub const CATALOG_PUBLISH: &str = "catalog.publish";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogSpec {
    pub op: u32,
    #[serde(default)]
    pub models: bool,
}

impl Manifest {
    pub(super) fn catalog_models(&self) -> bool {
        self.services
            .as_ref()
            .and_then(|s| s.catalog.as_ref())
            .is_some_and(|c| c.models)
    }

    pub(super) fn check_catalog(&self, ops: &mut HashSet<u32>) -> Result<()> {
        let Some(services) = self.services.as_ref() else {
            return Ok(());
        };
        let Some(spec) = &services.catalog else {
            return Ok(());
        };
        if !self
            .permissions
            .required
            .iter()
            .chain(&self.permissions.optional)
            .any(|k| k == CATALOG_PUBLISH)
            || spec.op == 0
            || !ops.insert(spec.op)
        {
            return Err(invalid(
                "动态注册须声明 catalog.publish 权限和独立的操作编号",
            ));
        }
        if spec.models && !services.routes.iter().any(|r| r.model_route()) {
            return Err(invalid("动态模型供应商须预先声明固定的 JSON POST 路由"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in crate::plugins) struct Contributions {
    #[serde(default)]
    tools: Vec<PluginTool>,
    #[serde(default)]
    provides: Vec<CapabilityExport>,
    #[serde(default)]
    model_providers: Vec<NamedModelProvider>,
    #[serde(default)]
    ui: Vec<UiContribution>,
}

pub(in crate::plugins) type Entries = BTreeMap<String, (String, Value)>;

impl Contributions {
    pub fn parse(value: Value) -> Result<Self> {
        if !Services::named_fields(&value) || value.get("ui").is_some_and(|v| !ui::named_fields(v))
        {
            return Err(invalid("请用具名字段描述动态入口"));
        }
        serde_json::from_value(value).map_err(|_| invalid("动态入口含有不支持的字段或格式"))
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
            && self.provides.is_empty()
            && self.ui.is_empty()
            && self.model_providers.is_empty()
    }

    pub fn permissions(&self) -> Vec<String> {
        self.tools
            .iter()
            .map(PluginTool::permission)
            .chain(self.provides.iter().map(CapabilityExport::permission))
            .chain(self.ui.iter().map(UiContribution::permission))
            .collect()
    }

    fn check_fixed_routes(&self) -> Result<()> {
        if self
            .model_providers
            .iter()
            .any(NamedModelProvider::uses_network)
        {
            return Err(invalid("动态模型供应商只能使用原包声明的固定 POST 路由"));
        }
        Ok(())
    }

    pub fn check_routes(&self, grants: &[String]) -> Result<()> {
        self.check_fixed_routes()?;
        if self
            .model_providers
            .iter()
            .any(|m| !grants.contains(&format!("network:{}", m.route)))
        {
            return Err(super::PluginError::Denied(
                "请先授权动态模型使用的网络路由，再刷新动态能力".into(),
            ));
        }
        Ok(())
    }

    /// 在原包上重建。审批、重启、热调用和 UI 入口都走同一校验。
    pub fn merge(&self, mut package: Manifest) -> Result<Manifest> {
        // 原包允许预留未知可选权限。动态界面或工具不能让原本不可授予的宿主
        // 按钮、状态、文件等权限变得可用，否则清空目录时会留下无入口的授权。
        let reserved: Vec<_> = package
            .permissions
            .optional
            .iter()
            .filter(|k| !super::Device::CURRENT.supports_permission(k, &package))
            .cloned()
            .collect();
        let services = package
            .services
            .as_mut()
            .ok_or_else(|| invalid("原插件未声明动态注册"))?;
        let spec = services
            .catalog
            .as_ref()
            .ok_or_else(|| invalid("原插件未声明动态注册"))?;
        if !spec.models && !self.model_providers.is_empty() {
            return Err(invalid("原插件未声明动态模型服务"));
        }
        self.check_fixed_routes()?;
        if self
            .ui
            .iter()
            .any(|entry| entry.web.as_ref().is_some_and(|web| web.script.is_some()))
        {
            return Err(invalid("界面脚本须随安装包提供，不能动态注册"));
        }
        if self.ui.iter().any(UiContribution::uses_components) {
            return Err(invalid("界面组件和引用须随安装包提供，不能动态注册"));
        }
        if self.ui.iter().any(UiContribution::uses_shared_state) {
            return Err(invalid("共享选项须随安装包提供，不能动态注册"));
        }
        if self
            .ui
            .iter()
            .any(|entry| entry.store_keys().next().is_some())
        {
            return Err(invalid("结构化状态控件须随安装包提供，不能动态注册"));
        }
        services.tools.extend_from_slice(&self.tools);
        services.provides.extend_from_slice(&self.provides);
        services
            .model_providers
            .extend_from_slice(&self.model_providers);
        package.ui.extend_from_slice(&self.ui);
        package.permissions.optional.extend(self.permissions());
        package.check()?;
        if reserved
            .iter()
            .any(|k| super::Device::CURRENT.supports_permission(k, &package))
        {
            return Err(invalid("动态入口只能复用原包在本机已经支持的权限"));
        }
        Ok(package)
    }

    /// 同名但定义已变的条目也须重新确认，差异按种类和标识定位。
    pub fn entries(&self) -> Entries {
        let mut map = Entries::new();
        for t in &self.tools {
            map.insert(
                t.permission(),
                (
                    format!("工具 · {} · {}", t.name, t.id),
                    serde_json::json!(t),
                ),
            );
        }
        for c in &self.provides {
            map.insert(
                c.permission(),
                (
                    format!("协作能力 · {} · {}", c.name, c.id),
                    serde_json::json!(c),
                ),
            );
        }
        for m in &self.model_providers {
            map.insert(
                format!("model:{}", m.id),
                (
                    format!("模型供应商 · {} · {} · {}", m.name, m.id, m.route),
                    serde_json::json!(m),
                ),
            );
        }
        for u in &self.ui {
            map.insert(
                u.permission(),
                (
                    format!("界面 · {} · {} · {}", u.label, u.id, u.slot),
                    serde_json::json!(u),
                ),
            );
        }
        map
    }
}
