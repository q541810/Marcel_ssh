//! 同步的「流」抽象：一台设备的远端目录分成几条互相独立的流，每条流有自己的序号、
//! 游标、压缩计数和 AAD 前缀。
//!
//! ```text
//! config  配置（一期，devices/<id>/seg-…）          恒为开
//! conv    对话与记忆（二期，devices/<id>/conv/…）   conversation 档
//! sec     机密（三期，devices/<id>/sec/…）          secret 档
//! ```
//!
//! 引擎只认 [`StreamDriver`]：捕获 → 上传 → 拉取 → 落地 → 再捕获 → 压缩，每一步都由驱动
//! 自己决定怎么做（配置流还是那套 JSON 叶子镜像，对话流是按行后写者赢，机密流是加密 op）。
//! 引擎负责**编排**：挑开着的流、按顺序调驱动、按流记账与报错——一条流失败不影响别的流。
//!
//! [`StreamRemote`] 是引擎交给驱动的远端只读视图：驱动只能按流拼好的路径与 AAD 读，
//! 拿不到 DK 本身。上传方向由引擎按 [`aad_tag_for`] 封包，驱动只给明文。
//!
//! 本模块的 `StreamName` / `TierSwitches` 定义在 [`crate::sync::store`]（账本按流存状态，
//! 依赖方向是 `streams → store`），这里原样再导出，契约里的 `sync::streams::StreamName` 照样可用。

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use std::sync::Arc;

use super::backends::Backend;
use super::core::crypto::DataKey;
use super::core::format::{self, FormatError};
use super::rows::AliasMap;
use super::storage::{RemoteEntry, StorageError};
use super::types::{HeldSummary, JoinStrategy};
use crate::error::AppError;

mod channel_capture;
pub mod config;
pub mod conv;
pub mod memory;
pub mod sec;
mod sec_channels;
pub(super) use channel_capture::{check_held_channels, hold_legacy_removals};
pub(super) use sec_channels::withdraw_held_channels;

pub use super::store::{StreamName, TierSwitches};
pub use config::ConfigStreamDriver;
pub use conv::{
    ConvDatabase, ConvDbHandle, ConvStreamDriver, ConvStreamFactory,
    CONV_TABLES,
};

/// 一个远端文件的种类（相对它所在的流）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamFileKind {
    Segment,
    Snapshot,
    /// 分包快照的索引（`conv/snap-<seq>/index.msync`）。
    SnapshotIndex,
    /// 分包快照的一个包（`conv/snap-<seq>/part-<i:04>.msync`）。
    SnapshotPart,
    /// 每台设备的对话保留声明（`conv/retention.msync`），不是数据段。
    Retention,
}

impl StreamFileKind {
    /// 分包快照才有 part。
    pub fn needs_part(self) -> bool {
        matches!(self, StreamFileKind::SnapshotPart)
    }
}

/// 引擎交给流的一张「远端只读视图」：只读、按流拼好 AAD。
#[async_trait]
pub trait StreamRemote: Send + Sync {
    /// 对端设备 id（AAD 用）。
    fn peer(&self) -> &str;
    /// 这条视图对应哪条流。
    fn stream(&self) -> StreamName;
    async fn list(&self, dir: &str) -> Result<Vec<RemoteEntry>, StorageError>;
    async fn get(&self, path: &str) -> Result<Option<Vec<u8>>, StorageError>;
    /// 仅在清单已校验时使用密文长度提示，读完仍要验证密文和明文摘要。
    async fn get_sized(&self, path: &str, _size: u64) -> Result<Option<Vec<u8>>, StorageError> {
        self.get(path).await
    }
    fn parallel_reads(&self) -> usize {
        1
    }
    /// 解密本流的一个文件。`part` 只有分页快照才用（`None` = 非分页）。
    fn open(
        &self,
        kind: StreamFileKind,
        seq: u64,
        part: Option<u32>,
        bytes: &[u8],
    ) -> Result<Vec<u8>, FormatError>;
}

