//! 管理页只向用户点名的记忆服务发起请求。选择、安装修订和作用域均在宿主复核，
//! 不能把上一家插件的编辑窗口拿去操作新的库。内置库的撤销和同步继续走原命令。
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;

use serde::Serialize;
use tauri::State;

use super::memory::MemoryOverview;
use crate::cancel::CancellationRegistry;
use crate::error::AppError;
use crate::memory::model::{dedup_key, NewMemory, WriteOp};
use crate::memory::reflect::emit_changed;
use crate::memory::scope::{management_scopes, management_targets, ManagementTargets};
use crate::memory::service::{MemoryUse, PluginMemory};
use crate::memory::store::ScopeSummary;
use crate::memory::{MemoryItem, MemoryStore, ScopeRef, Source};
use crate::plugins::{PluginError, PluginManager, ProviderKind};
use crate::AppState;

#[cfg(test)]
#[path = "plugin_memory_tests.rs"]
mod tests;

fn request_key(id: &str) -> String {
    format!("request:{id}")
}

/// 取消贯穿读取、逐页查询及最终写入；已经交给插件的写入不能假装撤销。
async fn request<T>(
    registry: &CancellationRegistry,
    id: &str,
    run: impl Future<Output = Result<T, AppError>>,
) -> Result<T, AppError> {
    if id.trim().is_empty() {
        return Err(AppError::Other("缺少记忆操作标识".into()));
    }
    let operation = registry
        .try_register(&request_key(id))
        .ok_or_else(|| AppError::Other("这项记忆操作已在进行中".into()))?;
    let mut cancel = operation.receiver();
    tokio::select! {
        biased;
        _ = cancel.changed() => Err(AppError::Cancelled("记忆操作".into())),
        result = run => result,
    }
}

#[tauri::command]
pub fn memory_plugin_cancel(state: State<'_, AppState>, request_id: String) -> bool {
    state
        .memory
        .plugin_operations
        .cancel(&request_key(&request_id))
}

async fn selected(
    manager: &PluginManager,
    selection: &str,
    revision: &str,
) -> Result<PluginMemory, AppError> {
    let binding = manager.provider_binding(ProviderKind::Memory).await?;
    if binding.selection != selection || binding.revision.as_deref() != Some(revision) {
        return Err(AppError::PluginConflict(
            "记忆库或授权已变更，请重新打开管理页".into(),
        ));
    }
    Ok(PluginMemory::bound(manager, &binding, MemoryUse::Manage).await?)
}

/// 在第一次等待插件前同时固定范围和对应的实际连接。不能在等待网络时持有连接表锁。
struct OperationScopes {
    scopes: Vec<ScopeRef>,
    targets: ManagementTargets,
}

impl OperationScopes {
    async fn capture(
        state: &AppState,
        select: impl FnOnce(Vec<ScopeRef>) -> Result<Vec<ScopeRef>, AppError>,
    ) -> Result<Self, AppError> {
        let connections = state.connection_store.read().await;
        let scopes = select(management_scopes(connections.get_all()))?;
        let targets = management_targets(connections.get_all(), &scopes);
        Ok(Self { scopes, targets })
    }

    async fn check(&self, state: &AppState) -> crate::plugins::Result<()> {
        let connections = state.connection_store.read().await;
        let current: HashSet<_> = management_scopes(connections.get_all())
            .into_iter()
            .collect();
        if self.scopes.iter().any(|scope| !current.contains(scope))
            || self.targets != management_targets(connections.get_all(), &self.scopes)
        {
            return Err(PluginError::Invalid(
                "记忆所属的连接或分组已变更，请刷新后重试".into(),
            ));
        }
        Ok(())
    }

    async fn apply(
        &self,
        state: &AppState,
        library: &PluginMemory,
        ops: &[WriteOp],
    ) -> Result<(), AppError> {
        // 修改和删除在服务内还会异步分页读取旧记录。让服务在读完、复核绑定后，
        // 真正提交前再核对连接，不能提前检查一次就放行。
        library
            .apply_checked(&self.scopes, Source::User, ops, self.check(state))
            .await?;
        emit_changed(state, Source::User, None);
        Ok(())
    }
}

