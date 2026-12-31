mod channel_cleanup;
pub(crate) mod channel_credentials;
pub mod connections;
pub mod keychain;
mod normalize;
#[cfg(test)]
mod profile;
pub mod quick_commands;
pub(crate) mod secret_store;
pub mod settings;
pub(crate) mod tavily_migration;

pub(crate) use channel_cleanup::{
    acknowledge_channel_removals, local_channel_removals, verify_channel_addresses,
    Channels as CredentialChannels,
};
pub use connections::ConnectionStore;
pub(crate) use normalize::normalize_settings_for_save;
pub use quick_commands::QuickCommandStore;
pub use settings::AppSettings;

/// 编译时确定，独立 MCP 进程没有 GUI 运行时，也必须找到同一份数据。
pub(crate) const APP_IDENTIFIER: &str = env!("MARCEL_APP_IDENTIFIER");

/// 生产构建保留全部历史名称。调试构建默认使用独立目录与密钥服务。
pub(crate) const PROFILE_IDENTIFIER: &str = env!("MARCEL_PROFILE_IDENTIFIER");

pub(crate) fn profile_dir(app_dir: std::path::PathBuf) -> std::path::PathBuf {
    storage_path(app_dir, APP_IDENTIFIER, PROFILE_IDENTIFIER)
}

fn storage_path(app_dir: std::path::PathBuf, app: &str, profile: &str) -> std::path::PathBuf {
    if app == profile {
        app_dir
    } else if app_dir.file_name().is_some_and(|name| name == app) {
        app_dir.with_file_name(profile)
    } else {
        // Android 返回应用自身的 files 目录，不能跳出应用私有目录。
        app_dir.join(profile)
    }
}
