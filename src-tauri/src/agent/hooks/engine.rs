//! 任务引擎只管理决策和自身状态。工具和子任务照常走宿主的意图确认、审批与执行，
//! 模型的完整文本交付并通过收尾守卫之后，引擎才能申请继续下一轮。
use parking_lot::Mutex;
use serde_json::Map;

use super::*;
use crate::agent::hooks::{visible, EngineAccess};

#[derive(Default)]
enum Stage {
    #[default]
    Idle,
    Model,
    Resume,
}

#[derive(Default)]
struct Progress {
    state: Map<String, Value>,
    stage: Stage,
    context: Option<String>,
}

/// 放在 run_agent_loop 栈上，主任务之间、主子任务之间都不共享。仅为了与
/// RetryPolicy 共用只读轮次引用而加锁，发起回调和审批前释放。
#[derive(Default)]
pub(in crate::agent) struct EngineState(Mutex<Progress>);

pub(in crate::agent) enum AfterReply {
    Complete,
    Interjection,
    Resume,
}

struct Step {
    action: Action,
    state: Option<Map<String, Value>>,
    context: Option<String>,
}

enum Reply {
    Complete,
    Continue {
        reason: String,
        state: Option<Map<String, Value>>,
    },
}

/// 先按全文判断是否需要隐藏，再按插件的实际缓冲区裁剪。只复制能交出去的前缀。
fn add_text(input: &mut Value, field: &str, text: &str, capacity: usize) -> Result<(), ()> {
    let (body, readable) = visible::public_input(text);
    input[field] = Value::String(String::new());
    let budget = capacity.checked_sub(input.to_string().len()).ok_or(())?;
    let mut end = visible::prefix_len(body, budget);
    if end < body.len() {
        if !readable {
            // 不能把不完整的隐藏标记冒充成用户输入。
            return Err(());
        }
        let reduced = budget.checked_sub(r#","truncated":true"#.len()).ok_or(())?;
        end = visible::prefix_len(body, reduced);
        input["truncated"] = Value::Bool(true);
    }
    input[field] = Value::String(body[..end].to_owned());
    Ok(())
}

/// 状态与工具名称优先保留。两种正文同时存在时先为工具预留至多一半的余量，
/// 用户输入较短时再把剩下的字节全部给工具。每项独立标注截断，不改变旧协议。
fn add_bodies(
    input: &mut Value,
    field: &str,
    text: &str,
    result: Option<(&str, &str)>,
    capacity: usize,
) -> Result<(), ()> {
    let Some((name, public)) = result else {
        return add_text(input, field, text, capacity);
    };
    input["toolResults"] = json!([{"tool":name, "text":"", "truncated":false}]);
    if !text.trim().is_empty() {
        let half = capacity.checked_sub(input.to_string().len()).ok_or(())? / 2;
        let reserve = if public.len() < half {
            half.min(json!(public).to_string().len() - 2)
        } else {
            half
        };
        add_text(input, field, text, capacity - reserve)?;
    }
    let budget = capacity.checked_sub(input.to_string().len()).ok_or(())?;
    let end = visible::prefix_len(public, budget);
    input["toolResults"][0]["text"] = Value::String(public[..end].to_owned());
    input["toolResults"][0]["truncated"] = Value::Bool(end < public.len());
    Ok(())
}

impl Workflow<'_> {
    fn reader(&self, target: &ExtensionTarget) -> Option<&EngineAccess> {
        self.hooks.engine_access.as_ref().filter(|access| {
            self.event == ENGINE
                && access.target.id == target.id
                && access.target.revision == target.revision
        })
    }

    async fn add_engine_text(
        &self,
        target: &ExtensionTarget,
        input: &mut Value,
        field: &str,
        text: &str,
        result: Option<(&str, &str)>,
    ) -> Result<(), LoopOutcome> {
        if text.trim().is_empty() && result.is_none() {
            return Ok(());
        }
        let capacity = self
            .hooks
            .host
            .extension_input_capacity(target, ExtensionCall::Hook(ENGINE))
            .await
            .map_err(|_| {
                intercepted(format!(
                    "无法核对插件 {} 的任务引擎权限，请检查组合",
                    target.id
                ))
            })?;
        add_bodies(input, field, text, result, capacity).map_err(|_| {
            intercepted(format!(
                "插件 {} 的缓冲区无法容纳本次任务引擎输入，请检查插件和引擎状态",
                target.id
            ))
        })
    }
}

