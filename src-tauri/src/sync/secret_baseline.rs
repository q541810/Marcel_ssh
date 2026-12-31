//! 机密基线：**不存明文**地记住「本机上次同步出去的每个 Key 是什么样」。
//!
//! 密钥链没有变更通知，所以「本机哪个 Key 变了」只能靠比对。比对需要一份基线，而基线本身
//! 不能是明文——否则同步功能反而在磁盘上多存了一份密码。这里存的是
//! `HMAC-SHA256(本机随机盐, 值)`：
//!
//! ```text
//! sync/secret_baseline.json
//! {"salt":"<base64 32 字节>","entries":{"llm_channel_c1":"<hex>", …}}
//! ```
//!
//! - 盐是**本机**随机生成的，只用于「这台设备认不认得自己上次写出去的那个值」；
//! - HMAC 不可逆，也不与别的设备可比（每台设备的盐不同），拿到这个文件推不出任何 Key；
//! - 比较用常量时间，避免把「前几位猜对了」暴露成时间差。
//!
//! 什么时候用：
//! - `capture` 全量比对：密钥链里的值与基线摘要不同 → 发一条 `set op`；
//! - `land` 落地成功后把新值写进基线（否则下一轮会把它当成「本机改动」再发一遍）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

use super::core::Hlc;
use crate::data::atomic_write;
use crate::data::DataSourceId;
use crate::error::AppError;

/// 只有成功上传或落地的渠道值才有此记录。没有记录（旧版本、重新加入时
/// 只拍了本机快照）与明确属于首次创建的渠道（generation = None）不同。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct ChannelVersion {
    pub generation: Option<Hlc>,
    pub write: Hlc,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<ChannelRoute>,
}

/// 只记录渠道身份和配置地址的写入时钟，地址、机密值都不落入基线。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelRoute {
    pub id: String,
    pub endpoint: Hlc,
    /// 改址前最后确认的槽位写入，供离线接收端核对并发编辑。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<Hlc>,
    /// 同一槽位各设备已确认过的最后写入。中间多次换值后，离线端仍能分辨
    /// 自己的写入是否已被改址方看到。只记时钟，不保留旧值或摘要。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub observed: BTreeMap<String, Hlc>,
}

impl ChannelRoute {
    pub(super) fn next(id: &str, endpoint: &Hlc, version: Option<&ChannelVersion>) -> Self {
        let old = version.and_then(|v| v.route.as_ref());
        let previous = match old {
            Some(route) if &route.endpoint == endpoint => route.previous.clone(),
            _ => version.map(|v| v.write.clone()),
        };
        let mut observed = old.map(|r| r.observed.clone()).unwrap_or_default();
        for write in [
            old.and_then(|r| r.previous.as_ref()),
            version.map(|v| &v.write),
        ]
        .into_iter()
        .flatten()
        {
            if previous.as_ref() != Some(write)
                && observed.get(&write.device).is_none_or(|last| last < write)
            {
                observed.insert(write.device.clone(), write.clone());
            }
        }
        Self {
            id: id.to_owned(),
            endpoint: endpoint.clone(),
            previous,
            observed,
        }
    }

    pub(super) fn includes(&self, write: &Hlc) -> bool {
        self.previous.as_ref() == Some(write)
            || self
                .observed
                .get(&write.device)
                .is_some_and(|seen| seen.device == write.device && seen >= write)
    }
}

/// 上传已经送达而回执丢失时，不能把这次清空重试成一次更晚的删除。
/// 仅记录本机动作编号、同代地址和时钟，不记录密钥或服务地址。
#[derive(Clone, Debug, Serialize, Deserialize)]
struct ClearAttempt {
    token: Option<uuid::Uuid>,
    endpoint: Hlc,
    generation: Option<Hlc>,
    clock: Hlc,
}

/// 基线文件名（在 `sync/` 目录下，属 `DataSourceId::SyncState`）。
const BASELINE_FILE: &str = "secret_baseline.json";
/// 盐长度（字节）。
const SALT_LEN: usize = 32;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct BaselineFile {
    /// base64 的本机随机盐。文件不存在时生成。
    salt: String,
    /// `account` → HMAC-SHA256 hex。
    entries: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    channel_versions: BTreeMap<String, ChannelVersion>,
    /// 旧版已确认的值尚未绑定到本机刚改的地址。作用域限定到该账号和地址版本。
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pending_routes: BTreeMap<String, (String, Hlc)>,
    // 上次确认非空值时见过的本机清空编号。旧清空不得用于之后再次意外丢失的凭据。
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    consumed_clears: BTreeMap<String, uuid::Uuid>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    clear_attempts: BTreeMap<String, ClearAttempt>,
    /// 私钥 id → 私钥正文的 HMAC-SHA256 hex（T7）。
    ///
    /// 私钥库没有变更通知，也只能靠比对：不比就把**别的设备落地进来的**私钥
    /// 当成本机新导入的，每轮再传回去（两边来回弹、段数无限涨）。
    keys: BTreeMap<String, String>,
}

