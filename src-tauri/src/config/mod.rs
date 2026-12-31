#[cfg(any(test, not(target_os = "android")))]
mod channel_cleanup;
pub mod connections;
pub mod keychain;
mod normalize;
pub mod quick_commands;
pub mod settings;
pub(crate) mod tavily_migration;

pub use connections::ConnectionStore;
pub(crate) use normalize::normalize_settings_for_save;
pub use quick_commands::QuickCommandStore;
pub use settings::AppSettings;

/// 编译时确定，独立 MCP 进程没有 GUI 运行时，也必须找到同一份数据。
pub(crate) const APP_IDENTIFIER: &str = env!("MARCEL_APP_IDENTIFIER");