fn take_state(fields: &mut Map<String, Value>) -> Result<Option<Map<String, Value>>, ()> {
    match fields.remove("state") {
        None => Ok(None),
        Some(Value::Object(state)) => Ok(Some(state)),
        _ => Err(()),
    }
}

impl Step {
    fn parse(
        value: Value,
        mode: &AgentMode,
        can_delegate: bool,
        tools: &[&str],
    ) -> Result<Self, ()> {
        let Value::Object(mut fields) = value else {
            return Err(());
        };
        let state = take_state(&mut fields)?;
        let action = Action::parse(
            fields.remove("next").ok_or(())?,
            mode,
            can_delegate,
            Some(tools),
        )?
        .ok_or(())?;
        let context = match fields.remove("context") {
            None => None,
            Some(Value::String(text))
                if matches!(action, Action::Model(true)) && valid_body(&text) =>
            {
                Some(text)
            }
            _ => return Err(()),
        };
        if !fields.is_empty() {
            return Err(());
        }
        Ok(Self {
            action,
            state,
            context,
        })
    }
}

impl Reply {
    fn parse(value: Value, can_continue: bool) -> Result<Self, ()> {
        let Value::Object(mut fields) = value else {
            return Err(());
        };
        if fields.len() == 1 && fields.get("complete") == Some(&Value::Bool(true)) {
            return Ok(Self::Complete);
        }
        let state = take_state(&mut fields)?;
        let Some(Value::String(reason)) = fields.remove("continue") else {
            return Err(());
        };
        if !can_continue || !fields.is_empty() || !valid_body(&reason) {
            return Err(());
        }
        Ok(Self::Continue { reason, state })
    }
}

impl EngineState {
    pub(super) fn reset(&self) {
        *self.0.lock() = Progress::default();
    }

    pub(super) fn resuming(&self) -> bool {
        matches!(self.0.lock().stage, Stage::Resume)
    }

    pub(in crate::agent) fn awaits_reply(&self) -> bool {
        matches!(self.0.lock().stage, Stage::Model)
    }

    /// 超长压缩只重试本步，不重跑引擎。每次投影均从同一份参考资料开始。
    pub(in crate::agent) fn request_context(&self) -> Option<String> {
        self.0.lock().context.clone()
    }

    pub(in crate::agent) fn request_succeeded(&self) {
        self.0.lock().context = None;
    }

    fn accept(&self, id: &str, step: Step) -> Action {
        let mut progress = self.0.lock();
        if let Some(state) = step.state {
            progress.state = state;
        }
        progress.stage = match step.action {
            Action::Model(_) | Action::Pause(_) => Stage::Model,
            _ => Stage::Idle,
        };
        progress.context = step
            .context
            .map(|text| format!("[插件 {id} 提供的参考资料]\n{text}"));
        step.action
    }

    fn resume(&self, state: Option<Map<String, Value>>) {
        let mut progress = self.0.lock();
        if let Some(state) = state {
            progress.state = state;
        }
        progress.stage = Stage::Resume;
    }
}