/// 一次落地 / 捕获的结果。
#[derive(Default, Debug)]
pub struct StreamApplied {
    pub changed: bool,
    /// 落地后要随 `sync-data-applied` 告诉前端的会话 id（conv 用，其它留空）。
    pub conversation_ids: Vec<String>,
    /// 供 `sync_status` 显示的进度（首次加入时「已同步 N / 共 M 段对话」）。
    pub progress: Option<StreamProgress>,
}

/// 快照是否完整落地。游标只认 `Complete`，不能把「暂时没有读到」当成「已经同步」。
#[derive(Debug)]
pub enum SnapshotApplied {
    Complete(StreamApplied),
    Incomplete,
    Unsupported,
}

/// 驱动在长操作中及时报告真实阶段或已落地的状态，不等整轮成功。
pub enum StreamUpdate {
    Phase(super::types::SyncPhase),
    Progress(StreamName, super::types::SyncPhase, StreamProgress),
    SecretsChanged,
}

pub type StreamReporter = Arc<dyn Fn(StreamUpdate) + Send + Sync>;

/// `sync_status.streams[].progress`（契约第 8 节）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamProgress {
    pub done: usize,
    pub total: usize,
    pub label: String,
    /// 已接收 / 清单声明的密文字节数。增量没有预先总字节数时不填。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_done: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_total: Option<u64>,
}

impl StreamProgress {
    pub fn parts(done: usize, total: usize, label: impl Into<String>, bytes: Option<(u64, u64)>) -> Self {
        Self {
            done,
            total,
            label: label.into(),
            bytes_done: bytes.map(|(done, _)| done),
            bytes_total: bytes.map(|(_, total)| total),
        }
    }
}

/// 远端回收的保留声明。**只表达本机需求**：谁的目录就代表谁；不代替别的设备做决定。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConvRetention {
    pub format: u32,
    /// source device id → 本机仍需要的最旧检查点序号。缺少键等同于未知。
    pub needs: BTreeMap<String, u64>,
}

/// 读其他设备的保留声明。文件缺失 / 解不开 / 不认识的版本一律按「仍需要最旧历史」处理。
pub async fn read_peer_retention(
    remote: &dyn StreamRemote,
) -> Result<Option<ConvRetention>, AppError> {
    let path = format::conv_retention_path(remote.peer());
    let Some(sealed) = remote.get(&path).await? else {
        return Ok(None);
    };
    let plain = remote.open(StreamFileKind::Retention, 0, None, &sealed)?;
    let retention: ConvRetention = serde_json::from_slice(&plain)
        .map_err(|e| AppError::Other(format!("保留声明无法解析：{e}")))?;
    if retention.format != 1 {
        return Ok(None);
    }
    Ok(Some(retention))
}

/// 判断哪些本机旧检查点可以回收。
///
/// `source_device` 是这些检查点所在的本机设备 id。每个对端都必须在保留声明里
/// 明确给出这个 source 的需求上界，缺失 / 0 / 声明无法读取都不会回收任何文件。
pub fn reclaimable_checkpoints(
    source_device: &str,
    own_published: &[u64],
    peers: &[Option<ConvRetention>],
) -> Vec<u64> {
    if own_published.len() <= 1 || peers.iter().any(|p| p.is_none()) {
        return Vec::new();
    }
    let Some(latest) = own_published.iter().copied().max() else {
        return Vec::new();
    };
    let mut oldest_needed = u64::MAX;
    for retention in peers.iter().flatten() {
        let Some(&needed) = retention.needs.get(source_device) else {
            return Vec::new();
        };
        if needed == 0 {
            return Vec::new();
        }
        oldest_needed = oldest_needed.min(needed);
    }
    own_published
        .iter()
        .copied()
        .filter(|seq| *seq != latest && *seq < oldest_needed)
        .collect()
}

/// 快照的远端布局：单文件（配置 / 机密）还是目录 + 分包（对话）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StreamSnapshotLayout {
    /// `devices/<id>[/sec]/snap-<seq>.msync`
    SingleFile,
    /// `devices/<id>/conv/snap-<seq>/…`（`files` 的 key 是相对这个目录的名字）
    #[default]
    Directory,
}

