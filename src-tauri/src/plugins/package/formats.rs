//! 离线导入格式属于本机已授权的插件。转出的独立包仍走普通的兼容和授权检查。
use std::collections::HashSet;

use semver::Version;
use serde::{Deserialize, Serialize};

use super::{
    digest, identifier, incompatible, invalid, label, Device, Manifest, Result, CODE_EXECUTE,
    JS_COMPAT, JS_EXTERNAL, RUNTIME_JS,
};

pub(super) const IMPORT_PREFIX: &str = "importer:";
pub(super) const IMPORT_ALL: &str = "importer:*";
const CHILD_PREFIX: &str = "marcel-import-";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Importer {
    pub id: String,
    pub name: String,
    pub op: u32,
    pub extensions: Vec<String>,
    #[serde(default)]
    pub archive: bool,
}

impl Importer {
    pub fn permission(&self) -> String {
        format!("{IMPORT_PREFIX}{}", self.id)
    }

    fn valid(&self) -> bool {
        let mut seen = HashSet::new();
        identifier(&self.id)
            && label(&self.name)
            && !self.extensions.is_empty()
            && self.extensions.iter().all(|ext| {
                let edge = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
                ext.as_bytes().first().copied().is_some_and(edge)
                    && ext.as_bytes().last().copied().is_some_and(edge)
                    && ext.bytes().all(|c| edge(c) || matches!(c, b'-' | b'_'))
                    && seen.insert(ext)
            })
    }
}

/// 来源只由宿主写入转换产物。安装后独立运行，不记录路径、账号或本机选择的修订。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Imported {
    pub adapter_id: String,
    pub adapter_name: String,
    pub adapter_version: String,
    pub format: String,
    pub source_id: String,
    pub source_digest: String,
}

impl Imported {
    /// 同一格式的同一插件跨版本保持身份。各分量均不允许 NUL，不能拼接出相同的标识。
    pub fn id(&self) -> String {
        let key = format!("{}\0{}\0{}", self.adapter_id, self.format, self.source_id);
        format!("{CHILD_PREFIX}{}", digest(key.as_bytes()))
    }

    /// 注册表清单已经损坏，无法读取来源时，仍能限定由同一格式重新转换修复。
    pub(in crate::plugins) fn generated_id(id: &str) -> bool {
        id.strip_prefix(CHILD_PREFIX).is_some_and(valid_digest)
    }

    fn valid(&self) -> bool {
        identifier(&self.adapter_id)
            && label(&self.adapter_name)
            && Version::parse(&self.adapter_version).is_ok()
            && identifier(&self.format)
            && label(&self.source_id)
            && valid_digest(&self.source_digest)
    }
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Manifest {
    pub(in crate::plugins) fn js_compat(&self) -> bool {
        self.runtime == RUNTIME_JS && self.runtime_features.iter().any(|f| f == JS_COMPAT)
    }

    pub(in crate::plugins) fn js_external(&self) -> bool {
        self.runtime == RUNTIME_JS && self.runtime_features.iter().any(|f| f == JS_EXTERNAL)
    }

    pub(super) fn needs_29(&self) -> bool {
        self.imported.is_some()
            || !self.runtime_features.is_empty()
            || self.services.as_ref().is_some_and(|s| {
                !s.importers.is_empty()
                    || s.needs_points_29()
                    || s.hooks.iter().any(|h| h.event.needs_29())
            })
    }

    pub(super) fn check_format(&self) -> Result<()> {
        let mut features = HashSet::new();
        if self.runtime_features.iter().any(|feature| {
            self.runtime != RUNTIME_JS
                || !matches!(feature.as_str(), JS_COMPAT | JS_EXTERNAL)
                || !features.insert(feature)
        }) {
            return Err(incompatible(
                "插件需要当前运行环境不支持的扩展，请检查 runtimeFeatures 和插件版本",
            ));
        }
        if self.js_external()
            && (self.services.is_none()
                || !self.permissions.required.iter().any(|p| p == CODE_EXECUTE))
        {
            return Err(invalid(
                "js.external 须声明 services 和必需权限 code.execute",
            ));
        }
        if let Some(origin) = &self.imported {
            if !origin.valid() || self.id != origin.id() {
                return Err(invalid("导入来源与插件标识不匹配，请重新转换"));
            }
        }
        Ok(())
    }

    pub(super) fn check_importers(&self, ops: &mut HashSet<u32>) -> Result<()> {
        let Some(services) = &self.services else {
            return Ok(());
        };
        let mut ids = HashSet::new();
        for importer in &services.importers {
            let key = importer.permission();
            if !importer.valid()
                || !ids.insert(&importer.id)
                || !self.permissions.required.contains(&key)
                    && !self.permissions.optional.contains(&key)
                || importer.op == 0
                || !ops.insert(importer.op)
            {
                return Err(invalid(
                    "导入格式需要名称、唯一标识、独立操作编号、对应授权和不带点的小写扩展名",
                ));
            }
        }
        Ok(())
    }
}

impl Device<'_> {
    pub(super) fn supports_importer(self, id: &str, key: &str, manifest: &Manifest) -> bool {
        (self.permissions.contains(&IMPORT_ALL) || self.permissions.contains(&key))
            && Version::parse(self.api).is_ok_and(|v| v >= Version::new(2, 9, 0))
            && manifest
                .services
                .as_ref()
                .is_some_and(|s| s.importers.iter().any(|i| i.id == id))
    }
}