fn overview(items: Vec<MemoryItem>) -> MemoryOverview {
    let mut summaries = BTreeMap::new();
    for item in &items {
        let summary = summaries
            .entry(item.scope_ref())
            .or_insert_with_key(|scope| ScopeSummary {
                scope: scope.scope,
                key: scope.key.clone(),
                count: 0,
                new_count: 0,
            });
        summary.count += 1;
        summary.new_count += usize::from(item.is_new);
    }
    MemoryOverview {
        items: Some(items),
        summaries: summaries.into_values().collect(),
    }
}

#[tauri::command]
pub async fn memory_plugin_overview(
    state: State<'_, AppState>,
    manager: State<'_, PluginManager>,
    selection: String,
    revision: String,
    request_id: String,
) -> Result<MemoryOverview, AppError> {
    request(&state.memory.plugin_operations, &request_id, async {
        let plan = OperationScopes::capture(&state, Ok).await?;
        let library = selected(&manager, &selection, &revision).await?;
        let items = library.list(&plan.scopes).await?;
        plan.check(&state).await?;
        Ok(overview(items))
    })
    .await
}

/// 写一条只带这一条需要的范围。移动时同时需要来源和目的地，不能仅凭插件
/// 自己分配的记录 id 推断范围，也不能顺带给出其他机器的可见范围。
fn write_scopes(
    visible: &[ScopeRef],
    op: &WriteOp,
    previous: Option<ScopeRef>,
) -> Result<Vec<ScopeRef>, AppError> {
    let invalid = || AppError::Other("记忆或所属范围已变更，请刷新后重试".into());
    let scopes = match op {
        WriteOp::Add { memory } => {
            if previous.is_some()
                || memory.source_conversation_id.is_some()
                || memory.source_message_id.is_some()
            {
                return Err(invalid());
            }
            vec![ScopeRef {
                scope: memory.scope,
                key: memory.scope_key.clone(),
            }]
        }
        WriteOp::Update {
            expected_version, ..
        }
        | WriteOp::Delete {
            expected_version, ..
        } => {
            if !expected_version.is_some_and(|version| version > 0) {
                return Err(invalid());
            }
            let mut scopes = vec![previous.ok_or_else(invalid)?];
            if let WriteOp::Update { patch, .. } = op {
                if let Some(destination) = &patch.scope {
                    if destination != &scopes[0] {
                        scopes.push(destination.clone());
                    }
                }
            }
            scopes
        }
    };
    if scopes.iter().any(|scope| !visible.contains(scope)) {
        return Err(invalid());
    }
    Ok(scopes)
}