/// `make_snapshot` 的产物：文件名（相对快照目录）→ 明文。
pub struct StreamSnapshot {
    pub files: BTreeMap<String, Vec<u8>>,
    pub total_items: usize,
    /// 新版对话快照：数据包先就位，引擎最后发布 manifest；旧配置流仍为 Legacy。
    pub publication: SnapshotPublication,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SnapshotPublication {
    #[default]
    Legacy,
    CommittedManifest,
}

/// 新快照的最终清单。路径使用 `checkpoint-<seq>`，与旧 `snap-<seq>` 隔离。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotManifest {
    pub format: u32,
    pub kind: String,
    pub device: String,
    pub seq: u64,
    pub parts: Vec<SnapshotManifestPart>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotManifestPart {
    pub index: u32,
    /// 明文段长度。
    pub bytes: u64,
    /// 暂存与下载预算使用的密文长度。
    pub sealed_bytes: u64,
    /// SHA-256（明文 / 密文），均非密钥，仅用于完整性。
    pub plain_sha256: String,
    pub sealed_sha256: String,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn validate_snapshot_manifest(
    manifest: &SnapshotManifest,
    peer: &str,
    seq: u64,
) -> Result<(), AppError> {
    if manifest.format > 1 {
        return Err(AppError::Other("对话检查点来自更新版本，请升级应用。".into()));
    }
    if manifest.format != 1
        || manifest.kind != "conv-checkpoint"
        || manifest.device != peer
        || manifest.seq != seq
        || manifest.parts.is_empty()
    {
        return Err(AppError::Other("对话检查点清单与它所在的位置不一致。".into()));
    }
    for (expected, part) in manifest.parts.iter().enumerate() {
        if part.index != expected as u32
            || part.plain_sha256.len() != 64
        {
            return Err(AppError::Other("对话检查点的分包清单不完整。".into()));
        }
    }
    if manifest.parts.iter().any(|p| p.sealed_bytes > 0) {
        if manifest
            .parts
            .iter()
            .any(|p| p.sealed_bytes == 0 || p.sealed_sha256.len() != 64)
        {
            return Err(AppError::Other("对话检查点的密文摘要不完整。".into()));
        }
    }
    Ok(())
}


#[async_trait]
pub trait StreamDriver: Send + Sync {
    fn name(&self) -> StreamName;

    /// 这条流自己的账本（序号、对每台设备的游标、压缩计数、是否落地过）。
    ///
    /// **引擎是权威**：序号由引擎分配、游标由引擎推进、压缩计数由引擎累加，都写在
    /// `state.json` 里。驱动只是在构造时拿到一份起始状态（`StreamDriverFactory::create`），
    /// 需要自己记内部进度时覆盖这两个方法把状态同步回来；不需要就保持默认（空实现）。
    fn state(&self) -> super::store::StreamState {
        super::store::StreamState::default()
    }

    fn set_state(&mut self, _state: super::store::StreamState) {}

    fn has_deferred_rows(&self) -> bool {
        false
    }

    /// 捕获本机改动，返回待上传的明文段（已序列化 JSON，每段 ≤ 1 MB）。
    /// 返回空 = 没有改动。**上传成功、账本落盘之后**引擎才调 `ack_capture`。
    ///
    /// 约定：第 1 段用序号 `state.seq + 1`、第 2 段 `state.seq + 2`……（引擎上传时按同样顺序
    /// 递增并写进账本）。驱动要把序号写进明文 JSON 里——这样段的身份（AAD、文件名、内容自称
    /// 的 seq）始终一致。
    async fn capture(&mut self) -> Result<Vec<Vec<u8>>, AppError>;

    /// 配置和机密分流。每次捕获和落地前重新绑定渠道目录，不能沿用本轮开始时的旧快照。
    fn set_channel_context(
        &mut self,
        _settings: &crate::data::JsonStore<crate::config::settings::AppSettings>,
        _ledger: &super::ledger::Ledger,
    ) {
    }

    /// 配置上传后仍有未发布的地址或删除时，连同依赖它的凭据一起留待重试。
    async fn defer_unpublished_channels(
        &mut self,
        _pending_config: &[super::core::Op],
        _segments: &mut Vec<Vec<u8>>,
    ) -> Result<(), AppError> {
        Ok(())
    }

    async fn ack_capture(&mut self) -> Result<(), AppError> {
        Ok(())
    }

    /// 全量导出（首次开启该档 / 服务端还没有本机数据时）：返回若干明文段。
    async fn export_full(&mut self) -> Result<Vec<Vec<u8>>, AppError>;

    /// 首次打开该档时按 [`JoinStrategy`] 导出本机已有数据。
    ///
    /// 默认：`Cloud`（以云端为准）不上传本机已有内容、也不删它——本机内容原样留着，只是不参与同步；
    /// 其余走 [`Self::export_full`]。有本机待传队列的驱动还要自行处理积压的改动。
    async fn export_full_for_join(
        &mut self,
        strategy: JoinStrategy,
    ) -> Result<Vec<Vec<u8>>, AppError> {
        match strategy {
            JoinStrategy::Cloud => Ok(Vec::new()),
            _ => self.export_full().await,
        }
    }

    /// 落地一个远端增量段（明文 JSON）。只更新这条流的镜像 / 缓存；真正写进本机数据的时机
    /// 由 [`Self::land`] 统一决定（配置流要等所有设备读完再一次性对齐，行为与一期一致）。
    async fn apply_segment(&mut self, plain: &[u8]) -> Result<StreamApplied, AppError>;

    /// 引擎读取远端增量的入口。默认先验版本；只有在解析时已校验版本、校验失败
    /// 绝不会修改时钟或本机数据的驱动才可以合并这两步。
    async fn apply_remote_segment(&mut self, plain: &[u8]) -> Result<StreamApplied, AppError> {
        format::check_format(plain)?;
        self.apply_segment(plain).await
    }

    /// 把已吸收的远端改动写进本机数据。引擎在拉取完所有设备后调用一次。
    /// 依赖渠道地址的新凭据只在本轮完整检查配置并成功落地设置后应用。
    async fn land(&mut self, _settings_ready: bool) -> Result<StreamApplied, AppError> {
        Ok(StreamApplied::default())
    }

    /// 本机增量段攒够 `COMPACT_AFTER_SEGS` 后调用，生成快照。`None` = 这条流不做快照。
    /// 对话检查点可直接按现有导出遍历打包；旧配置快照维持原样。
    async fn make_snapshot(&mut self) -> Result<Option<StreamSnapshot>, AppError> {
        Ok(None)
    }

    /// 游标已成功写入账本，驱动才能删除已合并的密文暂存。
    async fn ack_snapshot(&mut self, _peer: &str, _seq: u64) -> Result<(), AppError> {
        Ok(())
    }

    /// 快照的远端布局。配置流是单文件，对话流是分包目录。
    fn snapshot_layout(&self) -> StreamSnapshotLayout {
        StreamSnapshotLayout::Directory
    }

    /// 引擎拿到 DK 之后补进**已经构造好的**驱动。
    ///
    /// 每轮开头引擎先构造驱动（那时还没取 DK），再去取后端与 DK。不补这一步的话，
    /// 需要 DK 的活（私钥落地、图片下载）在「重启后的第一轮」会被整轮跳过——
    /// 表现为「刚启动时同步总要跑两轮才补齐」。默认什么都不做。
    fn set_data_key(&mut self, _dk: &DataKey) {}

    /// 引擎拿到存储后端之后补进已经构造好的驱动（图片 / 私钥 blob 上传下载用）。
    /// 与 `set_data_key` 同理：构造驱动时后端可能还没建好。默认什么都不做。
    fn set_backend(&mut self, _backend: Arc<dyn super::backends::Backend>) {}

    /// 拉取并落地远端快照。driver 自己决定要不要分包、按什么顺序拉。
    /// `remote` 只读；`index_seq` 是该快照的序号。
    async fn apply_snapshot(
        &mut self,
        remote: &dyn StreamRemote,
        index_seq: u64,
    ) -> Result<SnapshotApplied, AppError> {
        let _ = (remote, index_seq);
        Ok(SnapshotApplied::Unsupported)
    }
}

/// 二、三期的流驱动构造器：引擎构造时登记进 `SyncDeps::stream_drivers`。
///
/// 每轮开始时引擎把账本里这条流的 `StreamState` 交给它构造一个驱动，结束后再取回来写回。
/// T0 只有配置流的驱动（引擎内部直接构造），这个列表为空。
pub trait StreamDriverFactory: Send + Sync {
    fn name(&self) -> StreamName;

    /// 每轮构造驱动之前，引擎把「这一轮本机是谁」告诉工厂（设备 id、连接别名、在跑判定、
    /// 墙钟）。为什么不让 `create` 多传参数：`create` 的签名是 T0 定死的，而工厂是跨轮存活的
    /// 单例——放一个 `set_context` 比改签名对其它任务的冲击小。
    fn set_context(&self, ctx: &StreamDriverContext) {
        let _ = ctx;
    }

    /// 引擎在拿到存储后端之后注入（上传图片 / 私钥 blob 用）。不起作用就保持默认。
    fn set_backend(&self, backend: Arc<dyn super::backends::Backend>) {
        let _ = backend;
    }

    /// `dk` 只有引擎在「需要封包 / 解本机镜像」的阶段才给得出（捕获阶段可能是 `None`）。
    fn create(
        &self,
        state: super::store::StreamState,
        dk: Option<DataKey>,
    ) -> Result<Box<dyn StreamDriver>, AppError>;

    /// 这条流有多少待上传内容（`sync_status.streams[].pending`）。
    ///
    /// 二三期的段在驱动手里（磁盘上的 changelog / 基线差），引擎数不到；默认 0 = 界面
    /// 不显示这条流的待上传量。
    fn pending(&self) -> usize {
        0
    }

    /// 这条流扣住等用户确认的大量删除（`SyncStatus.held`）。
    fn held(&self) -> Vec<HeldSummary> {
        Vec::new()
    }

    /// 用户在同步面板点了「放行（accept）/ 撤销」。只有二三期的流需要。
    fn confirm_held(&self, accept: bool) {
        let _ = accept;
    }
}

/// 引擎交给工厂的「这一轮的本机上下文」。
///
/// 用 `Arc<dyn Fn>` 而不是具体类型：`streams` 是纯逻辑层，不该认识 `AppState`（那是
/// `lib.rs` 的接线问题）。测试里注入一个永远 false 的闭包就够。
#[derive(Clone)]
pub struct StreamDriverContext {
    /// 本机设备 id（段头的 `device` 字段、HLC 的兜底）。
    pub device: String,
    /// 连接 id 别名（上传前换算成云端 id，落地后再换算回来）。
    pub aliases: AliasMap,
    /// 「这段对话有任务在跑或在压缩」。conv 流据此把对它的远端改动挂起。
    pub running: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    /// 当前墙钟（毫秒）。测试注入可控时钟。
    pub now_ms: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// 长操作（分包快照）中途报告进度。引擎给的是一个直接更新共享视图 + 发事件的闭包
    /// ——否则一轮同步跑几分钟，界面上的「正在同步对话 N / M」永远停在 0。
    pub progress: Option<StreamReporter>,
}

impl std::fmt::Debug for StreamDriverContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamDriverContext")
            .field("device", &self.device)
            .field("aliases", &self.aliases)
            .finish_non_exhaustive()
    }
}

