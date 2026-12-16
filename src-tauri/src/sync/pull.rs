//! 拉取前的目录查询。只共用本轮成功读到的设备列表，下一轮重新发现设备。
//! 并发只用于只读请求。按原有流、设备、序号顺序交给引擎，失败也在对应的位置处理。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::StreamExt;

use super::backends::{Backend, RemoteUpdates};
use super::core::crypto::CryptoError;
use super::core::format::{self, is_valid_device_id, DEVICES_DIR};
use super::core::FileKind;
use super::storage::{RemoteEntry, StorageError};
use super::store::{Cursor, PersistedState, StreamName};

#[derive(Default)]
pub(super) struct PullReport {
    pub needs_upgrade: bool,
    pub soft_errors: Vec<String>,
    /// 只在完整读完一片、后面还有段时连发。读到一半出错不能对着坏文件空转。
    pub follow_up: bool,
    /// 确实吸收了快照或增量，空目录、缺文件和不认识的格式都不算。
    pub received: bool,
}

pub(super) type PeerListings = Vec<Result<PeerFiles, StorageError>>;

/// 一批密文只代替网络读取。仍由原来的有序下载循环逐段验密、解码、应用和记账。
pub(super) async fn segment_inputs<'a>(
    backend: &Arc<dyn Backend>,
    stream: StreamName,
    device: &str,
    segments: &'a [(u64, u64)],
) -> impl Iterator<Item = (u64, u64, Option<Vec<u8>>)> + 'a {
    let mut batch = backend
        .segment_batch(stream, device, segments)
        .await
        .filter(|parts| parts.len() == segments.len())
        .unwrap_or_default()
        .into_iter();
    segments
        .iter()
        .map(move |&(seq, size)| (seq, size, batch.next()))
}

/// 目录里的大小只是提示。若服务端恰好在错误的大小处短读，验密会失败，
/// 此时用原来的 EOF 读法复核一次。格式过新或已验密的坏 JSON 不重试。
pub(super) async fn read_segment<T>(
    backend: &Arc<dyn Backend>,
    path: &str,
    size: u64,
    prefetched: Option<Vec<u8>>,
    decode: impl Fn(&[u8]) -> Result<T, format::FormatError>,
) -> Result<Option<(u64, Result<T, format::FormatError>)>, StorageError> {
    let bytes = match prefetched {
        Some(data) => data,
        None => match backend.get_sized(path, size).await? {
            Some(data) => data,
            None => return Ok(None),
        },
    };
    let decoded = decode(&bytes);
    if size != 0
        && size == bytes.len() as u64
        && matches!(
            decoded,
            Err(format::FormatError::Crypto(
                CryptoError::Decrypt | CryptoError::BadEnvelope
            ))
        )
    {
        return Ok(backend
            .get(path)
            .await?
            .map(|full| (full.len() as u64, decode(&full))));
    }
    Ok(Some((bytes.len() as u64, decoded)))
}

type Directories = BTreeMap<StreamName, BTreeSet<String>>;

/// 只记录从上次拉取以来变过的目录。一条不完整的通知就足以让整批改走完整发现。
#[derive(Default)]
pub(super) struct RemotePull {
    full: bool,
    dirs: Directories,
    segments: BTreeMap<(StreamName, String), (u64, u64)>,
}

impl RemotePull {
    pub fn observe(
        &mut self,
        state: &PersistedState,
        old: &RemoteUpdates,
        new: &RemoteUpdates,
    ) -> bool {
        self.full |= new.revisions.iter().any(|(stream, rev)| {
            state.stream_enabled(*stream) && old.revisions.get(stream) != Some(rev)
        });
        for (key @ (stream, id), rev) in &new.peers {
            if old.peers.get(key) == Some(rev)
                || !state.stream_enabled(*stream)
                || id == &state.device_id
            {
                continue;
            }
            // 只用本机已见过、格式合法的设备标识拼目录。新设备可能同时带来多档数据。
            if !is_valid_device_id(id) || !state.devices.contains_key(id) {
                self.full = true;
                break;
            }
            // 同一目录收到多条通知（包括 watch 合并掉的）时，不能只取最后一条。
            let first = self.dirs.entry(*stream).or_default().insert(id.clone());
            let previous = old.peers.get(key).copied().unwrap_or_default();
            if first && previous.wrapping_add(1) == *rev {
                if let Some(hint) = new.segments.get(key) {
                    self.segments.insert(key.clone(), *hint);
                }
            } else {
                self.segments.remove(key);
            }
        }
        self.full || !self.dirs.is_empty()
    }

    pub fn targets(self, state: &PersistedState) -> Option<Self> {
        if self.full || self.dirs.is_empty() || state.stream(StreamName::Sec).merge_pending {
            return None;
        }
        Some(self)
    }
}

