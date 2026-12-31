//! 只执行本机设置提交明确授权的清理。没有任务时不读凭据，也绝不枚举系统密钥链。
//! 本机任务先写准备记录，设置提交后转为可重试。崩溃恢复只认对应的落盘版本。
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::keychain::{self, SecretSlot};
use super::secret_store::SecretStore;
use super::{AppSettings, PROFILE_IDENTIFIER};
use crate::data::{atomic_write, DataSourceId};
use crate::error::AppError;

#[derive(Default, Clone, PartialEq, Eq)]
pub(crate) struct Channels {
    // 插件和重复 ID 都参与归属检查，但只有普通渠道可以发起清理。
    pub ids: BTreeSet<String>,
    pub ordinary: BTreeMap<String, String>,
    accounts: BTreeMap<String, usize>,
}

fn account_key(slot: &SecretSlot) -> String {
    let account = slot.account();
    if cfg!(windows) {
        account.to_lowercase()
    } else {
        account.into_owned()
    }
}

/// 历史手工连接 ID 直接用作密码账号，可能与模型槽同名。只取连接编号，不读任何口令。
pub(super) fn connection_accounts(dir: &Path) -> Result<BTreeSet<String>, AppError> {
    #[derive(Deserialize)]
    struct Document {
        connections: Vec<Owner>,
    }
    #[derive(Deserialize)]
    struct Owner {
        id: String,
    }
    let invalid =
        || AppError::Config("连接配置无法核对，已保留原有渠道凭据。请检查连接配置后重试".into());
    let raw = match std::fs::read(DataSourceId::Connections.path(dir)) {
        Ok(data) => Zeroizing::new(data),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(_) => return Err(invalid()),
    };
    if raw.iter().all(u8::is_ascii_whitespace) {
        return Ok(BTreeSet::new());
    }
    let doc: Document = serde_json::from_slice(&raw).map_err(|_| invalid())?;
    Ok(doc
        .connections
        .into_iter()
        .map(|c| account_key(&SecretSlot::SshPassword(c.id)))
        .collect())
}

impl Channels {
    pub fn from_settings(settings: &AppSettings) -> Self {
        Self::from_channels(&settings.llm_registry.channels)
    }
    pub fn from_channels(channels: &[crate::llm::registry::ChannelConfig]) -> Self {
        let mut this = Self::default();
        let mut ambiguous = BTreeSet::new();
        for channel in channels {
            let id = &channel.id;
            if !this.ids.insert(id.clone()) || channel.is_plugin() || id.trim().is_empty() {
                ambiguous.insert(id.clone());
            } else {
                this.ordinary
                    .insert(id.clone(), channel.base_url.trim().to_owned());
            }
            for slot in SecretSlot::for_channel(id) {
                *this.accounts.entry(account_key(&slot)).or_default() += 1;
            }
        }
        this.ordinary.retain(|id, _| !ambiguous.contains(id));
        this
    }

    pub(super) fn reserve(&mut self, accounts: &BTreeSet<String>) {
        for account in accounts {
            *self.accounts.entry(account.clone()).or_default() += 1;
        }
    }

    pub(super) fn install_read_guards(&self) {
        for id in &self.ids {
            let ambiguous = SecretSlot::for_channel(id)
                .iter()
                .any(|s| !self.owns_exclusively(s));
            keychain::mark_channel_conflict(id, ambiguous);
        }
    }

    pub fn owns_exclusively(&self, slot: &SecretSlot) -> bool {
        self.accounts.get(&account_key(slot)) == Some(&1)
    }

    pub(crate) fn protects(&self, slot: &SecretSlot) -> bool {
        self.accounts.contains_key(&account_key(slot))
    }
}

