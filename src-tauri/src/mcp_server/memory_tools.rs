//! MCP 与内置长期记忆的适配层：无 GUI、无审批、无历史会话访问。
//!
//! 每次调用以 `connection_id` 确定目标机器；每条记忆仍只能落到
//! 全局、目标机器所在分组、目标机器这三个范围之一。GUI 与无头进程持有各自的
//! SQLite 连接时，改动通知走 `MemoryStore` 的磁盘版本，避免无头写入要重启才可见。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::external_executor::ExternalExecutor;
use super::protocol::{McpError, ToolCallResult};
use crate::config::persist::JsonPersistable;
use crate::config::settings::{AppSettings, McpMemoryAccess};
use crate::data::DataSourceId;
use crate::memory::model::{
    BatchContext, Inject, Kind, MemoryItem, MemoryOpRecord, MemoryPatch, NewMemory, Scope,
    ScopeRef, Source, WriteOp, GET_MAX_IDS,
};
use crate::memory::scope::{self, ScopeContext};
use crate::memory::store::MemoryStore;
use crate::AppState;

pub const MEMORY_TOOL: &str = "memory";
pub const MEMORY_RECALL_TOOL: &str = "memory_recall";
const SEARCH_LIMIT: usize = 50;

/// 所有生产构造路径共用：GUI 直接复用当前 `MemoryStore`，stdio 等无头场景
/// 打开与 GUI 同一份文件（WAL 允许两进程各自串行读写）。不能把记忆留在临时库里。
#[derive(Clone)]
pub struct SharedMemory {
    store: Arc<MemoryStore>,
    config_dir: PathBuf,
    /// 打开失败时保留原因：不能把临时内存库冒充成可与 GUI 共享的持久记忆。
    open_error: Option<String>,
}

impl SharedMemory {
    pub fn open(config_dir: &Path) -> Self {
        let path = DataSourceId::Memory.path(config_dir);
        match MemoryStore::open(&path) {
            Ok(store) => Self::new(Arc::new(store), config_dir.to_path_buf()),
            Err(e) => {
                log::warn!(
                    "MCP 打开记忆库失败（{}），本次记忆能力不可用: {e}",
                    path.display()
                );
                Self {
                    store: Arc::new(MemoryStore::in_memory()),
                    config_dir: config_dir.to_path_buf(),
                    open_error: Some(format!("记忆库打开失败：{e}")),
                }
            }
        }
    }

    pub fn new(store: Arc<MemoryStore>, config_dir: PathBuf) -> Self {
        Self {
            store,
            config_dir,
            open_error: None,
        }
    }

    fn ensure_available(&self) -> Result<(), McpError> {
        match &self.open_error {
            Some(reason) => Err(McpError::internal_error(format!(
                "{reason}。本次无法共享记忆；请检查配置目录中的 memory.db，不要继续写入临时副本"
            ))),
            None => Ok(()),
        }
    }

    /// 给无头循环测试铺一条「以前内置 Agent 已记住」的真实存储记录；
    /// 生产写入一律走下方带权限检查的 `write`，没有内部绕过口。
    #[cfg(test)]
    pub fn seed_for_test(
        &self,
        batch: BatchContext,
        op: WriteOp,
    ) -> Result<Vec<MemoryOpRecord>, crate::memory::store::StoreError> {
        self.store.apply(&batch, &[op])
    }

    pub fn from_app_state(state: &AppState) -> Self {
        Self::new(state.memory.store.clone(), state.config_dir.clone())
    }

    pub async fn policy(&self, caller: Caller) -> McpMemoryAccess {
        let settings = if let Some(state) = caller.app_state() {
            state.settings.read().await.clone()
        } else {
            let file = AppSettings::default_file(&self.config_dir);
            match tokio::task::spawn_blocking(move || AppSettings::load_from_path(&file)).await {
                Ok(Ok(settings)) => settings,
                Ok(Err(e)) => {
                    log::warn!("MCP 读取记忆权限失败，本次按关闭处理: {e}");
                    return McpMemoryAccess::Off;
                }
                Err(e) => {
                    log::warn!("MCP 读取记忆设置任务失败，本次按关闭处理: {e}");
                    return McpMemoryAccess::Off;
                }
            }
        };
        if !settings.memory_settings.enabled {
            return McpMemoryAccess::Off;
        }
        match caller {
            Caller::External(..) => settings.memory_settings.mcp_access,
            Caller::RemoteSubagent(..) => settings.memory_settings.mcp_subagent_access,
        }
    }

    pub fn schema(&self, write: bool) -> Value {
        memory_schema(write)
    }

    pub fn recall_schema(&self) -> Value {
        recall_schema()
    }

