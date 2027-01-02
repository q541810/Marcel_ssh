//! 只有用户选择了具体的导入器，才把本次文件交给它离线转换。转换器的授权和
//! 新插件的授权互不继承。产物按普通插件存储，日后运行、回退不再执行转换器。
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;

use super::execution::{Target, Ticket};
use super::package::{self, Imported, Importer, Package};
use super::registry::{self, Registry};
use super::{conversion, manager, Installed, PluginError, Result};

#[cfg(test)]
#[path = "importing_tests.rs"]
mod tests;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImportTarget {
    pub id: String,
    pub revision: String,
    pub format: String,
}

impl ImportTarget {
    pub(super) fn target(&self) -> Target {
        Target {
            id: self.id.clone(),
            revision: self.revision.clone(),
        }
    }

    fn check<'a>(&self, item: &'a Installed) -> Result<&'a Importer> {
        if !item.enabled
            || item.needs_regrant
            || item.problem.is_some()
            || item.revision != self.revision
            || item.manifest.id != self.id
        {
            return Err(PluginError::Conflict);
        }
        item.manifest
            .services
            .as_ref()
            .and_then(|services| services.importers.iter().find(|i| i.id == self.format))
            .filter(|spec| item.grants.contains(&spec.permission()))
            .ok_or_else(|| PluginError::Denied("未授权此导入格式，请在本机插件中检查权限".into()))
    }

    /// 在新插件提交的同一事务内复核，覆盖其他进程修改了导入器的情况。
    pub(super) fn check_current(&self, db: &Connection) -> Result<()> {
        let item = registry::current(db, &self.id)?.ok_or(PluginError::Conflict)?;
        self.check(&item)?;
        Ok(())
    }
}

pub(super) fn stamp(
    adapter: &Package,
    importer: &Importer,
    manifest: &mut Value,
    source_digest: String,
) -> Result<()> {
    let source_id = manifest
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| package::label(id))
        .ok_or_else(|| PluginError::Invalid("转换结果缺少可识别的来源标识".into()))?;
    let origin = Imported {
        adapter_id: adapter.manifest.id.clone(),
        adapter_name: adapter.manifest.name.clone(),
        adapter_version: adapter.manifest.version.clone(),
        format: importer.id.clone(),
        source_id: source_id.into(),
        source_digest,
    };
    if manifest.get("imported").is_some() {
        return Err(PluginError::Invalid("导入来源只能由 Marcel 填写".into()));
    }
    let id = origin.id();
    remap_self(manifest, &origin.source_id, &id);
    manifest["id"] = Value::String(id);
    manifest["imported"] = serde_json::to_value(origin).map_err(|_| PluginError::Storage)?;
    Ok(())
}

// 只重定位清单中明确指向自己的稳定标识，不改页面正文、脚本或任意 JSON 数据。
fn remap_self(manifest: &mut Value, source: &str, id: &str) {
    let remap = |value: &mut Value| {
        let Some((owner, local)) = value
            .as_str()
            .and_then(|s| s.strip_prefix("plugin:"))
            .and_then(|s| s.split_once(':'))
        else {
            return;
        };
        if owner == "$self" || owner == source {
            *value = Value::String(format!("plugin:{id}:{local}"));
        }
    };
    if let Some(entries) = manifest.get_mut("ui").and_then(Value::as_array_mut) {
        for entry in entries {
            if let Some(slot) = entry.get_mut("slot") {
                remap(slot);
            }
            if let Some(key) = entry.get_mut("key") {
                remap(key);
            }
        }
    }
    for path in ["/services/outputTools", "/services/engineTools"] {
        if let Some(tools) = manifest.pointer_mut(path).and_then(Value::as_array_mut) {
            tools.iter_mut().for_each(remap);
        }
    }
}

/// 同一个入口用于预览和安装。没有选择导入器时不猜文件类型，也不试跑其它插件。
pub(super) fn prepare(
    db: &Registry,
    importer: Option<&ImportTarget>,
    bytes: Vec<u8>,
    ticket: &Ticket,
) -> Result<Vec<u8>> {
    ticket.check()?;
    let Some(target) = importer else {
        return Ok(bytes);
    };
    let current = manager::enabled(db, &target.target())?;
    let spec = target.check(&current)?;
    // 只加载已安装原包中的静态声明，动态目录不能生成导入器或借用操作编号。
    let adapter = db.load_package(&target.id, &target.revision, false, false)?;
    if adapter.digest != current.digest {
        return Err(PluginError::Conflict);
    }
    ticket.check()?;
    let archive = conversion::convert(&adapter, spec, &bytes, ticket.cancel_probe())?;
    ticket.check()?;
    Ok(archive)
}

pub(super) fn parse(bytes: &[u8], importer: Option<&ImportTarget>) -> Result<Package> {
    let package = package::parse(bytes)?;
    match (&package.manifest.imported, importer) {
        (None, None) => Ok(package),
        (Some(origin), Some(target))
            if origin.adapter_id == target.id && origin.format == target.format =>
        {
            Ok(package)
        }
        _ => Err(PluginError::Invalid(
            "请使用对应的导入器重新选择原始文件".into(),
        )),
    }
}

/// 防止手工构造的普通包与转换包互相覆盖。既有普通插件的合法旧标识仍可继续使用。
pub(super) fn check_replacement(pkg: &Package, current: Option<&Installed>) -> Result<()> {
    if let Some(old) = current {
        let was_imported = old.manifest.imported.is_some()
            || (old.manifest.format_version == 0 && Imported::generated_id(&old.manifest.id));
        if was_imported != pkg.manifest.imported.is_some() {
            return Err(PluginError::Conflict);
        }
    }
    Ok(())
}