#[derive(Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Jobs {
    // 按槽位确认。已成功的一项绝不能因为另一项失败而重复删除。
    remove: BTreeMap<String, [bool; 2]>,
    // 只记目的渠道和地址指纹，不记录地址、密钥或请求头。
    legacy: Option<(String, String)>,
    // 地址来源不明、编辑中断或账号归属冲突时暂停使用，等待重新填写或删除渠道。
    #[serde(default)]
    paused: SlotFlags,
    // 本机确认过的地址指纹。单独恢复 settings.json 时，不能把当前凭据送到旧地址。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    endpoints: BTreeMap<String, String>,
    // 一次明确的单项清空有一个本机随机编号。无此记录，单凭系统返回空值不能向别的设备发删除。
    // 只在本机保留到再次编辑该项或移除渠道，不含任何凭据或摘要。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    cleared: BTreeMap<String, [Option<uuid::Uuid>; 2]>,
    // 本机明确删掉的渠道。清理完成不代表配置同步已经记账，两个状态分开保存。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    removed_locally: BTreeMap<String, uuid::Uuid>,
}

pub(super) type SlotFlags = BTreeMap<String, [bool; 2]>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Prepared {
    #[serde(default)]
    editing: SlotFlags,
    settings_digest: String,
    jobs: Jobs,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    app: String,
    pending: Jobs,
    prepared: Option<Prepared>,
}

pub(super) struct Queue {
    path: PathBuf,
    persisted: Option<String>,
    journal: Journal,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn io_error() -> AppError {
    AppError::Config("无法核对本机渠道凭据的待处理记录。请检查配置目录和磁盘空间后重试".into())
}

impl Jobs {
    fn pause(&mut self, editing: SlotFlags) {
        for (id, flags) in editing {
            let paused = self.paused.entry(id).or_default();
            paused[0] |= flags[0];
            paused[1] |= flags[1];
        }
    }

    fn keep_authorized(&mut self, channels: &Channels) {
        self.removed_locally
            .retain(|id, _| !channels.ids.contains(id));
        self.cleared.retain(|id, tokens| {
            if !channels.ordinary.contains_key(id) {
                return false;
            }
            for (slot, token) in SecretSlot::for_channel(id).iter().zip(tokens.iter_mut()) {
                if !channels.owns_exclusively(slot) {
                    *token = None;
                }
            }
            tokens.iter().any(Option::is_some)
        });
        // 临时丢失配置时可能看不到任何旧渠道。暂停标记只随明确删除或重新填写释放。
        let mut retained = SlotFlags::new();
        self.remove.retain(|id, flags| {
            if id.trim().is_empty() || channels.ids.contains(id) {
                // 旧清理还没有做完，备份里的同编号渠道却回来了。不能再删，
                // 也不能把清理失败的旧槽位直接交给这份配置。
                if channels.ids.contains(id) && flags.iter().any(|flag| *flag) {
                    retained.insert(id.clone(), *flags);
                }
                return false;
            }
            // 兼容旧的手工 ID。headers_X 的 Key 与 X 的请求头会使用同一账号。
            for (flag, slot) in flags.iter_mut().zip(SecretSlot::for_channel(id)) {
                *flag &= !channels.protects(&slot);
            }
            flags.iter().any(|flag| *flag)
        });
        self.pause(retained);
        if let Some((id, expected)) = &self.legacy {
            if self.paused.contains_key(id)
                || !channels
                    .ordinary
                    .get(id)
                    .is_some_and(|url| digest(url.as_bytes()) == *expected)
                || !channels.owns_exclusively(&SecretSlot::LlmChannel(id.clone()))
            {
                self.legacy = None;
            }
        }
    }

    fn run(&mut self, store: &dyn SecretStore) {
        self.remove.retain(|id, flags| {
            for (flag, slot) in flags.iter_mut().zip(SecretSlot::for_channel(id)) {
                if *flag && store.delete(&slot).is_ok() {
                    *flag = false;
                }
            }
            flags.iter().any(|flag| *flag)
        });
        if let Some((id, _)) = &self.legacy {
            if migrate_legacy(store, id).is_ok() {
                self.legacy = None;
            }
        }
    }

    fn work_pending(&self) -> bool {
        !self.remove.is_empty() || self.legacy.is_some()
    }

