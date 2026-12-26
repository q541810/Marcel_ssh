//! 按内容寻址的大块内容（图片 / 私钥正文）：`devices/<id>/blob/<名字>.msync`。
//!
//! 为什么不把这些东西直接塞进段里：一张图 / 一把私钥是几 MB，塞进段会让「改一个标题」
//! 也要重传整段；而且同一张图在多条消息里复用、同一把私钥也能被多条连接共用，
//! 按内容寻址天然去重。
//!
//! **名字是 HMAC-SHA256(DK, 明文) 的十六进制**，不是裸 SHA-256：
//! 裸 hash 能被「我猜你传过这张图」比对出来（拿候选文件的 hash 去比对云端文件名），
//! HMAC 用的是他人不知道的 DK，没有 DK 就算不出名字。

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use super::backends::Backend;
use super::core::crypto::DataKey;
use super::core::format;
use crate::data::atomic_write;
use crate::data::DataSourceId;
use crate::error::AppError;

type HmacSha256 = Hmac<Sha256>;

pub fn blob_dir(device: &str) -> String {
    format!("{}/blob", format::device_dir(device))
}

pub fn blob_path(device: &str, name: &str) -> String {
    format!("{}/{}.{}", blob_dir(device), name, format::FILE_EXT)
}

/// 名字是否合法：64 位小写十六进制。
pub fn is_valid_blob_name(name: &str) -> bool {
    name.len() == 64
        && name
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// `HMAC-SHA256(DK, 明文)` 的十六进制（小写）。**名字就是它**。
pub fn blob_name(dk: &DataKey, plaintext: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(dk.secret_bytes()).expect("HMAC 接受任意长度密钥");
    mac.update(plaintext);
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct UploadedIndex {
    names: BTreeSet<String>,
}

/// 本机已上传过的 blob 名字（`sync/blob_uploaded.json`，属 `DataSourceId::SyncState`）。
pub struct BlobLedger {
    path: PathBuf,
    index: UploadedIndex,
}

impl BlobLedger {
    fn path(config_dir: &std::path::Path) -> PathBuf {
        DataSourceId::SyncState
            .path(config_dir)
            .join("blob_uploaded.json")
    }

    pub fn load(config_dir: &std::path::Path) -> Self {
        let path = Self::path(config_dir);
        let index = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<UploadedIndex>(&t).ok())
            .unwrap_or_default();
        Self { path, index }
    }

    pub fn contains(&self, name: &str) -> bool {
        self.index.names.contains(name)
    }

    pub fn mark(&mut self, name: &str) -> Result<(), AppError> {
        self.mark_all(std::iter::once(name))
    }

    fn mark_all<'a>(&mut self, names: impl Iterator<Item = &'a str>) -> Result<(), AppError> {
        let before = self.index.names.len();
        self.index.names.extend(names.map(str::to_owned));
        if self.index.names.len() != before {
            self.save()?;
        }
        Ok(())
    }

    fn save(&self) -> Result<(), AppError> {
        let text = serde_json::to_string_pretty(&self.index)
            .map_err(|e| AppError::Config(format!("序列化 blob 登记失败：{e}")))?;
        atomic_write(&self.path, &text)
            .map_err(|e| AppError::Config(format!("写入 blob 登记失败：{e}")))
    }
}

/// 上传一块内容（已存在就跳过）。返回 `(blob 名字, 是否真的传了)`。
pub async fn upload_blob(
    backend: &Arc<dyn Backend>,
    ledger: &mut BlobLedger,
    dk: &DataKey,
    device: &str,
    plaintext: &[u8],
) -> Result<(String, bool), AppError> {
    let name = blob_name(dk, plaintext);
    if ledger.contains(&name) {
        return Ok((name, false));
    }
    let bytes = format::seal_blob(dk, device, &name, plaintext).map_err(AppError::from)?;
    backend
        .put(&blob_path(device, &name), &bytes)
        .await
        .map_err(AppError::from)?;
    ledger.mark(&name)?;
    Ok((name, true))
}

/// 保留消息边界。一条消息可以跨多个批次，只有读完最后一张才登记整条消息的引用。
fn image_paths(rows: &[(String, Vec<String>)]) -> impl Iterator<Item = (&str, &str, bool)> {
    rows.iter().flat_map(|(id, rels)| {
        rels.iter()
            .enumerate()
            .map(move |(i, rel)| (id.as_str(), rel.as_str(), i + 1 == rels.len()))
    })
}

