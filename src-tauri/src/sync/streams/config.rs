//! 配置流（一期）的驱动：把原先写在 `engine.rs` 里的那套「JSON 叶子镜像」搬到这里。
//!
//! **行为、文件名、AAD 一律逐字节不变**——一期已经部署在老用户机器上，改任何一处都会让他们
//! 读不懂新文件（或新版本读不懂老文件）。
//!
//! 驱动借用 [`Ledger`]：配置流的序号 / 游标 / 镜像 / 基线 / 待上传队列都还在一期账本里
//! （`PersistedState` 顶层字段），不搬家——搬了只会让一期账本与测试一起变形。
//!
//! 引擎在每一轮里依次调用下面的阶段方法（捕获 / 上传 / 拉取 / 落地 / 压缩）。阶段之间会释放
//! 借用、去处理别的流，所以状态都放在账本里，驱动本身不攒东西。

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt;
use serde_json::Value;
use zeroize::Zeroizing;

use super::super::backends::Backend;
use super::super::core::crypto::DataKey;
use super::super::core::format::{
    self, decode_snapshot_plain, snapshot_plain, DeviceInfo, SegmentFile, SnapshotFile,
    TierSwitches,
};
use super::super::core::path::{split_platform_prefix, PrefixKind};
use super::super::core::FileKind;
use super::super::core::{
    affected_vs_doc, apply_to_doc, export_all_at, flatten_scoped, Hlc, Op, OpKind, Path, Platform,
    Seg,
};
use super::super::docedit;
use super::super::engine::{plain_error, rfc3339_from_ms, ApplyMode, SharedView, SyncDeps};
use super::super::history::{change_records, source_label, ChangeCtx, HistoryRecord};
use super::super::join::{prune_local_only, reconcile_connections, remap_connection_refs};
use super::super::ledger::Ledger;
use super::super::pull::{
    list_round, read_segment, segment_inputs, PeerFiles, PeerListings, PullReport,
};
use super::super::sources::{AdapterUpdate, ChannelSync, GuardWarning, SourceAdapter};
use super::super::store::{Cursor, LedgerFiles, StreamName, StreamState};
use super::super::types::JoinStrategy;
use super::channel_capture;
use super::sec_channels::{
    channel_element, channel_endpoint, pending_rebuilds, rebuild_checks, remember_channels,
    verify_removals,
};
use super::{
    SnapshotApplied, StreamApplied, StreamDriver, StreamFileKind, StreamRemote, StreamSnapshot,
    StreamSnapshotLayout,
};
use crate::config::keychain::SecretSlot;
use crate::error::AppError;

/// 一个增量段最多装多少条 op（超过的拆成多个段，免得单个文件大到传不动）。与一期相同。
pub const MAX_OPS_PER_SEGMENT: usize = 4000;

pub enum PullError {
    /// 网络 / 认证 / 权限：整轮失败，退避重试。
    Hard(AppError),
    /// 这台设备有本版本读不懂的新格式数据。
    TooNew,
    /// 这台设备的某个文件坏了（解不开 / 结构不对）：记下来，不耽误其它设备。
    Soft(String),
}

/// 配置流的驱动。见模块文档。
pub struct ConfigStreamDriver<'a> {
    ledger: &'a mut Ledger,
    deps: &'a SyncDeps,
    view: &'a SharedView,
    join_remap: &'a mut BTreeMap<String, String>,
    files: LedgerFiles,
    /// 数据密钥。捕获阶段不需要它（密钥链坏了也要能把本机改动记下来），
    /// 上传 / 拉取 / 压缩时才要求有。
    dk: Option<DataKey>,
}

impl<'a> ConfigStreamDriver<'a> {
    pub fn new(
        ledger: &'a mut Ledger,
        deps: &'a SyncDeps,
        view: &'a SharedView,
        join_remap: &'a mut BTreeMap<String, String>,
        files: LedgerFiles,
        dk: Option<DataKey>,
    ) -> Self {
        Self {
            ledger,
            deps,
            view,
            join_remap,
            files,
            dk,
        }
    }

    fn device_info(&self) -> DeviceInfo {
        DeviceInfo {
            id: self.ledger.st.device_id.clone(),
            name: self.ledger.st.device_name.clone(),
            platform: self.deps.platform.as_str().to_string(),
            app_version: self.deps.app_version.clone(),
        }
    }

    fn tiers(&self) -> TierSwitches {
        self.ledger.st.tiers
    }

    fn now_ms(&self) -> u64 {
        (self.deps.now_ms)()
    }

    pub fn flush(&mut self) -> Result<(), AppError> {
        self.ledger.flush(&self.files)
    }

