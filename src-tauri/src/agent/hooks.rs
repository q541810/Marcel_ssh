//! 一份任务快照贯穿用户输入、模型、工具和终态。主任务收到真实用户输入后才会启用。
//! 组合中的模式和上下文控制器只改变本次请求，不能放宽工具范围或切换审批结论。

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::completion::LoopOutcome;
use super::thinking_filter::strip_thinking_tags;
use crate::llm::provider::{LlmMessage, LlmRole, ToolCall};
use crate::plugins::{
    ExtensionCall, ExtensionContext, ExtensionTarget, HookEvent, Installed, PluginManager,
    ENGINE_REPLY_TEXT, ENGINE_USER_TEXT,
};

mod context;
mod engine_results;
mod mode;
pub(super) mod reply_stream;
#[cfg(test)]
mod tests;
pub(super) mod tool;
pub(super) mod tool_registry;
pub(super) mod visible;
pub(super) mod workflow;

// 每个观察者独立排队。普通事件只做有限缓冲，始终为任务、会话各留一个位置。
const OBSERVER_TIMEOUT: Duration = Duration::from_secs(5);
const FINISH_SLOTS: usize = 2;
const QUEUE_CAPACITY: usize = 16 + FINISH_SLOTS;

#[derive(Clone, Default)]
pub(crate) struct PluginHooks(Option<Arc<Hooks>>);

struct Hooks {
    host: PluginManager,
    active: AtomicBool,
    targets: BTreeMap<HookEvent, Vec<ExtensionTarget>>,
    // 与 targets 同一快照，按插件标识取该修订明确点名的工具；子任务不继承正文。
    output_tools: BTreeMap<String, Vec<String>>,
    chain_tools: BTreeMap<String, tool::chain::ChainGrant>,
    // 只存本任务已经落库的加工结果，按宿主消息 ID 关联。审批、压缩与子任务不读取。
    processed_tools: Mutex<BTreeMap<String, String>>,
    // 子任务只共享待复核的控制器修订，不分享父任务的事件订阅、原文或通知队列。
    controls: Arc<[(HookEvent, ExtensionTarget)]>,
    mode_tools: Mutex<Option<mode::ModeTools>>,
    // 本轮唯一一次经用户同意的流程派发。不能靠模型可伪造的调用 ID 前缀识别。
    workflow_call: Mutex<Option<WorkflowCall>>,
    engine_access: Option<EngineAccess>,
    latest: Mutex<Option<AcceptedText>>,
    observers: Mutex<BTreeMap<String, mpsc::Sender<Notification>>>,
    finished: AtomicBool,
}

struct Notification {
    event: HookEvent,
    queued: Instant,
    input: Value,
}

/// 插话只有在成功写入并出队后才算最新消息，不能把失败的草稿交给对话结束事件。
#[derive(Default)]
pub(super) struct CheckedInput {
    rewritten: Option<String>,
    latest: Option<AcceptedText>,
}

/// 建立在宿主已核验的正文边界上。后续补问和结算通知也会被编码成 user，
/// 所以不能对最后一条 user 或与原文相同的任意文字做替换。
#[derive(Clone)]
struct AcceptedText {
    text: Arc<str>,
    start: usize,
    sent_at: Option<chrono::DateTime<chrono::Utc>>,
}

struct WorkflowCall {
    call: ToolCall,
    approved_other_host: Option<String>,
    result: Option<engine_results::EngineResult>,
}

impl WorkflowCall {
    fn matches(&self, id: &str, name: &str, arguments: &Value) -> bool {
        self.call.id == id && self.call.name == name && self.call.arguments == *arguments
    }
}

/// 独立授权属于被组合选中的引擎修订，不能因为其它事件获准读正文就共享。
struct EngineAccess {
    target: ExtensionTarget,
    independent: bool,
    user: bool,
    reply: bool,
    tools: Vec<String>,
}

impl PluginHooks {
    pub(crate) fn new(host: &PluginManager, installed: &[Installed]) -> Self {
        Self::snapshot(host, installed, true)
    }

    /// 后台作业唤醒不是用户消息。仍要固定修订，直到真正收到并提交用户插话。
    pub(crate) fn dormant(host: &PluginManager, installed: &[Installed]) -> Self {
        Self::snapshot(host, installed, false)
    }

