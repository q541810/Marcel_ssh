//! 对话快照发布：同一目录的数据包互相独立，只有最后一个文件能让整份快照对读端可见。

use futures::stream::{FuturesUnordered, StreamExt};

use super::core::{crypto::DataKey, format};
use super::storage::SyncStorage;
use super::store::StreamName;
use super::streams::{
    seal_stream_file, sha256_hex, validate_snapshot_manifest, SnapshotManifest,
    SnapshotPublication, StreamFileKind, StreamSnapshot,
};
use crate::error::AppError;

pub(super) async fn publish(
    backend: &dyn SyncStorage,
    dk: &DataKey,
    device: &str,
    seq: u64,
    mut snapshot: StreamSnapshot,
) -> Result<(), AppError> {
    let (dir, marker) = match snapshot.publication {
        SnapshotPublication::CommittedManifest => (
            format::committed_snapshot_dir(device, seq),
            "manifest.msync",
        ),
        SnapshotPublication::Legacy => (
            format::snapshot_dir(device, format::RemoteStream::Conv, seq),
            "index.msync",
        ),
    };
    let mut index = snapshot
        .files
        .remove(marker)
        .ok_or_else(|| AppError::Other(format!("对话快照缺少 {marker}")))?;
    let mut manifest = if snapshot.publication == SnapshotPublication::CommittedManifest {
        let manifest: SnapshotManifest = serde_json::from_slice(&index)
            .map_err(|e| AppError::Other(format!("检查点清单无效：{e}")))?;
        validate_snapshot_manifest(&manifest, device, seq)?;
        if manifest.parts.len() != snapshot.files.len() {
            return Err(AppError::Other("检查点分包数量与清单不一致".into()));
        }
        Some(manifest)
    } else {
        None
    };

    // 逐包取走明文，封好后即可释放。清单补齐密文摘要后只封一次。
    let mut parts = Vec::with_capacity(snapshot.files.len());
    for (filename, plain) in snapshot.files {
        let part = filename
            .strip_prefix("part-")
            .and_then(|s| s.strip_suffix(".msync"))
            .and_then(|s| s.parse::<u32>().ok())
            .ok_or_else(|| AppError::Other("快照分包名无效".into()))?;
        let sealed = seal_stream_file(
            dk,
            StreamName::Conv,
            StreamFileKind::SnapshotPart,
            device,
            seq,
            Some(part),
            &plain,
        )?;
        if let Some(manifest) = &mut manifest {
            let entry = manifest
                .parts
                .get_mut(part as usize)
                .filter(|p| p.index == part && filename == format!("part-{part:04}.msync"))
                .ok_or_else(|| AppError::Other("检查点包号不连续".into()))?;
            if entry.bytes != plain.len() as u64 || entry.plain_sha256 != sha256_hex(&plain) {
                return Err(AppError::Other("检查点包摘要与明文不一致".into()));
            }
            entry.sealed_bytes = sealed.len() as u64;
            entry.sealed_sha256 = sha256_hex(&sealed);
        }
        parts.push((format!("{dir}/{filename}"), sealed));
    }
    if let Some(manifest) = manifest {
        index = serde_json::to_vec(&manifest)
            .map_err(|e| AppError::Other(format!("序列化检查点清单失败：{e}")))?;
    }
    let sealed_index = seal_stream_file(
        dk,
        StreamName::Conv,
        StreamFileKind::SnapshotIndex,
        device,
        seq,
        None,
        &index,
    )?;
    upload_parts(backend, parts).await?;
    backend
        .put(&format!("{dir}/{marker}"), &sealed_index)
        .await?;
    Ok(())
}

