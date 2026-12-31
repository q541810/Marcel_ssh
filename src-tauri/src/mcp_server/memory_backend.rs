//! 一个外部调用或一整个 remote_subagent 的记忆选择。只接受当前设备明示的
//! 选择、插件修订和外部权限，不把损坏的绑定或被撤销的授权解释为切回内置。
use std::future::Future;
use std::sync::Arc;

use futures::future::Either;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::memory_tools::{json_result, store_error, write_result};
use super::protocol::{McpError, ToolCallResult};
use crate::memory::model::{BatchContext, MemoryItem, ScopeRef, Source, WriteOp};
use crate::memory::scope::ScopeContext;
use crate::memory::service::{MemoryUse, PluginMemory};
use crate::memory::store::{search_items, MemoryStore};
use crate::plugins::{PluginError, PluginManager, ProviderBinding, ProviderKind};

pub(super) enum MemoryBackend {
    Builtin {
        host: PluginManager,
        binding: ProviderBinding,
        store: Arc<MemoryStore>,
    },
    Plugin {
        service: PluginMemory,
        external_prefix: String,
    },
}

fn unavailable() -> McpError {
    McpError::invalid_params(
        "当前记忆服务不可用。请重新确认本机记忆库选择、插件及其「外部 MCP 访问」授权（memory.external）。",
    )
}

// 插件的错误文本可能含内部数据，不能把它直接发给外部调用方。
fn plugin_error(err: PluginError) -> McpError {
    match err {
        PluginError::Cancelled | PluginError::Conflict | PluginError::Denied(_) => unavailable(),
        _ => McpError::internal_error(
            "记忆插件未能完成操作，请先重新查询，核对条目版本和实际结果后再试。",
        ),
    }
}

impl MemoryBackend {
    pub(super) async fn open(
        host: Option<&PluginManager>,
        store: &Arc<MemoryStore>,
        open_error: Option<&str>,
        external: bool,
    ) -> Result<Self, McpError> {
        let host = host.ok_or_else(unavailable)?;
        let binding = host
            .provider_binding(ProviderKind::Memory)
            .await
            .map_err(plugin_error)?;
        if binding.plugin_id.is_some() {
            let service = PluginMemory::bound(host, &binding, MemoryUse::External)
                .await
                .map_err(plugin_error)?;
            // 外部客户端可能跨请求缓存 id。切换到另一家、重选同一插件或换账号后，
            // 即使新库恰好也有同名、同版本的条目，旧 id 也不能指向新库。
            // 子任务的选择和目标已全程固定，可直接使用注入文本中的原始 id。
            let external_prefix = if external {
                let tag = Sha256::new()
                    .chain_update(binding.selection.as_bytes())
                    .chain_update([0])
                    .chain_update(binding.revision.as_deref().unwrap_or_default().as_bytes())
                    .finalize();
                format!("pm:{tag:x}:")
            } else {
                String::new()
            };
            return Ok(Self::Plugin {
                service,
                external_prefix,
            });
        }
        if open_error.is_some() {
            return Err(McpError::internal_error(
                "本机 memory.db 无法打开，不能用临时记忆代替。请检查配置目录。",
            ));
        }
        Ok(Self::Builtin {
            host: host.clone(),
            binding,
            store: store.clone(),
        })
    }

