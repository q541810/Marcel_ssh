//! 结构化状态以本包声明的标识为边界。共享和导入分别绑定已有的能力声明和用户授权。
use std::collections::HashSet;

use semver::Version;
use serde::{Deserialize, Serialize};

use super::{
    identifier, invalid, label, Device, Manifest, PluginError, Result, Services, STORAGE_LOCAL,
};

pub(super) const STORE_ALL: &str = "store:*";
pub(super) const STORE_SHARE_ALL: &str = "store.share:*";
pub(super) const STORE_READ_ALL: &str = "store.read:*";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StoreSpec {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub persist: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub share: bool,
}

impl StoreSpec {
    pub fn permission(&self) -> String {
        format!("store:{}", self.id)
    }

    pub fn share_permission(&self) -> String {
        format!("store.share:{}", self.id)
    }
}

#[derive(Clone, Copy)]
enum Access<'a> {
    Own(&'a str),
    Share(&'a str),
    Read(&'a str),
}

impl<'a> Access<'a> {
    fn parse(key: &'a str) -> Option<Self> {
        if let Some(id) = key.strip_prefix("store:") {
            Some(Self::Own(id))
        } else if let Some(id) = key.strip_prefix("store.share:") {
            Some(Self::Share(id))
        } else {
            key.strip_prefix("store.read:").map(Self::Read)
        }
    }

    fn group(self) -> &'static str {
        match self {
            Self::Own(_) => STORE_ALL,
            Self::Share(_) => STORE_SHARE_ALL,
            Self::Read(_) => STORE_READ_ALL,
        }
    }

    /// None 表示没有相符的静态声明，包括旧版清单中预留的可选权限。
    /// 安装、授权和设备能力检查都沿这条依赖关系收窄。
    fn dependencies(self, services: &Services) -> Option<Vec<String>> {
        match self {
            Self::Own(id) => {
                let spec = services.stores.iter().find(|s| s.id == id)?;
                Some(if spec.persist {
                    vec![STORAGE_LOCAL.into()]
                } else {
                    Vec::new()
                })
            }
            Self::Share(id) => {
                let spec = services.stores.iter().find(|s| s.id == id && s.share)?;
                let export = services.provides.iter().find(|p| p.id == id)?;
                Some(vec![spec.permission(), export.permission()])
            }
            Self::Read(id) => {
                services.store_imports.iter().find(|key| *key == id)?;
                let import = services.requires.iter().find(|r| r.id == id)?;
                Some(vec![import.permission()])
            }
        }
    }

    fn help(self) -> &'static str {
        match self {
            Self::Own(_) => "保存结构化状态还须允许本机存储 storage.local",
            Self::Share(_) => "共享状态须同时允许该状态和同名的插件服务供其他插件使用",
            Self::Read(_) => "读取其他插件的状态须同时允许调用同名服务",
        }
    }
}

impl Manifest {
    pub(super) fn check_stores(&self) -> Result<()> {
        let Some(services) = self
            .services
            .as_ref()
            .filter(|s| !s.stores.is_empty() || !s.store_imports.is_empty())
        else {
            return Ok(());
        };
        let mut ids = HashSet::new();
        let mut expected = HashSet::new();
        for spec in &services.stores {
            if !identifier(&spec.id) || !label(&spec.name) || !ids.insert(&spec.id) {
                return Err(invalid("结构化状态须有唯一标识和可见的单行名称"));
            }
            expected.insert(spec.permission());
            if spec.share {
                expected.insert(spec.share_permission());
            }
        }
        for id in &services.store_imports {
            if !identifier(id) || !ids.insert(id) {
                return Err(invalid(
                    "请检查导入状态的标识，不能重复或与本插件的状态重名",
                ));
            }
            expected.insert(format!("store.read:{id}"));
        }
        let required = &self.permissions.required;
        let optional = &self.permissions.optional;
        for key in required.iter().chain(optional) {
            let Some(access) = Access::parse(key) else {
                continue;
            };
            if !expected.remove(key) {
                return Err(invalid(
                    "结构化状态权限缺少对应的 stores 或 storeImports 声明",
                ));
            }
            let dependencies = access.dependencies(services).ok_or_else(|| {
                invalid("共享状态须在安装包中声明同名 provides，导入状态须声明同名 requires")
            })?;
            for parent in dependencies {
                if !required.contains(&parent)
                    && (required.contains(key) || !optional.contains(&parent))
                {
                    return Err(invalid(&format!(
                        "{}，必需权限的依赖也须列为必需",
                        access.help()
                    )));
                }
            }
        }
        if !expected.is_empty() {
            return Err(invalid(
                "请逐项声明结构化状态对应的 store、store.share 或 store.read 权限",
            ));
        }
        Ok(())
    }

