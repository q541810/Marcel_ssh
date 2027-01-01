pub mod auth;
pub(crate) mod connect_config;
pub mod key_material;
pub mod key_store;
pub mod known_hosts;
pub(crate) mod sftp_atomic;
#[cfg(any(target_os = "android", test))]
pub(crate) mod sftp_device;
pub(crate) mod sftp_extract;
pub(crate) mod sftp_transfer;

mod client;
mod manager;
mod session;
// `session_unusable` 被跨设备同步的 SFTP 存储适配器复用（判断「会话本身坏了」只有这一份依据）。
pub(crate) mod sftp_shared;
#[cfg(test)]
pub(crate) mod sudo_test_support;
#[cfg(test)]
pub(crate) mod test_support;

pub(crate) use connect_config::{
    build_connect_auth_method, build_jump_config, build_private_key_auth,
    build_saved_connection_config,
};

pub mod connection {
    pub(crate) use super::manager::Activity;
    pub use super::manager::{ConnectionConfig, SessionInfo, SshManager, SshStatus};
    pub use super::session::SshConnection;
}
