//! 记忆服务共用的插件入口。一次操作固定选择与授权，原作用域键和历史定位信息
//! 不进入插件。老插件继续用文本协议，结构化读写须由用户另行授权。
use std::collections::{HashMap, HashSet};
use std::{future::Future, time::Duration};

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::model::{
    demotion_withheld, effective_inject, normalize_text, validate_scope, Inject, Kind, MemoryItem,
    NewMemory, Scope, ScopeRef, Source, WriteOp, DEMOTION_WITHHELD_REASON,
};
use super::scope::ScopeContext;
use crate::plugins::{
    valid_label, ExtensionCall, ExtensionContext, ExtensionTarget, PluginError, PluginManager,
    ProviderBinding, ProviderKind, Result, MEMORY_EXTERNAL, MEMORY_MANAGE, MEMORY_REFLECT,
};

#[cfg(test)]
mod tests;
#[cfg(all(test, target_os = "windows"))]
pub(crate) use tests::while_memory_queued;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemoryUse {
    Manage,
    Reflect,
    External,
    Interactive,
}

impl MemoryUse {
    fn permission(self) -> Option<&'static str> {
        match self {
            Self::Manage => Some(MEMORY_MANAGE),
            Self::Reflect => Some(MEMORY_REFLECT),
            Self::External => Some(MEMORY_EXTERNAL),
            Self::Interactive => None,
        }
    }

    fn may_apply(self, source: Source) -> bool {
        matches!(
            (self, source),
            (Self::Manage, Source::User | Source::Assistant)
                | (Self::Reflect, Source::Reflection)
                | (Self::External, Source::Mcp)
        )
    }
}

#[derive(Clone)]
pub(crate) struct PluginMemory {
    host: PluginManager,
    binding: ProviderBinding,
    target: ExtensionTarget,
    access: MemoryUse,
}

/// 分类也参与散列。插件升级后同一个目标仍能取回原有数据，不共享别家的键。
fn opaque(plugin_id: &str, scope: &ScopeRef) -> ScopeRef {
    if scope.scope == Scope::User {
        return ScopeRef::user();
    }
    let hash = Sha256::new()
        .chain_update(b"marcel.memory\0")
        .chain_update(plugin_id)
        .chain_update([0])
        .chain_update(scope.scope.as_str())
        .chain_update([0])
        .chain_update(&scope.key)
        .finalize();
    ScopeRef {
        scope: scope.scope,
        key: format!("{hash:x}"),
    }
}

pub(crate) fn scopes(plugin_id: &str, context: &ScopeContext) -> Vec<ScopeRef> {
    context
        .scopes()
        .iter()
        .map(|scope| opaque(plugin_id, scope))
        .collect()
}

pub(crate) fn injection(plugin_id: &str, scope: &ScopeContext, read_only: bool) -> Value {
    json!({"action":"inject","scopes":scopes(plugin_id,scope),"readOnly":read_only})
}

fn invalid() -> PluginError {
    PluginError::Invalid("记忆插件返回的数据无效，请检查插件版本及服务设置".into())
}

fn denied() -> PluginError {
    PluginError::Denied("当前操作无法访问这项记忆，请检查服务权限和可见范围".into())
}

fn check_error(mut result: Value) -> Result<Value> {
    let fields = result.as_object_mut().ok_or_else(invalid)?;
    if let Some(error) = fields.remove("error") {
        if let Value::String(message) = error {
            if !message.trim().is_empty() && fields.is_empty() {
                return Err(PluginError::Runtime(message));
            }
        }
        return Err(invalid());
    }
    Ok(result)
}

pub(crate) fn response(result: Value, inject: bool) -> Result<String> {
    let mut result = check_error(result)?;
    let fields = result.as_object_mut().ok_or_else(invalid)?;
    if fields.len() == 1 {
        if let Some(Value::String(text)) = fields.remove("text") {
            if inject || !text.trim().is_empty() {
                return Ok(text);
            }
        }
    }
    Err(invalid())
}