    // ═══════════════════════════════════════════════════════════════════
    // 捕获
    // ═══════════════════════════════════════════════════════════════════

    /// 对每个源捕获一次本机改动（一期 `capture_all`）。
    pub async fn capture_all(&mut self) -> Result<(), AppError> {
        let wall = self.now_ms();
        let platform = self.deps.platform;
        let adapters = self.deps.adapters.clone();
        for adapter in &adapters {
            let key = adapter.key();
            if self.ledger.is_restoring(key) {
                continue; // 等恢复落地，不能把「全变成默认值」推出去
            }
            let doc = adapter.read_json().await?;
            let receipts = channel_capture::capture(
                self.ledger,
                adapter.as_ref(),
                platform,
                wall,
                &doc,
                &self.deps.config_dir,
            )?;
            if !receipts.is_empty() {
                self.flush()?;
                channel_capture::acknowledge(&self.deps.config_dir, receipts).await;
            }
            if key == "settings" {
                remember_channels(self.ledger);
            }
        }
        // 每个源都至少捕获过一次（恢复中的源会被镜像整份覆盖，不需要再抑制）：升级抑制到此为止
        self.ledger.suppress_pending.clear();
        if self.ledger.st.last_app_version != self.deps.app_version {
            self.ledger.st.last_app_version = self.deps.app_version.clone();
            self.ledger.dirty.state = true;
        }
        Ok(())
    }

    /// 捕获阶段：捕获本机改动并落盘。
    pub async fn phase_capture(&mut self) -> Result<(), AppError> {
        self.capture_all().await?;
        self.flush()
    }

    pub fn has_pending(&self) -> bool {
        !self.ledger.outbox.is_empty()
    }

    // ═══════════════════════════════════════════════════════════════════
    // 上传
    // ═══════════════════════════════════════════════════════════════════

    /// 把待上传队列写成增量段（一期 `upload_outbox`）：4000 op / 段、序号先落盘再 put、
    /// put 成功后才从队列里摘掉。
    pub async fn upload_outbox(&mut self, backend: &Arc<dyn Backend>) -> Result<(), AppError> {
        super::sec_channels::remember_legacy_routes(self.ledger, &self.deps.config_dir)?;
        while !self.ledger.outbox.is_empty() {
            let n = self.ledger.outbox.len().min(MAX_OPS_PER_SEGMENT);
            let batch: Vec<Op> = self.ledger.outbox[..n].to_vec();
            // 序号先预留并落盘：put 成功但随后记账失败时，重传用的是新序号，
            // 读的一方不会因为「这个序号我读过了」漏掉重传里多出来的 op。序号允许有空洞。
            self.ledger.st.seq += 1;
            let seq = self.ledger.st.seq;
            self.ledger.dirty.state = true;
            self.flush()?;
            let plain = format::segment_plain(&self.device_info(), seq, &batch, self.tiers())?;
            let bytes = self.seal_plain(StreamFileKind::Segment, seq, None, &plain)?;
            let path = format::file_path(&self.ledger.st.device_id, FileKind::Segment, seq);
            backend.put(&path, &bytes).await.map_err(storage_err)?;
            self.ledger.outbox.drain(..n);
            self.ledger.dirty.outbox = true;
            self.ledger.st.segs_since_snapshot += 1;
            self.ledger.dirty.state = true;
            self.flush()?;
        }
        Ok(())
    }

    /// 配置流的封包：AAD 用一期的 `seg` / `snap`。
    fn seal_plain(
        &self,
        kind: StreamFileKind,
        seq: u64,
        part: Option<u32>,
        plain: &[u8],
    ) -> Result<Vec<u8>, AppError> {
        let tag = super::aad_tag_for(StreamName::Config, kind);
        let device = &self.ledger.st.device_id;
        let dk = self.dk.as_ref().ok_or_else(missing_data_key)?;
        let bytes = match (kind, part) {
            (StreamFileKind::SnapshotPart, Some(p)) => {
                format::seal_json_part(dk, tag, device, seq, p, plain)?
            }
            _ => format::seal_json(dk, tag, device, seq, plain)?,
        };
        Ok(bytes)
    }

    // ═══════════════════════════════════════════════════════════════════
    // 拉取
    // ═══════════════════════════════════════════════════════════════════

    /// 加入时只有配置流，和日常轮次共用目录查询与拉取逻辑。
    pub(in crate::sync) async fn pull(
        &mut self,
        backend: &Arc<dyn Backend>,
    ) -> Result<PullReport, AppError> {
        let mut dirs = list_round(backend, &self.ledger.st, &[StreamName::Config], None).await;
        self.pull_listed(
            backend,
            dirs.remove(&StreamName::Config).expect("配置流已登记"),
        )
        .await
    }