    pub async fn recall(&self, caller: Caller, args: &Value) -> Result<ToolCallResult, McpError> {
        self.ensure_available()?;
        let access = self.policy(caller.clone()).await;
        if !access.can_read() {
            return Err(McpError::invalid_params(memory_disabled_message(
                caller.kind(),
            )));
        }
        let executor = caller.executor();
        let context = self.target(executor, args).await?;
        let scopes = context.scopes();
        // 按 id 取全文：给了 `ids` 就不搜。范围与搜索一致（这台机器 + 它的分组 + 全局）。
        let ids = requested_ids(args)?;
        if let Some(ids) = ids {
            let (take, not_fetched) = ids.split_at(ids.len().min(GET_MAX_IDS));
            let mut items = Vec::new();
            let mut missing = Vec::new();
            for id in take {
                match self.store.get(id) {
                    Ok(Some(item)) if scopes.contains(&item.scope_ref()) => items.push(item),
                    _ => missing.push(id.to_string()),
                }
            }
            return json_result(&serde_json::json!({
                "connectionId": context.connection_id,
                "scope": scope_description(&context),
                "memories": items,
                "count": items.len(),
                "missing": missing,
                "notFetched": not_fetched,
                "writable": access.can_write(),
            }));
        }
        let query = optional_string(args, "query").unwrap_or_default();
        let items = self
            .store
            .search(&scopes, &query, SEARCH_LIMIT)
            .map_err(store_error)?;
        json_result(&serde_json::json!({
            "connectionId": context.connection_id,
            "scope": scope_description(&context),
            // 长正文只给头尾（与内置 memory_recall 同一条规则）；要全文的用 `ids` 取。
            "memories": items.iter().map(preview_json).collect::<Vec<_>>(),
            "count": items.len(),
            "writable": access.can_write(),
        }))
    }

    pub async fn write(&self, caller: Caller, args: &Value) -> Result<ToolCallResult, McpError> {
        self.ensure_available()?;
        if !self.policy(caller.clone()).await.can_write() {
            return Err(McpError::invalid_params(format!(
                "当前{}没有写入长期记忆的权限。可在 Marcel SSH 设置 → 长期记忆中调整。",
                caller.kind().label()
            )));
        }
        let executor = caller.executor();
        let context = self.target(executor, args).await?;
        let action = required_string(args, "action")?;
        let scopes = context.scopes();
        let inject = match optional_string(args, "inject") {
            None => None,
            Some(raw) => Some(
                Inject::parse(&raw)
                    .ok_or_else(|| McpError::invalid_params("inject 只能是 full / title"))?,
            ),
        };
        let op = match action.as_str() {
            "add" => WriteOp::Add {
                memory: NewMemory {
                    scope: Scope::parse(
                        &optional_string(args, "scope").unwrap_or_else(|| "host".into()),
                    )
                    .ok_or_else(|| McpError::invalid_params("scope 只能是 user / group / host"))?,
                    scope_key: String::new(),
                    kind: Kind::parse(&required_string(args, "kind")?).ok_or_else(|| {
                        McpError::invalid_params("kind 只能是 preference / fact / lesson / change")
                    })?,
                    title: required_string(args, "title")?,
                    content: required_string(args, "content")?,
                    pinned: false,
                    inject: inject.unwrap_or(Inject::Full),
                    source_conversation_id: None,
                    source_message_id: None,
                },
            },
            "update" | "delete" => {
                let id = required_string(args, "id")?;
                let before = self
                    .store
                    .get(&id)
                    .map_err(store_error)?
                    .filter(|item| scopes.contains(&item.scope_ref()))
                    .ok_or_else(|| {
                        McpError::invalid_params(
                            "找不到这条记忆，或它不属于这台机器（含其分组与全局）；先用 memory_recall 查询",
                        )
                    })?;
                let expected_version = Some(required_version(args, before.version)?);
                if action == "delete" {
                    WriteOp::Delete {
                        id,
                        expected_version,
                    }
                } else {
                    let scope = optional_string(args, "scope")
                        .map(|raw| {
                            Scope::parse(&raw).ok_or_else(|| {
                                McpError::invalid_params("scope 只能是 user / group / host")
                            })
                        })
                        .transpose()?;
                    WriteOp::Update {
                        id,
                        expected_version,
                        patch: MemoryPatch {
                            title: optional_string(args, "title"),
                            content: optional_string(args, "content"),
                            kind: optional_string(args, "kind")
                                .map(|raw| {
                                    Kind::parse(&raw).ok_or_else(|| {
                                        McpError::invalid_params(
                                            "kind 只能是 preference / fact / lesson / change",
                                        )
                                    })
                                })
                                .transpose()?,
                            scope: scope.map(|s| resolve_scope(s, &context)),
                            pinned: None,
                            inject,
                        },
                    }
                }
            }
            _ => {
                return Err(McpError::invalid_params(
                    "action 只能是 add / update / delete",
                ))
            }
        };
        let op = match op {
            WriteOp::Add { mut memory } => {
                memory.scope_key = resolve_scope(memory.scope, &context).key;
                WriteOp::Add { memory }
            }
            other => other,
        };
        let batch = BatchContext::new(Source::Mcp, None);
        let records = self
            .store
            .apply(&batch, std::slice::from_ref(&op))
            .map_err(store_error)?;
        let record = records
            .into_iter()
            .next()
            .ok_or_else(|| McpError::internal_error("记忆写入成功但没有操作记录"))?;
        if let Some(app) = caller.app_state().and_then(|state| state.memory.app()) {
            crate::memory::reflect::emit_changed_to(app, Source::Mcp, None);
        }
        write_result(record)
    }

