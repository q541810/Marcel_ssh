//! 机密流的加密镜像。这里负责读写和合并版本，写入设备凭据由驱动单独处理。

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{
    AppError, ChannelRevision, ChannelRoute, DataKey, Hlc, SecretOp, SecretSlot, SecretSlotCatalog,
    SyncTier, ZeroizingString,
};
use crate::sync::core::{crypto::aad_tag, format};

/// 镜像里的一条：最后一次写入的 op（后写者赢靠 HLC）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct MirrorEntry {
    pub(super) hlc: Hlc,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) route: Option<ChannelRoute>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) channel: Option<ChannelRevision>,
    /// `None` = 已删除。值只在 `Set` 时有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) value: Option<ZeroizingString>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct MirrorDoc {
    /// 槽位账号 → 最后状态。
    pub(super) secrets: BTreeMap<String, MirrorEntry>,
    /// 后续新值会盖掉退役操作。单独留最近一次的（配置删除时钟、旧槽写入时钟），
    /// 离线期间一次收到了两者也能核对，没有旧值或摘要。
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) retired_writes: BTreeMap<String, (Hlc, Hlc)>,
    /// 用于区分尚未抵达的新版本改址机密与旧版本未附地址信息的记录。
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) route_writers: BTreeSet<String>,
    /// 私钥 id → 最后状态（`meta` 与 blob 名；正文在 blob 文件里，不在镜像里）。
    pub(super) keys: BTreeMap<String, KeyMirrorEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct KeyMirrorEntry {
    pub(super) hlc: Hlc,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) meta: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) blob: Option<String>,
}

/// 机密流镜像的落盘口（`sync/mirror/secrets.msync`，DK 封装）。
pub struct SecretMirror {
    path: PathBuf,
    pub(super) doc: MirrorDoc,
}

impl SecretMirror {
    pub(in crate::sync::streams) fn retired_writes(self) -> BTreeMap<String, (Hlc, Hlc)> {
        self.doc.retired_writes
    }

    pub fn path(config_dir: &std::path::Path) -> PathBuf {
        crate::data::DataSourceId::SyncState
            .path(config_dir)
            .join("mirror")
            .join("secrets.msync")
    }

    /// 读镜像。**没有 DK 或文件不存在 = 空镜像**；解不开（换了设备 / DK 变了）也按空处理，
    /// 下一轮会从远端重新学回来——丢的只是「本机不认识的那些槽位」的暂存，不是用户数据。
    pub fn load(config_dir: &std::path::Path, dk: Option<&DataKey>) -> Self {
        let path = Self::path(config_dir);
        let doc = match dk {
            Some(dk) => std::fs::read(&path)
                .ok()
                .and_then(|bytes| {
                    format::open_json(dk, aad_tag::SEC_MIRROR, "", 0, &bytes)
                        .ok()
                        .map(Zeroizing::new)
                        .and_then(|plain| serde_json::from_slice::<MirrorDoc>(&plain).ok())
                })
                .unwrap_or_default(),
            None => MirrorDoc::default(),
        };
        Self { path, doc }
    }