    fn empty(&self) -> bool {
        !self.work_pending()
            && self.paused.is_empty()
            && self.endpoints.is_empty()
            && self.cleared.is_empty()
            && self.removed_locally.is_empty()
    }
}

fn migrate_legacy(store: &dyn SecretStore, id: &str) -> Result<(), AppError> {
    let destination = SecretSlot::LlmChannel(id.to_owned());
    // 迁移只填空位。同步、本机新写入或其他进程已经写好的内容优先。
    if store.get(&destination)?.map(Zeroizing::new).is_none() {
        if let Some(key) = store.get(&SecretSlot::LegacyLlmApiKey)?.map(Zeroizing::new) {
            if !key.is_empty() {
                store.set(&destination, &key)?;
            }
        }
    }
    Ok(())
}

impl Queue {
    fn load(dir: &Path) -> Result<Self, AppError> {
        let path = DataSourceId::ChannelCredentialJobs.path(dir);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    path,
                    persisted: None,
                    journal: Journal {
                        app: PROFILE_IDENTIFIER.to_owned(),
                        pending: Jobs::default(),
                        prepared: None,
                    },
                })
            }
            Err(_) => return Err(io_error()),
        };
        let journal: Journal = serde_json::from_slice(&bytes).map_err(|_| io_error())?;
        if journal.app != PROFILE_IDENTIFIER {
            return Err(io_error());
        }
        Ok(Self {
            path,
            persisted: Some(digest(&bytes)),
            journal,
        })
    }

    /// 仅供首次合并的只读比较。文件缺失时只允许纯地址指纹，准备记录和待办都要拦住。
    pub fn permits_snapshot(dir: &Path, live: &mut Channels) -> bool {
        let Ok(mut queue) = Self::load(dir) else {
            return false;
        };
        if queue.journal.prepared.is_some()
            || live
                .ordinary
                .iter()
                .any(|(id, url)| queue.address_changed(id, url))
        {
            return false;
        }
        queue.journal.pending.endpoints.clear();
        if !queue.journal.pending.empty() {
            return false;
        }
        let Ok(reserved) = connection_accounts(dir) else {
            return false;
        };
        live.reserve(&reserved);
        true
    }

    /// 调用方持有渠道文件锁。不存在时什么也不创建。
    pub fn open(dir: &Path, live: &Channels) -> Result<Self, AppError> {
        let mut queue = Self::load(dir)?;
        let journal = &mut queue.journal;
        if let Some(prepared) = journal.prepared.take() {
            let applied = match std::fs::read(DataSourceId::Settings.path(dir)) {
                Ok(raw) => digest(&Zeroizing::new(raw)) == prepared.settings_digest,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                Err(_) => return Err(io_error()),
            };
            if applied {
                journal.pending = prepared.jobs;
            }
            // 崩溃也可能发生在配置已回滚、凭据尚未恢复时。两个地址都不能冒险。
            // 只有删除和迁移必须匹配提交摘要，暂停使用不删除任何数据。
            journal.pending.pause(prepared.editing);
        }
        journal.pending.keep_authorized(live);
        Ok(queue)
    }

    pub fn after_install(&self) -> &SlotFlags {
        self.journal
            .prepared
            .as_ref()
            .map_or(&self.journal.pending.paused, |p| &p.jobs.paused)
    }

    pub fn paused(&self) -> &SlotFlags {
        &self.journal.pending.paused
    }

    /// 一次性兼容没有地址指纹的旧安装。若存在上次同步时的本机快照，用它核对，
    /// 否则以首次完整读取的设置为准。这里不读取系统机密，也不解除旧暂停。
    pub fn check_addresses(
        &mut self,
        live: &Channels,
        previous: impl FnOnce() -> BTreeMap<String, String>,
    ) {
        let jobs = &mut self.journal.pending;
        let previous = live
            .ordinary
            .keys()
            .any(|id| !jobs.endpoints.contains_key(id))
            .then(previous)
            .unwrap_or_default();
        for (id, url) in &live.ordinary {
            let expected = jobs
                .endpoints
                .entry(id.clone())
                .or_insert_with(|| digest(previous.get(id).unwrap_or(url).trim().as_bytes()));
            if *expected != digest(url.as_bytes()) {
                jobs.paused.insert(id.clone(), [true; 2]);
                jobs.cleared.remove(id);
            }
        }
        jobs.keep_authorized(live);
    }

    pub fn address_changed(&self, id: &str, url: &str) -> bool {
        self.journal
            .pending
            .endpoints
            .get(id)
            .is_some_and(|expected| *expected != digest(url.trim().as_bytes()))
    }

    pub fn clear_tokens(&self) -> BTreeMap<String, uuid::Uuid> {
        self.journal
            .pending
            .cleared
            .iter()
            .flat_map(|(id, tokens)| {
                SecretSlot::for_channel(id)
                    .into_iter()
                    .zip(*tokens)
                    .filter_map(|(slot, token)| token.map(|t| (slot.account().into_owned(), t)))
            })
            .collect()
    }

    /// 启动自愈可能马上重写设置。先把已核对的准备记录转成普通待办，保留每个未完成槽位。
    pub fn checkpoint(&mut self, trustworthy: bool) -> Result<(), AppError> {
        if !trustworthy {
            // 缺文件或回落到默认设置，不能让之后的自动回写给旧操作背书。
            let interrupted = std::mem::take(&mut self.journal.pending.remove);
            self.journal.pending.pause(interrupted);
            self.journal.pending.legacy = None;
            self.journal.pending.cleared.clear();
            self.journal.pending.removed_locally.clear();
        }
        self.save()
    }

    fn save(&mut self) -> Result<(), AppError> {
        if self.journal.pending.empty() && self.journal.prepared.is_none() {
            if self.persisted.is_some() {
                match std::fs::remove_file(&self.path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return Err(io_error()),
                }
                self.persisted = None;
            }
            return Ok(());
        }
        let text = serde_json::to_string(&self.journal).map_err(|_| io_error())?;
        let hash = digest(text.as_bytes());
        if self.persisted.as_ref() == Some(&hash) {
            return Ok(());
        }
        atomic_write(&self.path, &text).map_err(|_| io_error())?;
        self.persisted = Some(hash);
        Ok(())
    }

    /// 若设置写入失败，旧任务仍有效。本次新增的删除意图不会执行。
    pub fn prepare(
        &mut self,
        before: &Channels,
        after: &Channels,
        text: &str,
        migrate: Option<String>,
        edits: &SlotFlags,
        pause: SlotFlags,
        local_clears: &[SecretSlot],
        record_local_removals: bool,
    ) -> Result<(), AppError> {
        let mut next = self.journal.pending.clone();
        if record_local_removals {
            // 配置同步包括插件渠道，只有下面的普通渠道分支能实际回收凭据。
            for id in before.ids.difference(&after.ids) {
                next.removed_locally
                    .insert(id.clone(), uuid::Uuid::new_v4());
            }
        }
        for (id, flags) in edits {
            for (index, slot) in SecretSlot::for_channel(id).into_iter().enumerate() {
                if flags[index] {
                    next.cleared.entry(id.clone()).or_default()[index] =
                        local_clears.contains(&slot).then(uuid::Uuid::new_v4);
                }
            }
        }
        next.paused.retain(|id, flags| {
            if let Some(edit) = edits.get(id) {
                flags[0] &= !edit[0];
                flags[1] &= !edit[1];
            }
            flags.iter().any(|flag| *flag)
        });
        next.pause(pause);
        for id in before.ids.difference(&after.ids) {
            next.endpoints.remove(id);
        }
        for (id, url) in &after.ordinary {
            if before.ordinary.get(id) != Some(url)
                || (edits.contains_key(id) && !next.paused.contains_key(id))
                || migrate.as_ref() == Some(id)
            {
                next.endpoints.insert(id.clone(), digest(url.as_bytes()));
            }
        }
        for (id, flags) in &next.remove {
            if after.ordinary.contains_key(id) && flags.iter().any(|v| *v) {
                return Err(AppError::Config(
                    "同一编号的旧渠道凭据正在清理，请稍后重试".into(),
                ));
            }
        }
        for id in before.ordinary.keys().filter(|id| !after.ids.contains(*id)) {
            next.paused.remove(id);
            // 即便两个冲突的手工编号同时被删除，也不能认领原本就无法分辨的账号。
            let flags = SecretSlot::for_channel(id).map(|slot| before.owns_exclusively(&slot));
            next.remove.insert(id.clone(), flags);
        }
        if let Some(id) = migrate {
            if let Some(url) = after.ordinary.get(&id) {
                next.legacy = Some((id, digest(url.as_bytes())));
            }
        }
        if next
            .legacy
            .as_ref()
            .is_some_and(|(id, _)| edits.get(id).is_some_and(|slots| slots[0]))
        {
            next.legacy = None;
        }
        next.keep_authorized(after);
        // 不论是改地址、跨代重建还是两个槽位的组合修改，异常中断都要重新确认。
        let editing = edits.clone();
        if next != self.journal.pending || !editing.is_empty() {
            self.journal.prepared = Some(Prepared {
                editing,
                settings_digest: digest(text.as_bytes()),
                jobs: next,
            });
            self.save()?;
        }
        Ok(())
    }

    pub fn abort(&mut self, recovery_needed: bool) {
        let Some(prepared) = self.journal.prepared.take() else {
            return;
        };
        if recovery_needed {
            self.journal.pending.pause(prepared.editing);
        }
        if self.save().is_err() {
            log::warn!("未能撤销渠道凭据准备记录，重试时将重新核对设置版本");
        }
    }

    /// 设置已经提交。删除失败保留对应槽位，不能把已提交的设置回报成失败。
    pub fn finish(mut self, store: &dyn SecretStore) -> bool {
        if let Some(prepared) = self.journal.prepared.take() {
            self.journal.pending = prepared.jobs;
        }
        self.journal.pending.run(store);
        let pending = self.journal.pending.work_pending();
        let dirty = self.save().is_err();
        if dirty || pending {
            log::warn!("本机有未完成的模型渠道凭据操作，将自动重试");
        }
        dirty || pending
    }
}