async fn upload_parts(
    backend: &dyn SyncStorage,
    parts: Vec<(String, Vec<u8>)>,
) -> Result<(), AppError> {
    let mut writes = parts
        .into_iter()
        .map(|(path, sealed)| async move { backend.put(&path, &sealed).await });
    // 首包负责建目录，避免并发 PUT 都遇到父目录不存在、各自重建整条路径。
    if let Some(first) = writes.next() {
        first.await?;
    }
    let parallel = backend.parallel_writes().max(1);
    let mut active: FuturesUnordered<_> = writes.by_ref().take(parallel).collect();
    while let Some(result) = active.next().await {
        if let Err(err) = result {
            // 不再派发新包。已打开的 SFTP 文件必须等写完并关闭，不能直接丢弃 future。
            while active.next().await.is_some() {}
            return Err(err.into());
        }
        if let Some(next) = writes.next() {
            active.push(next);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    use super::*;
    use crate::sync::storage::{MemoryStorage, RemoteEntry, StorageError};
    use crate::sync::streams::{aad_tag_for, SnapshotManifestPart};

    const DEVICE: &str = "test-device";
    const SEQ: u64 = 17;
    const PARTS: usize = 9;

    #[derive(Default)]
    struct Probe {
        cloud: MemoryStorage,
        active: AtomicUsize,
        peak: AtomicUsize,
        fail: bool,
    }

    #[async_trait::async_trait]
    impl SyncStorage for Probe {
        fn parallel_writes(&self) -> usize {
            3
        }

        async fn put(&self, path: &str, bytes: &[u8]) -> Result<(), StorageError> {
            if !path.contains("/part-") {
                assert_eq!(self.active.load(SeqCst), 0, "提交时仍有分包在传");
                assert_eq!(self.cloud.paths().len(), PARTS, "分包尚未传齐");
                return self.cloud.put(path, bytes).await;
            }
            if !path.ends_with("/part-0000.msync") {
                assert!(!self.cloud.paths().is_empty(), "首包应先创建目录");
            }
            let n = self.active.fetch_add(1, SeqCst) + 1;
            self.peak.fetch_max(n, SeqCst);
            tokio::task::yield_now().await;
            self.active.fetch_sub(1, SeqCst);
            if self.fail && path.ends_with("/part-0001.msync") {
                return Err(StorageError::Network("分包上传中断".into()));
            }
            self.cloud.put(path, bytes).await
        }

        async fn get(&self, path: &str) -> Result<Option<Vec<u8>>, StorageError> {
            self.cloud.get(path).await
        }
        async fn list(&self, dir: &str) -> Result<Vec<RemoteEntry>, StorageError> {
            self.cloud.list(dir).await
        }
        async fn delete(&self, path: &str) -> Result<(), StorageError> {
            self.cloud.delete(path).await
        }
        async fn probe(&self) -> Result<(), StorageError> {
            self.cloud.probe().await
        }
    }

    fn snapshot(publication: SnapshotPublication) -> StreamSnapshot {
        let mut files = std::collections::BTreeMap::new();
        let mut parts = Vec::new();
        for index in 0..PARTS as u32 {
            let plain = format!("分包 {index}").into_bytes();
            parts.push(SnapshotManifestPart {
                index,
                bytes: plain.len() as u64,
                sealed_bytes: 0,
                plain_sha256: sha256_hex(&plain),
                sealed_sha256: String::new(),
            });
            files.insert(format!("part-{index:04}.msync"), plain);
        }
        if publication == SnapshotPublication::CommittedManifest {
            let manifest = SnapshotManifest {
                format: 1,
                kind: "conv-checkpoint".into(),
                device: DEVICE.into(),
                seq: SEQ,
                parts,
            };
            files.insert(
                "manifest.msync".into(),
                serde_json::to_vec(&manifest).unwrap(),
            );
        } else {
            files.insert("index.msync".into(), b"legacy".to_vec());
        }
        StreamSnapshot {
            files,
            total_items: PARTS,
            publication,
        }
    }

    #[tokio::test]
    async fn parallel_uploads_commit_both_layouts_only_after_all_parts() {
        let dk = DataKey::generate().unwrap();
        let tag = aad_tag_for(StreamName::Conv, StreamFileKind::SnapshotIndex);
        for layout in [
            SnapshotPublication::CommittedManifest,
            SnapshotPublication::Legacy,
        ] {
            let probe = Probe::default();
            publish(&probe, &dk, DEVICE, SEQ, snapshot(layout))
                .await
                .unwrap();
            assert_eq!(probe.peak.load(SeqCst), probe.parallel_writes());
            if layout == SnapshotPublication::Legacy {
                let path = format::snapshot_index_path(DEVICE, format::RemoteStream::Conv, SEQ);
                let sealed = probe.cloud.peek(&path).unwrap();
                assert_eq!(
                    format::open_json(&dk, tag, DEVICE, SEQ, &sealed).unwrap(),
                    b"legacy"
                );
                continue;
            }
            let dir = format::committed_snapshot_dir(DEVICE, SEQ);
            let marker = probe.cloud.peek(&format!("{dir}/manifest.msync")).unwrap();
            let plain = format::open_json(&dk, tag, DEVICE, SEQ, &marker).unwrap();
            let manifest: SnapshotManifest = serde_json::from_slice(&plain).unwrap();
            validate_snapshot_manifest(&manifest, DEVICE, SEQ).unwrap();
            assert_eq!(manifest.parts.len(), PARTS);
            for part in manifest.parts {
                let path = format!("{dir}/part-{:04}.msync", part.index);
                let sealed = probe.cloud.peek(&path).unwrap();
                assert_eq!(part.sealed_bytes, sealed.len() as u64);
                assert_eq!(part.sealed_sha256, sha256_hex(&sealed));
            }
        }
    }

    #[tokio::test]
    async fn failed_part_drains_inflight_writes_and_never_commits() {
        let dk = DataKey::generate().unwrap();
        for layout in [
            SnapshotPublication::CommittedManifest,
            SnapshotPublication::Legacy,
        ] {
            let probe = Probe {
                fail: true,
                ..Probe::default()
            };
            let err = publish(&probe, &dk, DEVICE, SEQ, snapshot(layout))
                .await
                .unwrap_err();
            assert!(err.to_string().contains("分包上传中断"));
            assert_eq!(probe.active.load(SeqCst), 0);
            let paths = probe.cloud.paths();
            assert!(paths.iter().all(|p| p.contains("/part-")));
            assert!(
                paths.len() >= probe.parallel_writes(),
                "已发出的写入都得收尾"
            );
            assert!(paths.len() < PARTS - 1, "收到错误后不能继续派发新包");
        }
    }
}