    pub(in crate::sync) async fn pull_listed(
        &mut self,
        backend: &Arc<dyn Backend>,
        listings: PeerListings,
    ) -> Result<PullReport, AppError> {
        let mut report = PullReport::default();
        for listing in listings {
            let result = match listing {
                Ok(files) => self.pull_device(backend, files, &mut report).await,
                Err(e) => Err(PullError::Hard(storage_err(e))),
            };
            match result {
                Ok(()) => {}
                Err(PullError::Hard(e)) => {
                    // 已读到的部分先落盘（镜像先于游标），下一轮接着来
                    let _ = self.flush();
                    return Err(e);
                }
                Err(PullError::TooNew) => report.needs_upgrade = true,
                Err(PullError::Soft(msg)) => report.soft_errors.push(msg),
            }
        }
        self.flush()?;
        Ok(report)
    }

    fn classify(&self, device: &str, e: format::FormatError) -> PullError {
        if e.is_too_new() {
            return PullError::TooNew;
        }
        let name = self
            .ledger
            .st
            .devices
            .get(device)
            .map(|d| d.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "另一台设备".to_string());
        PullError::Soft(format!("读取「{name}」的同步数据失败：{e}"))
    }

    async fn pull_device(
        &mut self,
        backend: &Arc<dyn Backend>,
        files: PeerFiles,
        report: &mut PullReport,
    ) -> Result<(), PullError> {
        let PeerFiles {
            device,
            mut cursor,
            snapshot,
            segments,
        } = files;
        let device = device.as_str();
        let wall = self.now_ms();

        // 先完整吸收快照，才读它之后的增量段。
        if let Some(latest) = snapshot {
            let path = format::file_path(device, FileKind::Snapshot, latest);
            let Some(bytes) = backend
                .get(&path)
                .await
                .map_err(|e| PullError::Hard(storage_err(e)))?
            else {
                report.missing_file = true;
                return Ok(()); // 列出来又读不到（对方正在压缩）：下一轮重新列
            };
            let dk = self
                .dk
                .as_ref()
                .ok_or_else(|| PullError::Hard(missing_data_key()))?;
            let snap = format::decode_snapshot(dk, device, latest, &bytes)
                .map_err(|e| self.classify(device, e))?;
            self.ledger.ingest_snapshot(&snap, wall, rfc3339_from_ms);
            cursor = Cursor::snapshot(latest);
            self.ledger.set_cursor(device, cursor.clone());
            report.received = true;
        }

        // 并发取文件并验密，仍按序处理结果、推进游标。前一段读不到时不能吸收后面的段。
        let dk = self
            .dk
            .as_ref()
            .ok_or_else(|| PullError::Hard(missing_data_key()))?;
        let inputs = segment_inputs(backend, StreamName::Config, device, &segments).await;
        let downloads = futures::stream::iter(inputs)
            .map(|(seq, size, prefetched)| async move {
                let path = format::file_path(device, FileKind::Segment, seq);
                let result = read_segment(backend, &path, size, prefetched, |bytes| {
                    format::decode_segment(dk, device, seq, bytes)
                })
                .await;
                (seq, result)
            })
            .buffered(backend.parallel_reads().max(1));
        futures::pin_mut!(downloads);
        while let Some((seq, result)) = downloads.next().await {
            let Some((_, decoded)) = result.map_err(|e| PullError::Hard(storage_err(e)))? else {
                report.missing_file = true;
                return Ok(());
            };
            let seg = decoded.map_err(|e| self.classify(device, e))?;
            self.ledger.ingest_segment(&seg, wall, rfc3339_from_ms);
            cursor.seg = seq;
            self.ledger.set_cursor(device, cursor.clone());
            report.received = true;
        }
        Ok(())
    }

    // ═══════════════════════════════════════════════════════════════════
    // 落地
    // ═══════════════════════════════════════════════════════════════════

    /// 对所有需要落地的源落地。返回各源的错误文案（落地失败不影响别的源）。
    pub async fn apply_pending(&mut self, channels_ready: bool) -> Vec<String> {
        let mut errors = Vec::new();
        let adapters = self.deps.adapters.clone();
        for adapter in adapters {
            let key = adapter.key();
            if !self.ledger.needs_apply(key) {
                continue;
            }
            let mode = if self.ledger.is_restoring(key) {
                ApplyMode::Restore
            } else if !channels_ready && key == "settings" {
                ApplyMode::DeferEndpoints
            } else {
                ApplyMode::Normal
            };
            if let Err(e) = self.merge_into_doc(&adapter, mode).await {
                log::warn!(
                    "同步：{} 落地失败（下一轮重试）: {}",
                    source_label(key),
                    plain_error(&e)
                );
                errors.push(format!("{}：{}", source_label(key), plain_error(&e)));
            }
        }
        errors
    }

