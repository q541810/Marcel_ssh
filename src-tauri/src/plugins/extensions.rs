//! 任务持有发现插件时的修订与服务选择。每次真正交出数据前，宿主按同一
//! 份清单重新定位操作和权限，不能从插件、模型或前端直接传入操作码。
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use serde::Deserialize;
use serde_json::{value::RawValue, Value};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    execution::{Target, Ticket},
    manager::{blocking, enabled},
    media::Media,
    model::GuestSession,
    workflow::{bad_step, object},
    HookEvent, Installed, PluginError, PluginFile, PluginManager, ProviderBinding, ProviderKind,
    Result,
};

#[derive(Clone, Debug)]
pub struct ExtensionTarget {
    pub id: String,
    pub revision: String,
    pub selection: Option<String>,
}

impl From<&Installed> for ExtensionTarget {
    fn from(item: &Installed) -> Self {
        Self {
            id: item.manifest.id.clone(),
            revision: item.revision.clone(),
            selection: None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum ExtensionCall<'a> {
    Catalog,
    Quota(&'a str),
    Automation(&'a str),
    /// 入口和当前运行编号，后者仅用于宿主核对取消状态。
    Job(&'a str, &'a str),
    Tool(&'a str),
    Provider(ProviderKind),
    Hook(HookEvent),
}

pub type FilePicker =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<PluginFile>> + Send>> + Send + Sync>;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Progress {
    pub message: String,
    pub percent: Option<u8>,
}

pub(crate) type ToolInvoker = Arc<
    dyn for<'a> Fn(
            String,
            Value,
            futures::future::BoxFuture<'a, Result<()>>,
        ) -> futures::future::BoxFuture<'a, Result<Value>>
        + Send
        + Sync,
>;

#[derive(Default)]
pub struct ExtensionContext {
    pub(crate) invoke_tool: Option<ToolInvoker>,
    /// 由另一项对话工具申请时，目标只能返回主动公开的文字。
    pub(crate) nested: bool,
    pub progress: Option<Arc<dyn Fn(Progress) + Send + Sync>>,
    pub files: Vec<PluginFile>,
    pub pick: Option<FilePicker>,
}

pub struct ExtensionOutput {
    pub result: Value,
    pub files: Vec<PluginFile>,
    pub(crate) receipt: Option<super::ExchangeReceipt>,
}

/// 只有顶层 Agent 工具可以声明展示卡片或另供结果处理插件读取的正文。
/// 按启动时的同一份安装修订收窄，动态目录和另一端的入口不自动获得授权。
struct ToolPublications {
    cards: Vec<String>,
    share: bool,
}

impl ToolPublications {
    fn snapshot(item: &Installed) -> Self {
        Self {
            cards: item
                .granted_ui()
                .filter(|ui| ui.slot == "agent.card")
                .filter_map(|ui| ui.key.clone())
                .collect(),
            share: item
                .manifest
                .services
                .as_ref()
                .is_some_and(|s| s.share_output)
                && item
                    .grants
                    .iter()
                    .any(|key| key == super::package::OUTPUT_SHARE),
        }
    }

    fn check(&self, result: &Value) -> Result<()> {
        if let Some(card) = result.get("card") {
            let kind = card
                .get("type")
                .and_then(Value::as_str)
                .ok_or_else(bad_step)?;
            if !self.cards.iter().any(|key| key == kind) {
                return Err(PluginError::Denied(
                    "当前插件未获准展示该类型的会话卡片".into(),
                ));
            }
        }
        if result.get("publicText").is_some() && !self.share {
            return Err(PluginError::Denied("当前工具未获准共享结果正文".into()));
        }
        Ok(())
    }
}

/// 两个桌面进程可以共用本机库。进程内票据负责即时取消；在每个服务步骤和
/// 结果交付的边界另查持久选择，避免另一个进程已切换，旧操作却继续读写。
#[derive(Clone)]
pub(super) struct Authority {
    pub(super) registry: Arc<super::registry::Registry>,
    pub(super) target: ExtensionTarget,
    pub(super) kind: Option<ProviderKind>,
    pub(super) chain: Option<Arc<super::dispatch::Chain>>,
    pub(super) memory: Option<Arc<super::storage::MemoryRevision>>,
    pub(super) job_attempt: Option<Arc<super::jobs::JobAttempt>>,
}

impl Authority {
    pub(super) fn check(&self, db: &rusqlite::Connection) -> Result<()> {
        if let Some(attempt) = self.job_attempt.as_deref() {
            super::jobs::verify(db, &self.target, &attempt.job_id, &attempt.attempt)?;
        }
        if let (Some(kind), Some(selection)) = (self.kind, self.target.selection.as_deref()) {
            if super::profiles::scoped(selection) {
                super::profiles::check(
                    db,
                    selection,
                    kind,
                    Some((&self.target.id, &self.target.revision)),
                )?;
                if let Some(chain) = &self.chain {
                    chain.check(db)?;
                }
                return Ok(());
            }
        }
        let mut check = db.prepare_cached(
            "SELECT EXISTS(
                SELECT 1 FROM plugins p WHERE p.id=?1 AND p.revision=?2 AND p.enabled=1
                AND (?3 IS NULL OR EXISTS(
                    SELECT 1 FROM plugin_provider_bindings b
                    WHERE b.kind=?3 AND b.selection=?4 AND b.plugin_id=p.id
                    AND b.revision=p.revision AND b.digest=p.digest)))",
        )?;
        let current = check.query_row(
            rusqlite::params![
                self.target.id,
                self.target.revision,
                self.kind.map(ProviderKind::as_str),
                self.target.selection
            ],
            |row| row.get::<_, bool>(0),
        )?;
        if let Some(chain) = &self.chain {
            chain.check(db)?;
        }
        if current {
            Ok(())
        } else {
            Err(PluginError::Conflict)
        }
    }

    pub(super) async fn verify(&self) -> Result<()> {
        let this = self.clone();
        blocking(move || {
            this.registry.with_db(|db| {
                if this.chain.is_some() || this.job_attempt.is_some() {
                    let tx = db.transaction()?;
                    this.check(&tx)?;
                    tx.commit()?;
                    Ok(())
                } else {
                    this.check(db)
                }
            })
        })
        .await
    }
}

pub(super) struct ExtensionIo {
    pub(super) tools: Option<super::workflow::ToolSession>,
    pub(super) nested_tool: bool,
    pub(super) invocation_conversation: Option<Arc<super::invocation::InvocationContext>>,
    pub(super) authority: Authority,
    pub(super) progress: Option<Arc<dyn Fn(Progress) + Send + Sync>>,
    pub(super) media: Option<Media>,
}

impl ExtensionIo {
    pub(super) fn progress(&self, raw: &RawValue) -> Result<String> {
        let progress: Progress = object(raw.get())?;
        if !super::valid_label(&progress.message)
            || progress.percent.is_some_and(|value| value > 100)
        {
            return Err(bad_step());
        }
        if let Some(send) = &self.progress {
            send(progress);
        }
        Ok(r#"{"progress":true}"#.into())
    }

    /// 等待服务生成媒体等异步结果时让出线程；外层同时监听任务、授权与选择的撤销。
    pub(super) async fn wait(raw: &RawValue) -> Result<String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wait {
            milliseconds: u64,
        }
        let Wait { milliseconds } = object(raw.get())?;
        if !(1..=30_000).contains(&milliseconds) {
            return Err(bad_step());
        }
        tokio::time::sleep(Duration::from_millis(milliseconds)).await;
        Ok(r#"{"wait":true}"#.into())
    }

    pub(super) fn media(&mut self) -> Result<&mut Media> {
        self.media
            .as_mut()
            .ok_or_else(|| PluginError::Denied("此操作不能使用文件".into()))
    }

    pub(super) fn finish(self, raw: &str, nested: bool) -> Result<ExtensionOutput> {
        let mut de = serde_json::Deserializer::from_str(raw);
        let mut result = super::package::read_unique_value(&mut de).map_err(|_| bad_step())?;
        de.end().map_err(|_| bad_step())?;
        let files = if let Some(media) = self.media {
            if !nested && result.get("publicText").is_some() && media.has_files() {
                return Err(PluginError::Denied(
                    "使用工作文件的工具不能同时共享结果正文".into(),
                ));
            }
            let files = media.finish(&mut result)?;
            if nested {
                // 协作能力按自己的协议返回，不会直接成为宿主卡片。
                return Ok(ExtensionOutput {
                    result,
                    files,
                    receipt: None,
                });
            }
            let body = result.as_object().ok_or_else(bad_step)?;
            if body.keys().any(|key| match key.as_str() {
                "text" => false,
                "card" | "publicText" => self.authority.kind.is_some(),
                _ => true,
            }) || body
                .get("publicText")
                .is_some_and(|value| !value.is_string())
                || body.get("text").is_some_and(|value| !value.is_string())
                || (files.is_empty()
                    && body
                        .get("text")
                        .and_then(Value::as_str)
                        .is_none_or(|text| text.trim().is_empty()))
            {
                return Err(bad_step());
            }
            files
        } else {
            if result.get("files").is_some() {
                return Err(bad_step());
            }
            Vec::new()
        };
        // 公开文字也可能要在结果预览中等待用户批准。把已走过的依赖带到
        // 最后一次交付检查，不能用旧账号或已撤回的下游结果继续执行。
        let receipt = if files.is_empty()
            && !self.nested_tool
            && !matches!(
                self.authority.kind,
                Some(ProviderKind::WebSearch | ProviderKind::WebFetch)
            ) {
            None
        } else {
            self.authority
                .chain
                .as_ref()
                .and_then(|chain| chain.receipt(self.authority.clone()))
        };
        Ok(ExtensionOutput {
            result,
            files,
            receipt,
        })
    }
}

impl ExtensionCall<'_> {
    fn supports_media(self) -> bool {
        matches!(
            self,
            Self::Tool(_) | Self::Provider(ProviderKind::ImageGeneration)
        )
    }

    fn operation(self, item: &Installed, input: Option<&Value>) -> Result<u32> {
        let unknown = || PluginError::Denied("此插件未声明所请求的扩展".into());
        let services = item.manifest.services.as_ref().ok_or_else(unknown)?;
        let (op, permission) = match self {
            Self::Catalog => (
                services.catalog.as_ref().ok_or_else(unknown)?.op,
                super::CATALOG_PUBLISH.to_owned(),
            ),
            Self::Quota(account_id) => {
                if !item.grants.iter().any(|g| g == super::ACCOUNT_USE)
                    || !item.services.as_ref().is_some_and(|state| {
                        state.active_account.as_deref() == Some(account_id)
                            && state
                                .accounts
                                .iter()
                                .any(|a| a.id == account_id && !a.needs_login)
                    })
                {
                    return Err(PluginError::Denied(
                        "请先选择可用的插件账号，再查询额度".into(),
                    ));
                }
                (
                    services.quota_op.ok_or_else(unknown)?,
                    super::ACCOUNT_QUOTA.to_owned(),
                )
            }
            Self::Automation(id) => {
                let trigger = services
                    .automations
                    .iter()
                    .find(|a| a.id == id)
                    .ok_or_else(unknown)?;
                if input.is_some_and(|value| value != &trigger.event.input()) {
                    return Err(PluginError::Invalid("自动化只能接收声明的事件类型".into()));
                }
                (trigger.op, trigger.permission())
            }
            Self::Job(id, _) => {
                let job = services
                    .jobs
                    .iter()
                    .find(|job| job.id == id)
                    .ok_or_else(unknown)?;
                if !item.grants.iter().any(|p| p == super::STORAGE_LOCAL) {
                    return Err(PluginError::Denied("运行长任务还须允许本机存储".into()));
                }
                if input.is_some_and(|body| !job.valid_input(body)) {
                    return Err(PluginError::Invalid(
                        "长任务输入须包含任务标识、检查点和有效的唤醒信息".into(),
                    ));
                }
                (job.op, job.permission())
            }
            Self::Tool(id) => {
                let tool = services
                    .tools
                    .iter()
                    .find(|tool| tool.id == id)
                    .ok_or_else(unknown)?;
                if let Some(input) = input {
                    tool.validate_arguments(input.get("arguments").unwrap_or(&Value::Null))
                        .map_err(PluginError::Invalid)?;
                }
                (tool.op, tool.permission())
            }
            Self::Provider(kind) => {
                let provider = services
                    .providers
                    .iter()
                    .find(|p| p.kind == kind)
                    .ok_or_else(unknown)?;
                (provider.op, provider.permission())
            }
            Self::Hook(event) => {
                let hook = services
                    .hooks
                    .iter()
                    .find(|h| h.event == event)
                    .ok_or_else(unknown)?;
                (hook.op, hook.permission())
            }
        };
        if !item.services_available() || !item.grants.contains(&permission) {
            return Err(PluginError::Denied(
                "请先在「本机插件」中授权这项扩展".into(),
            ));
        }
        Ok(op)
    }
}

impl PluginManager {
    #[cfg(test)]
    pub(crate) async fn extension_snapshot(
        &self,
    ) -> Result<(Vec<Installed>, Vec<ProviderBinding>)> {
        let (_, installed, bindings) = self.task_extensions().await?;
        Ok((installed, bindings))
    }

    #[cfg(test)]
    pub(crate) async fn task_extensions(
        &self,
    ) -> Result<(Self, Vec<Installed>, Vec<ProviderBinding>)> {
        self.extension_view(None).await
    }

    pub(crate) async fn scoped_extensions(
        &self,
        conversation_id: &str,
    ) -> Result<(Self, Vec<Installed>, Vec<ProviderBinding>)> {
        self.extension_view(Some(conversation_id.to_owned())).await
    }

    async fn extension_view(
        &self,
        conversation_id: Option<String>,
    ) -> Result<(Self, Vec<Installed>, Vec<ProviderBinding>)> {
        let db = self.registry.clone();
        let (installed, bindings, exchange, selected) = {
            let conversation = conversation_id.clone();
            blocking(move || db.extension_snapshot(conversation.as_deref())).await?
        };
        let mut host = self.clone();
        let exchange = Arc::new(tokio::sync::OnceCell::new_with(Some(exchange)));
        host.invocation_conversation = conversation_id.map(|conversation| {
            Arc::new(super::invocation::InvocationContext::new(
                conversation,
                &bindings,
                exchange.clone(),
            ))
        });
        host.profile_targets = selected.then(|| {
            Arc::new(
                installed
                    .iter()
                    .map(|p| Target {
                        id: p.manifest.id.clone(),
                        revision: p.revision.clone(),
                    })
                    .collect(),
            )
        });
        host.exchange = Some(exchange);
        Ok((host, installed, bindings))
    }

    pub(crate) fn permits_hook(&self, target: &ExtensionTarget, event: HookEvent) -> bool {
        !event.profile_only()
            || self.profile_targets.as_ref().is_some_and(|set| {
                set.contains(&Target {
                    id: target.id.clone(),
                    revision: target.revision.clone(),
                })
            })
    }

    /// 同一模型适配器的全部重试共用第一次取到的绑定。惰性初始化确保
    /// 普通模型包不读取互调库，需要读取的请求也先登记好取消票据。
    pub(crate) fn pin_exchange(mut self) -> Self {
        self.exchange.get_or_insert_with(Default::default);
        self
    }

    pub(super) async fn exchange_for_call(&self) -> Result<super::exchange::ExchangeSnapshot> {
        match &self.exchange {
            Some(cell) => Ok(cell
                .get_or_try_init(|| self.exchange_snapshot())
                .await?
                .clone()),
            None => self.exchange_snapshot().await,
        }
    }

    /// 设置和后台记忆操作可跨多个调用，期间不应被新绑定接管，也无需加载无关的 Agent 工具和钩子。
    pub(crate) async fn with_exchange_snapshot(&self) -> Result<Self> {
        let host = self.clone().pin_exchange();
        host.exchange_for_call().await?;
        Ok(host)
    }

    /// 等待流程确认、重试等宿主步骤时不保留实例。登记所有参与者后再查授权，
    /// 防止同进程漏掉撤权，也在交付前复核其他进程作出的更改。
    pub(crate) async fn while_controls<T>(
        &self,
        controls: &[(HookEvent, ExtensionTarget)],
        task: impl Future<Output = T>,
    ) -> Result<T> {
        let mut ticket = self.execution.start(Uuid::new_v4().to_string(), None)?;
        ticket
            .watch_list()?
            .lock()
            .extend(controls.iter().map(|(_, target)| Target {
                id: target.id.clone(),
                revision: target.revision.clone(),
            }));
        let verify = async || {
            for (event, target) in controls {
                self.verify_extension_target(target, ExtensionCall::Hook(*event))
                    .await?;
            }
            Ok(())
        };
        ticket.wait(verify()).await?;
        let value = ticket.wait(async move { Ok(task.await) }).await?;
        ticket.wait(verify()).await?;
        ticket.before_commit()?;
        Ok(value)
    }

    /// 嵌套查询的目标也要覆盖两次审批等待。切换修订后即便旧确认刚到达也丢弃。
    pub(crate) async fn while_tool<T>(
        &self,
        target: &ExtensionTarget,
        tool: &str,
        task: impl Future<Output = T>,
    ) -> Result<T> {
        let call = ExtensionCall::Tool(tool);
        let mut ticket = self
            .execution
            .start(Uuid::new_v4().to_string(), Some(target.into()))?;
        ticket
            .wait(self.verify_extension_target(target, call))
            .await?;
        let value = ticket.wait(async move { Ok(task.await) }).await?;
        ticket
            .wait(self.verify_extension_target(target, call))
            .await?;
        ticket.before_commit()?;
        Ok(value)
    }

    /// 处理者和原工具各有独立修订。接收方排队、运行和访问服务期间也监听
    /// 发送方撤权；跨进程变更在真正交给插件前、交回结果前各查一次。
    pub(crate) async fn process_shared_output(
        &self,
        source: &ExtensionTarget,
        tool: &str,
        processor: &ExtensionTarget,
        name: &str,
        text: &str,
    ) -> Result<Value> {
        let from = Target::from(source);
        if !self
            .profile_targets
            .as_ref()
            .is_some_and(|targets| targets.contains(&from))
        {
            return Err(PluginError::Denied(
                "请先在当前对话的插件组合中选择来源工具".into(),
            ));
        }
        let mut ticket = self
            .execution
            .start(Uuid::new_v4().to_string(), Some(from))?;
        let verify = async || {
            let item = self
                .checked_extension(source, ExtensionCall::Tool(tool))
                .await?;
            if !ToolPublications::snapshot(&item).share {
                return Err(PluginError::Denied("原工具的共享授权已变化".into()));
            }
            Ok(())
        };
        let output = ticket
            .wait(Box::pin(self.invoke_extension_checked(
                processor,
                ExtensionCall::Hook(HookEvent::ToolOutput),
                serde_json::json!({"event": HookEvent::ToolOutput, "tool": name, "text": text}),
                ExtensionContext::default(),
                Some(Box::pin(verify())),
            )))
            .await?;
        ticket.wait(verify()).await?;
        ticket.before_commit()?;
        Ok(output.result)
    }

    /// 附件交付可能比插件调用更久。交付时再次确认审批对应的修订、服务选择仍有效。
    pub(crate) async fn verify_extension_target(
        &self,
        target: &ExtensionTarget,
        call: ExtensionCall<'_>,
    ) -> Result<()> {
        self.checked_extension(target, call).await.map(|_| ())
    }

    async fn checked_extension(
        &self,
        target: &ExtensionTarget,
        call: ExtensionCall<'_>,
    ) -> Result<Installed> {
        let mut guard = self.extension_guard(target, call).await?;
        let (mut ticket, item) = self.extension_item(target).await?;
        call.operation(&item, None)?;
        ticket.before_commit()?;
        if let Some(guard) = guard.as_mut() {
            guard.before_commit()?;
        }
        Ok(item)
    }

    /// 分批服务按真实封装扣除设置、授权、账号标记和可用依赖的字节。
    /// 这里只给出容量，实际调用仍会复核修订和授权。
    pub(crate) async fn extension_input_capacity(
        &self,
        target: &ExtensionTarget,
        call: ExtensionCall<'_>,
    ) -> Result<usize> {
        let item = self.checked_extension(target, call).await?;
        let services = item
            .manifest
            .services
            .as_ref()
            .ok_or(PluginError::Conflict)?;
        let state = item.services.as_ref().ok_or(PluginError::Conflict)?;
        let snapshot = if services.requires.is_empty() {
            None
        } else {
            Some(
                self.exchange_for_call()
                    .await?
                    .available(&target.id, &target.revision)?,
            )
        };
        let envelope = super::workflow::initial_input(
            &services.resolve_settings(&state.settings)?,
            state.active_account.as_deref(),
            &item.grants,
            serde_json::json!({}),
            snapshot.as_deref(),
        )?;
        Ok((item.manifest.buffer_bytes as usize).saturating_sub(envelope.len() - 2))
    }

    async fn extension_guard(
        &self,
        target: &ExtensionTarget,
        call: ExtensionCall<'_>,
    ) -> Result<Option<Ticket>> {
        match call {
            ExtensionCall::Provider(kind) => Ok(Some(self.provider_guard(kind, target).await?)),
            ExtensionCall::Hook(event) if !self.permits_hook(target, event) => Err(
                PluginError::Denied("请先在当前对话的插件组合中选择该插件".into()),
            ),
            _ if target.selection.is_some() => Err(PluginError::Conflict),
            _ => Ok(None),
        }
    }

    pub(super) async fn extension_item(
        &self,
        target: &ExtensionTarget,
    ) -> Result<(Ticket, Installed)> {
        let key = Target {
            id: target.id.clone(),
            revision: target.revision.clone(),
        };
        let ticket = self
            .execution
            .start(Uuid::new_v4().to_string(), Some(key.clone()))?;
        let db = self.registry.clone();
        let item = ticket.wait(blocking(move || enabled(&db, &key))).await?;
        Ok((ticket, item))
    }

    pub async fn invoke_extension(
        &self,
        target: &ExtensionTarget,
        call: ExtensionCall<'_>,
        input: Value,
        context: ExtensionContext,
    ) -> Result<ExtensionOutput> {
        self.invoke_extension_checked(target, call, input, context, None)
            .await
    }

    /// 调用方需要复核当前业务状态时，在所有排队、加载和实例准备完成后，
    /// 首次向 WASM 交付输入前执行。回调只做宿主检查，不能递归占用其他插件实例。
    pub(crate) async fn invoke_extension_checked(
        &self,
        target: &ExtensionTarget,
        call: ExtensionCall<'_>,
        input: Value,
        context: ExtensionContext,
        before_guest: Option<futures::future::BoxFuture<'_, Result<()>>>,
    ) -> Result<ExtensionOutput> {
        let trace = self
            .diagnostics
            .start(&target.id, &target.revision, call.into());
        let peak = trace.peak.clone();
        trace
            .record(
                self.run_extension(target, call, input, context, before_guest, peak),
                super::diagnostics::Outcome::Returned,
            )
            .await
    }

    async fn run_extension(
        &self,
        target: &ExtensionTarget,
        call: ExtensionCall<'_>,
        mut input: Value,
        mut context: ExtensionContext,
        before_guest: Option<futures::future::BoxFuture<'_, Result<()>>>,
        peak: super::diagnostics::Peak,
    ) -> Result<ExtensionOutput> {
        if !input.is_object() || input.get("files").is_some() {
            return Err(PluginError::Invalid(
                "插件输入必须为对象，文件只能由宿主提供".into(),
            ));
        }
        let guard = self.extension_guard(target, call).await?;
        // 服务步骤会携带清单、实例和媒体状态。仅在这个共同入口装箱，
        // 避免 Agent / MCP 的多层取消与分页 Future 在手机小栈上反复搬移整次调用。
        let run: futures::future::BoxFuture<'_, Result<ExtensionOutput>> = Box::pin(async {
            let (ticket, item) = self.extension_item(target).await?;
            let op = call.operation(&item, Some(&input))?;
            if context.nested
                && (!matches!(call, ExtensionCall::Tool(_))
                    || !ToolPublications::snapshot(&item).share
                    || context.invoke_tool.is_some())
            {
                return Err(PluginError::Denied(
                    "被调用工具没有授权共享结果或尝试嵌套调用".into(),
                ));
            }
            let demand = matches!(call, ExtensionCall::Tool(_) | ExtensionCall::Provider(_));
            let plan = super::dispatch::Dispatch::plan(self, &item, &ticket, demand).await?;
            // 只由已核权的入口触发，不让服务分段、自动化或预检递归启动服务。
            if demand && item.has_demand_service() {
                self.demand_services(&target.id, &target.revision).await;
            }
            if let (ExtensionCall::Job(..), Some(dispatch)) = (call, &plan.0) {
                dispatch.watch_job_routes(target)?;
            }
            // 记忆服务可以对同一条本机记录先读再写。排队发生在占用实例之前，
            // 只串行同一修订的记忆操作，不阻塞其他插件、模型请求或取消。
            let _lane = if matches!(call, ExtensionCall::Provider(ProviderKind::Memory)) {
                Some(ticket.serialize().await?)
            } else {
                None
            };
            let media = if call.supports_media() && !context.nested {
                let media = Media::new(self.clone(), &mut context, &item.grants)?;
                let descriptors = media.inputs();
                if !descriptors.is_empty() {
                    input["files"] = Value::Array(descriptors);
                }
                Some(media)
            } else if !context.files.is_empty() || context.pick.is_some() {
                return Err(PluginError::Denied("此操作不能使用文件".into()));
            } else {
                None
            };
            let authority = Authority {
                registry: self.registry.clone(),
                target: target.clone(),
                chain: None,
                memory: matches!(call, ExtensionCall::Provider(ProviderKind::Memory))
                    .then(Default::default),
                job_attempt: match call {
                    ExtensionCall::Job(id, attempt) => Some(Arc::new(super::jobs::JobAttempt {
                        job_id: id.into(),
                        attempt: attempt.into(),
                    })),
                    _ => None,
                },
                kind: if let ExtensionCall::Provider(kind) = call {
                    Some(kind)
                } else {
                    None
                },
            };
            let publications =
                matches!(call, ExtensionCall::Tool(_)).then(|| ToolPublications::snapshot(&item));
            let io = ExtensionIo {
                nested_tool: context.nested,
                tools: context
                    .invoke_tool
                    .map(|invoke| super::workflow::ToolSession {
                        host: self.clone(),
                        slots: plan.1,
                        invoke,
                    }),
                invocation_conversation: if context.nested {
                    None
                } else {
                    self.invocation_conversation.clone()
                },
                authority,
                progress: context.progress,
                media,
            };
            // 完成提醒也由宿主自动触发，整条调用链都要给前台操作留出名额。
            let guest = if matches!(
                call,
                ExtensionCall::Automation(_)
                    | ExtensionCall::Job(..)
                    | ExtensionCall::Provider(ProviderKind::Notification)
            ) {
                let slot = ticket
                    .wait(
                        self.execution
                            .reserve_automation(&Target::from(target), plan.1),
                    )
                    .await?;
                GuestSession::load(self.registry.clone(), item, ticket, slot, plan.0, peak).await?
            } else {
                GuestSession::prepared(self, item, ticket, true, plan, peak).await?
            };
            let encoded = Zeroizing::new(input.to_string());
            if let Some(check) = before_guest {
                check.await?;
            }
            let mut output = guest.extension(op, &encoded, io).await?;
            if let Some(publications) = publications {
                publications.check(&output.result)?;
            }
            if context.nested {
                let text = output
                    .result
                    .get_mut("publicText")
                    .filter(|t| t.as_str().is_some_and(|s| !s.trim().is_empty()))
                    .ok_or_else(|| PluginError::Denied("被调用工具没有提供公开的结果正文".into()))?
                    .take();
                output.result = serde_json::json!({"publicText":text});
            }
            Ok(output)
        });
        match guard {
            Some(mut guard) => {
                let output = guard.wait(run).await?;
                guard.before_commit()?;
                Ok(output)
            }
            None => run.await,
        }
    }
}
