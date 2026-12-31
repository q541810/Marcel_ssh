//! 同一段对话始终绑定同一份选择和权限。只有宿主的记忆模型看到转写，
//! 记忆服务仅列出本次可见条目，并在模型完成后接收提炼的写操作。

use std::collections::HashMap;
use std::future::Future;

use chrono::{DateTime, Utc};
use tauri::Manager;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::RwLockReadGuard;

use super::provider::{BuiltinMemory, MemoryProvider};
use super::{
    involved_machines, Machine, Outcome, Transcript, Trigger, INTRO_KEY, PROVIDER_CHANGED,
};
use crate::config::connections::ConnectionStore;
use crate::data::DataSourceId;
use crate::memory::model::{BatchContext, MemoryItem, ReflectionNote, ScopeRef, Source, WriteOp};
use crate::memory::scope::{self, ManagementTargets};
use crate::memory::service::{MemoryUse, PluginMemory};
use crate::memory::store::{MemoryStore, ReflectionProgress, Rejection, StoreError};
use crate::plugins::{PluginError, PluginManager};
use crate::AppState;

/// 关闭标签可能刚好抢在删除命令清理定时器之前。回调带正文，触发时也需复核；
/// 若连接表正在换入新配置，就等它写完再决定，不能用旧值或丢掉其他连接的通知。
pub(super) fn notify_if_present(
    state: &AppState,
    connection_id: String,
    on_end: Box<dyn FnOnce() + Send + 'static>,
) {
    let available = state
        .connection_store
        .try_read()
        .map(|s| !s.is_missing_server(&connection_id));
    match available {
        Ok(true) => on_end(),
        Ok(false) => {}
        Err(_) => {
            let connections = state.connection_store.clone();
            tokio::spawn(async move {
                if !connections.read().await.is_missing_server(&connection_id) {
                    on_end();
                }
            });
        }
    }
}

enum Backend {
    Builtin(BuiltinMemory),
    Plugin(PluginMemory),
}

pub(super) struct Session<'a> {
    backend: Backend,
    store: &'a MemoryStore,
    conversation_id: &'a str,
    progress: Option<ReflectionProgress>,
}

pub(super) struct Applied {
    pub(super) count: usize,
    pub(super) failed: usize,
    pub(super) note: Option<ReflectionNote>,
}

pub(super) struct Targets<'a> {
    state: &'a AppState,
    connection_id: &'a str,
    pub(super) machines: Vec<Machine>,
    pub(super) scopes: Vec<ScopeRef>,
    snapshot: ManagementTargets,
}

impl Targets<'_> {
    /// 只比作用域集合会漏掉两台机器互换分组。沿用管理页按机器核对的规则，
    /// 不在等插件和模型时占住设置或连接表的锁。
    async fn check(
        &self,
        cid: &str,
    ) -> crate::plugins::Result<RwLockReadGuard<'_, ConnectionStore>> {
        let (settings, connections) = tokio::join!(
            self.state.settings.read(),
            self.state.connection_store.read()
        );
        if !settings.memory_settings.enabled
            || !settings.memory_settings.auto_reflect
            || connections.is_missing_server(self.connection_id)
            || scope::management_targets(connections.get_all(), &self.scopes) != self.snapshot
        {
            return Err(PluginError::Conflict);
        }
        let conversation = self
            .state
            .conversation_db
            .get_conversation(cid)
            .map_err(|_| PluginError::Storage)?
            .ok_or(PluginError::Conflict)?;
        if conversation.connection_id != self.connection_id
            || conversation.parent_conversation_id.is_some()
        {
            return Err(PluginError::Conflict);
        }
        Ok(connections)
    }
}

impl<'a> Session<'a> {
    pub(super) async fn pending(
        state: &'a AppState,
        conversation_id: &'a str,
        trigger: Trigger,
        enabled: bool,
    ) -> Result<Option<(Self, ReflectionProgress, Transcript)>, String> {
        let store = &state.memory.store;
        let Some(provider) = MemoryProvider::current_for_conversation(state, conversation_id).await
        else {
            return Ok(None);
        };
        let (since, progress) = match &provider {
            MemoryProvider::Builtin(memory) => (memory.since, store.progress(conversation_id)),
            MemoryProvider::Plugin(binding) => {
                // 毫秒精度不足以分辨切换同一毫秒内的消息，不能把上一服务的历史带过来。
                let since = binding
                    .changed_at
                    .checked_add(1)
                    .filter(|_| binding.changed_at > 0)
                    .and_then(DateTime::<Utc>::from_timestamp_millis)
                    .ok_or(PROVIDER_CHANGED)?;
                (Some(since), store.plugin_progress(conversation_id))
            }
        };
        let progress = progress.map_err(|e| e.to_string())?;
        let created = store.meta("store_created_at").map_err(|e| e.to_string())?;
        let Some((next, segment)) = state
            .conversation_db
            .read_pending_transcript(
                conversation_id,
                progress.as_ref(),
                created.as_deref(),
                since,
                trigger == Trigger::Compaction,
                enabled,
            )
            .map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };

        // 启动补跑可能检查很多已处理过的会话。只对确有新消息的会话取依赖图、
        // 核验包体和权限。读取转写后如已重新选择服务，绝不能在这批内容上沿用。
        let backend = match provider {
            MemoryProvider::Builtin(memory) => Backend::Builtin(memory),
            MemoryProvider::Plugin(binding) => {
                let Some(host) = state
                    .memory
                    .app()
                    .and_then(|app| app.try_state::<PluginManager>())
                else {
                    return Ok(None);
                };
                let Ok((host, _, choices)) = host.scoped_extensions(conversation_id).await else {
                    return Ok(None);
                };
                if !choices.contains(&binding) {
                    return Ok(None);
                }
                let Ok(memory) = PluginMemory::bound(&host, &binding, MemoryUse::Reflect).await
                else {
                    // 旧插件和没有单独授权后台复盘的插件不能自动收到任何数据。
                    return Ok(None);
                };
                Backend::Plugin(memory)
            }
        };
        Ok(Some((
            Self {
                backend,
                store,
                conversation_id,
                progress,
            },
            next,
            segment,
        )))
    }

    pub(super) async fn targets<'b>(
        &self,
        state: &'b AppState,
        connection_id: &'b str,
        host_refs: &[String],
    ) -> Option<Targets<'b>> {
        let connections = state.connection_store.read().await;
        if connections.is_missing_server(connection_id) {
            return None;
        }
        let rows = connections.get_all();
        let ctx = scope::from_connections(rows, Some(connection_id));
        let machines = involved_machines(rows, &ctx, host_refs);
        let mut scopes = vec![ScopeRef::user()];
        for m in &machines {
            if let Some(g) = &m.group {
                let s = ScopeRef::group(g.clone());
                if !scopes.contains(&s) {
                    scopes.push(s);
                }
            }
            scopes.push(ScopeRef::host(m.connection_id.clone()));
        }
        let snapshot = scope::management_targets(rows, &scopes);
        Some(Targets {
            state,
            connection_id,
            machines,
            scopes,
            snapshot,
        })
    }

    pub(super) async fn existing(
        &self,
        scopes: &[ScopeRef],
    ) -> Result<(Vec<MemoryItem>, Vec<Rejection>), String> {
        match &self.backend {
            Backend::Builtin(_) => Ok((
                self.store.list_scopes(scopes).map_err(|e| e.to_string())?,
                self.store.rejections(scopes).map_err(|e| e.to_string())?,
            )),
            // 内置的撤销清单属于内置库，不能用来给第三方服务生成复盘。
            Backend::Plugin(memory) => {
                let items = memory.list(scopes).await.map_err(|_| "读取插件记忆失败")?;
                Ok((items, Vec::new()))
            }
        }
    }

    pub(super) async fn run<T>(
        &self,
        targets: &Targets<'_>,
        task: impl Future<Output = T>,
    ) -> Option<T> {
        // 分页列举和服务校验都可能耗时。真正发给模型之前再确认一次。
        let checked = async {
            drop(targets.check(self.conversation_id).await.ok()?);
            Some(task.await)
        };
        match &self.backend {
            Backend::Builtin(memory) => memory.run(checked).await.flatten(),
            Backend::Plugin(memory) => memory.while_current(checked).await.ok().flatten(),
        }
    }

    /// 先订阅再读，避免准备复盘时漏掉关闭或删除。后台请求尚未返回也能释放闸门。
    pub(super) async fn wait_interrupted(
        &self,
        state: &AppState,
        connection_id: &str,
        next: &ReflectionProgress,
    ) -> Result<Outcome, String> {
        let mut changes = state.data_changes.subscribe();
        loop {
            if state
                .connection_store
                .read()
                .await
                .is_missing_server(connection_id)
            {
                return Ok(Outcome::Skipped("服务器已删除"));
            }
            let settings = state.settings.read().await.memory_settings.clone();
            if !settings.enabled || !settings.auto_reflect {
                return match &self.backend {
                    Backend::Builtin(_) => self.advance(next, "后台复盘已关闭，只推进进度").await,
                    Backend::Plugin(_) => Ok(Outcome::Skipped("插件复盘中途已关闭")),
                };
            }
            loop {
                match changes.recv().await {
                    Ok(change)
                        if !matches!(
                            change.source,
                            DataSourceId::Settings | DataSourceId::Connections
                        ) =>
                    {
                        continue
                    }
                    Err(RecvError::Closed) => return Ok(Outcome::Skipped("复盘已停止")),
                    _ => break,
                }
            }
        }
    }

    async fn claim(
        &self,
        memory: &PluginMemory,
        next: &ReflectionProgress,
    ) -> Result<bool, String> {
        if memory.verify().await.is_err() {
            return Ok(false);
        }
        self.store
            .claim_plugin_progress(self.conversation_id, self.progress.as_ref(), next)
            .map_err(|e| e.to_string())
    }

    pub(super) async fn advance(
        &self,
        next: &ReflectionProgress,
        reason: &'static str,
    ) -> Result<Outcome, String> {
        let applied = match &self.backend {
            Backend::Builtin(memory) => memory
                .commit(|| self.store.set_progress(self.conversation_id, next))
                .transpose()
                .map_err(|e| e.to_string())?
                .is_some(),
            Backend::Plugin(memory) => self.claim(memory, next).await?,
        };
        Ok(Outcome::Skipped(if applied {
            reason
        } else {
            PROVIDER_CHANGED
        }))
    }

    pub(super) async fn apply(
        &self,
        next: &ReflectionProgress,
        targets: &Targets<'_>,
        known: HashMap<String, i64>,
        mut ops: Vec<WriteOp>,
    ) -> Result<Option<Applied>, String> {
        let cid = self.conversation_id;
        match &self.backend {
            Backend::Builtin(memory) => {
                // 与删除连接串行。若先写入，随后的删连接会照常清理用户选中的记忆；
                // 若先删除则不再提交。锁只包内置库同步落盘，不跨 await。
                let Ok(_connections) = targets.check(cid).await else {
                    return Ok(None);
                };
                memory
                    .commit(|| {
                        let ctx = BatchContext::new(Source::Reflection, Some(cid.to_owned()));
                        let (records, failures) = if ops.is_empty() {
                            (Vec::new(), Vec::new())
                        } else {
                            self.store.apply_lenient(&ctx, &ops)?
                        };
                        self.store.set_progress(cid, next)?;
                        let intro = self.store.claim_once(INTRO_KEY).unwrap_or(false);
                        let note = if !records.is_empty() || intro {
                            let batch = (!records.is_empty()).then_some(ctx.batch_id.as_str());
                            Some(
                                self.store
                                    .add_note(cid, &next.anchor_message_id, batch, intro)?,
                            )
                        } else {
                            None
                        };
                        Ok::<_, StoreError>(Applied {
                            count: records.len(),
                            failed: failures.len(),
                            note,
                        })
                    })
                    .transpose()
                    .map_err(|e| e.to_string())
            }
            Backend::Plugin(memory) => {
                prepare_plugin_ops(&mut ops, known)?;
                // 编辑和删除会让插件重新列举以校验版本。模型生成期间范围已变时，
                // 连这次读取也跳过。真正提交前还要覆盖这次列举期间的变化。
                if ops.iter().any(|op| !matches!(op, WriteOp::Add { .. }))
                    && targets.check(cid).await.is_err()
                {
                    return Ok(None);
                }
                // 此前的读取、模型或解析失败都可安全重试。提交后可能已在外部落盘，
                // 超时、取消或无效回包均不能让下次启动把同一段再次提交。
                let mut claimed = false;
                let result = memory
                    .apply_checked(&targets.scopes, Source::Reflection, &ops, async {
                        let _connections = targets.check(cid).await?;
                        claimed = self
                            .store
                            .claim_plugin_progress(cid, self.progress.as_ref(), next)
                            .map_err(|_| PluginError::Storage)?;
                        claimed.then_some(()).ok_or(PluginError::Conflict)
                    })
                    .await;
                let count = match result {
                    Ok(ids) => ids.len(),
                    Err(PluginError::Conflict | PluginError::Cancelled) if !claimed => {
                        return Ok(None)
                    }
                    Err(_) if !claimed => return Err("插件复盘提交前检查失败".into()),
                    Err(_) => {
                        // 插件错误文本可能回显正文，不能记进日志。
                        log::warn!("插件复盘写入未确认，本段不会自动重发");
                        0
                    }
                };
                Ok(Some(Applied {
                    count,
                    failed: ops.len() - count,
                    note: None,
                }))
            }
        }
    }
}