async fn call(
    host: &PluginManager,
    target: &ExtensionTarget,
    input: Value,
    context: ExtensionContext,
    before_guest: Option<BoxFuture<'_, Result<()>>>,
) -> Result<Value> {
    let output = host
        .invoke_extension_checked(
            target,
            ExtensionCall::Provider(ProviderKind::Memory),
            input,
            context,
            before_guest,
        )
        .await?;
    if !output.files.is_empty() {
        return Err(invalid());
    }
    Ok(output.result)
}

/// 2.3 文本协议。Agent 已在本轮快照内核对工具权限并受任务审批约束，
/// 不能经这里绕过管理、后台复盘和外部访问的额外授权。
pub(crate) async fn invoke(
    host: &PluginManager,
    target: &ExtensionTarget,
    input: Value,
    context: ExtensionContext,
    before_guest: Option<BoxFuture<'_, Result<()>>>,
) -> Result<String> {
    let action = input["action"].as_str().ok_or_else(invalid)?;
    if !matches!(
        action,
        "inject" | "search" | "get" | "add" | "update" | "delete"
    ) {
        return Err(denied());
    }
    let inject = action == "inject";
    response(
        call(host, target, input, context, before_guest).await?,
        inject,
    )
}

impl PluginMemory {
    pub(crate) async fn bound(
        host: &PluginManager,
        binding: &ProviderBinding,
        access: MemoryUse,
    ) -> Result<Self> {
        if binding.kind != ProviderKind::Memory {
            return Err(denied());
        }
        let target = binding.target()?;
        let service = Self {
            host: Box::pin(host.with_exchange_snapshot()).await?,
            binding: binding.clone(),
            target,
            access,
        };
        service.verify().await?;
        Ok(service)
    }