impl StreamDriverContext {
    /// 测试 / 无别名场景的简洁构造。
    pub fn new(device: impl Into<String>, now_ms: Arc<dyn Fn() -> u64 + Send + Sync>) -> Self {
        Self {
            device: device.into(),
            aliases: AliasMap::default(),
            running: Arc::new(|_| false),
            now_ms,
            progress: None,
        }
    }
}

/// 一条流的 AAD tag（契约第 2 节）。引擎用它封包 / 解释远端文件名。
pub fn aad_tag_for(stream: StreamName, kind: StreamFileKind) -> &'static str {
    use super::core::crypto::aad_tag;
    match (stream, kind) {
        (StreamName::Config, StreamFileKind::Segment) => aad_tag::CONFIG_SEG,
        (StreamName::Config, StreamFileKind::Snapshot) => aad_tag::CONFIG_SNAP,
        (StreamName::Conv, StreamFileKind::Segment) => aad_tag::CONV_SEG,
        (StreamName::Conv, StreamFileKind::SnapshotIndex) => aad_tag::CONV_SNAP_INDEX,
        (StreamName::Conv, StreamFileKind::SnapshotPart) => aad_tag::CONV_SNAP_PART,
        (StreamName::Conv, StreamFileKind::Retention) => aad_tag::CONV_RETENTION,
        // 对话流只用分包快照；单文件快照的 tag 不存在，归到索引（不会被用到）
        (StreamName::Conv, StreamFileKind::Snapshot) => aad_tag::CONV_SNAP_INDEX,
        (StreamName::Sec, StreamFileKind::Segment) => aad_tag::SEC_SEG,
        (StreamName::Sec, StreamFileKind::Snapshot) => aad_tag::SEC_SNAP,
        (StreamName::Sec, StreamFileKind::SnapshotIndex)
        | (StreamName::Sec, StreamFileKind::SnapshotPart)
        | (StreamName::Sec, StreamFileKind::Retention) => aad_tag::SEC_SNAP,
        // 配置流从不用分包快照（单文件）。给个同流 tag 而不是 panic：真被误用时 AAD 仍限在本流内。
        (StreamName::Config, StreamFileKind::SnapshotIndex)
        | (StreamName::Config, StreamFileKind::SnapshotPart)
        | (StreamName::Config, StreamFileKind::Retention) => aad_tag::CONFIG_SNAP,
    }
}