pub(super) struct PeerFiles {
    pub device: String,
    pub cursor: Cursor,
    pub snapshot: Option<u64>,
    /// 序号和密文字节数。已读过的段在列目录时就丢弃，不参与排序。
    pub segments: Vec<(u64, u64)>,
}

impl PeerFiles {
    fn from_entries(
        stream: StreamName,
        device: String,
        cursor: Cursor,
        entries: Vec<RemoteEntry>,
    ) -> Self {
        // 配置流会压缩并清掉旧段，必须看新快照。其它流建立基线后只收增量。
        let use_snapshot = stream == StreamName::Config || !cursor.initialized;
        let mut snapshot = None;
        let mut segments = Vec::new();
        for entry in entries {
            if entry.is_dir {
                if use_snapshot && stream != StreamName::Config {
                    if let Some(seq) = snapshot_dir_seq(&entry.name).filter(|s| *s > cursor.seg) {
                        snapshot = snapshot.max(Some(seq));
                    }
                }
                continue;
            }
            // 各条流的单文件名相同，直接解析文件名，避免为每个历史段拼接、再拆解完整路径。
            match format::parse_file_name(&entry.name) {
                Some((FileKind::Segment, seq)) if seq > cursor.seg => {
                    segments.push((seq, entry.size));
                }
                Some((FileKind::Snapshot, seq))
                    if use_snapshot && stream != StreamName::Conv && seq > cursor.seg =>
                {
                    snapshot = snapshot.max(Some(seq));
                }
                _ => {}
            }
        }
        if let Some(latest) = snapshot {
            segments.retain(|(seq, _)| *seq > latest);
        }
        segments.sort_unstable_by_key(|&(seq, _)| seq);
        segments.dedup_by_key(|(seq, _)| *seq);
        Self {
            device,
            cursor,
            snapshot,
            segments,
        }
    }
}

fn snapshot_dir_seq(name: &str) -> Option<u64> {
    let num = name
        .strip_prefix("checkpoint-")
        .or_else(|| name.strip_prefix("snap-"))?;
    if !num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    num.parse().ok()
}

/// 只列开启、有驱动且未失败的流。不能用对端旧文件头里的档位判断目录是否存在。
pub(super) async fn list_round(
    backend: &Arc<dyn Backend>,
    state: &PersistedState,
    streams: &[StreamName],
    targets: Option<&RemotePull>,
) -> BTreeMap<StreamName, PeerListings> {
    let mut result = BTreeMap::new();
    let mut peers = None;
    let mut requests = Vec::new();
    for &stream in streams {
        let listings = result.entry(stream).or_insert_with(Vec::new);
        if targets.is_none() && peers.is_none() {
            match backend.list(DEVICES_DIR).await {
                Ok(entries) => {
                    let ids: BTreeSet<_> = entries
                        .into_iter()
                        .filter(|e| {
                            e.is_dir && is_valid_device_id(&e.name) && e.name != state.device_id
                        })
                        .map(|e| e.name)
                        .collect();
                    peers = Some(ids);
                }
                Err(e) => {
                    // 不共用失败结果。下一条流仍有机会单独重试。
                    listings.push(Err(e));
                    continue;
                }
            }
        }
        let Some(selected) = targets.map_or_else(|| peers.as_ref(), |pull| pull.dirs.get(&stream))
        else {
            continue;
        };
        let progress = state.stream(stream);
        for device in selected {
            let cursor = progress.cursors.get(device).cloned().unwrap_or_default();
            let hint = targets.and_then(|pull| pull.segments.get(&(stream, device.clone())));
            requests.push((stream, device.clone(), cursor, hint.copied()));
        }
    }

    let dirs = futures::stream::iter(requests)
        .map(|(stream, device, cursor, hint)| async move {
            // 配置必须发现压缩快照。其它流已有基线、只差紧邻的下一段时，可省去遍历
            // 整个历史目录。路径仍由本地构造，内容仍要正常下载、验密、落地才推进游标。
            if let Some((seq, size)) = hint {
                if stream != StreamName::Config
                    && cursor.initialized
                    && cursor.seg.checked_add(1) == Some(seq)
                {
                    return (
                        stream,
                        Ok(PeerFiles {
                            device,
                            cursor,
                            snapshot: None,
                            segments: vec![(seq, size)],
                        }),
                    );
                }
            }
            let files = backend
                .list(&stream.remote_dir(&device))
                .await
                .map(|entries| PeerFiles::from_entries(stream, device, cursor, entries));
            (stream, files)
        })
        .buffered(backend.parallel_reads().max(1));
    futures::pin_mut!(dirs);
    while let Some((stream, files)) = dirs.next().await {
        result.entry(stream).or_default().push(files);
    }
    result
}