    /// 模型生成、插件读写可能嵌套。先装箱再交给选择和修订两层取消守卫，
    /// 避免每层 select 都把完整任务带进上层 Future，撑爆移动端线程栈。
    pub(crate) fn while_current<'a, T: 'a>(
        &'a self,
        task: impl Future<Output = T> + 'a,
    ) -> impl Future<Output = Result<T>> + 'a {
        Box::pin(
            self.host
                .while_provider(&self.binding, self.access.permission(), Box::pin(task)),
        )
    }

    pub(crate) async fn verify(&self) -> Result<()> {
        self.while_current(std::future::ready(())).await
    }

    fn checked<'a>(
        &'a self,
        check: impl Future<Output = Result<()>> + Send + 'a,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { self.while_current(check).await? })
    }

    async fn text(&self, input: Value, check: Option<BoxFuture<'_, Result<()>>>) -> Result<String> {
        invoke(
            &self.host,
            &self.target,
            input,
            ExtensionContext::default(),
            check,
        )
        .await
    }

    pub(crate) async fn inject(&self, scope: &ScopeContext, read_only: bool) -> Result<String> {
        if self.access != MemoryUse::External {
            return Err(denied());
        }
        self.text(injection(&self.target.id, scope, read_only), None)
            .await
    }

    pub(crate) async fn search(
        &self,
        scope: &ScopeContext,
        query: &str,
        check: impl Future<Output = Result<()>> + Send,
    ) -> Result<String> {
        if self.access != MemoryUse::Interactive {
            return Err(denied());
        }
        if query.trim().is_empty() {
            return Err(PluginError::Invalid("请输入要查询的内容".into()));
        }
        self.text(
            json!({"action":"search","scopes":scopes(&self.target.id,scope),"query":query.trim()}),
            Some(self.checked(check)),
        )
        .await
    }

    pub(crate) async fn add(
        &self,
        scope: &ScopeContext,
        memory: &NewMemory,
        check: impl Future<Output = Result<()>> + Send,
    ) -> Result<String> {
        if self.access != MemoryUse::Interactive || memory.pinned {
            return Err(denied());
        }
        let allowed = Allowed::new(&self.target.id, &scope.scopes())?;
        let mut input = allowed.add(memory)?;
        let fields = input.as_object_mut().ok_or_else(invalid)?;
        fields.remove("pinned");
        fields.remove("op");
        fields.insert("action".into(), json!("add"));
        fields.insert("scopes".into(), json!(allowed.keys));
        self.text(input, Some(self.checked(check))).await
    }

    async fn request(
        &self,
        input: Value,
        before_guest: Option<BoxFuture<'_, Result<()>>>,
    ) -> Result<Value> {
        check_error(
            call(
                &self.host,
                &self.target,
                input,
                ExtensionContext::default(),
                before_guest,
            )
            .await?,
        )
    }

    /// 逐页取回，只有整次列表有效才交给调用方。不能用越界记录更新或删除其他范围。
    pub(crate) async fn list(&self, scopes: &[ScopeRef]) -> Result<Vec<MemoryItem>> {
        if self.access == MemoryUse::Interactive {
            return Err(denied());
        }
        // 每一页各自有 WASM 请求预算。还要限制所有页合计的时间，不能让服务
        // 每页只返回一个新编号，拖住后台复盘或整理助手。
        tokio::time::timeout(Duration::from_secs(300), Box::pin(self.pages(scopes)))
            .await
            .map_err(|_| PluginError::Limit("读取插件记忆超时，请检查记忆服务后重试".into()))?
    }

    async fn pages(&self, scopes: &[ScopeRef]) -> Result<Vec<MemoryItem>> {
        let allowed = Allowed::new(&self.target.id, scopes)?;
        if allowed.keys.is_empty() {
            self.verify().await?;
            return Ok(Vec::new());
        }
        let mut pages = Pages::default();
        loop {
            let body = self
                .request(json!({
                    "action":"list", "scopes":allowed.keys, "offset":pages.items.len(), "limit":PAGE
                }), None)
                .await?;
            if !pages.push(body, &allowed)? {
                return Ok(pages.items);
            }
        }
    }

    /// 一批修改只交给同一修订一次。插件须在自身提交时再核对作用域和版本，
    /// 不能因收到多条就拆成多个有部分成功风险的请求，失败后也不自动重发。
    /// 读取旧版本可能经过多轮插件请求，授权与目标集合需要在提交前再次确认。
    /// 复盘在即将发出批次时认领这段对话。预检失败不消费进度，提交结果不明时不重发。
    pub(crate) async fn apply_checked(
        &self,
        scopes: &[ScopeRef],
        source: Source,
        ops: &[WriteOp],
        before_submit: impl Future<Output = Result<()>> + Send,
    ) -> Result<Vec<String>> {
        if !self.access.may_apply(source) {
            return Err(denied());
        }
        let allowed = Allowed::new(&self.target.id, scopes)?;
        let current = if ops.iter().any(|op| !matches!(op, WriteOp::Add { .. })) {
            self.list(scopes).await?
        } else {
            Vec::new()
        };
        let changes = allowed.changes(current, source, ops)?;
        if ops.is_empty() {
            // 空复盘也要认领进度，但不能为此唤起插件。
            self.while_current(before_submit).await??;
            return Ok(Vec::new());
        }
        let input = json!({
            "action":"apply", "scopes":allowed.keys, "source":source,
            "now":chrono::Utc::now().to_rfc3339(), "ops":changes,
        });
        // 同一记忆修订串行执行，WASM 名额也可能被其他插件占用。等锁和名额都
        // 到手再核对权限及目标，while_current 在核对前后复验选择和修订。
        let result = self
            .request(input, Some(self.checked(before_submit)))
            .await?;
        applied(result, ops)
    }
}

/// 双向表只存活于该次请求。正向检查目标，反向严格限定插件返回的键。
struct Allowed {
    keys: Vec<ScopeRef>,
    by_scope: HashMap<ScopeRef, usize>,
    by_key: HashMap<ScopeRef, ScopeRef>,
}