/// 按流 + 文件种类把明文封成远端文件（AAD 由 [`aad_tag_for`] 决定）。
pub fn seal_stream_file(
    dk: &DataKey,
    stream: StreamName,
    kind: StreamFileKind,
    device: &str,
    seq: u64,
    part: Option<u32>,
    plain: &[u8],
) -> Result<Vec<u8>, FormatError> {
    let tag = aad_tag_for(stream, kind);
    match (kind, part) {
        (StreamFileKind::SnapshotPart, Some(p)) => {
            format::seal_json_part(dk, tag, device, seq, p, plain)
        }
        _ => format::seal_json(dk, tag, device, seq, plain),
    }
}

/// 这条流的远端目录（相对同步根目录）。
pub fn remote_dir(stream: StreamName, device: &str) -> String {
    stream.remote_dir(device)
}

/// 远端只读视图：把某个对端设备在某条流下的文件读出来并**按这条流的 AAD 解密**。
///
/// 驱动拿不到 DK 本身，只能按 `kind` / `seq` / `part` 请求解密——AAD 由这里统一拼，
/// 所以一条流不可能解出另一条流的文件。
pub struct BackendStreamRemote {
    backend: Arc<dyn Backend>,
    dk: DataKey,
    peer: String,
    stream: StreamName,
}

