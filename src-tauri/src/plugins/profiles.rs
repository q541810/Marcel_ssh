//! 本机插件组合。选择属于对话；工具、事件、可调用服务和对话内服务的实现
//! 从同一次数据库快照确定。未选择组合的对话仍跟随全局，空组合明确关闭扩展。
mod memory;
mod routing;
mod storage;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::manager::blocking;
use super::{
    exchange, registry, HookEvent, Installed, PluginError, PluginManager, ProviderBinding,
    ProviderKind, Result,
};
pub(super) use memory::MemoryRoutes;
pub(super) use routing::{check, global_bindings, observe, scoped};
pub(super) use storage::{advance, init};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileTarget {
    id: String,
    revision: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderChoice {
    kind: ProviderKind,
    plugin_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProfileSave {
    id: Option<String>,
    revision: Option<String>,
    name: String,
    model_id: Option<String>,
    plugins: Vec<ProfileTarget>,
    providers: Vec<ProviderChoice>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum ProfileChange {
    Save {
        profile: ProfileSave,
    },
    Remove {
        id: String,
        revision: String,
        #[serde(default)]
        detach: bool,
    },
    Select {
        id: Option<String>,
        revision: Option<String>,
        selection: String,
    },
}

#[derive(Debug, Serialize)]
struct Member {
    id: String,
    name: String,
    revision: Option<String>,
    #[serde(skip)]
    digest: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    id: String,
    name: String,
    revision: String,
    model_id: Option<String>,
    plugins: Vec<Member>,
    providers: Vec<ProviderChoice>,
    problem: Option<String>,
    in_use: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileState {
    profiles: Vec<Profile>,
    active_id: Option<String>,
    selection: String,
}

#[derive(Default)]
struct Session {
    id: Option<String>,
    selection: String,
    changed_at: i64,
}

pub(super) struct ResolvedProfile {
    positions: HashMap<String, usize>,
    pub bindings: Vec<ProviderBinding>,
}

impl ResolvedProfile {
    /// 顺序和成员资格来自同一次校验，组合之外的插件不能通过排序进入快照。
    pub(super) fn apply(&self, items: &mut Vec<Installed>) {
        items.retain(|item| self.positions.contains_key(&item.manifest.id));
        items.sort_unstable_by_key(|item| self.positions[&item.manifest.id]);
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn new_id() -> String {
    Uuid::new_v4().to_string()
}
fn invalid(text: &str) -> PluginError {
    PluginError::Invalid(text.into())
}

impl ProviderKind {
    /// 跨对话搜索、文件和设备级任务不归属某个 Agent，不能被组合改选或中断。
    fn in_profile(self) -> bool {
        match self {
            Self::Memory
            | Self::WebSearch
            | Self::WebFetch
            | Self::ImageGeneration
            | Self::ConversationTitle
            | Self::HistorySummary
            | Self::ToolSearchFiles
            | Self::ToolReadFile
            | Self::ToolListDirectory
            | Self::ToolSystemInfo
            | Self::ToolConnectionInfo
            | Self::ModelRouting => true,
            Self::HistorySearch
            | Self::FilePreview
            | Self::FileEdit
            | Self::FileTransfer
            | Self::Notification
            | Self::TaskPolicy => false,
        }
    }
}

fn profile_kinds() -> impl Iterator<Item = ProviderKind> {
    ProviderKind::ALL.into_iter().filter(|k| k.in_profile())
}

fn can_participate(item: &Installed) -> bool {
    let Some(services) = &item.manifest.services else {
        return false;
    };
    let granted = |key: String| item.grants.contains(&key);
    item.services_available()
        && (services
            .providers
            .iter()
            .any(|p| p.kind.in_profile() && granted(p.permission()))
            || services.tools.iter().any(|t| granted(t.permission()))
            || services.hooks.iter().any(|h| granted(h.permission()))
            || services.provides.iter().any(|p| granted(p.permission()))
            || services.requires.iter().any(|r| granted(r.permission()))
            || services.publishes.iter().any(|p| granted(p.permission()))
            || services.subscribes.iter().any(|s| granted(s.permission())))
}

fn ensure_providers(providers: &[ProviderChoice], members: &[&Installed]) -> Result<()> {
    // 流程事件可按次放弃决定。引擎必须负责整次任务，保存、选用与启动时都须唯一。
    let mut engines = members.iter().filter(|item| {
        item.manifest.services.as_ref().is_some_and(|services| {
            services.hooks.iter().any(|hook| {
                hook.event == HookEvent::AgentEngine && item.grants.contains(&hook.permission())
            })
        })
    });
    if engines.nth(1).is_some() {
        return Err(invalid(
            "每个组合只能启用一个任务引擎，请取消多余的授权或移出对应插件",
        ));
    }
    let mut seen = HashSet::new();
    // 旧组合必须包含原来的四项。新版对话服务未指定时使用内置，全局项的空占位不落盘。
    if providers.iter().any(|p| !seen.insert(p.kind))
        || profile_kinds().any(|kind| !kind.needs_27() && !seen.contains(&kind))
    {
        return Err(invalid("每种服务需要且只能选择一次，请检查组合设置"));
    }
    for choice in providers {
        if let Some(id) = &choice.plugin_id {
            if !choice.kind.in_profile() {
                return Err(invalid("此服务只能在本机插件设置中选择"));
            }
            if !members
                .iter()
                .any(|i| i.manifest.id == *id && i.provider_authorized(choice.kind))
            {
                return Err(PluginError::Denied(format!(
                    "组合中的插件 {id} 不可用或未获该服务授权"
                )));
            }
        }
    }
    Ok(())
}

fn validate_dependencies(db: &Connection, items: &[&Installed]) -> Result<()> {
    let participants: Vec<_> = items
        .iter()
        .filter(|i| {
            i.manifest
                .services
                .as_ref()
                .is_some_and(|s| s.has_contracts())
        })
        .map(|i| (*i).clone())
        .collect();
    if !participants.is_empty() {
        let graph = exchange::snapshot(db, Some(&participants))?;
        for item in &participants {
            graph.check_required(&item.manifest.id, &item.revision)?;
        }
    }
    Ok(())
}

fn save(db: &Connection, draft: &ProfileSave) -> Result<Vec<String>> {
    if !super::valid_label(&draft.name)
        || draft
            .model_id
            .as_deref()
            .is_some_and(|v| !super::valid_label(v))
    {
        return Err(invalid("请检查组合名称和所选模型"));
    }
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for target in &draft.plugins {
        if !seen.insert(&target.id) {
            return Err(invalid("组合中不能重复添加同一插件"));
        }
        let item = registry::active_services(db, &target.id, &target.revision)?;
        if !can_participate(&item) {
            return Err(PluginError::Denied(
                "该插件未提供已启用的 Agent 扩展".into(),
            ));
        }
        items.push(item);
    }
    let members = items.iter().collect::<Vec<_>>();
    ensure_providers(&draft.providers, &members)?;
    validate_dependencies(db, &members)?;
    let (_, old) = storage::save(db, draft, &items)?;
    Ok(old)
}

impl Profile {
    /// 失效后保留原来的名称和选择，让用户能核对、删掉或重新选定成员。
    fn validate(&mut self, db: &Connection, installed: Option<&[Installed]>) -> Result<()> {
        if let Some(problem) = &self.problem {
            return Err(PluginError::Incompatible(problem.clone()));
        }
        let loaded;
        let items = if let Some(snapshot) = installed {
            snapshot
        } else {
            loaded = self
                .plugins
                .iter()
                .filter_map(|m| registry::current(db, &m.id).transpose())
                .collect::<Result<Vec<_>>>()?;
            &loaded
        };
        let mut members = Vec::new();
        let mut lost = None;
        for member in &mut self.plugins {
            let item = items.iter().find(|i| {
                i.manifest.id == member.id
                    && i.services_available()
                    && Some(&i.revision) == member.revision.as_ref()
                    && i.digest == member.digest
            });
            if let Some(item) = item {
                members.push(item);
            } else {
                member.revision = None;
                lost.get_or_insert(&member.name);
            }
        }
        if let Some(name) = lost {
            return Err(PluginError::Denied(format!(
                "插件「{name}」已失效，请编辑组合并重新选择"
            )));
        }
        ensure_providers(&self.providers, &members)?;
        // 运行快照会在过滤候选后统一检查依赖，此处只在设置列表和确认时预检。
        if installed.is_none() {
            validate_dependencies(db, &members)?;
        }
        Ok(())
    }

    fn resolved(self, session: Session) -> ResolvedProfile {
        let bindings = self
            .providers
            .iter()
            .map(|choice| {
                let member = self
                    .plugins
                    .iter()
                    .find(|m| Some(&m.id) == choice.plugin_id.as_ref());
                ProviderBinding {
                    kind: choice.kind,
                    selection: session.selection.clone(),
                    changed_at: session.changed_at,
                    plugin_id: choice.plugin_id.clone(),
                    name: member.map(|m| m.name.clone()),
                    revision: member.and_then(|m| m.revision.clone()),
                }
            })
            .collect();
        ResolvedProfile {
            positions: self
                .plugins
                .into_iter()
                .enumerate()
                .map(|(position, m)| (m.id, position))
                .collect(),
            bindings,
        }
    }
}

fn state(db: &Connection, conversation: &str) -> Result<ProfileState> {
    let session = storage::session(db, conversation)?;
    let mut profiles = Vec::new();
    for id in storage::ids(db)? {
        let mut profile = storage::read(db, &id)?;
        if let Err(e) = profile.validate(db, None) {
            profile.problem = Some(e.to_string());
        }
        profiles.push(profile);
    }
    Ok(ProfileState {
        profiles,
        active_id: session.id,
        selection: session.selection,
    })
}

fn change(db: &Connection, conversation: &str, action: ProfileChange) -> Result<Vec<String>> {
    match action {
        ProfileChange::Save { profile } => save(db, &profile),
        ProfileChange::Remove {
            id,
            revision,
            detach,
        } => storage::remove(db, &id, &revision, detach),
        ProfileChange::Select {
            id,
            revision,
            selection,
        } => {
            let previous = storage::session(db, conversation)?;
            if previous.selection != selection {
                return Err(PluginError::Conflict);
            }
            match (&id, &revision) {
                (None, None) => {}
                (Some(id), Some(revision)) => {
                    let mut profile = storage::read(db, id)?;
                    if profile.revision != *revision {
                        return Err(PluginError::Conflict);
                    }
                    profile.validate(db, None)?;
                }
                _ => return Err(PluginError::Conflict),
            }
            // 重新应用同一组合的建议模型不应改变复盘起点或打断当前记忆操作。
            if previous.id == id {
                return Ok(vec![]);
            }
            storage::choose(db, conversation, id.as_deref())?;
            routing::revoked(db, conversation, &previous)
        }
    }
}

pub(super) fn resolve(
    db: &Connection,
    conversation: &str,
    items: &[Installed],
) -> Result<Option<ResolvedProfile>> {
    let session = storage::session(db, conversation)?;
    let Some(id) = session.id.as_ref() else {
        return Ok(None);
    };
    let mut profile = storage::read(db, id)?;
    profile.validate(db, Some(items))?;
    Ok(Some(profile.resolved(session)))
}

impl PluginManager {
    /// 已选组合的成员在构造快照时已按用户指定的处理顺序排列。
    pub(crate) fn uses_profile(&self) -> bool {
        self.profile_targets.is_some()
    }

    /// 先给分支一个自己的选择。即使源会话未使用组合，也隔离复盘起点。
    pub(crate) fn fork_profile(&self, source: &str, fork: &str) -> Result<()> {
        self.registry.with_db(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let parent = storage::session(&tx, source)?;
            if !storage::session(&tx, fork)?.selection.is_empty() {
                return Err(PluginError::Conflict);
            }
            storage::choose(&tx, fork, parent.id.as_deref())?;
            tx.commit()?;
            Ok(())
        })
    }

    /// 仅在永久删除时清理，归档、关闭标签和断开连接保留原组合。
    pub(crate) fn forget_profiles(&self, conversations: &[String]) -> Result<()> {
        if conversations.is_empty() {
            return Ok(());
        }
        let mut ticket = self.execution.start(new_id(), None)?;
        self.registry.with_db(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut old = Vec::new();
            {
                let mut clear = tx.prepare(
                    "DELETE FROM plugin_profile_sessions WHERE conversation_id=?1 RETURNING selection",
                )?;
                for id in conversations {
                    if let Some(row) = clear.query([id])?.next()? {
                        old.push(row.get(0)?);
                    }
                }
            }
            ticket.before_commit()?;
            tx.commit()?;
            routing::cancel(&ticket, old, conversations);
            Ok(())
        })
    }

    pub async fn profiles(&self, conversation: String) -> Result<ProfileState> {
        let registry = self.registry.clone();
        blocking(move || {
            registry.with_db(|db| {
                let tx = db.transaction()?;
                let rows = state(&tx, &conversation)?;
                tx.commit()?;
                Ok(rows)
            })
        })
        .await
    }

    pub async fn change_profile(
        &self,
        conversation: String,
        action: ProfileChange,
    ) -> Result<ProfileState> {
        if conversation.trim().is_empty() {
            return Err(invalid("请先打开对话"));
        }
        let mut ticket = self.execution.start(new_id(), None)?;
        let registry = self.registry.clone();
        blocking(move || {
            registry.with_db(|db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let routes = match &action {
                    ProfileChange::Save { profile } if profile.id.is_some() => {
                        Some(MemoryRoutes::read(&tx)?)
                    }
                    _ => None,
                };
                let old = change(&tx, &conversation, action)?;
                let changed = routes.map(|before| before.finish(&tx)).transpose()?;
                let latest = state(&tx, &conversation)?;
                ticket.before_commit()?;
                tx.commit()?;
                if let Some(changed) = changed {
                    changed.cancel(&ticket);
                }
                routing::cancel(&ticket, old, &[]);
                Ok(latest)
            })
        })
        .await
    }

    /// 复盘和预览使用同一会话选择。即使用户已切回全局，也不能处理选择前的其他库对话。
    pub(crate) async fn conversation_binding(
        &self,
        conversation: &str,
        kind: ProviderKind,
    ) -> Result<ProviderBinding> {
        if !kind.in_profile() {
            return self.provider_binding(kind).await;
        }
        let conversation = conversation.to_owned();
        let registry = self.registry.clone();
        blocking(move || {
            registry.with_db(|db| {
                let tx = db.transaction()?;
                let session = storage::session(&tx, &conversation)?;
                let result = if let Some(id) = session.id.as_deref() {
                    let mut profile = storage::read(&tx, id)?;
                    profile.validate(&tx, None)?;
                    profile
                        .resolved(session)
                        .bindings
                        .into_iter()
                        .find(|b| b.kind == kind)
                        .ok_or(PluginError::Conflict)?
                } else {
                    let mut b = super::bindings::binding(&tx, kind, None)?;
                    routing::track(&conversation, &session, &mut b);
                    b
                };
                tx.commit()?;
                Ok(result)
            })
        })
        .await
    }
}