/// 跨消息并发上传图片。正文按内容去重，引用仍按每条消息原有的图片顺序登记。
pub(super) async fn upload_image_rows(
    backend: &dyn Backend,
    ledger: &mut BlobLedger,
    dk: &DataKey,
    device: &str,
    rows: &[(String, Vec<String>)],
    read: impl Fn(&str) -> Result<Vec<u8>, String>,
    on_upload: impl FnOnce(),
    mut save: impl FnMut(&str, &str) -> Result<(), AppError>,
) -> Result<(), AppError> {
    // 普通图片至多并发后端允许的数量。密文累计到 8 MiB 就先发本批，
    // 避免一次把所有大图读进内存。最后一张可超过这个值，不限制单图大小。
    const WINDOW_BYTES: usize = 8 * 1024 * 1024;
    let parallel = backend.parallel_writes().max(1);
    let mut on_upload = Some(on_upload);
    let mut images = image_paths(rows).peekable();
    let mut entries = Vec::new();
    while images.peek().is_some() {
        let mut batch = BTreeMap::new();
        let mut refs = Vec::new();
        let mut size = 0;
        for (id, rel, last) in images.by_ref().take(parallel) {
            let name = if let Ok(bytes) = read(rel) {
                let name = blob_name(dk, &bytes);
                if !ledger.contains(&name) && !batch.contains_key(&name) {
                    let sealed = format::seal_blob(dk, device, &name, &bytes)?;
                    size += sealed.len();
                    batch.insert(name.clone(), sealed);
                }
                Some(name)
            } else {
                None // 本机也没这张图了（被删）：仍要保留消息边界。
            };
            refs.push((id, rel, name, last));
            if size >= WINDOW_BYTES {
                break;
            }
        }

        // 某一张失败也等其余 PUT 完整收尾。只登记已成功的，重试不用重传这些图片。
        // 仅本机缺图、已上传或全部去重时，不报告上传。
        if !batch.is_empty() {
            if let Some(started) = on_upload.take() {
                started();
            }
        }
        let writes = batch.into_iter().map(|(name, sealed)| async move {
            let result = backend.put(&blob_path(device, &name), &sealed).await;
            (name, result)
        });
        let results = futures::future::join_all(writes).await;
        ledger.mark_all(
            results
                .iter()
                .filter_map(|(name, r)| r.is_ok().then_some(name.as_str())),
        )?;
        for (id, rel, name, last) in refs {
            if let Some(name) = name {
                if !ledger.contains(&name) {
                    break; // 本条消息还不完整，留给下一轮重试。
                }
                entries.push(serde_json::json!({"rel": rel, "blob": name, "device": device}));
            }
            if last && !entries.is_empty() {
                let json = serde_json::to_string(&entries)
                    .map_err(|e| AppError::Config(format!("序列化图片引用失败：{e}")))?;
                save(id, &json)?;
                entries.clear();
            }
        }
        for (_, result) in results {
            result?;
        }
    }
    Ok(())
}

