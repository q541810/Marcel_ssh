//! 存储后端的构造：把 [`StorageConfig`] 变成可用的 [`SyncStorage`]。
//!
//! 引擎只依赖 [`Backend`] / [`BackendFactory`]；生产实现 [`ProductionBackends`] 用 GUI 那份
//! `SshManager`（known_hosts 同一份，主机密钥校验照常）和连接表，测试实现直接交出一个共享的
//! `MemoryStorage`。

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock, Weak};

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::watch;

use super::storage::{
    MemoryStorage, SftpStorage, StorageConfig, StorageError, SyncStorage, WebDavStorage,
};
use super::store::StreamName;
use crate::config::connections::ConnectionStore;
use crate::data::JsonStore;
use crate::ssh::connection::SshManager;

/// 由同一台设备的同步引擎和连接共用。只在本轮内记住建连失败，文件错误不影响别的请求。
#[derive(Default)]
pub struct ConnectionControl {
    pub(super) stopping: watch::Sender<usize>,
    failure: Mutex<Weak<OnceLock<StorageError>>>,
}

impl ConnectionControl {
    /// 轮次由引擎串行执行。最后一个强引用随轮次释放，手动重试、独立命令都能重新连接。
    pub(super) fn begin_round(&self) -> Arc<OnceLock<StorageError>> {
        let failure = Arc::new(OnceLock::new());
        *self.failure.lock() = Arc::downgrade(&failure);
        failure
    }

    pub(super) fn failure(&self) -> Option<StorageError> {
        self.failure.lock().upgrade()?.get().cloned()
    }

    pub(super) fn record_failure(&self, error: &StorageError) {
        if let Some(failure) = self.failure.lock().upgrade() {
            let _ = failure.set(error.clone());
        }
    }

    pub(super) fn request_stop(&self) -> StopRequest {
        self.stopping.send_modify(|n| *n += 1);
        StopRequest(self.stopping.clone())
    }
}

/// 跟随停止命令排队。并发停止、调用方放弃等待或队列关闭都不能遗留或提前撤销信号。
pub(super) struct StopRequest(watch::Sender<usize>);

impl Drop for StopRequest {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

/// 仅供唤醒。watch 会合并消息，每个目录单独计数，忙时也不会丢掉其他设备的变化。
#[derive(Clone, Debug, Default)]
pub struct RemoteUpdates {
    pub listening: bool,
    pub revisions: BTreeMap<StreamName, u64>,
    pub peers: BTreeMap<(StreamName, String), u64>,
    /// 最后一次提示明确指向一个增量时，附上序号和密文字节数。仍由客户端决定读哪个文件。
    pub(super) segments: BTreeMap<(StreamName, String), (u64, u64)>,
}

impl RemoteUpdates {
    pub(super) fn signal(&mut self, stream: StreamName, device: Option<String>) {
        self.notify(stream, device, None);
    }

    pub(super) fn notify(
        &mut self,
        stream: StreamName,
        device: Option<String>,
        segment: Option<(u64, u64)>,
    ) {
        // 通知来自远端。只限制提示缓存的内存，溢出就走正常发现，不限制设备数量。
        if self.peers.len() >= 256 {
            self.peers.clear();
            self.segments.clear();
            let all = self.revisions.entry(StreamName::Config).or_default();
            *all = all.wrapping_add(1);
        }
        let rev = match device {
            Some(id) => {
                let key = (stream, id);
                if let Some(hint) = segment {
                    self.segments.insert(key.clone(), hint);
                } else {
                    self.segments.remove(&key);
                }
                self.peers.entry(key).or_default()
            }
            None => self.revisions.entry(stream).or_default(),
        };
        *rev = rev.wrapping_add(1);
    }
}

/// 同步存储及可选能力。
#[async_trait]
pub trait Backend: SyncStorage {
    /// 只有需要自行建连的后端使用。独立的「测试连接」不接入同步轮次。
    fn set_connection_control(&self, _control: Arc<ConnectionControl>) {}