#[tauri::command]
pub async fn memory_plugin_apply(
    state: State<'_, AppState>,
    manager: State<'_, PluginManager>,
    selection: String,
    revision: String,
    request_id: String,
    op: WriteOp,
    previous_scope: Option<ScopeRef>,
) -> Result<(), AppError> {
    request(&state.memory.plugin_operations, &request_id, async {
        let plan = OperationScopes::capture(&state, |visible| {
            write_scopes(&visible, &op, previous_scope)
        })
        .await?;
        let library = selected(&manager, &selection, &revision).await?;
        if plan.scopes.len() == 2 {
            // 移动需给插件两个范围。先仅在来源范围内确认目标，防同 id 被当作目的地条目。
            let WriteOp::Update {
                id,
                expected_version,
                ..
            } = &op
            else {
                return Err(AppError::Other("记忆移动操作无效".into()));
            };
            let source = library.list(&plan.scopes[..1]).await?;
            if !source
                .iter()
                .any(|item| item.id == *id && Some(item.version) == *expected_version)
            {
                return Err(AppError::Other("待移动的记忆已变更，请刷新后重试".into()));
            }
        }
        plan.apply(&state, &library, &[op]).await
    })
    .await
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyResult {
    copied: usize,
    skipped: usize,
    failed: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn same_entry(a: &MemoryItem, b: &MemoryItem) -> bool {
    a.scope == b.scope
        && a.scope_key == b.scope_key
        && a.title == b.title
        && a.content == b.content
        && a.kind == b.kind
        && a.pinned == b.pinned
        && a.inject == b.inject
}

/// 异步读取目标库之后再核对源条目。跨设备同步可能带来版本号相同但内容
/// 不同的更新，所以还要逐项对照用户看到的内容。绝不将来源对话或消息标识交给插件。
fn prepare_copy(
    store: &MemoryStore,
    visible: &[ScopeRef],
    confirmed: &[MemoryItem],
    existing: &[MemoryItem],
) -> Result<(Vec<WriteOp>, CopyResult), AppError> {
    let visible: HashSet<_> = visible.iter().collect();
    let mut titles = HashMap::new();
    let mut seen = HashSet::new();
    for item in existing {
        titles.insert((item.scope_ref(), dedup_key(&item.title)), item);
    }
    let mut ops = Vec::new();
    let mut result = CopyResult::default();
    let mut changed = 0;
    let mut conflicts = 0;
    for approved in confirmed {
        if !seen.insert(&approved.id) {
            result.skipped += 1;
            continue;
        }
        let source = store
            .get(&approved.id)
            .map_err(|err| AppError::Other(err.to_string()))?;
        let Some(item) = source.filter(|entry| {
            visible.contains(&entry.scope_ref())
                && entry.version == approved.version
                && same_entry(entry, approved)
        }) else {
            changed += 1;
            continue;
        };
        let key = (item.scope_ref(), dedup_key(&item.title));
        if let Some(other) = titles.get(&key) {
            if same_entry(&item, other) {
                result.skipped += 1;
            } else {
                conflicts += 1;
            }
            continue;
        }
        titles.insert(key, approved);
        ops.push(WriteOp::Add {
            memory: NewMemory {
                scope: item.scope,
                scope_key: item.scope_key,
                kind: item.kind,
                title: item.title,
                content: item.content,
                pinned: item.pinned,
                inject: item.inject,
                source_conversation_id: None,
                source_message_id: None,
            },
        });
    }
    let mut problems = Vec::new();
    if changed > 0 {
        problems.push(format!(
            "{changed} 条内置记忆或所属范围已变更，请刷新后重新选择"
        ));
    }
    if conflicts > 0 {
        problems.push(format!(
            "{conflicts} 条记忆在同一范围内有同名冲突，已保留两边原有内容"
        ));
    }
    result.failed = changed + conflicts;
    if !problems.is_empty() {
        result.error = Some(problems.join("。"));
    }
    Ok((ops, result))
}

#[tauri::command]
pub async fn memory_plugin_copy(
    state: State<'_, AppState>,
    manager: State<'_, PluginManager>,
    selection: String,
    revision: String,
    request_id: String,
    items: Vec<MemoryItem>,
) -> Result<CopyResult, AppError> {
    let requests = &state.memory.plugin_operations;
    request(requests, &request_id, async {
        if items.is_empty() {
            return Err(AppError::Other("请先选择要复制的内置记忆".into()));
        }
        let requested: HashSet<_> = items.iter().map(MemoryItem::scope_ref).collect();
        let plan = OperationScopes::capture(&state, |mut visible| {
            visible.retain(|scope| requested.contains(scope));
            Ok(visible)
        })
        .await?;
        let library = selected(&manager, &selection, &revision).await?;
        // 同一次选择的两份确认页不能同时通过查重，再各自追加相同条目。
        let _copy = requests
            .try_register(&format!("copy:{selection}"))
            .ok_or_else(|| AppError::Other("正在复制记忆，请稍后再试".into()))?;
        let existing = library.list(&plan.scopes).await?;
        // 批量迁移可能逐条核对很多 SQLite 记录，不能阻塞手机的异步运行线程。
        // 这个工作线程只读；请求被取消时，即使它还在收尾也不会再进入写入步骤。
        let source = state.memory.store.clone();
        let scopes = plan.scopes.clone();
        let (ops, mut result) =
            tokio::task::spawn_blocking(move || prepare_copy(&source, &scopes, &items, &existing))
                .await
                .map_err(|_| AppError::Other("核对内置记忆失败，请刷新后重试".into()))??;
        if !ops.is_empty() {
            plan.apply(&state, &library, &ops).await?;
            result.copied = ops.len();
        } else {
            library.verify().await?;
            plan.check(&state).await?;
        }
        Ok(result)
    })
    .await
}