    pub(super) fn while_current<'a, T: 'a>(
        &'a self,
        task: impl Future<Output = Result<T, McpError>> + 'a,
    ) -> impl Future<Output = Result<T, McpError>> + 'a {
        // 进取消分支前只固定一次任务。插件侧由 PluginMemory 负责装箱。
        let guarded = match self {
            Self::Builtin { host, binding, .. } => {
                Either::Left(host.while_builtin(binding, Box::pin(task)))
            }
            Self::Plugin { service, .. } => Either::Right(service.while_current(task)),
        };
        async move { guarded.await.map_err(plugin_error)? }
    }

    fn public_id(&self, id: &str) -> String {
        match self {
            Self::Builtin { .. } => id.to_owned(),
            Self::Plugin {
                external_prefix, ..
            } => format!("{external_prefix}{id}"),
        }
    }

    pub(super) fn local_id(&self, id: &str) -> Result<String, McpError> {
        match self {
            Self::Builtin { .. } => Ok(id.to_owned()),
            Self::Plugin {
                external_prefix, ..
            } => id
                .strip_prefix(external_prefix.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| {
                    McpError::invalid_params("记忆库已切换，请用 memory_recall 重新查询。")
                }),
        }
    }

    pub(super) async fn by_ids(
        &self,
        scopes: &[ScopeRef],
        ids: &[String],
    ) -> Result<Vec<MemoryItem>, McpError> {
        match self {
            Self::Builtin { store, .. } => {
                let mut visible = Vec::new();
                for id in ids {
                    if let Some(item) = store.get(id).map_err(store_error)? {
                        if scopes.contains(&item.scope_ref()) {
                            visible.push(item);
                        }
                    }
                }
                Ok(visible)
            }
            Self::Plugin { service, .. } => {
                // 整批先确认出自当前选择。旧请求不能唤起另一套插件访问其服务。
                let local = ids
                    .iter()
                    .map(|id| self.local_id(id))
                    .collect::<Result<Vec<_>, _>>()?;
                let items = service.list(scopes).await.map_err(plugin_error)?;
                let mut visible = Vec::new();
                for (id, key) in ids.iter().zip(local) {
                    if let Some(item) = items.iter().find(|item| item.id == key) {
                        let mut item = item.clone();
                        item.id.clone_from(id);
                        visible.push(item);
                    }
                }
                Ok(visible)
            }
        }
    }

    pub(super) async fn search(
        &self,
        scopes: &[ScopeRef],
        query: &str,
        limit: usize,
    ) -> Result<Vec<MemoryItem>, McpError> {
        match self {
            Self::Builtin { store, .. } => store.search(scopes, query, limit).map_err(store_error),
            Self::Plugin { service, .. } => {
                let items = service.list(scopes).await.map_err(plugin_error)?;
                let mut found = search_items(items, query, limit);
                for item in &mut found {
                    item.id = self.public_id(&item.id);
                }
                Ok(found)
            }
        }
    }

    pub(super) async fn apply(
        &self,
        scopes: &[ScopeRef],
        op: WriteOp,
        before_submit: impl Future<Output = Result<(), McpError>> + Send,
    ) -> Result<ToolCallResult, McpError> {
        match self {
            Self::Builtin {
                store,
                host,
                binding,
            } => {
                // 外部拿到 id 也不表示可以跨机器操作。先核对原范围和读到的版本，
                // 最终 apply 在写事务里再核对版本，挡住检查后被移到别处的情况。
                if let WriteOp::Update {
                    id,
                    expected_version,
                    ..
                }
                | WriteOp::Delete {
                    id,
                    expected_version,
                } = &op
                {
                    let current = store.get(id).map_err(store_error)?
                        .filter(|item| scopes.contains(&item.scope_ref()))
                        .ok_or_else(|| McpError::invalid_params(
                            "找不到这条记忆，或它不属于这台机器（含其分组与全局）；先用 memory_recall 查询",
                        ))?;
                    if *expected_version != Some(current.version) {
                        return Err(McpError::invalid_params(
                            "记忆刚被改过，请用 memory_recall 重新查询。",
                        ));
                    }
                }
                before_submit.await?;
                let batch = BatchContext::new(Source::Mcp, None);
                let records = host
                    .commit_builtin(binding, || store.apply(&batch, &[op]))
                    .map_err(plugin_error)?
                    .map_err(store_error)?;
                let record = records
                    .into_iter()
                    .next()
                    .ok_or_else(|| McpError::internal_error("记忆写入成功但没有操作记录"))?;
                write_result(record)
            }
            Self::Plugin { service, .. } => {
                let action = match &op {
                    WriteOp::Add { .. } => "add",
                    WriteOp::Update { .. } => "update",
                    WriteOp::Delete { .. } => "delete",
                };
                // 更新、删除先向插件查询旧版本。查询可能耗时，提交前必须重新
                // 校验 MCP 权限和目标范围。只保留宿主产生的可公开错误。
                let mut rejected = None;
                let result = service
                    .apply_checked(scopes, Source::Mcp, &[op], async {
                        if let Err(err) = before_submit.await {
                            rejected = Some(err);
                            return Err(PluginError::Conflict);
                        }
                        Ok(())
                    })
                    .await;
                if let Some(err) = rejected {
                    return Err(err);
                }
                let ids = result.map_err(plugin_error)?;
                let id = ids.first().ok_or_else(unavailable)?;
                json_result(&json!({
                    "ok": true, "action": action, "memoryId": self.public_id(id),
                    "provider": "plugin", "note": "已提交给当前记忆插件，请用 memory_recall 查看条目和版本。"
                }))
            }
        }
    }

    pub(super) async fn injection(
        &self,
        context: &ScopeContext,
        write: bool,
    ) -> Result<String, McpError> {
        match self {
            Self::Plugin { service, .. } => {
                service.inject(context, !write).await.map_err(plugin_error)
            }
            Self::Builtin { store, .. } => {
                let items = store.list_scopes(&context.scopes()).map_err(store_error)?;
                if !items.is_empty() {
                    return Ok(crate::memory::inject::render_section(
                        context,
                        &items,
                        !write,
                        chrono::Utc::now(),
                    )
                    .section);
                }
                Ok(if write {
                    "## 长期记忆\n目前还没有相关记忆。可以用 memory_recall 按关键词检索。\n".into()
                } else {
                    "## 长期记忆\n目前还没有相关记忆。需要时用 memory_recall 检索；当前为只读模式。\n".into()
                })
            }
        }
    }
}