    /// 在一个源的写者锁内：（常规模式）先捕获本机改动 → 把文档对齐到镜像 → 提交 → 基线 = 提交后的序列化。
    pub async fn merge_into_doc(
        &mut self,
        adapter: &Arc<dyn SourceAdapter>,
        mode: ApplyMode,
    ) -> Result<bool, AppError> {
        let key = adapter.key();
        let rules = adapter.rules();
        let platform = self.deps.platform;
        let wall = self.now_ms();
        let zero = Hlc::zero_for(self.ledger.device_id().to_string());
        let join_strategy = match mode {
            ApplyMode::Join(strategy) => Some(strategy),
            _ => None,
        };
        let remap = if join_strategy.is_some() {
            self.join_remap.clone()
        } else {
            BTreeMap::new()
        };

        #[derive(Default)]
        struct Scratch {
            dedupe: Vec<(String, String)>,
            receipts: channel_capture::Receipts,
            deferred_endpoint: bool,
            warnings: Vec<GuardWarning>,
            /// 加入同步时本机引用改写的落点（sync 路径 → 改写后的值）。落地之后要再确认一次。
            ref_fixes: Vec<(Path, Value)>,
            /// 「以云端为准」加入时丢弃的本机独有条目数。
            dropped: usize,
        }
        let mut scratch = Scratch::default();
        // 一台设备离线期间另一台删掉又复建同一 ID，最终配置可能只表现为改地址，
        // 甚至完全不变。明确旧代的两槽随一次设置事务处理，不能先把旧值交给新地址。
        let rebuilds =
            if key == "settings" && matches!(mode, ApplyMode::Normal | ApplyMode::DeferEndpoints) {
                pending_rebuilds(self.ledger)
            } else {
                BTreeMap::new()
            };
        let checks = if mode == ApplyMode::Normal {
            let dk = self.dk.as_ref().filter(|_| self.ledger.st.tiers.secret);
            rebuild_checks(&rebuilds, &self.deps.config_dir, dk)?
        } else {
            BTreeMap::new()
        };
        let rejoined = channel_capture::rejoined_channels(self.ledger, key, join_strategy);
        let has_checks = !checks.is_empty() || !rejoined.is_empty();
        let deletion_guard = channel_capture::removal_guard(
            key,
            mode,
            self.ledger.st.tiers.secret,
            &self.deps.config_dir,
        );
        let endpoints =
            if key == "settings" && mode == ApplyMode::Normal && self.ledger.st.tiers.secret {
                Some(super::sec::endpoint_lookup(
                    self.ledger,
                    &self.deps.config_dir,
                    self.dk.as_ref().ok_or_else(missing_data_key)?,
                )?)
            } else {
                None
            };

        let update: AdapterUpdate = {
            let dir = &self.deps.config_dir;
            let ledger = &mut *self.ledger;
            let scratch = &mut scratch;
            let proposal = {
                let adapter_ref = adapter.clone();
                Box::new(move |current: &Value| {
                    let mut doc = current.clone();
                    match mode {
                        ApplyMode::Normal | ApplyMode::DeferEndpoints => {
                            // 防抖窗口里的本机改动：落地之前先捕获，否则会被镜像里的旧值盖回去
                            scratch.receipts = channel_capture::capture(
                                ledger,
                                adapter_ref.as_ref(),
                                platform,
                                wall,
                                current,
                                dir,
                            )?;
                        }
                        ApplyMode::Restore if key == "settings" => {
                            channel_capture::protect_offline_additions(
                                ledger, current, rules, platform, wall,
                            )?;
                        }
                        ApplyMode::Restore => {}
                        ApplyMode::Join(strategy) => {
                            if key == "connections" {
                                let visible = ledger
                                    .mirrors
                                    .get(key)
                                    .map(|m| m.visible())
                                    .unwrap_or_default();
                                scratch.dedupe = reconcile_connections(&mut doc, &visible);
                            }
                            if !remap.is_empty() {
                                remap_connection_refs(key, &mut doc, &remap);
                                // 记下改写后的值：下面 ZERO 导出的本机数据对上云端的同名字段时会输给
                                // 云端（云端赢），落地后要把这些引用改回来，否则留下指向已删连接的悬空引用
                                scratch.ref_fixes = ref_targets(key, &doc, rules, platform, ledger);
                            }
                            if strategy == JoinStrategy::Cloud {
                                // 以云端为准：本机独有的条目丢弃、不上传；同名字段稍后由云端的值盖掉。
                                // 引用改写（上面的 ref_fixes）是「本机比云端新」的修正，这里不适用。
                                scratch.ref_fixes.clear();
                                let visible = ledger
                                    .mirrors
                                    .get(key)
                                    .map(|m| m.visible())
                                    .unwrap_or_default();
                                let idmaps = ledger.st.idmaps.entry(key.to_string()).or_default();
                                scratch.dropped =
                                    prune_local_only(&mut doc, &visible, rules, platform, idmaps);
                            } else {
                                // 本机已有数据并入镜像并上传（别的设备也该有这些）：
                                // 合并 = 以 ZERO 并入，同名字段云端赢、本机独有的保留；
                                // 以本机为准 = 以当前时钟并入，同名字段本机赢。
                                let hlc = if strategy == JoinStrategy::Local {
                                    ledger.clock.now(wall)
                                } else {
                                    zero.clone()
                                };
                                let idmaps = ledger.st.idmaps.entry(key.to_string()).or_default();
                                let ops = export_all_at(key, &doc, rules, platform, idmaps, &hlc);
                                if !ops.is_empty() {
                                    let mirror = ledger.mirrors.entry(key.to_string()).or_default();
                                    for op in &ops {
                                        mirror.merge(op);
                                    }
                                    ledger.dirty.mirrors.insert(key.to_string());
                                    ledger.outbox.extend(ops);
                                    ledger.dirty.outbox = true;
                                }
                            }
                        }
                    }

                    let mirror = ledger.mirrors.get(key).cloned().unwrap_or_default();
                    let mut affected = {
                        let idmaps = ledger.st.idmaps.entry(key.to_string()).or_default();
                        affected_vs_doc(&doc, &mirror, rules, platform, idmaps)
                    };
                    ledger.dirty.state = true;

                    // 机密未追平时，旧凭据也不能先换到新地址。只暂缓已有渠道的改址，
                    // 新增、删除和其他配置照常落地，保留待落地标记供下轮重新对齐。
                    let visible = mirror.visible();
                    if mode == ApplyMode::DeferEndpoints {
                        let count = affected.len();
                        affected.retain(|path| {
                            if path
                                .get(..3)
                                .and_then(channel_element)
                                .is_some_and(|id| rebuilds.contains_key(id))
                            {
                                return false;
                            }
                            channel_endpoint(path).is_none()
                                || !visible.contains_key(path)
                                || docedit::get_leaf(&doc, path).is_none()
                        });
                        scratch.deferred_endpoint = affected.len() != count || !rebuilds.is_empty();
                    }

                    // 扣下的大量删除：这些元素在镜像里还活着，但本机已经删了，别把它们写回来
                    let held = ledger.held_paths(key);
                    if !held.is_empty() {
                        affected.retain(|p| !held.iter().any(|h| p.starts_with(h)));
                    }
                    // 来源特有的安全过滤（known_hosts 的指纹冲突）
                    scratch.warnings = adapter_ref.guard_affected(&doc, &visible, &mut affected);

                    let mut new_doc = if affected.is_empty() {
                        doc.clone()
                    } else {
                        apply_to_doc(&doc, &mirror, &affected, rules, platform)
                    };
                    // 加入同步：让改写过的引用在落地之后仍然成立。上面按 ZERO 导出的本机数据遇到
                    // 「云端也有这个字段」会输给云端（云端赢），一条指向已被去重掉的连接的引用就被
                    // 云端的旧值盖回去了（典型：云端的多机清单是空的）。悬空引用是错的，所以这里把
                    // 它按当前时钟写回来——这是本机的修正，不是要让云端旧值赢。
                    if join_strategy.is_some() && !scratch.ref_fixes.is_empty() {
                        let mut ops = Vec::new();
                        for (path, value) in &scratch.ref_fixes {
                            let dpath = match split_platform_prefix(path, platform) {
                                (PrefixKind::Other, _) => continue,
                                (_, rest) => rest.to_vec(),
                            };
                            if docedit::get_leaf(&new_doc, &dpath) == Some(value) {
                                continue;
                            }
                            docedit::set_leaf(&mut new_doc, &dpath, value.clone());
                            let hlc = ledger.clock.now(wall);
                            ops.push(Op {
                                source: key.to_string(),
                                path: path.clone(),
                                kind: OpKind::Set(value.clone()),
                                hlc,
                            });
                        }
                        if !ops.is_empty() {
                            let mirror = ledger.mirrors.entry(key.to_string()).or_default();
                            for op in &ops {
                                mirror.merge(op);
                            }
                            ledger.dirty.mirrors.insert(key.to_string());
                            ledger.outbox.extend(ops);
                            ledger.dirty.outbox = true;
                        }
                    }
                    // 仅用户明确选择「以云端为准」加入时允许清掉本机独有的项目。
                    if key == "settings" && join_strategy != Some(JoinStrategy::Cloud) {
                        verify_removals(ledger, current, &new_doc)?;
                    }
                    if new_doc == *current && !has_checks {
                        Ok(None)
                    } else {
                        Ok(Some(new_doc))
                    }
                })
            };
            adapter
                .update_for_sync(
                    proposal,
                    ChannelSync {
                        origin: super::super::sources::ChannelOrigin::Remote,
                        rejoined,
                        deletion_guard,
                        rebuilds: checks,
                        endpoints,
                    },
                )
                .await?
        };

        let AdapterUpdate {
            committed,
            json,
            before,
        } = update;

        // 提交成功（或确认无需改动）才推进基线与落地标记
        self.ledger.set_baseline(key, json.clone());
        self.ledger.set_applied(key, !scratch.deferred_endpoint);
        self.ledger.set_needs_restore(key, false);
        if key == "settings" {
            remember_channels(self.ledger);
        }
        self.ledger.dirty.mirrors.insert(key.to_string());

        let mut records: Vec<HistoryRecord> = Vec::new();
        let at = rfc3339_from_ms(self.now_ms());
        if committed {
            let idmaps = self.ledger.st.idmaps.get(key).cloned().unwrap_or_default();
            let mirror = self.ledger.mirrors.get(key).cloned().unwrap_or_default();
            let ctx = ChangeCtx {
                source: key,
                rules,
                platform,
                idmaps: &idmaps,
                mirror: &mirror,
                devices: self.ledger.device_records(),
                self_device_id: self.ledger.device_id(),
                at: &at,
            };
            let changes = change_records(&ctx, &before, &json);
            if join_strategy.is_some() {
                if !changes.is_empty() {
                    records.push(HistoryRecord::summary(
                        key,
                        &at,
                        "云端",
                        &format!(
                            "加入同步：把云端的 {} 处{}合并到了本机",
                            changes.len(),
                            source_label(key)
                        ),
                    ));
                }
                if scratch.dropped > 0 {
                    records.push(HistoryRecord::summary(
                        key,
                        &at,
                        "本机",
                        &format!(
                            "以云端为准加入同步：本机独有的 {} 项{}已丢弃",
                            scratch.dropped,
                            source_label(key)
                        ),
                    ));
                }
            } else {
                records.extend(changes);
            }
        }
        for w in &scratch.warnings {
            records.push(HistoryRecord::warning(
                key,
                &at,
                "云端",
                &w.path,
                &w.text,
                &w.dedupe_key,
            ));
        }
        if !records.is_empty() {
            self.view.history.lock().push_many(records);
        }

        // 加入同步的连接去重：被丢掉的本机连接的密码 / 口令搬到云端那条名下。
        // **必须在 `after_apply` 之前**：`ConnectionsPostApply` 会把从文档里消失的连接
        // 在密钥链里的凭据一并删掉（同 `config_delete_connection`），搬晚了就什么都搬不着了。
        if !scratch.dedupe.is_empty() {
            for (local_id, cloud_id) in &scratch.dedupe {
                migrate_connection_secrets(self.deps.secrets.as_ref(), local_id, cloud_id);
                self.join_remap.insert(local_id.clone(), cloud_id.clone());
            }
        }

        if committed {
            adapter.after_apply(&before, &json).await;
            self.deps.events.data_applied(key);
        }
        if !scratch.receipts.is_empty() {
            self.flush()?;
            channel_capture::acknowledge(&self.deps.config_dir, scratch.receipts).await;
        }
        Ok(committed)
    }