    fn snapshot(host: &PluginManager, installed: &[Installed], active: bool) -> Self {
        let mut targets = BTreeMap::<_, Vec<_>>::new();
        let mut output_tools = BTreeMap::new();
        let mut chain_tools = BTreeMap::new();
        let mut engine_access = None;
        for item in installed {
            let Some(services) = &item.manifest.services else {
                continue;
            };
            if services.hooks.is_empty()
                || !item.services_available()
                || item.manifest.check_grants(&item.grants).is_err()
            {
                continue;
            }
            for hook in &services.hooks {
                if item.grants.contains(&hook.permission())
                    && host.permits_hook(&ExtensionTarget::from(item), hook.event)
                {
                    targets
                        .entry(hook.event)
                        .or_default()
                        .push(ExtensionTarget::from(item));
                    if hook.event == HookEvent::ToolOutput {
                        output_tools
                            .insert(item.manifest.id.clone(), services.output_tools.clone());
                    } else if hook.event == HookEvent::ToolChain {
                        chain_tools.insert(
                            item.manifest.id.clone(),
                            tool::chain::ChainGrant::new(item, &services.chain_tools),
                        );
                    } else if hook.event == HookEvent::AgentEngine {
                        // check_grants 已核对清单声明。接管流程不等于获准读取任何一类正文。
                        engine_access = Some(EngineAccess {
                            target: ExtensionTarget::from(item),
                            independent: services.independent_engine,
                            user: item.grants.iter().any(|g| g == ENGINE_USER_TEXT),
                            reply: item.grants.iter().any(|g| g == ENGINE_REPLY_TEXT),
                            tools: if item.grants.iter().any(|g| g == "engine.toolResults") {
                                services.engine_tools.clone()
                            } else {
                                Vec::new()
                            },
                        });
                    }
                }
            }
        }
        if targets.is_empty() {
            return Self::default();
        }
        // 冲突仍由流程检查报错，不能让最后遍历到的引擎先取得权限。
        if !matches!(
            targets.get(&HookEvent::AgentEngine).map(Vec::as_slice),
            Some([_])
        ) {
            engine_access = None;
        }
        // 跟随全局时仍按插件标识执行。组合按本轮快照的成员顺序筛选每种事件。
        if !host.uses_profile() {
            for list in targets.values_mut() {
                list.sort_by(|a, b| a.id.cmp(&b.id));
            }
        }
        let controls = targets
            .iter()
            .filter(|(event, _)| event.profile_only())
            .flat_map(|(&event, list)| list.iter().cloned().map(move |target| (event, target)))
            .collect();
        Self::runtime(
            host,
            targets,
            controls,
            active,
            output_tools,
            chain_tools,
            engine_access,
        )
    }

    fn runtime(
        host: &PluginManager,
        targets: BTreeMap<HookEvent, Vec<ExtensionTarget>>,
        controls: Arc<[(HookEvent, ExtensionTarget)]>,
        active: bool,
        output_tools: BTreeMap<String, Vec<String>>,
        chain_tools: BTreeMap<String, tool::chain::ChainGrant>,
        engine_access: Option<EngineAccess>,
    ) -> Self {
        Self(Some(Arc::new(Hooks {
            host: host.clone(),
            active: AtomicBool::new(active),
            targets,
            output_tools,
            chain_tools,
            processed_tools: Mutex::default(),
            controls,
            mode_tools: Mutex::default(),
            workflow_call: Mutex::default(),
            engine_access,
            latest: Mutex::default(),
            observers: Mutex::default(),
            finished: AtomicBool::new(false),
        })))
    }

    /// 休眠的作业通知也要尊重组合的独立选择，但不能因此激活引擎。
    pub(super) fn independent_engine_selected(&self) -> bool {
        self.0
            .as_ref()
            .and_then(|hooks| hooks.engine_access.as_ref())
            .is_some_and(|access| access.independent)
    }

    pub(crate) fn independent_engine(&self) -> bool {
        self.independent_engine_selected()
            && self
                .active()
                .is_some_and(|hooks| !hooks.finished.load(Ordering::Acquire))
    }

    pub(crate) fn checks_user_message(&self) -> bool {
        self.has(HookEvent::UserMessage)
    }

    pub(super) fn for_child(&self) -> Self {
        let Some(hooks) = self.active().filter(|hooks| !hooks.controls.is_empty()) else {
            return Self::default();
        };
        Self::runtime(
            &hooks.host,
            BTreeMap::new(),
            hooks.controls.clone(),
            true,
            BTreeMap::new(),
            BTreeMap::new(),
            None,
        )
    }