impl WorkflowRound<'_> {
    fn engine_input(&self, mode: &AgentMode, can_delegate: bool, tools: &[&str]) -> Value {
        let mut input = self.driver_input(mode, can_delegate, tools);
        input["event"] = json!(ENGINE);
        let from = if self.engine.resuming() {
            "reply"
        } else if self.previous.is_empty() {
            "start"
        } else {
            "tools"
        };
        input["from"] = json!(from);
        input["state"] = Value::Object(self.engine.0.lock().state.clone());
        if let Some(items) = input["previousTools"].as_array_mut() {
            for (item, status) in items.iter_mut().zip(self.previous) {
                item["handedBack"] = json!(status.handed_back);
            }
        }
        input
    }

    fn reply_input(&self, mode: &AgentMode, characters: usize) -> Value {
        json!({
            "event":ENGINE, "phase":"reply", "mode": mode,
            "round":self.round, "maxRounds":self.max_rounds,
            "canContinue":self.round < self.max_rounds,
            "characters":characters,
            "state":self.engine.0.lock().state,
        })
    }

    pub(super) async fn engine_action(
        &self,
        mode: &AgentMode,
        tools: &[ToolDefinition],
        can_delegate: bool,
        prior: Option<&str>,
        result: Option<EngineResult>,
    ) -> Result<Option<(&str, Action)>, LoopOutcome> {
        let Some(engine) = self.hooks.workflow(ENGINE) else {
            return Ok(None);
        };
        let [target] = engine.targets else {
            return Err(intercepted(
                "任务引擎冲突，请在对话组合中只保留一个引擎".into(),
            ));
        };
        single_decision(prior, &target.id)?;
        let names = self.driver_tools(tools);
        let mut input = self.engine_input(mode, can_delegate, &names);
        let access = engine
            .reader(target)
            .ok_or_else(|| intercepted("任务引擎授权已失效，请检查对话组合".into()))?;
        if access.independent {
            input["independent"] = Value::Bool(true);
        }
        // 只取宿主已接收的输入。模型侧的 user 消息还可能是内部补问、作业通知或摘要。
        let accepted = if access.user {
            engine.hooks.latest.lock().clone()
        } else {
            None
        };
        let result = result.filter(|r| !access.tools.is_empty() && r.matches(self));
        engine
            .add_engine_text(
                target,
                &mut input,
                "userText",
                accepted.as_ref().map_or("", |latest| latest.text.as_ref()),
                result.as_ref().map(EngineResult::contents),
            )
            .await?;
        // 加工期间组合可能失效。即使已丢弃投影，也不能让旧组合再进入引擎。
        let decision = async {
            match result {
                Some(result) => result.invoke(self.hooks, target, input).await,
                None => engine.invoke(target, input).await,
            }
        };
        let value = self
            .hooks
            .guard_controls(Box::pin(decision))
            .await
            .and_then(|value| value)
            .map_err(intercepted)?;
        let step = Step::parse(value, mode, can_delegate, &names).map_err(|_| {
            intercepted(format!(
                "插件 {} 的任务引擎未选择合法的下一步，请检查组合和工具权限",
                target.id
            ))
        })?;
        // pause 恢复后会请求模型，不能等用户同意后才拒绝这项无效提议。
        if access.independent && !matches!(step.action, Action::Tool(_) | Action::Finish(_)) {
            return Err(intercepted(format!(
                "插件 {} 的独立任务引擎只能选择工具或结束，不能转交模型",
                target.id
            )));
        }
        Ok(Some((&target.id, self.engine.accept(&target.id, step))))
    }

    /// 默认只交付宿主计算的可见字数。另行授权后也只取收尾守卫通过的正文。
    pub(in crate::agent) async fn after_reply(
        &self,
        app: &AppHandle,
        state: &AppState,
        task_id: &str,
        mode: &AgentMode,
        reply: &str,
    ) -> Result<AfterReply, LoopOutcome> {
        let unavailable = || intercepted("任务引擎已失效，请检查对话组合".into());
        let engine = self.hooks.workflow(ENGINE).ok_or_else(unavailable)?;
        let [target] = engine.targets else {
            return Err(unavailable());
        };
        // finish_text_reply 已统一去掉推理标签。这里不接收原始消息、工具、推理或协议帧。
        let mut input = self.reply_input(mode, reply.chars().count());
        if engine.reader(target).is_some_and(|access| access.reply) {
            engine
                .add_engine_text(target, &mut input, "replyText", reply, None)
                .await?;
        }
        let value = engine.invoke(target, input).await.map_err(intercepted)?;
        self.hooks.verify_controls().await.map_err(intercepted)?;
        let can_continue = self.round < self.max_rounds;
        let decision = Reply::parse(value, can_continue).map_err(|_| {
            intercepted(format!(
                "插件 {} 返回了无效的收尾决定，请检查剩余轮数和任务引擎",
                target.id
            ))
        })?;
        // 回复处理时到达的插话优先，不再询问是否续跑，下一轮会重置引擎状态。
        if can_continue && crate::agent::interjection::reserve(state, task_id) {
            return Ok(AfterReply::Interjection);
        }
        match decision {
            Reply::Complete => Ok(AfterReply::Complete),
            Reply::Continue {
                reason,
                state: next_state,
            } => {
                self.confirm(
                    app,
                    state,
                    task_id,
                    &target.id,
                    "continueTask",
                    json!({"reason":reason}),
                )
                .await?;
                self.engine.resume(next_state);
                Ok(AfterReply::Resume)
            }
        }
    }
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