    /// 落盘。没有 DK 就什么都不写（不能明文写下去）。
    pub fn save(&self, dk: Option<&DataKey>) -> Result<(), AppError> {
        let Some(dk) = dk else { return Ok(()) };
        if self.doc.secrets.is_empty() && self.doc.keys.is_empty() {
            // 空镜像不落盘：省得留一个「什么都没有但看起来很重要」的加密文件
            let _ = std::fs::remove_file(&self.path);
            return Ok(());
        }
        let plain = serde_json::to_vec(&self.doc)
            .map(Zeroizing::new)
            .map_err(|e| AppError::Config(format!("序列化机密镜像失败：{e}")))?;
        let bytes =
            format::seal_json(dk, aad_tag::SEC_MIRROR, "", 0, &plain).map_err(AppError::from)?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AppError::Config(format!("创建同步镜像目录失败：{e}")))?;
        }
        crate::data::atomic_write_bytes(&self.path, &bytes)
            .map_err(|e| AppError::Config(format!("写入机密镜像失败：{e}")))
    }

    /// 合并一条 op（后写者赢）。返回镜像是否变了。
    ///
    /// 非 `Secret` 档的 account（`keys:master` 等 `SyncTier::Local`，设备绑定、注释原话
    /// 「绝不进机密同步」）一律不进镜像：否则旧版本已经写进来的坏条目会一直留在本机镜像里，
    /// 未来也还有被落地 / 转发的机会。认不出来的槽位（更新版本加的）保持原行为，留在镜像里等升级。
    pub(super) fn merge(&mut self, op: &SecretOp, catalog: &SecretSlotCatalog) -> bool {
        if let SecretOp::Set { account, .. } | SecretOp::Del { account, .. } = op {
            if let Some(slot) = SecretSlot::from_account(account, catalog) {
                if slot.tier() != SyncTier::Secret {
                    // 顺手清掉旧版本已经写进镜像的坏条目。
                    return self.doc.secrets.remove(account).is_some();
                }
            }
        }
        let mut recorded = false;
        if let SecretOp::Del {
            account,
            channel:
                Some(ChannelRevision {
                    removed_at,
                    active: false,
                    previous: Some(previous),
                }),
            ..
        } = op
        {
            if account.starts_with("llm_channel_")
                && self
                    .doc
                    .retired_writes
                    .get(account)
                    .is_none_or(|(last, _)| last < removed_at)
            {
                self.doc
                    .retired_writes
                    .insert(account.clone(), (removed_at.clone(), previous.clone()));
                recorded = true;
            }
        }
        if let SecretOp::Set {
            account,
            hlc,
            route: Some(route),
            ..
        }
        | SecretOp::Del {
            account,
            hlc,
            route: Some(route),
            ..
        } = op
        {
            if !SecretSlot::for_channel(&route.id)
                .iter()
                .any(|slot| slot.account() == account.as_str())
            {
                return false;
            }
            recorded |= self.doc.route_writers.insert(hlc.device.clone());
        }
        let changed = match op {
            SecretOp::Set {
                account,
                hlc,
                value,
                channel,
                route,
            } => merge_entry(
                &mut self.doc.secrets,
                account,
                hlc,
                Some(value.clone()),
                channel.as_ref(),
                route.as_ref(),
            ),
            SecretOp::Del {
                account,
                hlc,
                channel,
                route,
            } => merge_entry(
                &mut self.doc.secrets,
                account,
                hlc,
                None,
                channel.as_ref(),
                route.as_ref(),
            ),
            SecretOp::SetKey {
                key_id,
                hlc,
                meta,
                blob,
            } => merge_key(
                &mut self.doc.keys,
                key_id,
                hlc,
                Some(meta.clone()),
                Some(blob.clone()),
            ),
            SecretOp::DelKey { key_id, hlc } => {
                merge_key(&mut self.doc.keys, key_id, hlc, None, None)
            }
        };
        changed || recorded
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = (&String, &MirrorEntry)> {
        self.doc.secrets.iter()
    }

    pub(super) fn keys(&self) -> impl Iterator<Item = (&String, &KeyMirrorEntry)> {
        self.doc.keys.iter()
    }
}

pub(super) fn merge_entry(
    map: &mut BTreeMap<String, MirrorEntry>,
    id: &str,
    hlc: &Hlc,
    value: Option<ZeroizingString>,
    channel: Option<&ChannelRevision>,
    route: Option<&ChannelRoute>,
) -> bool {
    if channel.is_some_and(|revision| {
        !id.starts_with("llm_channel_") || (!revision.active && value.is_some())
    }) {
        return false;
    }
    match map.get(id) {
        Some(existing)
            if existing
                .channel
                .as_ref()
                .map(ChannelRevision::order)
                .cmp(&channel.map(ChannelRevision::order))
                .then_with(|| {
                    // 同一代内，明确绑定的地址优先。旧设备离线写出的值或删除
                    // 不得仅凭更晚的时间覆盖它。顺序颠倒时也必须收敛到同一结果。
                    existing
                        .route
                        .as_ref()
                        .map(|r| &r.endpoint)
                        .cmp(&route.map(|r| &r.endpoint))
                })
                .then_with(|| existing.hlc.cmp(hlc))
                .is_ge() =>
        {
            false
        }
        _ => {
            map.insert(
                id.to_string(),
                MirrorEntry {
                    hlc: hlc.clone(),
                    route: route.cloned(),
                    channel: channel.cloned(),
                    value,
                },
            );
            true
        }
    }
}

pub(super) fn merge_key(
    map: &mut BTreeMap<String, KeyMirrorEntry>,
    id: &str,
    hlc: &Hlc,
    meta: Option<serde_json::Value>,
    blob: Option<String>,
) -> bool {
    match map.get(id) {
        Some(existing) if existing.hlc >= *hlc => false,
        _ => {
            map.insert(
                id.to_string(),
                KeyMirrorEntry {
                    hlc: hlc.clone(),
                    meta,
                    blob,
                },
            );
            true
        }
    }
}
