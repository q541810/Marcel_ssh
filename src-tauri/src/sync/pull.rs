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
    /// 文件列出后又读不到（例如对端正在压缩）。正常等下轮，但不能当作已追平。
    pub missing_file: bool,
    /// 只在完整读完一片、后面还有段时连发。读到一半出错不能对着坏文件空转。
    pub follow_up: bool,
    /// 确实吸收了快照或增量，空目录、缺文件和不认识的格式都不算。
    pub received: bool,
}

impl PullReport {
    pub fn is_complete(&self) -> bool {
        !self.missing_file && !self.follow_up && !self.needs_upgrade && self.soft_errors.is_empty()
    }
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
    /// 渠道地址与凭据同轮检查。对话仍然只查通知对应的目录。
    pub check_channels: bool,
    dirs: Directories,
    segments: BTreeMap<(StreamName, String), (u64, u64)>,
}

impl RemotePull {
    pub fn config_or_secret_changed(&self) -> bool {
        self.dirs.contains_key(&StreamName::Config) || self.dirs.contains_key(&StreamName::Sec)
    }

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
        if self.full
            || self.dirs.is_empty()
            || state.stream(StreamName::Sec).merge_pending
            || (state.tiers.conversation && state.stream(StreamName::Conv).merge_pending)
        {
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
        Self::ordered(device, cursor, snapshot, segments)
    }

    fn ordered(
        device: String,
        cursor: Cursor,
        snapshot: Option<u64>,
        mut segments: Vec<(u64, u64)>,
    ) -> Self {
        let after = snapshot.unwrap_or(cursor.seg);
        segments.retain(|(seq, _)| *seq > after);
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
        let targets = targets.filter(|pull| !pull.check_channels || stream == StreamName::Conv);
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
        // 云端优先重开时，最后一次上传旧版本的也可能是本机。仅在显式登记的这次
        // 复核中读取本机目录，仍走相同的验密、切片和进度持久化。
        if stream == StreamName::Conv && targets.is_none() {
            if let Some(cursor) = progress.cursors.get(&state.device_id) {
                requests.push((stream, state.device_id.clone(), cursor.clone(), None));
            }
        }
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
            // 对话历史可累积成上万段。已有基线的设备不再取快照，允许后端只列
            // 游标后的段。查询失败仍走原目录，首次加入必须能看到完整的检查点。
            if stream == StreamName::Conv && cursor.initialized {
                if let Some(segments) = backend
                    .conversation_segments_since(&device, cursor.seg)
                    .await
                {
                    return (
                        stream,
                        Ok(PeerFiles::ordered(device, cursor, None, segments)),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::storage::{MemoryStorage, SyncStorage};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Probe {
        storage: MemoryStorage,
        scans: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl SyncStorage for Probe {
        async fn list(&self, dir: &str) -> Result<Vec<RemoteEntry>, StorageError> {
            self.storage.list(dir).await
        }
        async fn get(&self, _: &str) -> Result<Option<Vec<u8>>, StorageError> {
            unreachable!()
        }
        async fn put(&self, _: &str, _: &[u8]) -> Result<(), StorageError> {
            unreachable!()
        }
        async fn delete(&self, _: &str) -> Result<(), StorageError> {
            unreachable!()
        }
        async fn probe(&self) -> Result<(), StorageError> {
            unreachable!()
        }
    }

    #[async_trait::async_trait]
    impl Backend for Probe {
        async fn conversation_segments_since(
            &self,
            device: &str,
            after: u64,
        ) -> Option<Vec<(u64, u64)>> {
            assert_eq!((device, after), ("peer", 9734));
            match self.scans.fetch_add(1, Ordering::SeqCst) {
                0 => Some(vec![(9742, 5), (9736, 3), (9736, 3)]),
                1 => Some(vec![]),
                _ => None, // 加速不可用，原来的列表必须接手。
            }
        }
    }

    #[tokio::test]
    async fn existing_conv_peers_can_skip_history_but_never_cache_or_skip_first_snapshot() {
        let probe = Arc::new(Probe::default());
        let backend: Arc<dyn Backend> = probe.clone();
        let cloud = &probe.storage;
        let mut state = PersistedState::default();
        let conv = StreamName::Conv;
        for seq in 1..=9734 {
            cloud.insert(&format!("devices/peer/conv/seg-{seq:012}.msync"), b"x");
        }
        cloud.insert("devices/peer/conv/seg-000000009736.msync", b"abc");
        cloud.insert("devices/peer/conv/seg-000000009742.msync", b"abcde");
        cloud.insert(
            "devices/peer/conv/checkpoint-000000009740/manifest.msync",
            b"x",
        );

        let mut first = list_round(&backend, &state, &[conv], None).await;
        let files = first.remove(&conv).unwrap().pop().unwrap().unwrap();
        assert_eq!(files.snapshot, Some(9740));
        assert_eq!(files.segments, [(9742, 5)]);
        let mut progress = state.stream(conv);
        progress.cursors.insert("peer".into(), Cursor::at(9734));
        state.set_stream(conv, progress);

        for round in 0..3 {
            cloud.clear_calls();
            let mut dirs = list_round(&backend, &state, StreamName::ALL, None).await;
            let files = dirs.remove(&conv).unwrap().pop().unwrap().unwrap();
            assert_eq!(files.cursor, Cursor::at(9734));
            assert_eq!(files.snapshot, None);
            if round == 1 {
                assert!(files.segments.is_empty());
            } else {
                assert_eq!(files.segments, [(9736, 3), (9742, 5)]);
            }
            let calls = cloud.calls();
            assert!(calls.contains(&"list devices/peer".into()));
            assert!(calls.contains(&"list devices/peer/sec".into()));
            assert_eq!(calls.contains(&"list devices/peer/conv".into()), round == 2);
        }
        assert_eq!(probe.scans.load(Ordering::SeqCst), 3);
    }
}