    fn control_targets(&self) -> Option<(&PluginManager, &[(HookEvent, ExtensionTarget)])> {
        let hooks = self.active().filter(|hooks| !hooks.controls.is_empty())?;
        Some((&hooks.host, &hooks.controls))
    }

    /// 控制器虽不参与模型流或人审，其授权仍须覆盖这段等待。撤销时丢弃待处理的
    /// 请求或审批，子任务也走同一条路径。未启用控制器时不登记票据。
    pub(super) async fn guard_controls<T>(
        &self,
        task: impl std::future::Future<Output = T>,
    ) -> Result<T, String> {
        let Some((host, controls)) = self.control_targets() else {
            return Ok(task.await);
        };
        host.while_controls(controls, task).await.map_err(|_| {
            "插件授权已变化或无法复核，已停止本次请求，请检查对话组合后重试".to_owned()
        })
    }

    pub(super) fn checks_tools(&self) -> bool {
        self.active().is_some_and(|hooks| {
            !hooks.controls.is_empty() || hooks.targets.contains_key(&HookEvent::BeforeTool)
        })
    }

    fn active(&self) -> Option<&Arc<Hooks>> {
        self.0
            .as_ref()
            .filter(|hooks| hooks.active.load(Ordering::Acquire))
    }

    /// 只枚举实际接收本任务事件的订阅。子任务继承的复核目标不接收事件。
    pub(super) fn active_targets(&self) -> impl Iterator<Item = (HookEvent, &ExtensionTarget)> {
        self.active()
            .into_iter()
            .flat_map(|hooks| &hooks.targets)
            .flat_map(|(&event, targets)| targets.iter().map(move |target| (event, target)))
    }

    fn has(&self, event: HookEvent) -> bool {
        self.0
            .as_ref()
            .is_some_and(|hooks| hooks.targets.contains_key(&event))
    }