/// 不能把备份中的旧地址发布给其它设备。只在将要捕获地址变化时调用。
pub(crate) fn verify_channel_addresses<'a>(
    dir: &Path,
    changes: impl Iterator<Item = (&'a str, &'a str)>,
) -> Result<(), AppError> {
    let mut changes = changes.peekable();
    if changes.peek().is_none() {
        return Ok(());
    }
    let queue = Queue::load(dir)?;
    if queue.journal.prepared.is_some()
        || changes
            .any(|(id, url)| queue.address_changed(id, url) || queue.paused().contains_key(id))
    {
        return Err(AppError::Config(
            "渠道地址未确认，已暂停上传。请在模型设置核对服务地址、密钥和请求头后重新保存".into(),
        ));
    }
    Ok(())
}

/// 只读原子替换的本机记录。正在提交或中断的操作必须先由设置事务核实。
pub(crate) fn local_channel_removals(dir: &Path) -> Result<BTreeMap<String, uuid::Uuid>, AppError> {
    let queue = Queue::load(dir)?;
    if queue.journal.prepared.is_some() {
        return Err(AppError::Config("渠道保存尚未完成，请稍后重试同步".into()));
    }
    Ok(queue.journal.pending.removed_locally)
}

/// 账本、待上传或待确认队列一起持久化以后才消费。旧回执不得撤销同名新操作。
pub(crate) fn acknowledge_channel_removals(
    dir: &Path,
    saved: &BTreeMap<String, uuid::Uuid>,
) -> Result<(), AppError> {
    let _lock = keychain::channel_change_lock(dir)?;
    let mut queue = Queue::load(dir)?;
    if queue.journal.prepared.is_none() {
        let pending = &mut queue.journal.pending.removed_locally;
        let n = pending.len();
        pending.retain(|id, token| saved.get(id) != Some(token));
        if pending.len() != n {
            queue.save()?;
        }
    }
    Ok(())
}