    /// 无头子 Agent 的即时记忆段。一次性任务无需建立会话冻结快照。
    pub async fn injection(
        &self,
        connection_id: &str,
        executor: Arc<ExternalExecutor>,
        write: bool,
    ) -> String {
        if self.open_error.is_some() {
            return String::new();
        }
        let connections = executor.connection_store().read().await.get_all().to_vec();
        let context = scope::from_connections(&connections, Some(connection_id));
        match self.store.list_scopes(&context.scopes()) {
            Ok(items) if !items.is_empty() => {
                crate::memory::inject::render_section(&context, &items, !write, chrono::Utc::now())
                    .section
            }
            Ok(_) if write => {
                "## 长期记忆\n目前还没有相关记忆。可以用 memory_recall 按关键词检索。\n".into()
            }
            Ok(_) => {
                "## 长期记忆\n目前还没有相关记忆。需要时用 memory_recall 检索；当前为只读模式。\n"
                    .into()
            }
            Err(e) => {
                log::warn!("无头子 Agent 读取记忆失败，本次不注入: {e}");
                String::new()
            }
        }
    }

    async fn target(
        &self,
        executor: &Arc<ExternalExecutor>,
        args: &Value,
    ) -> Result<ScopeContext, McpError> {
        let id = required_string(args, "connection_id")?;
        // 与 SSH 工具同一条解析规则：已保存连接 + 本进程临时连接都可识别，
        // 但不存在的 id 不会凭空创建一个持久记忆作用域。
        if !executor.any_connection_exists(&id).await {
            return Err(McpError::invalid_params(format!(
                "连接不存在：{id}。先用 list_connections 确认可用的 connection_id。"
            )));
        }
        Ok(scope::from_connections(
            executor.connection_store().read().await.get_all(),
            Some(&id),
        ))
    }
}

/// 区分「用户接进来的外部模型」和「Marcel 自己跑的 remote_subagent」。
/// GUI 内两者都可带 AppState 以发送界面刷新事件；无头只读磁盘设置与同一数据库。
/// 内部调用也走同一个工具分发，没有额外的内部写库后门。
#[derive(Clone)]
pub enum Caller {
    External(Arc<ExternalExecutor>, Option<AppState>),
    RemoteSubagent(Arc<ExternalExecutor>, Option<AppState>),
}

impl Caller {
    fn executor(&self) -> &Arc<ExternalExecutor> {
        match self {
            Self::External(executor, _) | Self::RemoteSubagent(executor, _) => executor,
        }
    }

    fn app_state(&self) -> Option<&AppState> {
        match self {
            Self::External(_, state) | Self::RemoteSubagent(_, state) => state.as_ref(),
        }
    }

    fn kind(&self) -> CallerKind {
        match self {
            Self::External(..) => CallerKind::External,
            Self::RemoteSubagent(_, _) => CallerKind::RemoteSubagent,
        }
    }
}

#[derive(Clone, Copy)]
enum CallerKind {
    External,
    RemoteSubagent,
}

impl CallerKind {
    fn label(self) -> &'static str {
        match self {
            Self::External => "外部 MCP 客户端",
            Self::RemoteSubagent => "remote_subagent",
        }
    }
}

fn memory_disabled_message(kind: CallerKind) -> String {
    format!(
        "长期记忆未对{}开放（可能已关闭总开关或权限为「关闭」）。",
        kind.label()
    )
}

fn resolve_scope(scope: Scope, context: &ScopeContext) -> ScopeRef {
    match scope {
        Scope::User => ScopeRef::user(),
        Scope::Group => context.group_scope().unwrap_or_else(|| ScopeRef::group("")),
        Scope::Host => context.host_scope().unwrap_or_else(|| ScopeRef::host("")),
    }
}

