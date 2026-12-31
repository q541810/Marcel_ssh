//! 构建脚本和隔离测试共用的身份规则。这里不访问文件、系统钥匙串或运行时环境。
const PRODUCTION: &str = "com.marcel.ssh";

pub fn storage_identity(app_id: &str, debug: bool) -> (&str, String) {
    // 未另选测试标识时，调试客户端也不能打开正式配置或复用旧的系统服务名。
    let profile = if debug && app_id.eq_ignore_ascii_case(PRODUCTION) {
        "com.marcel.ssh.dev"
    } else {
        app_id
    };
    let service = if profile == PRODUCTION {
        profile.to_owned()
    } else {
        // 保留已有测试包的服务名编码，禁止与正式服务或插件的后缀相撞。
        let hex: String = profile.bytes().map(|b| format!("{b:02x}")).collect();
        format!("marcel-profile-{hex}")
    };
    (profile, service)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_and_phone_use_separate_debug_directories_within_their_own_roots() {
        use std::path::PathBuf;
        let desktop = PathBuf::from("mock-roaming").join(PRODUCTION);
        let phone = PathBuf::from("mock-private").join("files");
        for original in [&desktop, &phone] {
            assert_eq!(
                crate::config::storage_path(original.clone(), PRODUCTION, PRODUCTION),
                *original
            );
        }
        let (dev, _) = storage_identity(PRODUCTION, true);
        assert_eq!(
            crate::config::storage_path(desktop, PRODUCTION, dev),
            PathBuf::from("mock-roaming").join(dev)
        );
        assert_eq!(
            crate::config::storage_path(phone.clone(), PRODUCTION, dev),
            phone.join(dev)
        );
    }

    #[test]
    fn official_build_keeps_its_names_and_debug_never_reuses_them() {
        let (profile, service) = storage_identity(PRODUCTION, false);
        assert_eq!(profile, "com.marcel.ssh");
        assert_eq!(service, "com.marcel.ssh");
        for app in [PRODUCTION, "COM.MARCEL.SSH"] {
            let (dev, test) = storage_identity(app, true);
            assert!(!dev.eq_ignore_ascii_case(profile));
            assert!(!test.starts_with(&service));
        }
    }

    #[test]
    fn explicit_isolated_identities_are_stable_across_build_modes() {
        for app in [
            "com.marcel.ssh.preview",
            "com.marcel.ssh.plugin-account",
            "example",
        ] {
            let (profile, service) = storage_identity(app, true);
            assert_eq!(profile, app);
            assert_eq!((profile, service.clone()), storage_identity(app, false));
            assert!(service.starts_with("marcel-profile-"));
        }
    }
}