    /// 已建立对话基线时，只需列出游标后的增量（序号、密文字节数）。
    /// 必须是完整列表，不能截断、推断序号连续或跨轮复用。返回 None 时照常列整个目录。
    async fn conversation_segments_since(
        &self,
        _device: &str,
        _after: u64,
    ) -> Option<Vec<(u64, u64)>> {
        None
    }

    /// 可选的只读捷径。只交出按请求顺序排列的整批密文，无法确认时由原读取路径接手。
    async fn segment_batch(
        &self,
        _stream: StreamName,
        _device: &str,
        _segments: &[(u64, u64)],
    ) -> Option<Vec<Vec<u8>>> {
        None
    }

    /// 只订阅已启用的后端。没有通知能力时，照常依赖前台触发和定时检查。
    fn subscribe(&self, _device: &str) -> Option<watch::Receiver<RemoteUpdates>> {
        None
    }

    /// 同步目录在存储端的**绝对路径**（只有 SFTP 有意义）：创建同步时把它加进受保护路径，
    /// 防止 Agent 把同步目录删了。
    async fn protected_root(&self) -> Option<String> {
        None
    }

    /// 断开长连接（停止同步、换存储位置时）。默认什么都不用做。
    async fn close(&self) {}
}

#[async_trait]
impl Backend for MemoryStorage {}

#[async_trait]
impl Backend for WebDavStorage {}

#[async_trait]
impl Backend for SftpStorage {
    fn set_connection_control(&self, control: Arc<ConnectionControl>) {
        self.bind_control(control);
    }

    async fn conversation_segments_since(
        &self,
        device: &str,
        after: u64,
    ) -> Option<Vec<(u64, u64)>> {
        self.list_conv_segments(device, after).await
    }

    async fn segment_batch(
        &self,
        stream: StreamName,
        device: &str,
        segments: &[(u64, u64)],
    ) -> Option<Vec<Vec<u8>>> {
        self.read_segment_batch(stream, device, segments).await
    }

    fn subscribe(&self, device: &str) -> Option<watch::Receiver<RemoteUpdates>> {
        Some(self.watch_changes(device))
    }

    async fn protected_root(&self) -> Option<String> {
        self.resolved_root().await.ok()
    }

    async fn close(&self) {
        SftpStorage::close(self).await;
    }
}

pub trait BackendFactory: Send + Sync {
    /// 按配置构造后端。**不做网络 IO**（SFTP 惰性连接）。`secret` 是 WebDAV 的应用密码，SFTP 忽略。
    fn build(
        &self,
        config: &StorageConfig,
        secret: Option<&str>,
    ) -> Result<Arc<dyn Backend>, StorageError>;
}

pub struct ProductionBackends {
    ssh: SshManager,
    connections: JsonStore<ConnectionStore>,
}

impl ProductionBackends {
    pub fn new(ssh: SshManager, connections: JsonStore<ConnectionStore>) -> Self {
        Self { ssh, connections }
    }
}

impl BackendFactory for ProductionBackends {
    fn build(
        &self,
        config: &StorageConfig,
        secret: Option<&str>,
    ) -> Result<Arc<dyn Backend>, StorageError> {
        match config {
            StorageConfig::WebDav {
                url,
                username,
                root,
            } => Ok(Arc::new(WebDavStorage::new(
                url,
                username,
                secret.unwrap_or(""),
                root,
            )?)),
            StorageConfig::Sftp {
                connection_id,
                root,
            } => Ok(Arc::new(SftpStorage::for_saved_connection(
                self.ssh.clone(),
                self.connections.clone(),
                connection_id,
                root,
            ))),
        }
    }
}

/// 测试用：所有设备共用同一个 `MemoryStorage`（= 同一个云端）。
pub struct MemoryBackends {
    pub storage: MemoryStorage,
}

impl BackendFactory for MemoryBackends {
    fn build(
        &self,
        _config: &StorageConfig,
        _secret: Option<&str>,
    ) -> Result<Arc<dyn Backend>, StorageError> {
        Ok(Arc::new(self.storage.clone()))
    }
}