impl BackendStreamRemote {
    pub fn new(backend: Arc<dyn Backend>, dk: DataKey, peer: String, stream: StreamName) -> Self {
        Self {
            backend,
            dk,
            peer,
            stream,
        }
    }
}

#[async_trait]
impl StreamRemote for BackendStreamRemote {
    fn peer(&self) -> &str {
        &self.peer
    }

    fn stream(&self) -> StreamName {
        self.stream
    }

    async fn list(&self, dir: &str) -> Result<Vec<RemoteEntry>, StorageError> {
        self.backend.list(dir).await
    }

    async fn get(&self, path: &str) -> Result<Option<Vec<u8>>, StorageError> {
        self.backend.get(path).await
    }

    async fn get_sized(&self, path: &str, size: u64) -> Result<Option<Vec<u8>>, StorageError> {
        self.backend.get_sized(path, size).await
    }

    fn parallel_reads(&self) -> usize {
        self.backend.parallel_reads()
    }

    fn open(
        &self,
        kind: StreamFileKind,
        seq: u64,
        part: Option<u32>,
        bytes: &[u8],
    ) -> Result<Vec<u8>, FormatError> {
        let tag = aad_tag_for(self.stream, kind);
        match (kind, part) {
            (StreamFileKind::SnapshotPart, Some(p)) => {
                format::open_json_part(&self.dk, tag, &self.peer, seq, p, bytes)
            }
            _ => format::open_json(&self.dk, tag, &self.peer, seq, bytes),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_names_and_dirs_match_the_contract() {
        assert_eq!(StreamName::Config.as_str(), "config");
        assert_eq!(StreamName::Conv.as_str(), "conv");
        assert_eq!(StreamName::Sec.as_str(), "sec");
        assert_eq!(StreamName::Config.remote_dir("d"), "devices/d");
        assert_eq!(StreamName::Conv.remote_dir("d"), "devices/d/conv");
        assert_eq!(StreamName::Sec.remote_dir("d"), "devices/d/sec");
        assert_eq!(StreamName::Config.dir_suffix(), None);
        assert_eq!(StreamName::Conv.dir_suffix(), Some("conv"));
        assert_eq!(StreamName::Sec.dir_suffix(), Some("sec"));
        assert_eq!(StreamName::Config.tier(), crate::data::SyncTier::Config);
        assert_eq!(StreamName::Conv.tier(), crate::data::SyncTier::Conversation);
        assert_eq!(StreamName::Sec.tier(), crate::data::SyncTier::Secret);
        assert_eq!(StreamName::ALL.len(), 3);
        assert_eq!(remote_dir(StreamName::Conv, "d"), "devices/d/conv");
    }

    #[test]
    fn every_stream_file_kind_has_a_distinct_aad_tag() {
        // 同一个流内，段与快照必须用不同的 tag；不同流的同名种类也要不同
        let tags = [
            aad_tag_for(StreamName::Config, StreamFileKind::Segment),
            aad_tag_for(StreamName::Config, StreamFileKind::Snapshot),
            aad_tag_for(StreamName::Conv, StreamFileKind::Segment),
            aad_tag_for(StreamName::Conv, StreamFileKind::SnapshotIndex),
            aad_tag_for(StreamName::Conv, StreamFileKind::SnapshotPart),
            aad_tag_for(StreamName::Sec, StreamFileKind::Segment),
            aad_tag_for(StreamName::Sec, StreamFileKind::Snapshot),
        ];
        let unique: std::collections::BTreeSet<&str> = tags.iter().copied().collect();
        assert_eq!(unique.len(), tags.len(), "AAD tag 有重复: {tags:?}");
        assert_eq!(
            aad_tag_for(StreamName::Config, StreamFileKind::Segment),
            "seg"
        );
        assert_eq!(
            aad_tag_for(StreamName::Conv, StreamFileKind::SnapshotPart),
            "conv-snap-part"
        );
    }

    #[test]
    fn progress_serializes_camel_case() {
        let p = StreamProgress {
            done: 3,
            total: 10,
            label: "正在同步对话".into(),
            bytes_done: None,
            bytes_total: None,
        };
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            serde_json::json!({"done": 3, "total": 10, "label": "正在同步对话"})
        );
    }

    #[test]
    fn checkpoint_retention_never_drops_history_a_peer_still_needs() {
        let r = |needs: &[(&str, u64)]| ConvRetention {
            format: 1,
            needs: needs.iter().map(|(device, seq)| ((*device).into(), *seq)).collect(),
        };
        assert_eq!(
            reclaimable_checkpoints("source", &[3, 7, 12], &[Some(r(&[("source", 12)]))]),
            vec![3, 7],
            "对端声明 source 已越过 12，更旧检查点可以回收"
        );
        assert_eq!(
            reclaimable_checkpoints("source", &[3, 7, 12], &[Some(r(&[("source", 3)]))]),
            Vec::<u64>::new(),
            "对端还需要 3 起的检查点，一个都不能删"
        );
        assert_eq!(
            reclaimable_checkpoints(
                "source",
                &[3, 7, 12],
                &[Some(r(&[("source", 12)])), Some(r(&[("source", 7)]))],
            ),
            vec![3],
            "多个对端取最保守的需求阈值"
        );
        assert_eq!(
            reclaimable_checkpoints("source", &[3, 7, 12], &[Some(r(&[]))]),
            Vec::<u64>::new(),
            "缺少本机来源声明时必须保守保留"
        );
        assert_eq!(
            reclaimable_checkpoints("source", &[3, 7, 12], &[None]),
            Vec::<u64>::new(),
            "旧设备没有保留声明时必须保守保留"
        );
        assert_eq!(
            reclaimable_checkpoints("source", &[12], &[Some(r(&[("source", 12)]))]),
            Vec::<u64>::new(),
            "唯一一份已提交检查点永远保留"
        );
    }
}