    // ═══════════════════════════════════════════════════════════════════
    // 压缩
    // ═══════════════════════════════════════════════════════════════════

    /// 本机增量段攒到 50 个就写一个快照、清理旧文件（只删自己的）。失败只记日志，不影响这一轮。
    pub async fn maybe_compact(&mut self, backend: &Arc<dyn Backend>) -> Result<(), AppError> {
        if self.ledger.st.segs_since_snapshot < super::super::engine::COMPACT_AFTER_SEGS
            || !self.ledger.outbox.is_empty()
            || channel_capture::has_held_channels(self.ledger)
        {
            return Ok(());
        }
        let seq = self.ledger.st.seq;
        let device = self.ledger.st.device_id.clone();
        let (mirrors, idmaps) = self.ledger.snapshot_parts();
        let plain = snapshot_plain(&self.device_info(), seq, &mirrors, &idmaps, self.tiers())?;
        let bytes = self.seal_plain(StreamFileKind::Snapshot, seq, None, &plain)?;
        backend
            .put(&format::file_path(&device, FileKind::Snapshot, seq), &bytes)
            .await
            .map_err(storage_err)?;
        self.ledger.st.segs_since_snapshot = 0;
        self.ledger.dirty.state = true;
        self.flush()?;

        // 清理：本机 ≤ seq 的增量段，以及更早的快照（只留最新两个）。别人的文件永远不动。
        let own = backend
            .list(&format::device_dir(&device))
            .await
            .map_err(storage_err)?;
        let mut snaps: Vec<u64> = Vec::new();
        let mut stale: Vec<String> = Vec::new();
        for f in own.iter().filter(|f| !f.is_dir) {
            match format::parse_file_name(&f.name) {
                Some((FileKind::Segment, s)) if s <= seq => {
                    stale.push(format::file_path(&device, FileKind::Segment, s))
                }
                Some((FileKind::Snapshot, s)) => snaps.push(s),
                _ => {}
            }
        }
        snaps.sort_unstable();
        if snaps.len() > 2 {
            for s in &snaps[..snaps.len() - 2] {
                stale.push(format::file_path(&device, FileKind::Snapshot, *s));
            }
        }
        // 快照已发布且已落账，这些旧文件互不依赖。等本批全部结束再处理错误。
        for batch in stale.chunks(backend.parallel_writes().max(1)) {
            let results =
                futures::future::join_all(batch.iter().map(|path| backend.delete(path))).await;
            for result in results {
                result.map_err(storage_err)?;
            }
        }
        Ok(())
    }
}

