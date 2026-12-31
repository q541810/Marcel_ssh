//! 跨设备同步。
//!
//! 总原则：**存储端只会存取文件，所有判断都在客户端**；每台设备只往自己的目录写，
//! 永不两台设备写同一个文件，所以存储端不需要锁和版本比较。
//!
//! 子模块：
//! - [`core`]：核心库（纯逻辑，没有网络 / 文件 IO）——混合时钟、JSON ↔ 叶子的扁平化、
//!   镜像（按叶子的 LWW 合并）、本机改动捕获 `diff`、远端改动落地 `apply_to_doc`、
//!   作用域规则、加密与远端文件格式。整个同步的正确性地基，宁可多写测试。
//! - [`storage`]：存储适配器（WebDAV / SFTP / 内存测试替身），统一成 [`storage::SyncStorage`]。
//! - 运行时（manager）：
//!   - [`manager`]：`SyncManager`——actor + 定时器 + 命令，挂在 `AppState.sync`；
//!   - [`scheduler`]：什么时候跑哪一轮（纯逻辑，时间由调用方传入）；
//!   - [`engine`]：一轮同步（捕获 → 上传 → 拉取 → 落地 → 压缩）与开启 / 加入 / 停止；
//!   - [`pull`]：一轮内共用设备清单、并发列目录与筛选未读文件；
//!   - [`ledger`]：账本的纯逻辑部分（镜像 / 基线 / 待上传队列 / 大量删除闸 / 吸收远端文件）；
//!   - [`store`]：账本落盘（`<配置目录>/sync/`，登记表里的 `DataSourceId::SyncState`）；
//!   - [`sources`] / [`scopes`]：六个同步源的适配与作用域规则；
//!   - [`history`]：同步记录（人话说明 + 撤销）；
//!   - [`join`]：加入同步时的连接去重；
//!   - [`secrets`] / [`backends`]：机密与存储后端的注入口（测试替身）。
//!
//! 数据流与「为什么先捕获再落地」见 [`engine`] 的模块文档。

pub mod backends;
pub mod blob;
mod checkpoint_upload;
pub mod core;
pub mod docedit;
pub mod engine;
pub mod history;
pub mod join;
pub mod ledger;
pub mod manager;
mod pull;
pub mod rows;
pub mod scheduler;
pub mod scopes;
pub mod secret_baseline;
pub mod secrets;
pub mod sources;
pub mod storage;
pub mod store;
pub mod streams;
pub mod types;

#[cfg(test)]
mod conv_scope_guard;
#[cfg(test)]
mod scope_guard;
#[cfg(test)]
mod tests;
#[cfg(all(test, target_os = "windows"))]
pub(crate) use tests::with_synced_image_fork;

pub use manager::{SyncManager, SyncWiring};

/// 首次升级核对普通设置中的地址，绝不读取机密流。
pub(crate) fn previous_channel_endpoints(
    dir: &std::path::Path,
) -> std::collections::BTreeMap<String, String> {
    store::LedgerFiles::new(dir).previous_channel_endpoints()
}

/// 首次启动可以生成默认渠道。已加入同步的设备丢了设置则要从原镜像恢复，
/// 否则新增的随机默认渠道会干扰恢复，还会把其他设置的默认值推向对端。
pub(crate) fn prepare_settings_recovery(
    dir: &std::path::Path,
    channels: &crate::config::CredentialChannels,
    loaded: bool,
    explicit_legacy: bool,
) -> Result<bool, crate::error::AppError> {
    if explicit_legacy
        || !channels.ids.is_empty()
        || (loaded && crate::config::channel_credentials::verified_settings(dir, channels))
    {
        return Ok(false);
    }
    store::LedgerFiles::new(dir).prepare_settings_recovery()
}
pub use streams::StreamProgress;
pub use types::{
    JoinStrategy, SecretGroupEstimate, SyncCreateResult, SyncDataApplied, SyncDevice,
    SyncHistoryEntry, SyncState, SyncStatus, TierEstimate,
};