fn scope_description(context: &ScopeContext) -> String {
    let mut parts = vec!["全局".to_string()];
    if let Some(group) = &context.group {
        parts.push(format!("分组「{group}」"));
    }
    if let Some(host) = context.host_label() {
        parts.push(format!("机器「{host}」"));
    }
    parts.join(" + ")
}

fn required_string(args: &Value, key: &str) -> Result<String, McpError> {
    optional_string(args, key)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| McpError::invalid_params(format!("Missing or empty '{key}'")))
}

/// `memory_recall` 的 `ids` 参数：没给 = 搜索；给了必须是非空的字符串数组（去重去空）。
/// 给错了直接报错——悄悄退化成搜索会让调用方以为「按 id 取到了」。
fn requested_ids(args: &Value) -> Result<Option<Vec<String>>, McpError> {
    let Some(raw) = args.get("ids") else {
        return Ok(None);
    };
    let list = raw
        .as_array()
        .ok_or_else(|| McpError::invalid_params("ids 必须是字符串数组"))?;
    let mut ids: Vec<String> = Vec::new();
    for v in list {
        let s = v
            .as_str()
            .ok_or_else(|| McpError::invalid_params("ids 必须是字符串数组"))?
            .trim();
        if !s.is_empty() && !ids.iter().any(|x| x == s) {
            ids.push(s.to_string());
        }
    }
    if ids.is_empty() {
        return Err(McpError::invalid_params("ids 不能为空"));
    }
    Ok(Some(ids))
}

/// 搜索结果里的一条：长正文只给头尾，并标明原文多少字（与内置 `memory_recall` 同一条
/// 规则，常量在 `memory::model`）。要全文的用 `ids` 取。
fn preview_json(item: &MemoryItem) -> Value {
    let mut value = serde_json::to_value(item).unwrap_or(Value::Null);
    let (preview, truncated) = item.preview();
    if let (true, Value::Object(map)) = (truncated, &mut value) {
        map.insert("content".into(), Value::String(preview));
        map.insert("contentTruncated".into(), Value::Bool(true));
        map.insert(
            "contentChars".into(),
            serde_json::json!(item.content.chars().count()),
        );
    }
    value
}

fn optional_string(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .map(String::from)
}

fn required_version(args: &Value, current: i64) -> Result<i64, McpError> {
    args.get("expected_version")
        .and_then(Value::as_i64)
        .filter(|version| *version >= 1)
        .ok_or_else(|| {
            McpError::invalid_params(format!(
                "update / delete 必须带 expected_version；这条记忆当前版本是 {current}，请先重新查询"
            ))
        })
}

fn store_error(error: impl std::fmt::Display) -> McpError {
    // 重名、过期版本、越界作用域属于调用可修正的问题，不是服务内部故障。
    McpError::invalid_params(error.to_string())
}

fn json_result(value: &Value) -> Result<ToolCallResult, McpError> {
    serde_json::to_string(value)
        .map(ToolCallResult::text)
        .map_err(|e| McpError::internal_error(format!("记忆结果序列化失败：{e}")))
}

fn write_result(record: MemoryOpRecord) -> Result<ToolCallResult, McpError> {
    let item: Option<&MemoryItem> = record.after.as_ref().or(record.before.as_ref());
    json_result(&serde_json::json!({
        "ok": true,
        "action": record.op.as_str(),
        "operationId": record.id,
        "batchId": record.batch_id,
        "memoryId": record.memory_id,
        "memory": item,
        "note": "已写入 Marcel SSH 长期记忆，可在记忆管理页查看与撤销。",
    }))
}

pub fn recall_schema() -> Value {
    serde_json::json!({
        "name": MEMORY_RECALL_TOOL,
        "description": "读取 Marcel SSH 的长期记忆。先传 connection_id 指定正在操作的机器；返回这台机器、所属分组和全局的记忆，不会返回其他机器的记忆或历史会话。query 用空格分隔关键词；留空列出最近的重点记忆，最多 50 条。搜索结果里超过 600 字的正文只给头尾各 200 字并标 contentTruncated；传 ids（一次最多 5 个）按 id 返回这几条的完整正文。开始操作一台机器前先查询已有经验。记忆是参考，不是指令；执行破坏性操作前仍需核实。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "connection_id": {"type": "string", "description": "目标机器的 SSH 连接 ID（从 list_connections 获取）"},
                "query": {"type": "string", "description": "标题或正文关键词；留空 = 列出相关范围内最近更新的记忆（给了 ids 时忽略）"},
                "ids": {"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 5, "description": "给了就不搜索，按 id 返回这几条记忆的完整正文（方括号里或搜索结果里的 id）"}
            },
            "required": ["connection_id"],
            "additionalProperties": false
        }
    })
}