impl Allowed {
    fn new(id: &str, scopes: &[ScopeRef]) -> Result<Self> {
        let mut by_scope = HashMap::new();
        let mut by_key = HashMap::new();
        let mut keys = Vec::new();
        for scope in scopes {
            validate_scope(scope.scope, &scope.key).map_err(PluginError::Invalid)?;
            if by_scope.contains_key(scope) {
                continue;
            }
            let key = opaque(id, scope);
            by_scope.insert(scope.clone(), keys.len());
            by_key.insert(key.clone(), scope.clone());
            keys.push(key);
        }
        Ok(Self {
            keys,
            by_scope,
            by_key,
        })
    }

    fn lookup(&self, scope: &ScopeRef) -> Result<&ScopeRef> {
        self.by_scope
            .get(scope)
            .map(|i| &self.keys[*i])
            .ok_or_else(denied)
    }

    fn add(&self, memory: &NewMemory) -> Result<Value> {
        let key = self.lookup(&ScopeRef {
            scope: memory.scope,
            key: memory.scope_key.clone(),
        })?;
        let inject = effective_inject(memory.inject, memory.pinned, memory.kind);
        let (title, content) =
            normalize_text(&memory.title, &memory.content, inject).map_err(PluginError::Invalid)?;
        Ok(json!({
            "op":"add", "scope":key, "kind":memory.kind, "title":title,
            "content":content, "inject":inject, "pinned":memory.pinned,
        }))
    }

    fn changes(
        &self,
        items: Vec<MemoryItem>,
        source: Source,
        ops: &[WriteOp],
    ) -> Result<Vec<Value>> {
        let mut records: HashMap<_, _> = items
            .into_iter()
            .map(|item| (item.id.clone(), item))
            .collect();
        let mut changes = Vec::with_capacity(ops.len());
        for op in ops {
            let (id, version, patch) = match op {
                WriteOp::Add { memory } => {
                    changes.push(self.add(memory)?);
                    continue;
                }
                WriteOp::Delete {
                    id,
                    expected_version,
                } => (id, expected_version, None),
                WriteOp::Update {
                    id,
                    expected_version,
                    patch,
                } => (id, expected_version, Some(patch)),
            };
            let before = records.get(id).ok_or_else(denied)?;
            if version.is_some_and(|expected| expected != before.version) {
                return Err(PluginError::Invalid("记忆已被修改，请刷新后再试".into()));
            }
            let Some(patch) = patch else {
                changes.push(json!({"op":"delete","id":id,"expectedVersion":before.version}));
                records.remove(id);
                continue;
            };
            if patch.is_empty() {
                return Err(PluginError::Invalid("请选择要修改的字段".into()));
            }
            let locked = demotion_withheld(before, patch, source);
            if locked && patch.is_tier_only() {
                return Err(PluginError::Invalid(DEMOTION_WITHHELD_REASON.into()));
            }
            let mut after = super::store::apply_patch(before, patch, locked)
                .map_err(|e| PluginError::Invalid(e.to_string()))?;
            let key = self.lookup(&after.scope_ref())?;
            let mut change = json!({"op":"update","id":id,"expectedVersion":before.version});
            if patch.scope.is_some() {
                change["scope"] = json!(key);
            }
            if patch.title.is_some() {
                change["title"] = json!(after.title);
            }
            if patch.content.is_some() {
                change["content"] = json!(after.content);
            }
            if patch.kind.is_some() {
                change["kind"] = json!(after.kind);
            }
            if patch.pinned.is_some() {
                change["pinned"] = json!(after.pinned);
            }
            if (!locked && patch.inject.is_some()) || before.inject != after.inject {
                change["inject"] = json!(after.inject);
            }
            changes.push(change);
            after.version = before.version.checked_add(1).ok_or_else(invalid)?;
            after.source = source;
            records.insert(id.clone(), after);
        }
        Ok(changes)
    }
}