/// 机密基线（内存形态）。
pub struct SecretBaseline {
    path: PathBuf,
    /// 盐（base64）。`Zeroizing`：它虽然不算「机密本身」，但泄漏它能让弱口令的摘要被离线爆破，
    /// 成本为零，就别留。
    salt: Zeroizing<String>,
    entries: BTreeMap<String, String>,
    channel_versions: BTreeMap<String, ChannelVersion>,
    pending_routes: BTreeMap<String, (String, Hlc)>,
    consumed_clears: BTreeMap<String, uuid::Uuid>,
    clear_attempts: BTreeMap<String, ClearAttempt>,
    keys: BTreeMap<String, String>,
}

impl SecretBaseline {
    /// 从 `<config_dir>/sync/secret_baseline.json` 读；不存在 / 损坏都按空基线处理
    /// （空基线只会让第一次捕获把现有 Key 全发一遍，是多花一点流量，不是数据错误）。
    pub fn load(config_dir: &Path) -> Result<Self, AppError> {
        let path = DataSourceId::SyncState.path(config_dir).join(BASELINE_FILE);
        let file = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<BaselineFile>(&text).ok())
            .unwrap_or_default();
        let salt = if file.salt.is_empty() {
            Zeroizing::new(random_salt()?)
        } else {
            Zeroizing::new(file.salt)
        };
        Ok(Self {
            path,
            salt,
            entries: file.entries,
            channel_versions: file.channel_versions,
            pending_routes: file.pending_routes,
            consumed_clears: file.consumed_clears,
            clear_attempts: file.clear_attempts,
            keys: file.keys,
        })
    }

    fn digest_inner(&self, value: &str) -> String {
        let mut mac =
            HmacSha256::new_from_slice(self.salt.as_bytes()).expect("HMAC 接受任意长度的密钥");
        mac.update(value.as_bytes());
        mac.finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    pub fn digest(&self, value: &str) -> String {
        self.digest_inner(value)
    }

    /// 基线里记的摘要与「这个值的摘要」是不是同一个。
    /// 常量时间比较：先用等长填充再逐字节异或，长度不同也不提前返回。
    pub fn matches(&self, account: &str, value: &str) -> bool {
        let Some(recorded) = self.entries.get(account) else {
            return false;
        };
        constant_time_eq(recorded.as_bytes(), self.digest_inner(value).as_bytes())
    }

    /// 重新加入时只保留当前设备仍有的内容，避免旧基线把缺失项误判为删除。
    pub fn clear(&mut self) {
        self.entries.clear();
        self.channel_versions.clear();
        self.pending_routes.clear();
        self.consumed_clears.clear();
        self.clear_attempts.clear();
        self.keys.clear();
    }

    pub fn knows(&self, account: &str) -> bool {
        self.entries.contains_key(account)
    }

    pub fn upsert(&mut self, account: &str, value: &str) {
        self.channel_versions.remove(account);
        self.pending_routes.remove(account);
        self.consumed_clears.remove(account);
        self.clear_attempts.remove(account);
        self.entries
            .insert(account.to_string(), self.digest_inner(value));
    }

    /// 记录本机已确认的值时一并消耗旧清空，避免另一端补填后旧意图仍然有效。
    pub(super) fn record_value(&mut self, account: &str, value: &str, token: Option<&uuid::Uuid>) {
        self.upsert(account, value);
        if let Some(token) = token {
            self.consumed_clears.insert(account.to_owned(), *token);
        }
    }

    pub(super) fn pending_clear(&self, account: &str, token: Option<&uuid::Uuid>) -> bool {
        token.is_some() && self.consumed_clears.get(account) != token
    }

    /// 合并或按云端重新加入时，使用云端同名值。不能把开启前的老清空当成开启后的新操作。
    pub(super) fn reset_for_join(&mut self, existing: &BTreeMap<String, uuid::Uuid>) {
        self.clear();
        self.consumed_clears.clone_from(existing);
    }

    /// 必须先持久化再允许网络发送。同一动作重新封包、重启或部分成功，都沿用原始时间。
    pub(super) fn clear_clock(
        &mut self,
        account: &str,
        token: Option<uuid::Uuid>,
        endpoint: &Hlc,
        generation: Option<&Hlc>,
        device: &str,
        next: impl FnOnce() -> Hlc,
    ) -> Result<Hlc, AppError> {
        if let Some(old) = self.clear_attempts.get(account) {
            if old.token == token
                && old.endpoint == *endpoint
                && old.generation.as_ref() == generation
                && old.clock.device == device
            {
                return Ok(old.clock.clone());
            }
        }
        let clock = next();
        self.clear_attempts.insert(
            account.to_owned(),
            ClearAttempt {
                token,
                endpoint: endpoint.clone(),
                generation: generation.cloned(),
                clock: clock.clone(),
            },
        );
        self.save()?;
        Ok(clock)
    }

    pub(super) fn confirm_channel(
        &mut self,
        account: &str,
        generation: Option<Hlc>,
        write: &Hlc,
        route: Option<ChannelRoute>,
    ) {
        if self.knows(account) {
            self.channel_versions.insert(
                account.to_owned(),
                ChannelVersion {
                    generation,
                    write: write.clone(),
                    route,
                },
            );
        }
    }

    pub(super) fn channel_version(&self, account: &str) -> Option<&ChannelVersion> {
        self.channel_versions.get(account)
    }

    pub(super) fn confirm_clear(
        &mut self,
        account: &str,
        generation: Option<Hlc>,
        write: &Hlc,
        route: Option<ChannelRoute>,
    ) {
        self.remove(account);
        // 只有带地址的显式单槽删除才可随之后的改址重发。无记录的空槽不算。
        if route.is_some() {
            self.channel_versions.insert(
                account.to_owned(),
                ChannelVersion {
                    generation,
                    write: write.clone(),
                    route,
                },
            );
        }
    }

    pub(super) fn bind_on_retry(&mut self, account: &str, id: &str, endpoint: &Hlc) -> bool {
        if !self.knows(account)
            || self
                .channel_version(account)
                .is_some_and(|v| v.route.is_some())
            || self.awaiting_binding(account, id, endpoint)
        {
            return false;
        }
        self.pending_routes
            .insert(account.to_owned(), (id.to_owned(), endpoint.clone()));
        true
    }

    pub(super) fn awaiting_binding(&self, account: &str, id: &str, endpoint: &Hlc) -> bool {
        self.pending_routes
            .get(account)
            .is_some_and(|(who, when)| who == id && when == endpoint)
    }

    pub fn remove(&mut self, account: &str) {
        self.entries.remove(account);
        self.channel_versions.remove(account);
        self.pending_routes.remove(account);
        self.consumed_clears.remove(account);
        self.clear_attempts.remove(account);
    }

    /// 基线里有哪些 account（「上次同步过什么」的清单）。
    pub fn accounts(&self) -> Vec<String> {
        self.entries.keys().cloned().collect()
    }

    // ── 私钥（T7）────────────────────────────────────────────────

    /// 本机上次同步出去的这把这些私钥正文是什么样。
    pub fn key_matches(&self, key_id: &str, pem: &str) -> bool {
        let Some(recorded) = self.keys.get(key_id) else {
            return false;
        };
        constant_time_eq(recorded.as_bytes(), self.digest_inner(pem).as_bytes())
    }

    pub fn key_knows(&self, key_id: &str) -> bool {
        self.keys.contains_key(key_id)
    }

    pub fn key_upsert(&mut self, key_id: &str, pem: &str) {
        self.keys.insert(key_id.to_string(), self.digest_inner(pem));
    }

    pub fn key_remove(&mut self, key_id: &str) {
        self.keys.remove(key_id);
    }

    /// 基线里记着的私钥 id（「这台设备以前同步过哪些私钥」）。
    pub fn key_ids(&self) -> Vec<String> {
        self.keys.keys().cloned().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.keys.is_empty()
    }

    pub fn save(&self) -> Result<(), AppError> {
        let file = BaselineFile {
            salt: self.salt.as_str().to_string(),
            entries: self.entries.clone(),
            channel_versions: self.channel_versions.clone(),
            pending_routes: self.pending_routes.clone(),
            consumed_clears: self.consumed_clears.clone(),
            clear_attempts: self.clear_attempts.clone(),
            keys: self.keys.clone(),
        };
        let text = serde_json::to_string_pretty(&file)
            .map_err(|e| AppError::Config(format!("序列化机密基线失败：{e}")))?;
        atomic_write(&self.path, &text)
            .map_err(|e| AppError::Config(format!("写入机密基线失败：{e}")))
    }
}