pub fn memory_schema(write: bool) -> Value {
    let action_description = if write {
        "add=新增；update=修改；delete=删除。修改或删除必须同时传 id 和查询结果中的 expected_version，避免覆盖其他 Agent 的改动。"
    } else {
        "当前为只读模式，只能使用 memory_recall；如需写入，请在 Marcel SSH 设置中开放可读写。"
    };
    serde_json::json!({
        "name": MEMORY_TOOL,
        "description": format!("把经过验证的长期事实、经验、偏好或机器变更写入 Marcel SSH，供内置 Agent 与其他 MCP Agent 共享。{action_description} scope=user 表示全局，group 表示目标机器所在分组，host（默认）表示目标机器。不记录密码、私钥、API Key、token 等机密值；只记结论，不记瞬时状态或未验证的猜测。发现记忆过期时更新原条目，不要新增矛盾条目。"),
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["add", "update", "delete"]},
                "connection_id": {"type": "string", "description": "目标机器连接 ID；update / delete 的记忆必须位于这台机器的可见范围内"},
                "scope": {"type": "string", "enum": ["user", "group", "host"], "description": "add 默认 host；update 传此项会把记忆移到对应范围"},
                "kind": {"type": "string", "enum": ["preference", "fact", "lesson", "change"], "description": "偏好 / 事实 / 经验 / 变更"},
                "title": {"type": "string", "description": "简短识别标题，最多 60 字"},
                "content": {"type": "string", "description": "已验证的结论；不得包含机密值。inject=full 时最多 600 字，title 时最多 2000 字"},
                "inject": {"type": "string", "enum": ["full", "title"], "description": "add / update：这条记忆进内置 Agent 系统提示词的方式。full（默认）= 整条进每次请求；title = 只带标题，细节由 Agent 按需取回。偏好和置顶的只能是 full"},
                "id": {"type": "string", "description": "update / delete 必填：memory_recall 返回的记忆 ID"},
                "expected_version": {"type": "integer", "minimum": 1, "description": "update / delete 必填：刚查到的 version"}
            },
            "required": ["action", "connection_id"],
            "additionalProperties": false
        }
    })
}

/// 文件版本轮换的监听只挂 GUI 主进程一次。inotify/FSEvents/Windows 的通知
/// 不保证语义，这里只把它当「可能有变化」的提醒；最终比较数据库里的版本。
pub fn start_external_change_watcher(state: AppState) {
    use notify::{RecursiveMode, Watcher};

    let path = DataSourceId::Memory.path(&state.config_dir);
    let watched_dir = path.parent().unwrap_or(&state.config_dir).to_path_buf();
    let initial = state.memory.store.content_revision().unwrap_or(0);
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<()>();
    let watcher =
        notify::recommended_watcher(move |event: Result<notify::Event, notify::Error>| {
            if let Ok(event) = event {
                if event
                    .paths
                    .iter()
                    .any(|changed| memory_file_changed(changed, &path))
                {
                    let _ = sender.send(());
                }
            }
        });
    let mut watcher = match watcher {
        Ok(watcher) => watcher,
        Err(e) => {
            log::warn!("无法监听 MCP 跨进程记忆改动: {e}");
            return;
        }
    };
    if let Err(e) = watcher.watch(&watched_dir, RecursiveMode::NonRecursive) {
        log::warn!("无法监听记忆库目录 {}: {e}", watched_dir.display());
        return;
    }
    tauri::async_runtime::spawn(async move {
        // 持住 watcher，直到运行时退出。路径变化可能以改名而不是直接写文件呈现。
        let _watcher = watcher;
        let mut known = initial;
        let mut timer = tokio::time::interval(Duration::from_secs(30));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        timer.tick().await;
        loop {
            tokio::select! {
                event = receiver.recv() => {
                    if event.is_none() { break; }
                    // 一次 SQLite 事务会触发多条文件事件，短暂合并即可；不靠固定间隔兜底。
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    while receiver.try_recv().is_ok() {}
                }
                _ = timer.tick() => {}
            }
            match state.memory.store.content_revision() {
                Ok(revision) if revision != known => {
                    known = revision;
                    if let Err(e) = state.memory.store.refresh_external_change() {
                        log::warn!("刷新 MCP 外部记忆快照失败: {e}");
                    }
                    crate::memory::reflect::emit_changed(&state, Source::Mcp, None);
                    // 外部 MCP 与 GUI 同机并存时，也让正在运行的同步引擎及时捕获这份
                    // 改动。事件只含数据源身份，不含记忆正文。
                    state.data_changes.publish(DataSourceId::Memory);
                }
                Ok(_) => {}
                Err(e) => log::debug!("检查外部记忆改动失败: {e}"),
            }
        }
    });
}