/// 数据密钥丢了（系统密钥链被清理）：文案与一期一致，告诉用户怎么恢复。
fn missing_data_key() -> AppError {
    AppError::Other(
        "找不到同步的加密密钥（可能被系统清理了）。请先停止同步，再用恢复密钥重新加入。".into(),
    )
}

/// `storage::StorageError` → `AppError`（文案是给人看的中文整句）。
pub(crate) fn storage_err(e: super::super::storage::StorageError) -> AppError {
    AppError::from(e)
}

/// 把本机连接 `from` 的密码 / 私钥口令 / 跳板机凭据搬到 `to` 名下（`to` 已经有的不覆盖），再清掉 `from`。
pub fn migrate_connection_secrets(
    secrets: &dyn super::super::secrets::SyncSecretStore,
    from: &str,
    to: &str,
) {
    for (old, new) in SecretSlot::for_connection(from)
        .into_iter()
        .zip(SecretSlot::for_connection(to))
    {
        let moved = (|| -> Result<(), AppError> {
            if let Some(value) = secrets.get(&old)?.map(Zeroizing::new) {
                if secrets.get(&new)?.is_none() {
                    secrets.set(&new, &value)?;
                }
                secrets.delete(&old)?;
            }
            Ok(())
        })();
        if let Err(e) = moved {
            log::warn!("同步：迁移重复连接的{}失败: {}", old.describe(), e);
        }
    }
}