/// 编辑和删除只针对模型实际看过的版本，避免覆盖复盘时用户刚改好的内容。
fn prepare_plugin_ops(ops: &mut [WriteOp], mut known: HashMap<String, i64>) -> Result<(), String> {
    for op in ops {
        let update = matches!(op, WriteOp::Update { .. });
        match op {
            WriteOp::Add { memory } => {
                memory.source_conversation_id = None;
                memory.source_message_id = None;
            }
            WriteOp::Update {
                id,
                expected_version,
                ..
            }
            | WriteOp::Delete {
                id,
                expected_version,
            } => {
                let version = known.get_mut(id.as_str()).ok_or("复盘条目已更改")?;
                *expected_version = Some(*version);
                if update {
                    *version = version.checked_add(1).ok_or("复盘条目版本无效")?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::model::{BatchContext, ScopeRef};
    use serde_json::json;

    fn cursor(id: &str) -> ReflectionProgress {
        ReflectionProgress {
            anchor_message_id: id.to_owned(),
            anchor_created_at: format!("time-{id}"),
        }
    }

    #[test]
    fn plugin_progress_is_local_claimed_once_and_inherited_on_fork() {
        let store = MemoryStore::in_memory();
        let old = cursor("builtin");
        let first = cursor("plugin");
        let second = cursor("later");
        store.set_progress("c", &old).unwrap();
        assert_eq!(store.plugin_progress("c").unwrap(), None);
        assert!(store.claim_plugin_progress("c", None, &first).unwrap());
        assert!(!store.claim_plugin_progress("c", None, &second).unwrap());
        assert!(store
            .claim_plugin_progress("c", Some(&first), &second)
            .unwrap());
        assert!(!store
            .claim_plugin_progress("c", Some(&first), &first)
            .unwrap());
        assert_eq!(store.progress("c").unwrap(), Some(old));
        assert_eq!(store.plugin_progress("c").unwrap(), Some(second));
        let map = HashMap::from([("later".into(), "new-anchor".into())]);
        store
            .fork_conversation("c", "fork", &map, ("end", "time-end"))
            .unwrap();
        let fork = store.plugin_progress("fork").unwrap().unwrap();
        assert_eq!(fork.anchor_message_id, "new-anchor");
        assert_eq!(fork.anchor_created_at, "time-later");
        assert_eq!(store.progress("fork").unwrap(), Some(cursor("end")));
        store.forget_conversation("fork").unwrap();
        assert!(store.plugin_progress("fork").unwrap().is_none());
        assert!(store.plugin_progress("c").unwrap().is_some());
    }

    #[test]
    fn plugin_edits_require_the_seen_version_and_omit_conversation_links() {
        let store = MemoryStore::in_memory();
        let add: WriteOp = serde_json::from_value(json!({
            "op":"add", "scope":"user","kind":"fact","title":"测试","content":"正文",
            "sourceConversationId":"local","sourceMessageId":"private"
        }))
        .unwrap();
        store
            .apply(
                &BatchContext::new(Source::Agent, None),
                std::slice::from_ref(&add),
            )
            .unwrap();
        let scope = ScopeRef::user();
        let list = store.list_scopes(&[scope]).unwrap();
        let id = &list[0].id;
        let update: WriteOp = serde_json::from_value(json!({
            "op":"update","id":id,"title":"新标题",
        }))
        .unwrap();
        let remove = WriteOp::Delete {
            id: id.to_owned(),
            expected_version: None,
        };
        let mut ops = vec![add, update, remove];
        prepare_plugin_ops(&mut ops, super::super::versions(list)).unwrap();
        assert!(matches!(&ops[0], WriteOp::Add { memory }
            if memory.source_conversation_id.is_none() && memory.source_message_id.is_none()));
        assert!(matches!(
            &ops[1],
            WriteOp::Update {
                expected_version: Some(1),
                ..
            }
        ));
        assert!(matches!(
            &ops[2],
            WriteOp::Delete {
                expected_version: Some(2),
                ..
            }
        ));
        assert!(prepare_plugin_ops(&mut ops, HashMap::new()).is_err());
    }
}