fn random_salt() -> Result<String, AppError> {
    use aes_gcm::aead::rand_core::RngCore;
    let mut buf = Zeroizing::new([0u8; SALT_LEN]);
    aes_gcm::aead::OsRng
        .try_fill_bytes(&mut buf[..])
        .map_err(|_| AppError::Config("系统随机数不可用，无法生成机密基线盐".into()))?;
    Ok(B64.encode(&buf[..]))
}

/// 常量时间比较：长度不同也要走完整段循环。
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let len = a.len().max(b.len());
    let mut diff = (a.len() ^ b.len()) as u8;
    for i in 0..len {
        let x = *a.get(i).unwrap_or(&0);
        let y = *b.get(i).unwrap_or(&0);
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "sk-very-secret-value-123";

    fn baseline_at(dir: &Path) -> SecretBaseline {
        SecretBaseline::load(dir).unwrap()
    }

    #[test]
    fn digest_is_stable_and_value_sensitive() {
        let tmp = tempfile::tempdir().unwrap();
        let b = baseline_at(tmp.path());
        let d1 = b.digest(SECRET);
        let d2 = b.digest(SECRET);
        let d3 = b.digest("sk-very-secret-value-124");
        assert_eq!(d1, d2, "同一个值摘要必须稳定");
        assert_ne!(d1, d3, "不同值不能撞摘要");
        assert_eq!(d1.len(), 64, "hex 编码的 SHA-256");
    }

    #[test]
    fn different_salts_produce_different_digests() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let ba = baseline_at(a.path());
        let bb = baseline_at(b.path());
        assert_ne!(
            ba.digest(SECRET),
            bb.digest(SECRET),
            "每台设备的盐不同：两台设备的基线不可比对（也推不出对方存了什么）"
        );
    }

    #[test]
    fn upsert_and_matches_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let mut b = baseline_at(tmp.path());
        assert!(!b.matches("llm_channel_c1", SECRET), "没记过就不匹配");
        b.upsert("llm_channel_c1", SECRET);
        assert!(b.matches("llm_channel_c1", SECRET));
        assert!(!b.matches("llm_channel_c1", "other"));
        assert!(!b.matches("llm_channel_c2", SECRET), "按 account 隔离");

        b.remove("llm_channel_c1");
        assert!(!b.matches("llm_channel_c1", SECRET));
        assert!(b.accounts().is_empty());
    }

    #[test]
    fn save_and_load_preserve_salt_and_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let mut b = baseline_at(tmp.path());
        b.upsert("a", SECRET);
        b.save().unwrap();

        let again = baseline_at(tmp.path());
        assert!(
            again.matches("a", SECRET),
            "盐必须跟着文件走，否则重启后所有条目都不匹配、会把所有 Key 重发一遍"
        );
        assert_eq!(again.digest(SECRET), b.digest(SECRET));
    }

    /// 这是本模块存在的理由：**磁盘上不能有明文**。
    /// 扫描整个 `sync/` 目录的所有文件字节（不只是基线文件），断言连值的片段都不出现。
    #[test]
    fn nothing_on_disk_contains_the_plaintext_or_its_fragments() {
        let tmp = tempfile::tempdir().unwrap();
        let mut b = baseline_at(tmp.path());
        b.upsert("llm_channel_c1", SECRET);
        b.upsert("c1", "hunter2-password");
        b.save().unwrap();

        let sync_dir = DataSourceId::SyncState.path(tmp.path());
        let mut scanned = 0usize;
        let mut stack = vec![sync_dir.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let bytes = std::fs::read(&path).unwrap();
                scanned += 1;
                for needle in [
                    SECRET,
                    "sk-very-secret",
                    "very-secret-value",
                    "hunter2",
                    "hunter2-password",
                ] {
                    assert!(
                        !contains(&bytes, needle.as_bytes()),
                        "{} 里出现了明文片段「{needle}」",
                        path.display()
                    );
                }
                // base64 形式也不该出现（有人可能「顺手」存一份编码后的）
                let b64 = B64.encode(needle_bytes(SECRET));
                assert!(
                    !contains(&bytes, b64.as_bytes()),
                    "出现了 base64 形式的明文"
                );
            }
        }
        assert!(scanned >= 1, "至少要扫到基线文件");
    }

    fn needle_bytes(s: &str) -> &[u8] {
        s.as_bytes()
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn constant_time_eq_is_correct() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
        assert!(!constant_time_eq(b"", b"a"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn corrupt_or_missing_file_degrades_to_empty_baseline() {
        let tmp = tempfile::tempdir().unwrap();
        let b = baseline_at(tmp.path());
        assert!(b.is_empty(), "文件不存在 = 空基线");

        let dir = DataSourceId::SyncState.path(tmp.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(BASELINE_FILE), "{ broken").unwrap();
        let b = baseline_at(tmp.path());
        assert!(b.is_empty(), "损坏按空处理：多传一遍，不丢数据");
    }
}