/// 加入同步时记下「本机文档里指向连接 id 的引用」当前的值（sync 路径 → 值）。
///
/// 只取受 `remap_connection_refs` 影响的那几处（快捷指令的 `sessionKey`、设置里的多机清单），
/// 用同一个扁平化把路径算出来，落地之后照这份清单把值写回去。
pub fn ref_targets(
    key: &str,
    doc: &Value,
    rules: &super::super::core::ScopeRules,
    platform: Platform,
    ledger: &Ledger,
) -> Vec<(Path, Value)> {
    let mut reg = ledger.st.idmaps.get(key).cloned().unwrap_or_default();
    let flat = flatten_scoped(doc, rules, platform, &mut reg);
    flat.into_iter()
        .filter(|(path, _)| match key {
            "quickCommands" => {
                matches!(path.as_slice(), [Seg::Key(list), Seg::Id { .. }, Seg::Key(f)]
                    if list == "commands" && f == "sessionKey")
            }
            "settings" => path
                .last()
                .is_some_and(|s| matches!(s, Seg::Key(k) if k == "multiHostConnectionIds")),
            _ => false,
        })
        .collect()
}

#[async_trait]
impl<'a> StreamDriver for ConfigStreamDriver<'a> {
    fn name(&self) -> StreamName {
        StreamName::Config
    }

    fn state(&self) -> StreamState {
        self.ledger.st.stream(StreamName::Config)
    }

    fn set_state(&mut self, s: StreamState) {
        self.ledger.st.set_stream(StreamName::Config, s);
        self.ledger.dirty.state = true;
    }

    fn snapshot_layout(&self) -> StreamSnapshotLayout {
        StreamSnapshotLayout::SingleFile
    }

    async fn capture(&mut self) -> Result<Vec<Vec<u8>>, AppError> {
        self.capture_all().await?;
        // 配置流的段在 `upload_outbox` 里按段落盘 + 封包（要边传边摘队列），这里不预生成明文。
        Ok(Vec::new())
    }