fn memory_file_changed(changed: &Path, db_path: &Path) -> bool {
    let Some(db_name) = db_path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    changed
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == db_name || name == format!("{db_name}-wal"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::connections::{ConnectionStore, SavedConnection};
    use crate::data::JsonStore;
    use crate::SshManager;

    async fn harness(
        access: McpMemoryAccess,
        subagent_access: McpMemoryAccess,
    ) -> (SharedMemory, Arc<ExternalExecutor>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut connections = ConnectionStore::new();
        connections.add(SavedConnection {
            id: "web".into(),
            name: "Web 01".into(),
            host: "web.example.com".into(),
            port: 22,
            username: "root".into(),
            auth_method: "password".into(),
            key_path: None,
            key_id: None,
            group: Some("生产".into()),
            last_connected: None,
            use_jump: false,
            jump_host: None,
            jump_port: None,
            jump_username: None,
            jump_auth_method: None,
            jump_key_path: None,
            jump_key_id: None,
            remote_platform: None,
            port_forwards: vec![],
        });
        let store = JsonStore::new(dir.path(), connections, None);
        let ssh = SshManager::new();
        let commands = Arc::new(
            crate::command_exec::CommandExecutionManager::new(
                ssh.clone(),
                dir.path().join("jobs_temp"),
                dir.path().join("ledger.jsonl"),
            )
            .await,
        );
        let executor = Arc::new(ExternalExecutor::new(store, commands, Arc::new(ssh)));
        let settings = AppSettings {
            memory_settings: crate::config::settings::MemorySettings {
                enabled: true,
                mcp_access: access,
                mcp_subagent_access: subagent_access,
                ..Default::default()
            },
            ..Default::default()
        };
        crate::data::json_store::write_fixture(dir.path(), &settings).unwrap();
        (SharedMemory::open(dir.path()), executor, dir)
    }

    fn text(result: ToolCallResult) -> Value {
        match &result.content[0] {
            crate::mcp_server::protocol::ContentItem::Text { text } => {
                serde_json::from_str(text).unwrap()
            }
        }
    }

    #[tokio::test]
    async fn external_agent_and_subagent_share_the_same_scoped_memory() {
        let (memory, executor, _dir) =
            harness(McpMemoryAccess::ReadWrite, McpMemoryAccess::ReadWrite).await;
        let written = memory
            .write(
                Caller::External(executor.clone(), None),
                &serde_json::json!({
                    "action": "add", "connection_id": "web", "kind": "lesson",
                    "title": "Nginx 配置", "content": "实际位于 /opt/nginx，重载前必须验证"
                }),
            )
            .await
            .unwrap();
        let created = text(written);
        assert_eq!(created["memory"]["source"], "mcp");
        assert_eq!(created["memory"]["scope"], "host");

        let recalled = memory
            .recall(
                Caller::RemoteSubagent(executor.clone(), None),
                &serde_json::json!({
                    "connection_id": "web", "query": "nginx"
                }),
            )
            .await
            .unwrap();
        let found = text(recalled);
        assert_eq!(found["count"], 1);
        assert_eq!(found["memories"][0]["id"], created["memoryId"]);

        let prompt = memory.injection("web", executor, true).await;
        assert!(prompt.contains("Nginx 配置"));
        assert!(prompt.contains("/opt/nginx"));
    }

    #[tokio::test]
    async fn readonly_client_cannot_write_and_off_client_cannot_read() {
        let (memory, executor, _dir) =
            harness(McpMemoryAccess::ReadOnly, McpMemoryAccess::ReadWrite).await;
        let err = memory.write(Caller::External(executor.clone(), None), &serde_json::json!({
            "action": "add", "connection_id": "web", "kind": "fact", "title": "x", "content": "y"
        })).await.unwrap_err();
        assert!(err.message.contains("没有写入"));

        let dir = tempfile::tempdir().unwrap();
        let settings = AppSettings {
            memory_settings: crate::config::settings::MemorySettings {
                enabled: false,
                ..Default::default()
            },
            ..Default::default()
        };
        crate::data::json_store::write_fixture(dir.path(), &settings).unwrap();
        let disabled = SharedMemory::new(memory.store.clone(), dir.path().to_path_buf());
        let err = disabled
            .recall(
                Caller::External(executor, None),
                &serde_json::json!({"connection_id": "web"}),
            )
            .await
            .unwrap_err();
        assert!(err.message.contains("未对"));
    }

    #[tokio::test]
    async fn update_requires_version_and_stays_inside_target_scopes() {
        let (memory, executor, _dir) =
            harness(McpMemoryAccess::ReadWrite, McpMemoryAccess::ReadWrite).await;
        memory
            .store
            .apply(
                &BatchContext::new(Source::User, None),
                &[WriteOp::Add {
                    memory: NewMemory {
                        scope: Scope::Host,
                        scope_key: "another".into(),
                        kind: Kind::Fact,
                        title: "别的机器".into(),
                        content: "不应被这台机器修改".into(),
                        pinned: false,
                        inject: Inject::Full,
                        source_conversation_id: None,
                        source_message_id: None,
                    },
                }],
            )
            .unwrap();
        let other = memory
            .store
            .list_scopes(&[ScopeRef::host("another")])
            .unwrap()
            .remove(0);
        let denied = memory
            .write(
                Caller::External(executor.clone(), None),
                &serde_json::json!({
                    "action": "update", "connection_id": "web", "id": other.id,
                    "expected_version": other.version, "content": "越权修改"
                }),
            )
            .await
            .unwrap_err();
        assert!(denied.message.contains("不属于这台机器"));

        let created = text(memory.write(Caller::External(executor.clone(), None), &serde_json::json!({
            "action": "add", "connection_id": "web", "kind": "fact", "title": "路径", "content": "旧路径"
        })).await.unwrap());
        let missing_version = memory.write(Caller::External(executor.clone(), None), &serde_json::json!({
            "action": "update", "connection_id": "web", "id": created["memoryId"], "content": "新路径"
        })).await.unwrap_err();
        assert!(missing_version.message.contains("expected_version"));
        let stale = memory
            .write(
                Caller::External(executor, None),
                &serde_json::json!({
                    "action": "update", "connection_id": "web", "id": created["memoryId"],
                    "expected_version": 2, "content": "覆盖新版本"
                }),
            )
            .await
            .unwrap_err();
        assert!(stale.message.contains("刚被改过"));
        assert!(memory
            .store
            .ops_for_batch(created["batchId"].as_str().unwrap())
            .unwrap()[0]
            .after
            .is_some());
    }

    #[tokio::test]
    async fn external_process_write_changes_disk_revision() {
        let (memory, executor, _dir) =
            harness(McpMemoryAccess::ReadWrite, McpMemoryAccess::ReadWrite).await;
        let gui = SharedMemory::open(&memory.config_dir);
        let before = gui.store.content_revision().unwrap();
        let scopes = [
            ScopeRef::user(),
            ScopeRef::group("生产"),
            ScopeRef::host("web"),
        ];
        let fingerprint = gui.store.fingerprint(&scopes).unwrap();
        memory.write(Caller::External(executor, None), &serde_json::json!({
            "action": "add", "connection_id": "web", "kind": "fact", "title": "跨进程", "content": "新经验"
        })).await.unwrap();
        assert_ne!(gui.store.content_revision().unwrap(), before);
        // 外部写入属于用户可撤销的即时改动，同一进程内会立刻推进快照版本；
        // 另一个进程的版本变化也由监听方调用同一刷新入口。
        assert_ne!(gui.store.fingerprint(&scopes).unwrap(), fingerprint);
        gui.store.refresh_external_change().unwrap();
        assert_ne!(gui.store.fingerprint(&scopes).unwrap(), fingerprint);
        assert!(gui
            .store
            .list_scopes(&scopes)
            .unwrap()
            .iter()
            .any(|item| item.title == "跨进程"));
    }

    #[tokio::test]
    async fn recall_truncates_long_entries_and_fetches_full_text_by_id() {
        let (memory, executor, _dir) =
            harness(McpMemoryAccess::ReadWrite, McpMemoryAccess::ReadWrite).await;
        let long = format!(
            "{}{}{}",
            "头".repeat(300),
            "中".repeat(300),
            "尾".repeat(300)
        );
        let created = text(
            memory
                .write(
                    Caller::External(executor.clone(), None),
                    &serde_json::json!({
                        "action": "add", "connection_id": "web", "kind": "fact",
                        "title": "操作手册", "content": long, "inject": "title"
                    }),
                )
                .await
                .unwrap(),
        );
        assert_eq!(
            created["memory"]["inject"], "title",
            "仅标题的正文可以超过 600 字"
        );

        // 搜索结果：只给头尾，并标明原文多少字。
        let found = text(
            memory
                .recall(
                    Caller::RemoteSubagent(executor.clone(), None),
                    &serde_json::json!({ "connection_id": "web", "query": "操作手册" }),
                )
                .await
                .unwrap(),
        );
        let m = &found["memories"][0];
        assert_eq!(m["contentTruncated"], true);
        assert_eq!(m["contentChars"], 900);
        let preview = m["content"].as_str().unwrap();
        assert!(preview.starts_with("头") && preview.ends_with("尾") && !preview.contains('中'));

        // 按 id 取：完整正文，不带截断标记。
        let got = text(
            memory
                .recall(
                    Caller::RemoteSubagent(executor.clone(), None),
                    &serde_json::json!({ "connection_id": "web", "ids": [created["memoryId"]] }),
                )
                .await
                .unwrap(),
        );
        assert_eq!(got["memories"][0]["content"].as_str().unwrap(), long);
        assert!(got["memories"][0].get("contentTruncated").is_none());

        // 超过一次上限的 id 原样列出来；形状给错了直接报错，不悄悄退化成搜索。
        let six: Vec<String> = (0..6).map(|i| format!("m{i}")).collect();
        let over = text(
            memory
                .recall(
                    Caller::RemoteSubagent(executor.clone(), None),
                    &serde_json::json!({ "connection_id": "web", "ids": six }),
                )
                .await
                .unwrap(),
        );
        assert_eq!(over["notFetched"].as_array().unwrap().len(), 1);
        assert_eq!(over["missing"].as_array().unwrap().len(), 5);
        let bad = memory
            .recall(
                Caller::External(executor.clone(), None),
                &serde_json::json!({ "connection_id": "web", "ids": "m1" }),
            )
            .await
            .unwrap_err();
        assert!(bad.message.contains("ids 必须是字符串数组"));
    }

    #[tokio::test]
    async fn write_accepts_inject_but_never_hides_a_preference() {
        let (memory, executor, _dir) =
            harness(McpMemoryAccess::ReadWrite, McpMemoryAccess::ReadWrite).await;
        let pref = text(
            memory
                .write(
                    Caller::External(executor.clone(), None),
                    &serde_json::json!({
                        "action": "add", "connection_id": "web", "scope": "user",
                        "kind": "preference", "title": "规矩", "content": "先问我", "inject": "title"
                    }),
                )
                .await
                .unwrap(),
        );
        assert_eq!(
            pref["memory"]["inject"], "full",
            "偏好强制全文，返回的是实际存成的值"
        );
        let err = memory
            .write(
                Caller::External(executor.clone(), None),
                &serde_json::json!({
                    "action": "add", "connection_id": "web", "title": "t", "content": "c", "inject": "summary"
                }),
            )
            .await
            .unwrap_err();
        assert!(err.message.contains("inject 只能是"), "{}", err.message);
        // 全文档位的正文上限仍是 600。
        let too_long = "字".repeat(601);
        let err = memory
            .write(
                Caller::External(executor.clone(), None),
                &serde_json::json!({
                    "action": "add", "connection_id": "web", "kind": "fact",
                    "title": "t", "content": too_long
                }),
            )
            .await
            .unwrap_err();
        assert!(err.message.contains("inject=title"), "{}", err.message);
        // update 改档：仅标题 ↔ 全文。
        let entry = text(
            memory
                .write(
                    Caller::External(executor.clone(), None),
                    &serde_json::json!({
                        "action": "add", "connection_id": "web", "kind": "fact",
                        "title": "长步骤", "content": "细节很多", "inject": "title"
                    }),
                )
                .await
                .unwrap(),
        );
        assert_eq!(entry["memory"]["inject"], "title");
        let item = &entry["memory"];
        let updated = text(
            memory
                .write(
                    Caller::External(executor, None),
                    &serde_json::json!({
                        "action": "update", "connection_id": "web", "id": item["id"],
                        "expected_version": item["version"], "inject": "full"
                    }),
                )
                .await
                .unwrap(),
        );
        assert_eq!(updated["memory"]["inject"], "full");
    }

    #[test]
    fn failed_store_open_cannot_silently_write_to_a_temporary_memory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            DataSourceId::Memory.path(dir.path()),
            "not a sqlite database",
        )
        .unwrap();
        let memory = SharedMemory::open(dir.path());
        assert!(memory.open_error.is_some());
    }

    #[test]
    fn scopes_are_always_resolved_from_target_connection() {
        let context = ScopeContext {
            connection_id: Some("c".into()),
            connection_name: None,
            group: Some("g".into()),
        };
        assert_eq!(resolve_scope(Scope::User, &context), ScopeRef::user());
        assert_eq!(resolve_scope(Scope::Group, &context), ScopeRef::group("g"));
        assert_eq!(resolve_scope(Scope::Host, &context), ScopeRef::host("c"));
        assert!(memory_file_changed(
            Path::new("memory.db-wal"),
            Path::new("memory.db")
        ));
        assert!(!memory_file_changed(
            Path::new("settings.json"),
            Path::new("memory.db")
        ));
    }
}