    pub(super) fn check_store_grants(&self, grants: &[String]) -> Result<()> {
        for key in grants {
            let Some(access) = Access::parse(key) else {
                continue;
            };
            let dependencies = self
                .services
                .as_ref()
                .and_then(|s| access.dependencies(s))
                .ok_or_else(|| PluginError::Denied("插件未声明这项结构化状态权限".into()))?;
            if dependencies.iter().any(|parent| !grants.contains(parent)) {
                return Err(PluginError::Denied(access.help().into()));
            }
        }
        Ok(())
    }
}

impl Device<'_> {
    pub(super) fn supports_store(self, key: &str, manifest: &Manifest) -> Option<bool> {
        let access = Access::parse(key)?;
        Some(
            Version::parse(self.api).is_ok_and(|api| api >= Version::new(2, 11, 0))
                && (self.permissions.contains(&key) || self.permissions.contains(&access.group()))
                && manifest
                    .services
                    .as_ref()
                    .and_then(|s| access.dependencies(s))
                    .is_some_and(|parents| {
                        parents
                            .iter()
                            .all(|parent| self.supports_permission(parent, manifest))
                    }),
        )
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::super::tests::{archive, manifest};
    use super::super::{parse, Release};
    use super::*;

    const KEYS: [&str; 7] = [
        "store:temporary",
        "store:stock",
        "storage.local",
        "provide:stock",
        "store.share:stock",
        "require:metrics",
        "store.read:metrics",
    ];

    fn bundle() -> Value {
        let mut m = serde_json::to_value(manifest()).unwrap();
        m["api"] = json!("^2");
        m["permissions"]["optional"] = json!(KEYS);
        m["services"] = json!({
            "stores":[
                {"id":"temporary","name":"临时统计"},
                {"id":"stock","name":"库存","persist":true,"share":true}
            ],
            "provides":[{"id":"stock","name":"查询库存","version":"1.0.0","op":2}],
            "storeImports":["metrics"],
            "requires":[{"id":"metrics","name":"设备指标","version":"^1"}]
        });
        m
    }

    fn read(m: &Value) -> Result<Manifest> {
        Ok(parse(&archive(m.to_string().as_bytes()))?.manifest)
    }

    #[test]
    fn stores_require_211_on_each_device_even_without_ui_or_required_permissions() {
        let mut m = read(&bundle()).unwrap();
        let spec = &m.services.as_ref().unwrap().stores[0];
        assert_eq!(
            serde_json::to_value(spec).unwrap(),
            json!({"id":"temporary","name":"临时统计"})
        );
        m.platforms = vec!["windows".into(), "android".into()];
        let releases = [Release {
            manifest: &m,
            withdrawn: false,
        }];
        for platform in ["windows", "android"] {
            let current = Device {
                platform,
                api: "2.11.0",
                ..Device::CURRENT
            };
            let old = Device {
                api: "2.10.99",
                ..current
            };
            assert_eq!(current.select_compatible(&m.id, &releases, None), Some(0));
            assert_eq!(old.select_compatible(&m.id, &releases, None), None);
            for key in [
                "store:temporary",
                "store:stock",
                "store.share:stock",
                "store.read:metrics",
            ] {
                assert!(current.supports_permission(key, &m));
                assert!(!old.supports_permission(key, &m));
                assert!(Device {
                    permissions: &KEYS,
                    ..current
                }
                .supports_permission(key, &m));
            }
            for key in [
                "store:*",
                "store.share:*",
                "store.read:*",
                "store:metrics",
                "store.share:temporary",
                "store.read:stock",
            ] {
                assert!(!current.supports_permission(key, &m));
            }
            let limited = Device {
                permissions: &["store:*", "store.share:*", "store.read:*", "provide:*"],
                ..current
            };
            assert!(limited.supports_permission("store:temporary", &m));
            assert!(!limited.supports_permission("store:stock", &m));
            assert!(!limited.supports_permission("store.share:stock", &m));
            assert!(!limited.supports_permission("store.read:metrics", &m));
        }
    }

    #[test]
    fn store_declarations_and_imports_independently_set_the_minimum_version() {
        for (services, permissions) in [
            (
                json!({"stores":[{"id":"status","name":"当前进度"}]}),
                json!(["store:status"]),
            ),
            (
                json!({"storeImports":["status"],
                    "requires":[{"id":"status","name":"进度","version":"^1"}]}),
                json!(["require:status", "store.read:status"]),
            ),
        ] {
            let mut value = bundle();
            value["services"] = services;
            value["permissions"]["optional"] = permissions;
            let m = read(&value).unwrap();
            let old = Device {
                api: "2.10.99",
                ..Device::CURRENT
            };
            assert!(matches!(
                m.check_for(old),
                Err(PluginError::Incompatible(_))
            ));
        }
    }

    #[test]
    fn stores_check_every_grant_combination_without_affecting_plain_service_use() {
        let m = read(&bundle()).unwrap();
        for mask in 0..1usize << KEYS.len() {
            let granted: Vec<String> = KEYS
                .iter()
                .enumerate()
                .filter(|(index, _)| mask & (1 << index) != 0)
                .map(|(_, key)| key.to_string())
                .collect();
            let has = |key: &str| granted.iter().any(|value| value == key);
            let allowed = (!has("store:stock") || has("storage.local"))
                && (!has("store.share:stock") || has("store:stock") && has("provide:stock"))
                && (!has("store.read:metrics") || has("require:metrics"));
            assert_eq!(m.check_grants(&granted).is_ok(), allowed, "{granted:?}");
        }
        for key in ["store:stock", "store.share:stock", "store.read:metrics"] {
            let mut value = bundle();
            value["permissions"]["required"] = json!([key]);
            value["permissions"]["optional"]
                .as_array_mut()
                .unwrap()
                .retain(|item| item != key);
            assert!(read(&value).is_err(), "{key}");
        }
        let mut all = bundle();
        all["permissions"] = json!({"required":KEYS,"optional":[]});
        read(&all).unwrap();
    }

    #[test]
    fn stores_reject_unbound_keys_conflicts_and_ambiguous_shapes() {
        for (path, replacement) in [
            (
                "/services/stores/0",
                json!(["temporary", "临时统计", false, false]),
            ),
            (
                "/services/stores/0",
                json!({"id":"temporary","name":"名称","extra":true}),
            ),
            ("/services/stores/0/id", json!("*")),
            ("/services/stores/0/name", json!(" ")),
            ("/services/stores/1/id", json!("temporary")),
            ("/services/stores/1/share", json!(false)),
            ("/services/stores/1/persist", json!("true")),
            ("/services/provides/0/id", json!("another")),
            ("/services/requires/0/id", json!("another")),
            ("/services/storeImports", json!(["metrics", "metrics"])),
            ("/services/storeImports", json!(["stock"])),
            ("/services/storeImports", json!([{"id":"metrics"}])),
        ] {
            let mut value = bundle();
            *value.pointer_mut(path).unwrap() = replacement;
            assert!(read(&value).is_err(), "{path}");
        }
        // 即便两边同名服务的各自授权都有效，本地和导入也不能占用同一状态标识。
        let mut overlap = bundle();
        overlap["services"]["stores"][0]["id"] = json!("metrics");
        overlap["permissions"]["optional"][0] = json!("store:metrics");
        assert!(read(&overlap).is_err());
        // 服务改名后，旧的状态键不能借助另一条有效授权进行传递。
        for (field, index, permission) in [
            ("provides", 3, "provide:another"),
            ("requires", 5, "require:another"),
        ] {
            let mut value = bundle();
            value["services"][field][0]["id"] = json!("another");
            value["permissions"]["optional"][index] = json!(permission);
            assert!(read(&value).is_err(), "{field}");
        }
        for key in KEYS {
            let mut value = bundle();
            value["permissions"]["optional"]
                .as_array_mut()
                .unwrap()
                .retain(|item| item != key);
            assert!(read(&value).is_err(), "{key}");
        }
    }

    #[test]
    fn ordinary_services_and_reserved_permissions_do_not_enable_state_access() {
        let mut m = bundle();
        m["api"] = json!("^2.5");
        let services = m["services"].as_object_mut().unwrap();
        services.remove("stores");
        services.remove("storeImports");
        let m = read(&m).unwrap();
        m.check_grants(&["provide:stock".into(), "require:metrics".into()])
            .unwrap();
        for key in ["store:stock", "store.share:stock", "store.read:metrics"] {
            assert!(!Device::CURRENT.supports_permission(key, &m));
            assert!(m.check_grants(&[key.into()]).is_err());
        }
    }
}