/// 从**某个对端设备**的 blob 目录拉一块内容并解密。
///
/// `Ok(None)` = 对方那边已经没有这个文件了——调用方要给用户一句人话
/// （「图片在另一台设备上，暂时取不到」），不要抛底层错误。
pub async fn download_blob(
    backend: &Arc<dyn Backend>,
    dk: &DataKey,
    device: &str,
    name: &str,
) -> Result<Option<Vec<u8>>, AppError> {
    if !is_valid_blob_name(name) {
        return Err(AppError::Other("同步来的图片引用不合法。".into()));
    }
    let Some(bytes) = backend
        .get(&blob_path(device, name))
        .await
        .map_err(AppError::from)?
    else {
        return Ok(None);
    };
    let plain = format::open_blob(dk, device, name, &bytes).map_err(AppError::from)?;
    Ok(Some(plain))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::storage::{MemoryStorage, RemoteEntry, StorageError, SyncStorage};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    #[test]
    fn blob_name_is_hmac_not_plain_hash() {
        let dk = DataKey::generate().unwrap();
        let name = blob_name(&dk, b"hello world");
        assert_eq!(name.len(), 64);
        assert!(is_valid_blob_name(&name), "{name}");
        assert_eq!(name, blob_name(&dk, b"hello world"));
        let other = DataKey::generate().unwrap();
        assert_ne!(name, blob_name(&other, b"hello world"));
        use sha2::Digest;
        let sha: String = Sha256::digest(b"hello world")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_ne!(name, sha, "必须是 HMAC，不能是裸 hash");
    }

    #[test]
    fn blob_names_are_validated_before_becoming_paths() {
        for bad in [
            "",
            "../x",
            "abc",
            &"A".repeat(64),
            &"g".repeat(64),
            &"a".repeat(63),
            &"a".repeat(65),
        ] {
            assert!(!is_valid_blob_name(bad), "{bad:?}");
        }
        assert!(is_valid_blob_name(&"a".repeat(64)));
        assert!(is_valid_blob_name(&"0123456789abcdef".repeat(4)));
    }

    #[test]
    fn blob_path_is_under_the_own_device_dir() {
        assert_eq!(blob_dir("dev1"), "devices/dev1/blob");
        assert_eq!(
            blob_path("dev1", &"a".repeat(64)),
            format!("devices/dev1/blob/{}.msync", "a".repeat(64))
        );
    }

    #[test]
    fn ledger_round_trips_and_dedupes() {
        let tmp = tempfile::tempdir().unwrap();
        let mut ledger = BlobLedger::load(tmp.path());
        let name = "a".repeat(64);
        assert!(!ledger.contains(&name));
        ledger.mark(&name).unwrap();
        assert!(ledger.contains(&name));
        let again = BlobLedger::load(tmp.path());
        assert!(again.contains(&name), "登记要落盘");
    }

    #[derive(Default)]
    struct ImageBackend {
        cloud: MemoryStorage,
        active: AtomicUsize,
        peak: AtomicUsize,
        fail: Option<String>,
    }

    impl Backend for ImageBackend {}

    #[async_trait::async_trait]
    impl SyncStorage for ImageBackend {
        fn parallel_writes(&self) -> usize {
            3
        }

        async fn put(&self, path: &str, bytes: &[u8]) -> Result<(), StorageError> {
            let active = self.active.fetch_add(1, SeqCst) + 1;
            self.peak.fetch_max(active, SeqCst);
            tokio::task::yield_now().await;
            self.active.fetch_sub(1, SeqCst);
            if Some(path) == self.fail.as_deref() {
                return Err(StorageError::Network("图片上传中断".into()));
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

    fn read_image(rel: &str) -> Result<Vec<u8>, String> {
        if rel == "gone" {
            return Err("本机图片已被删除".into());
        }
        Ok(rel.trim_end_matches("-copy").as_bytes().to_vec())
    }

    #[tokio::test]
    async fn parallel_images_dedupe_across_messages_and_preserve_legacy_references() {
        let tmp = tempfile::tempdir().unwrap();
        let dk = DataKey::generate().unwrap();
        let backend = ImageBackend::default();
        let rows = vec![
            ("first".into(), vec!["a".into()]),
            (
                "second".into(),
                vec![
                    "b".into(),
                    "c".into(),
                    "d".into(),
                    "d-copy".into(),
                    "a-copy".into(),
                    "gone".into(),
                ],
            ),
            ("missing".into(), vec!["gone".into()]),
            ("third".into(), vec!["e".into()]),
        ];
        let mut saved = Vec::new();
        upload_image_rows(
            &backend,
            &mut BlobLedger::load(tmp.path()),
            &dk,
            "dev",
            &rows,
            read_image,
            || {},
            |id, json| {
                saved.push((
                    id.to_owned(),
                    serde_json::from_str::<serde_json::Value>(json).unwrap(),
                ));
                Ok(())
            },
        )
        .await
        .unwrap();
        assert_eq!(backend.peak.load(SeqCst), backend.parallel_writes());
        assert_eq!(
            backend.cloud.calls().len(),
            5,
            "同批重复和已登记的图都不重传"
        );
        assert_eq!(saved.len(), 3);
        for ((id, refs), row) in saved.iter().zip([0, 1, 3]) {
            assert_eq!(id, &rows[row].0);
            let mut expected = Vec::new();
            for rel in &rows[row].1 {
                let Ok(plain) = read_image(rel) else {
                    continue;
                };
                let name = blob_name(&dk, &plain);
                let sealed = backend.cloud.peek(&blob_path("dev", &name)).unwrap();
                assert_eq!(
                    format::open_blob(&dk, "dev", &name, &sealed).unwrap(),
                    plain
                );
                expected.push(serde_json::json!({"rel":rel, "blob":name, "device":"dev"}));
            }
            assert_eq!(refs.as_array().unwrap(), &expected);
        }
    }

    #[tokio::test]
    async fn failed_image_drains_the_batch_and_never_commits_a_partial_message() {
        let tmp = tempfile::tempdir().unwrap();
        let dk = DataKey::generate().unwrap();
        let path = |bytes| blob_path("dev", &blob_name(&dk, bytes));
        let mut backend = ImageBackend {
            fail: Some(path(b"b")),
            ..Default::default()
        };
        let rows = vec![
            ("first".into(), vec!["a".into()]),
            ("second".into(), vec!["b".into(), "c".into(), "d".into()]),
        ];
        let mut saved = Vec::new();
        let result = upload_image_rows(
            &backend,
            &mut BlobLedger::load(tmp.path()),
            &dk,
            "dev",
            &rows,
            read_image,
            || {},
            |id, _| {
                saved.push(id.to_owned());
                Ok(())
            },
        )
        .await;
        assert!(result.is_err());
        assert_eq!(backend.active.load(SeqCst), 0);
        assert_eq!(saved, ["first"]);
        assert!(
            backend.cloud.peek(&path(b"c")).is_some(),
            "仍要等同批成功的请求收尾"
        );
        assert!(backend.cloud.peek(&path(b"d")).is_none(), "不再发下一批");

        backend.fail = None;
        backend.cloud.clear_calls();
        upload_image_rows(
            &backend,
            &mut BlobLedger::load(tmp.path()),
            &dk,
            "dev",
            &rows[1..],
            read_image,
            || {},
            |id, json| {
                assert_eq!(id, "second");
                assert_eq!(
                    serde_json::from_str::<Vec<serde_json::Value>>(json)
                        .unwrap()
                        .len(),
                    3
                );
                saved.push(id.to_owned());
                Ok(())
            },
        )
        .await
        .unwrap();
        assert_eq!(saved, ["first", "second"]);
        let calls = backend.cloud.calls();
        assert_eq!(calls.len(), 2);
        assert!(calls.contains(&format!("put {}", path(b"b"))));
        assert!(calls.contains(&format!("put {}", path(b"d"))));
    }
}
