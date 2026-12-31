//! 长期记忆的前端命令：记忆管理页（列表、增删改、置顶、撤销、整理助手）、对话里的
//! 记忆卡片与复盘提示行（撤销）、Agent 面板「本会话带了哪些记忆」、删连接确认框。
//!
//! 这里的写入一律是**用户发起**的（`Source::User`，整理助手是 `Source::Assistant`）：
//! 进行中对话的注入快照会在下一轮刷新，删掉的东西立刻不再被模型看到。

use std::collections::HashMap;

use serde::Serialize;
use tauri::State;

use crate::error::AppError;
use crate::memory::assistant::{AssistantReply, AssistantTurn};
use crate::memory::inject::{carried_tiers, Carried};
use crate::memory::model::{BatchContext, MemoryOpRecord, ReflectionNote, WriteOp};
use crate::memory::reflect::{emit_changed, MemoryProvider};
use crate::memory::store::{ScopeSummary, StoreError};
use crate::memory::{MemoryItem, MemoryStore, ScopeRef, Source};
use crate::plugins::{PluginManager, ProviderBinding};
use crate::AppState;

fn store_err(e: StoreError) -> AppError {
    AppError::Other(e.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryOverview {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<MemoryItem>>,
    pub summaries: Vec<ScopeSummary>,
}

/// 默认返回管理页的完整列表。连接页只需计数，跳过正文读取和序列化。
#[tauri::command]
pub async fn memory_overview(
    state: State<'_, AppState>,
    summaries_only: Option<bool>,
) -> Result<MemoryOverview, AppError> {
    read_overview(&state.memory.store, summaries_only).map_err(store_err)
}

fn read_overview(
    store: &MemoryStore,
    summaries_only: Option<bool>,
) -> Result<MemoryOverview, StoreError> {
    Ok(MemoryOverview {
        items: if summaries_only.unwrap_or(false) {
            None
        } else {
            Some(store.list_all()?)
        },
        summaries: store.scope_summaries()?,
    })
}

/// 管理页的增删改 / 置顶（一批，全有或全无）。
#[tauri::command]
pub async fn memory_apply(
    state: State<'_, AppState>,
    ops: Vec<WriteOp>,
) -> Result<Vec<MemoryOpRecord>, AppError> {
    let ctx = BatchContext::new(Source::User, None);
    let records = state.memory.store.apply(&ctx, &ops).map_err(store_err)?;
    emit_changed(state.inner(), Source::User, None);
    Ok(records)
}

/// 撤销一步（对话里的记忆卡片、复盘提示行里的单条）。
#[tauri::command]
pub async fn memory_revert_op(
    state: State<'_, AppState>,
    op_id: i64,
) -> Result<MemoryOpRecord, AppError> {
    let rec = state.memory.store.revert_op(op_id).map_err(store_err)?;
    emit_changed(state.inner(), Source::User, rec.conversation_id.as_deref());
    Ok(rec)
}

/// 整批撤销（整理助手的「撤销这次」、复盘提示行的「全部撤销」、删连接后的反悔）。
#[tauri::command]
pub async fn memory_revert_batch(
    state: State<'_, AppState>,
    batch_id: String,
) -> Result<Vec<MemoryOpRecord>, AppError> {
    let recs = state
        .memory
        .store
        .revert_batch(&batch_id)
        .map_err(store_err)?;
    emit_changed(state.inner(), Source::User, None);
    Ok(recs)
}

/// 查一批的当前状态（前端卡片据此显示「已撤销」）。
#[tauri::command]
pub async fn memory_batch_ops(
    state: State<'_, AppState>,
    batch_id: String,
) -> Result<Vec<MemoryOpRecord>, AppError> {
    state
        .memory
        .store
        .ops_for_batch(&batch_id)
        .map_err(store_err)
}

/// 用户看过了：清掉「新」标记。
#[tauri::command]
pub async fn memory_mark_seen(
    state: State<'_, AppState>,
    ids: Vec<String>,
) -> Result<(), AppError> {
    state.memory.store.mark_seen(&ids).map_err(store_err)
}

/// 对话里的复盘提示行（加载会话时取）。
#[tauri::command]
pub async fn memory_reflection_notes(
    state: State<'_, AppState>,
    conversation_id: String,
) -> Result<Vec<ReflectionNote>, AppError> {
    state
        .memory
        .store
        .notes_for_conversation(&conversation_id)
        .map_err(store_err)
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InjectedMemories {
    /// 这段对话带着的记忆（仍存在的那些）。
    pub items: Vec<MemoryItem>,
    /// 已冻结（对话开始过）。`false` = 还没开始，列出的是「开始时会带上的」。
    pub frozen: bool,
    /// 冻结之后被删掉的条数（快照里还有，但库里已经没了——下一轮就不再带）。
    pub removed_since: usize,
    /// 这台机器（含分组、全局）现在有、但这段对话没带上的条数：冻结之后才记下的。
    /// 下一段对话（或压缩上下文）起才会带上。未冻结时恒为 0。
    pub pending: usize,
    /// 管理页里有、但属于别的机器 / 分组，不会带进这段对话的条数。
    pub elsewhere: usize,
    /// 每条实际让模型看到多少（完整 / 只有标题）。不在表里的 = 没带。
    pub carried: HashMap<String, Carried>,
    /// 模型这一轮收到的「长期记忆」段共多少字（含小标题与说明文字）。
    ///
    /// 记忆段**没有字数预算**：带多少完全由每条的档位决定。体积于是只能靠用户看得见
    /// 来管——这个数字摆在弹层里，涨得离谱时去管理页把条目改成仅标题或删掉。
    pub section_chars: usize,
    pub enabled: bool,
    /// 给面板说明当前选择。已选插件即使失效也不展示旧的内置快照。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderBinding>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub provider_unavailable: bool,
}

/// Agent 面板「本会话带了 N 条记忆」：告诉用户这次到底让模型看到了什么。
#[tauri::command]
pub async fn memory_conversation_injected(
    state: State<'_, AppState>,
    conversation_id: Option<String>,
    session_id: Option<String>,
) -> Result<InjectedMemories, AppError> {
    if !state.settings.read().await.memory_settings.enabled {
        return Ok(InjectedMemories::default());
    }
    let unavailable = || {
        Ok(InjectedMemories {
            enabled: true,
            provider_unavailable: true,
            ..Default::default()
        })
    };
    let provider = match conversation_id.as_deref() {
        Some(id) => MemoryProvider::current_for_conversation(state.inner(), id).await,
        None => MemoryProvider::current(state.inner()).await,
    };
    match provider {
        Some(MemoryProvider::Plugin(binding)) => Ok(InjectedMemories {
            enabled: true,
            provider: Some(binding),
            ..Default::default()
        }),
        Some(MemoryProvider::Builtin(memory)) => memory
            .run(read_builtin_injected(
                state.inner(),
                conversation_id.as_deref(),
                session_id.as_deref(),
            ))
            .await
            .unwrap_or_else(unavailable),
        None => unavailable(),
    }
}

async fn read_builtin_injected(
    state: &AppState,
    conversation_id: Option<&str>,
    session_id: Option<&str>,
) -> Result<InjectedMemories, AppError> {
    let store = &state.memory.store;
    let ctx = match session_id {
        Some(sid) => crate::memory::scope::for_session(state, sid).await,
        None => crate::memory::scope::ScopeContext::global_only(),
    };
    let visible = store.list_scopes(&ctx.scopes()).map_err(store_err)?;
    let total = store.list_all().map_err(store_err)?.len();
    let elsewhere = total.saturating_sub(visible.len());
    if let Some(cid) = conversation_id {
        let snap = store.snapshot(cid).map_err(store_err)?;
        // 快照已经不能原样用了（手动改过记忆 / 换了分组 / 缓存早就冷了）：下一轮会重渲染，
        // 所以这里列的是「下一轮会带上的」，不是那份旧快照——否则管理页里明明有，这里还写「没有」。
        let current_fp =
            crate::memory::inject::current_fingerprint(store, &ctx).map_err(store_err)?;
        if let Some(snap) = snap
            .filter(|s| crate::memory::inject::snapshot_usable(s, &current_fp, chrono::Utc::now()))
        {
            let mut items = Vec::new();
            for id in &snap.item_ids {
                if let Some(m) = store.get(id).map_err(store_err)? {
                    items.push(m);
                }
            }
            let removed_since = snap.item_ids.len() - items.len();
            let carried = carried_tiers(&snap.content, &snap.item_ids);
            // 只数冻结之后才记下的。
            let pending = visible
                .iter()
                .filter(|m| !snap.item_ids.contains(&m.id) && m.created_at > snap.created_at)
                .count();
            return Ok(InjectedMemories {
                items,
                frozen: true,
                removed_since,
                pending,
                elsewhere,
                section_chars: snap.content.chars().count(),
                carried,
                enabled: true,
                ..Default::default()
            });
        }
    }
    // 还没开始（或快照作废）：用和注入同一个渲染函数预演一遍，弹层说的就是模型下一轮会收到的。
    let rendered = crate::memory::inject::render_section(&ctx, &visible, false, chrono::Utc::now());
    let carried = carried_tiers(&rendered.section, &rendered.item_ids);
    let items = visible
        .into_iter()
        .filter(|m| carried.contains_key(&m.id))
        .collect();
    Ok(InjectedMemories {
        items,
        frozen: false,
        removed_since: 0,
        pending: 0,
        elsewhere,
        section_chars: rendered.section.chars().count(),
        carried,
        enabled: true,
        ..Default::default()
    })
}

#[derive(Serialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub enum ConnectionMemoryCount {
    Count(usize),
    WithPlugins {
        count: usize,
        plugin_available: bool,
    },
}

/// 删连接只会清理内置记忆，插件的记录需要用户在相应库中另行处理。
/// 旧调用只取数量，按需附带插件提示，不额外走一次 IPC。
#[tauri::command]
pub async fn memory_count_for_connection(
    state: State<'_, AppState>,
    manager: State<'_, PluginManager>,
    connection_id: String,
    include_plugin_status: Option<bool>,
) -> Result<ConnectionMemoryCount, AppError> {
    let count = state
        .memory
        .store
        .count_scope(&ScopeRef::host(connection_id))
        .map_err(store_err)?;
    if include_plugin_status.unwrap_or(false) {
        // 无法核对插件库时仍提示“可能另有记录”，不误导用户已清理全部数据。
        let plugin_available = manager.has_memory_provider().await.unwrap_or(true);
        Ok(ConnectionMemoryCount::WithPlugins {
            count,
            plugin_available,
        })
    } else {
        Ok(ConnectionMemoryCount::Count(count))
    }
}

/// 删除一整个作用域（管理页「清空这台机器 / 这个已删除连接的记忆」）。返回 batch id 供撤销。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteScopeResult {
    pub batch_id: String,
    pub count: usize,
}

#[tauri::command]
pub async fn memory_delete_scope(
    state: State<'_, AppState>,
    scope: ScopeRef,
) -> Result<DeleteScopeResult, AppError> {
    let (batch_id, count) = state.memory.store.delete_scope(&scope).map_err(store_err)?;
    if count > 0 {
        emit_changed(state.inner(), Source::User, None);
    }
    Ok(DeleteScopeResult { batch_id, count })
}

/// 整理助手：跑一次请求（进度经 `memory-assistant-progress` 事件推送）。
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn memory_assistant_run(
    state: State<'_, AppState>,
    run_id: String,
    history: Vec<AssistantTurn>,
    prompt: String,
    focus: Option<ScopeRef>,
    model_id: Option<String>,
    selection: Option<String>,
    revision: Option<String>,
) -> Result<AssistantReply, AppError> {
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err(AppError::Other("请先说说要怎么整理".into()));
    }
    crate::memory::assistant::run(
        state.inner(),
        &run_id,
        history,
        prompt,
        focus,
        model_id.as_deref(),
        selection.as_deref(),
        revision.as_deref(),
    )
    .await
}

#[tauri::command]
pub async fn memory_assistant_cancel(
    state: State<'_, AppState>,
    run_id: String,
) -> Result<bool, AppError> {
    Ok(state.memory.assistant.cancel(&run_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_overview_omits_items_only_when_requested() {
        let store = MemoryStore::in_memory();
        let op: WriteOp = serde_json::from_value(serde_json::json!({
            "op": "add", "scope": "host", "scopeKey": "server-a",
            "kind": "fact", "title": "部署", "content": "机器的记忆正文"
        }))
        .unwrap();
        store
            .apply(&BatchContext::new(Source::User, None), &[op])
            .unwrap();
        let read = |only| serde_json::to_value(read_overview(&store, only).unwrap()).unwrap();
        let counts = read(Some(true));
        assert!(counts.get("items").is_none());
        assert_eq!(counts["summaries"][0]["key"], "server-a");
        assert_eq!(counts["summaries"][0]["count"], 1);
        let full = read(None);
        assert_eq!(full["summaries"], counts["summaries"]);
        assert_eq!(full["items"][0]["content"], "机器的记忆正文");
        assert_eq!(full, read(Some(false)));
    }
}