fn applied(mut result: Value, ops: &[WriteOp]) -> Result<Vec<String>> {
    let fields = result.as_object_mut().ok_or_else(invalid)?;
    if fields.len() != 1 {
        return Err(invalid());
    }
    let ids: Vec<String> =
        serde_json::from_value(fields.remove("ids").ok_or_else(invalid)?).map_err(|_| invalid())?;
    if ids.len() != ops.len()
        || ids.iter().zip(ops).any(|(id, op)| {
            !valid_label(id)
                || id.trim() != id
                || match op {
                    WriteOp::Add { .. } => false,
                    WriteOp::Update { id: expected, .. } | WriteOp::Delete { id: expected, .. } => {
                        id != expected
                    }
                }
        })
    {
        return Err(invalid());
    }
    Ok(ids)
}

const PAGE: usize = 32;
// 覆盖本机插件整个 4 MiB 键值存储和展开后的条目、编号索引。
const LIST_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default)]
struct Pages {
    items: Vec<MemoryItem>,
    ids: HashSet<String>,
    bytes: usize,
}

impl Pages {
    fn push(&mut self, mut body: Value, allowed: &Allowed) -> Result<bool> {
        let fields = body.as_object_mut().ok_or_else(invalid)?;
        let more = fields
            .get("more")
            .and_then(Value::as_bool)
            .ok_or_else(invalid)?;
        let raw = fields
            .get_mut("items")
            .and_then(Value::as_array_mut)
            .ok_or_else(invalid)?;
        if raw.len() > PAGE || (more && raw.is_empty()) {
            return Err(invalid());
        }
        for value in raw.drain(..) {
            if !value.is_object() || value["scope"].as_object().is_none_or(|s| s.len() != 2) {
                return Err(invalid());
            }
            let wire: Entry = serde_json::from_value(value).map_err(|_| invalid())?;
            let item = wire.into_item(allowed)?;
            if !self.ids.insert(item.id.clone()) {
                return Err(invalid());
            }
            // 安卓和桌面采用相同的单次读取预算。恶意服务即使不断变换编号也不能无限追加。
            self.bytes += std::mem::size_of::<MemoryItem>()
                + 2 * item.id.len()
                + item.scope_key.len()
                + item.title.len()
                + item.content.len()
                + item.created_at.len()
                + item.updated_at.len();
            if self.bytes > LIST_BYTES {
                return Err(PluginError::Limit(
                    "插件返回的记忆过多，请缩小查询范围".into(),
                ));
            }
            self.items.push(item);
        }
        if fields.len() != 2 {
            return Err(invalid());
        }
        Ok(more)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    id: String,
    scope: ScopeRef,
    kind: Kind,
    title: String,
    content: String,
    inject: Inject,
    pinned: bool,
    version: i64,
    source: Option<Source>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
}

impl Entry {
    fn into_item(self, allowed: &Allowed) -> Result<MemoryItem> {
        let scope = allowed.by_key.get(&self.scope).ok_or_else(denied)?;
        // 版本要在 Tauri 和 WebView 的 JS number 之间无损往返，避免乐观锁命中另一版。
        if !valid_label(&self.id)
            || self.id.trim() != self.id
            || !(1..=9_007_199_254_740_991).contains(&self.version)
            || [&self.created_at, &self.updated_at]
                .into_iter()
                .any(|s| !s.is_empty() && chrono::DateTime::parse_from_rfc3339(s).is_err())
        {
            return Err(invalid());
        }
        let inject = effective_inject(self.inject, self.pinned, self.kind);
        let (title, content) =
            normalize_text(&self.title, &self.content, inject).map_err(|_| invalid())?;
        Ok(MemoryItem {
            id: self.id,
            scope: scope.scope,
            scope_key: scope.key.clone(),
            kind: self.kind,
            title,
            content,
            pinned: self.pinned,
            inject,
            source: self.source.unwrap_or(Source::Agent),
            source_conversation_id: None,
            source_message_id: None,
            created_at: self.created_at,
            updated_at: self.updated_at,
            version: self.version,
            is_new: false,
        })
    }
}
