//! 一份团队计划只属于本次主任务。按优先级每轮取一项，复用子任务的确认、
//! 角色校验、工具派发和结果历史。队尾不落库，也不提前授权。
use std::collections::HashMap;

use parking_lot::Mutex;

use super::*;

#[cfg(test)]
#[path = "team_tests.rs"]
mod tests;

#[derive(Default)]
pub(in crate::agent) struct TeamQueue(Mutex<Option<Schedule>>);

impl TeamQueue {
    pub(super) fn take(&self) -> Option<Schedule> {
        self.0.lock().take()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Plan {
    roles: Vec<SubagentRole>,
    tasks: Vec<Assignment>,
    #[serde(default)]
    stop_on: StopOn,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Assignment {
    description: String,
    prompt: String,
    role: String,
    #[serde(default)]
    priority: i32,
    #[serde(default)]
    mode: SubMode,
}

#[derive(Deserialize, Serialize, Default)]
#[serde(rename_all = "lowercase")]
enum StopOn {
    #[default]
    Failure,
    Success,
    Never,
}

pub(super) struct Schedule {
    owner: String,
    roles: HashMap<String, SubagentRole>,
    pending: std::vec::IntoIter<Assignment>,
    total: usize,
    stop_on: StopOn,
}

pub(super) struct TeamStep {
    schedule: Schedule,
    request: Delegation,
    priority: i32,
}

impl Schedule {
    fn parse(
        mut value: Value,
        owner: &str,
        mode: &AgentMode,
        tools: &[&str],
        remaining: usize,
    ) -> Result<Option<Self>, ()> {
        let decision = value.as_object().ok_or(())?;
        if decision.is_empty() {
            return Ok(None);
        }
        if decision.len() != 1 || remaining == 0 {
            return Err(());
        }
        // serde 的普通结构体也接受位置数组；这里只允许文档中的具名字段。
        let plan = value.get("team").and_then(Value::as_object).ok_or(())?;
        for field in ["roles", "tasks"] {
            if !plan
                .get(field)
                .and_then(Value::as_array)
                .is_some_and(|items| items.iter().all(Value::is_object))
            {
                return Err(());
            }
        }
        let Plan {
            roles,
            mut tasks,
            stop_on,
        } = serde_json::from_value(value["team"].take()).map_err(|_| ())?;
        if tasks.is_empty() || tasks.len() > remaining {
            return Err(());
        }
        let mut available = HashMap::new();
        for role in roles {
            driver::check_role(&role, tools)?;
            if role.name.trim() != role.name || available.insert(role.name.clone(), role).is_some()
            {
                return Err(());
            }
        }
        // 一次验证整份计划，末项无效也不能先启动前面的计费操作。
        for task in &tasks {
            if !available.contains_key(&task.role)
                || !valid_label(&task.description)
                || !valid_body(&task.prompt)
                || (*mode == AgentMode::Plan && task.mode != SubMode::Plan)
            {
                return Err(());
            }
        }
        tasks.sort_by_key(|task| std::cmp::Reverse(task.priority));
        Ok(Some(Self {
            owner: owner.to_owned(),
            total: tasks.len(),
            roles: available,
            pending: tasks.into_iter(),
            stop_on,
        }))
    }

    pub(super) fn owner(&self) -> &str {
        &self.owner
    }

    pub(super) fn stopped(&self, previous: &[ToolStatus]) -> bool {
        let [last] = previous else {
            return true;
        };
        self.pending.len() == 0
            || last.tool != SUBTASK
            || last.blocked
            || last.timed_out
            || last.handed_back
            || match self.stop_on {
                StopOn::Failure => !last.success,
                StopOn::Success => last.success,
                StopOn::Never => false,
            }
    }

    pub(super) fn next(
        mut self,
        round: &WorkflowRound<'_>,
        mode: &AgentMode,
        tools: &[ToolDefinition],
        can_delegate: bool,
    ) -> Result<TeamStep, LoopOutcome> {
        let changed = || intercepted("团队任务的可用角色、工具或连接已变化，请重新确认".into());
        if !can_delegate || self.pending.len() > round.max_rounds.saturating_sub(round.round) {
            return Err(changed());
        }
        let task = self.pending.next().ok_or_else(changed)?;
        let role = self.roles.get(&task.role).ok_or_else(changed)?;
        // 模式插件会在每轮重新收窄工具。不能把上一次同意的上限转给本次调用。
        if (*mode == AgentMode::Plan && task.mode != SubMode::Plan)
            || driver::check_role(role, &round.driver_tools(tools)).is_err()
        {
            return Err(changed());
        }
        Ok(TeamStep {
            priority: task.priority,
            request: Delegation {
                description: task.description.trim().to_string(),
                prompt: task.prompt.trim().to_string(),
                mode: task.mode,
                role: Some(role.clone()),
            },
            schedule: self,
        })
    }
}

impl WorkflowRound<'_> {
    pub(super) async fn propose_team(
        &self,
        mode: &AgentMode,
        tools: &[ToolDefinition],
        can_delegate: bool,
    ) -> Result<Option<Schedule>, LoopOutcome> {
        let Some(team) = self.hooks.workflow(TEAM) else {
            return Ok(None);
        };
        // 最后一轮留给主模型汇总结果。
        let remaining = if can_delegate {
            self.max_rounds.saturating_sub(self.round)
        } else {
            0
        };
        let names = self.driver_tools(tools);
        let mut input = self.input(mode, can_delegate);
        input["event"] = json!(TEAM);
        input["tools"] = json!(names);
        input["remaining"] = json!(remaining);
        let mut proposed: Option<Schedule> = None;
        for target in team.targets {
            let value = team
                .invoke(target, input.clone())
                .await
                .map_err(intercepted)?;
            let plan =
                Schedule::parse(value, &target.id, mode, &names, remaining).map_err(|_| {
                    intercepted(format!(
                        "插件 {} 的团队计划无效，请检查角色、工具权限和剩余轮次",
                        target.id
                    ))
                })?;
            if let Some(plan) = plan {
                single_decision(proposed.as_ref().map(Schedule::owner), &target.id)?;
                proposed = Some(plan);
            }
        }
        Ok(proposed)
    }
}

impl TeamStep {
    pub(super) async fn confirm(
        self,
        round: &WorkflowRound<'_>,
        app: &AppHandle,
        state: &AppState,
        task_id: &str,
    ) -> Result<LlmMessage, LoopOutcome> {
        let args = json!(self.request);
        let mut preview = args.clone();
        let plan = self.schedule;
        let position = plan.total - plan.pending.len();
        // 队列状态仅交给可信的确认框，执行工具时只提交用户核对过的子任务参数。
        preview["team"] = json!({
            "position": position,
            "total": plan.total,
            "priority": self.priority,
            "stopOn": plan.stop_on,
        });
        round
            .confirm(app, state, task_id, &plan.owner, "subtask", preview)
            .await?;
        let text = format!(
            "本机流程插件「{}」的团队任务 {position}/{} 已获同意。",
            plan.owner, plan.total
        );
        // 包括最后一项都保留进度，下一轮由主模型汇总，避免插件重复提交同一队列。
        *round.team.0.lock() = Some(plan);
        Ok(round.approved_call(text, SUBTASK.to_owned(), args, None, None))
    }
}