    async fn ack_capture(&mut self) -> Result<(), AppError> {
        // `upload_outbox` 自己按段摘队列；配置流没有额外的「ack」要做。
        Ok(())
    }

    /// 配置档恒为开，没有「首次开启」这回事；等价于一次普通捕获。
    async fn export_full(&mut self) -> Result<Vec<Vec<u8>>, AppError> {
        self.capture_all().await?;
        Ok(Vec::new())
    }

    /// 配置流的段已由引擎解密、核对过身份（设备 id / seq 与文件位置一致）。
    async fn apply_segment(&mut self, plain: &[u8]) -> Result<StreamApplied, AppError> {
        let file: SegmentFile = serde_json::from_slice(plain)
            .map_err(|e| AppError::Other(format!("同步数据无法解析：{e}")))?;
        let changed = self
            .ledger
            .ingest_segment(&file, self.now_ms(), rfc3339_from_ms);
        Ok(StreamApplied {
            changed: !changed.is_empty(),
            ..Default::default()
        })
    }

    /// 配置流的远端快照：单文件、整份镜像合并。
    async fn apply_snapshot(
        &mut self,
        remote: &dyn StreamRemote,
        index_seq: u64,
    ) -> Result<SnapshotApplied, AppError> {
        let path =
            format::stream_snapshot_path(remote.peer(), format::RemoteStream::Config, index_seq);
        let Some(bytes) = remote.get(&path).await? else {
            // 列出来又读不到（对方正在压缩）：不算完成，绝不能推进游标。
            return Ok(SnapshotApplied::Incomplete);
        };
        let plain = remote.open(StreamFileKind::Snapshot, index_seq, None, &bytes)?;
        let snap: SnapshotFile = decode_snapshot_plain(remote.peer(), index_seq, &plain)?;
        let changed = self
            .ledger
            .ingest_snapshot(&snap, self.now_ms(), rfc3339_from_ms);
        Ok(SnapshotApplied::Complete(StreamApplied {
            changed: !changed.is_empty(),
            ..Default::default()
        }))
    }

    async fn land(&mut self, settings_ready: bool) -> Result<StreamApplied, AppError> {
        let errors = self.apply_pending(settings_ready).await;
        if errors.is_empty() {
            Ok(StreamApplied {
                changed: true,
                ..Default::default()
            })
        } else {
            Err(AppError::Other(errors.join("；")))
        }
    }

    async fn make_snapshot(&mut self) -> Result<Option<StreamSnapshot>, AppError> {
        if self.ledger.st.segs_since_snapshot < super::super::engine::COMPACT_AFTER_SEGS
            || !self.ledger.outbox.is_empty()
            || channel_capture::has_held_channels(self.ledger)
        {
            return Ok(None);
        }
        let seq = self.ledger.st.seq;
        let (mirrors, idmaps) = self.ledger.snapshot_parts();
        let plain = snapshot_plain(&self.device_info(), seq, &mirrors, &idmaps, self.tiers())?;
        let mut files = BTreeMap::new();
        files.insert(format::file_name(FileKind::Snapshot, seq), plain);
        Ok(Some(StreamSnapshot {
            files,
            total_items: mirrors.len(),
            publication: super::SnapshotPublication::Legacy,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ref_targets_only_picks_connection_references() {
        let mut ledger = Ledger::fresh();
        ledger.set_identity("A");
        let doc = serde_json::json!({
            "commands": [
                {"id": "q1", "sessionKey": "c1"},
                {"id": "q2", "sessionKey": null}
            ]
        });
        let targets = ref_targets(
            "quickCommands",
            &doc,
            &crate::sync::core::ScopeRules::SHARED_ALL,
            crate::sync::core::Platform::Desktop,
            &ledger,
        );
        assert_eq!(
            targets.len(),
            2,
            "两个 sessionKey 叶子都在（null 也是叶子）"
        );
        assert!(targets
            .iter()
            .all(|(p, _)| matches!(p.last(), Some(Seg::Key(k)) if k == "sessionKey")));

        let settings = serde_json::json!({
            "experimentalSettings": {"multiHostConnectionIds": ["c1"]},
            "fontSize": 14
        });
        let targets = ref_targets(
            "settings",
            &settings,
            &crate::sync::core::ScopeRules::SHARED_ALL,
            crate::sync::core::Platform::Desktop,
            &ledger,
        );
        assert_eq!(targets.len(), 1);

        assert!(ref_targets(
            "skills",
            &settings,
            &crate::sync::core::ScopeRules::SHARED_ALL,
            crate::sync::core::Platform::Desktop,
            &ledger
        )
        .is_empty());
    }
}