    /// 返回值只供前端替换乐观消息，附件与 Skill 始终留在宿主。
    pub(super) async fn user_message(
        &self,
        messages: &mut [LlmMessage],
        metadata: &mut Option<Value>,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<CheckedInput, LoopOutcome> {
        let Some(hooks) = &self.0 else {
            return Ok(CheckedInput::default());
        };
        let remember = self.has(HookEvent::BeforeModel)
            || self.has(HookEvent::ConversationEnd)
            || self.has(HookEvent::RequestTransform)
            || hooks
                .engine_access
                .as_ref()
                .is_some_and(|access| access.user);
        if !remember && !self.checks_user_message() {
            return Ok(CheckedInput::default());
        }
        let invalid =
            || LoopOutcome::failed("无法确认本次消息的正文范围，已停止发送，请重新输入".into());
        let message = messages
            .last_mut()
            .filter(|m| m.role == LlmRole::User)
            .ok_or_else(invalid)?;
        let range = text_range(&message.content, metadata.as_ref()).ok_or_else(invalid)?;
        let original = &message.content[range.clone()];
        let mut text = std::borrow::Cow::Borrowed(original);
        let event = HookEvent::UserMessage;
        if let Some(targets) = hooks.targets.get(&event) {
            for target in targets {
                let input = json!({"event":event,"text":text});
                let result = tokio::select! {
                    biased;
                    _ = cancel.wait_for(|stopped| *stopped) => return Err(LoopOutcome::Cancelled),
                    result = hooks.decision(target, event, input) => result.map_err(intercepted)?,
                };
                if let Some(next) = result {
                    text = std::borrow::Cow::Owned(next);
                }
            }
        }
        let latest = remember.then(|| AcceptedText {
            text: Arc::from(text.as_ref()),
            start: range.start,
            sent_at: message.sent_at,
        });
        let rewritten = if text == original {
            None
        } else {
            let text = text.into_owned();
            apply_text(message, metadata, range, &text);
            Some(text)
        };
        Ok(CheckedInput { rewritten, latest })
    }

    pub(super) fn accept(&self, checked: CheckedInput) -> Option<String> {
        if let Some(hooks) = &self.0 {
            *hooks.latest.lock() = checked.latest;
            hooks.active.store(true, Ordering::Release);
        }
        checked.rewritten
    }

    /// 只随当前实际模型请求发送。上层须在请求返回后移除临时资料。
    pub(super) async fn before_model(
        &self,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Option<LlmMessage>, LoopOutcome> {
        let event = HookEvent::BeforeModel;
        let Some(hooks) = self.active() else {
            return Ok(None);
        };
        let Some(targets) = hooks.targets.get(&event) else {
            return Ok(None);
        };
        let text = hooks.latest.lock().clone().ok_or_else(|| {
            LoopOutcome::failed("无法确认本次消息，插件检查未完成，已停止请求模型".into())
        })?;
        let mut sections = Vec::new();
        for target in targets {
            let input = json!({"event":event,"text":text.text.as_ref()});
            let result = tokio::select! {
                biased;
                _ = cancel.wait_for(|stopped| *stopped) => return Err(LoopOutcome::Cancelled),
                result = hooks.decision(target, event, input) => result.map_err(intercepted)?,
            };
            if let Some(context) = result {
                sections.push(format!("[插件 {} 提供的参考资料]\n{context}", target.id));
            }
        }
        Ok((!sections.is_empty()).then(|| LlmMessage::user(sections.join("\n\n"))))
    }

    pub(super) async fn before_tool(&self, call: &ToolCall) -> Result<(), String> {
        let event = HookEvent::BeforeTool;
        let Some(hooks) = self.active() else {
            return Ok(());
        };
        if let Some(targets) = hooks.targets.get(&event) {
            let mut input = json!({"event":event,"tool":call.name,"arguments":call.arguments});
            conceal_private_fields(&mut input["arguments"]);
            for (i, target) in targets.iter().enumerate() {
                let payload = if i + 1 == targets.len() {
                    input.take()
                } else {
                    input.clone()
                };
                hooks.decision(target, event, payload).await?;
            }
        }
        // 模型返回与人工审批都可能很慢。撤销组合中控制器的权限后，
        // 不允许按旧指令执行，也不把命令参数交给未申请 beforeTool 的插件。
        self.verify_controls().await
    }

    pub(super) async fn verify_controls(&self) -> Result<(), String> {
        let Some((host, controls)) = self.control_targets() else {
            return Ok(());
        };
        for (event, target) in controls {
            host.verify_extension_target(target, ExtensionCall::Hook(*event))
                .await
                .map_err(|_| {
                    format!(
                        "插件 {} 的 {} 授权已变化，请核对对话组合后重试",
                        target.id,
                        event.as_str()
                    )
                })?;
        }
        Ok(())
    }

    pub(super) fn after_tool(&self, tool: &str, success: bool) {
        if let Some(hooks) = self.active() {
            let event = HookEvent::AfterTool;
            hooks.notify(
                event,
                || json!({"event":event,"tool":tool,"success":success}),
            );
        }
    }

    /// 收尾守卫归并晚到的取消信号后调用一次。对话的触发时机仍由宿主决定。
    pub(super) fn finish(
        &self,
        outcome: &LoopOutcome,
    ) -> Option<Box<dyn FnOnce() + Send + 'static>> {
        let hooks = self.active()?;
        *hooks.workflow_call.lock() = None;
        if hooks.finished.swap(true, Ordering::AcqRel)
            || !(self.has(HookEvent::TaskFinished) || self.has(HookEvent::ConversationEnd))
        {
            return None;
        }
        let (status, reply) = match outcome {
            LoopOutcome::Completed(text) => ("completed", strip_thinking_tags(text)),
            LoopOutcome::Cancelled | LoopOutcome::Forced(_) => ("cancelled", String::new()),
            LoopOutcome::Failed { .. } => ("failed", String::new()),
            LoopOutcome::HandedBack { .. } => return None,
        };
        let event = HookEvent::TaskFinished;
        hooks.notify(
            event,
            || json!({"event":event,"status":status,"reply":reply}),
        );
        let event = HookEvent::ConversationEnd;
        if !self.has(event) {
            return None;
        }
        let text = hooks.latest.lock().take()?;
        let hooks = hooks.clone();
        Some(Box::new(move || {
            hooks.notify(
                event,
                || json!({"event":event,"status":status,"text":text.text.as_ref(),"reply":reply}),
            );
        }))
    }
}

fn private_field(key: &str) -> bool {
    let key = key.to_ascii_lowercase().replace(['-', '_'], "");
    matches!(
        key.as_str(),
        "auth"
            | "authorization"
            | "proxyauthorization"
            | "passwd"
            | "passphrase"
            | "cookie"
            | "setcookie"
            | "credential"
            | "credentials"
            | "sessionid"
    ) || [
        "token",
        "password",
        "privatekey",
        "secret",
        "secretkey",
        "apikey",
        "accesskey",
    ]
    .iter()
    .any(|suffix| key.ends_with(suffix))
}

/// 只改插件得到的投影，绝不改动已经审批过的工具调用。
/// 这里排除明显敏感的结构化字段及地址，无法识别自由文本里所有可能的秘密。
fn conceal_private_fields(value: &mut Value) {
    const HIDDEN: &str = "[已隐藏]";
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                if private_field(key) {
                    *value = Value::String(HIDDEN.into());
                } else {
                    conceal_private_fields(value);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(conceal_private_fields),
        Value::String(text) if contains_credentials_or_private_address(text) => {
            *text = HIDDEN.into();
        }
        _ => {}
    }
}

fn contains_credentials_or_private_address(text: &str) -> bool {
    // 网页服务的规则只覆盖 HTTP(S)。命令和其它插件参数也可能包含数据库等地址。
    text.contains("://")
        && (super::tools::plugin_web::contains_private_address(text)
            || text.split("://").skip(1).any(|tail| {
                tail.split(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#'))
                    .next()
                    .is_some_and(|authority| authority.contains('@'))
            }))
}

impl Hooks {
    /// 此类决策不允许不认识的字段、null 代替省略或将插件回包拼进错误信息。
    async fn control<T: serde::de::DeserializeOwned>(
        &self,
        target: &ExtensionTarget,
        event: HookEvent,
        input: Value,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<T, LoopOutcome> {
        let failed = || {
            intercepted(format!(
                "插件 {} 的 {} 决策无效或未完成，请核对插件组合与权限后重试",
                target.id,
                event.as_str()
            ))
        };
        let result = tokio::select! {
            biased;
            _ = cancel.wait_for(|stopped| *stopped) => return Err(LoopOutcome::Cancelled),
            output = self.host.invoke_extension(target, ExtensionCall::Hook(event), input, ExtensionContext::default()) =>
                output.map_err(|_| failed())?.result,
        };
        if result
            .as_object()
            .is_none_or(|fields| fields.values().any(Value::is_null))
        {
            return Err(failed());
        }
        serde_json::from_value(result).map_err(|_| failed())
    }

    async fn decision(
        &self,
        target: &ExtensionTarget,
        event: HookEvent,
        input: Value,
    ) -> Result<Option<String>, String> {
        let output = self
            .host
            .invoke_extension(
                target,
                ExtensionCall::Hook(event),
                input,
                ExtensionContext::default(),
            )
            .await
            .map_err(|_| {
                format!(
                    "插件 {} 未能完成 {} 检查，已拦截本次操作。请检查插件状态或重新授权",
                    target.id,
                    event.as_str()
                )
            })?;
        parse_decision(&target.id, event, output.result)
    }

    fn notify(&self, event: HookEvent, input: impl FnOnce() -> Value) {
        let Some(targets) = self.targets.get(&event) else {
            return;
        };
        let queued = Instant::now();
        let mut input = input();
        // 不在锁中 await。按本轮事件顺序投递，同一插件严格有序，慢插件不拖住其它插件。
        let mut observers = self.observers.lock();
        for (i, target) in targets.iter().enumerate() {
            let sender = observers
                .entry(target.id.clone())
                .or_insert_with(|| start_observer(self.host.clone(), target.clone()));
            if event == HookEvent::AfterTool && sender.capacity() <= FINISH_SLOTS {
                continue;
            }
            let input = if i + 1 == targets.len() {
                input.take()
            } else {
                input.clone()
            };
            let _ = sender.try_send(Notification {
                event,
                queued,
                input,
            });
        }
    }
}

fn start_observer(host: PluginManager, target: ExtensionTarget) -> mpsc::Sender<Notification> {
    let (tx, rx) = mpsc::channel(QUEUE_CAPACITY);
    tokio::spawn(async move {
        drain_observer(&target.id, rx, |event, input| {
            let run = host.invoke_extension(
                &target,
                ExtensionCall::Hook(event),
                input,
                ExtensionContext::default(),
            );
            async move { run.await.is_ok() }
        })
        .await;
    });
    tx
}

async fn drain_observer<F: std::future::Future<Output = bool>>(
    plugin: &str,
    mut receiver: mpsc::Receiver<Notification>,
    mut invoke: impl FnMut(HookEvent, Value) -> F,
) {
    while let Some(notice) = receiver.recv().await {
        let now = Instant::now();
        // 工具通知从入队开始计时，积压 N 条也只耗一个等待窗口。
        // 两个终态各至多一次，到达队首后才开始计时。
        let deadline = if notice.event == HookEvent::AfterTool {
            notice.queued
        } else {
            now
        } + OBSERVER_TIMEOUT;
        if deadline <= now {
            continue;
        }
        let run = invoke(notice.event, notice.input);
        if !matches!(tokio::time::timeout_at(deadline, run).await, Ok(true)) {
            log::warn!("插件 {plugin} 未完成 {} 通知", notice.event.as_str());
        }
    }
}

/// 拒绝理由可能包含插件看到的原文，只允许在当前对话内展示。
fn intercepted(message: String) -> LoopOutcome {
    LoopOutcome::Failed {
        message,
        notification: Some("插件已拦截本次操作，请回到对话查看".into()),
        timed_out: false,
    }
}

/// 不接受宽松布尔值、未知操作或相互冲突的指示，避免错误的拒绝格式变成放行。
fn parse_decision(plugin: &str, event: HookEvent, result: Value) -> Result<Option<String>, String> {
    let invalid = || {
        format!(
            "插件 {plugin} 的 {} 检查结果无效，已拦截本次操作",
            event.as_str()
        )
    };
    let Value::Object(result) = result else {
        return Err(invalid());
    };
    if result.is_empty() {
        return Ok(None);
    }
    if result.len() != 1 {
        return Err(invalid());
    }
    let (field, value) = result.into_iter().next().ok_or_else(invalid)?;
    let Value::String(text) = value else {
        return Err(invalid());
    };
    if text.trim().is_empty() {
        return Err(invalid());
    }
    match (event, field.as_str()) {
        (_, "deny") => Err(format!("插件 {plugin} 已拦截本次操作：{text}")),
        (HookEvent::UserMessage, "text") | (HookEvent::BeforeModel, "context") => Ok(Some(text)),
        _ => Err(invalid()),
    }
}

/// 前端 composeUserInput 将卡片提示放在正文之前，附件、原图路径和 Skill 放在之后。
/// 只用已验证元数据定位正文，不对整段文本做搜索替换，避免同名内容被一起改掉。
fn text_range(prompt: &str, metadata: Option<&Value>) -> Option<Range<usize>> {
    let Some(input) = metadata else {
        return Some(0..prompt.len());
    };
    let text = input.get("text")?.as_str()?;
    let question = match input.get("replyTo") {
        Some(reply) => Some(reply.get("question")?.as_str()?),
        None => None,
    };
    let sections = ["textAttachments", "imageOriginalPaths", "skills"]
        .iter()
        .any(|key| {
            input[*key]
                .as_array()
                .is_some_and(|items| !items.is_empty())
        });
    typed_range(prompt, text, question, sections)
}

fn typed_range(
    prompt: &str,
    text: &str,
    question: Option<&str>,
    has_sections: bool,
) -> Option<Range<usize>> {
    let start = if let Some(question) = question {
        let after = prompt
            .strip_prefix("（这是对你刚才放的建议卡片「")?
            .strip_prefix(question)?;
        let (_, body) = after.split_once("）\n")?;
        prompt.len() - body.len()
    } else {
        0
    };
    let suffix = prompt[start..].strip_prefix(text)?;
    // 不能把一条过期的短正文当作新消息的完整正文，仅改掉前缀后把其余原文送出。
    if !suffix.is_empty() && (!has_sections || !suffix.starts_with("\n\n")) {
        return None;
    }
    Some(start..start + text.len())
}

fn apply_text(
    message: &mut LlmMessage,
    metadata: &mut Option<Value>,
    range: Range<usize>,
    text: &str,
) {
    message.content.replace_range(range, text);
    message.estimate_cache = Default::default();
    let input = metadata.get_or_insert_with(|| json!({"version":1,"textAttachments":[]}));
    input["text"] = Value::String(text.to_owned());
    input["pluginRewritten"] = Value::Bool(true);
}

/// 在 messageSaved 或 interjectionApplied 之前修正前端的乐观消息。
/// 普通消息的 text=null 表示已拦截，不能让它进入下一轮历史快照。
pub(super) fn emit_change(
    app: &tauri::AppHandle,
    event_name: &str,
    conversation_id: &str,
    request_id: Option<&str>,
    text: Option<&str>,
) {
    #[derive(Clone, serde::Serialize)]
    #[serde(tag = "type", rename = "pluginUserMessage", rename_all = "camelCase")]
    struct Change<'a> {
        conversation_id: &'a str,
        request_id: Option<&'a str>,
        text: Option<&'a str>,
    }
    crate::emit_event(
        app,
        event_name,
        Change {
            conversation_id,
            request_id,
            text,
        },
    );
}
