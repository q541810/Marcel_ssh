//! 在任务已有工具及 agentMode 允许范围内选择并排序。多工具调度只处理
//! 原始位置，参数、调用标识、预审批和结果都留在原来的位置上。
use std::collections::HashSet;

use serde::Deserialize;
use serde_json::json;
use tokio::sync::watch;

use super::{
    intercepted, tool::unambiguous_calls, HookEvent, Hooks, LoopOutcome, PluginHooks, ToolCall,
};
use crate::agent::task::AgentMode;

const EVENT: HookEvent = HookEvent::ToolRegistry;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    tools: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Dispatch {
    batches: Option<Vec<Vec<usize>>>,
}

fn select<'a>(current: &[&'a str], requested: Vec<String>) -> Option<Vec<&'a str>> {
    // take 只交回原工具名，并一次性排除重复项和未开放的工具。
    let mut remaining: HashSet<_> = current.iter().copied().collect();
    requested
        .into_iter()
        .map(|name| remaining.take(name.as_str()))
        .collect()
}

impl Hooks {
    pub(super) async fn register_tools(
        &self,
        mode: &AgentMode,
        round: usize,
        tools: &mut Vec<&str>,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(), LoopOutcome> {
        for target in self.targets.get(&EVENT).into_iter().flatten() {
            let input = json!({
                "event":EVENT,"phase":"register","mode":mode,"round":round,"tools":tools
            });
            let decision: Registration =
                Box::pin(self.control(target, EVENT, input, cancel)).await?;
            if let Some(requested) = decision.tools {
                *tools = select(tools, requested).ok_or_else(|| {
                    intercepted(format!(
                        "插件 {} 选择了重复或不可用的工具，请检查对话组合",
                        target.id
                    ))
                })?;
            }
        }
        Ok(())
    }
}

/// 只接受完整排列。外部不能构造任意索引。没有调度插件时沿用模型顺序，不分配索引表。
#[derive(Default)]
pub(in crate::agent) struct ToolSchedule {
    batches: Vec<Vec<usize>>,
}

impl ToolSchedule {
    pub(in crate::agent) fn checked(batches: Vec<Vec<usize>>, count: usize) -> Option<Self> {
        if batches.is_empty() || batches.iter().any(Vec::is_empty) {
            return None;
        }
        let mut seen = vec![false; count];
        for index in batches.iter().flatten() {
            if std::mem::replace(seen.get_mut(*index)?, true) {
                return None;
            }
        }
        seen.into_iter()
            .all(|used| used)
            .then_some(Self { batches })
    }

    /// (原位置，是否开始新一批)。并发安全性仍由最终工具决定。
    pub(in crate::agent) fn positions(
        &self,
        count: usize,
    ) -> impl Iterator<Item = (usize, bool)> + '_ {
        let natural = if self.batches.is_empty() { count } else { 0 };
        (0..natural).map(|i| (i, i == 0)).chain(
            self.batches
                .iter()
                .flat_map(|group| group.iter().enumerate().map(|(i, &index)| (index, i == 0))),
        )
    }
}

impl PluginHooks {
    /// 在助手消息落库、预取和执行前完成整批检查，失败不会只执行一部分。
    pub(in crate::agent) async fn tool_schedule(
        &self,
        mode: &AgentMode,
        round: usize,
        calls: &[ToolCall],
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<ToolSchedule, LoopOutcome> {
        let Some(hooks) = self.active() else {
            return Ok(ToolSchedule::default());
        };
        let targets = hooks.targets.get(&EVENT);
        if (self.plans_tools() || targets.is_some()) && !unambiguous_calls(calls) {
            return Err(LoopOutcome::failed(
                "模型返回的工具调用标识缺失或重复，无法核对改写与审批，已停止本轮执行".into(),
            ));
        }
        let Some(targets) = targets.filter(|_| calls.len() > 1) else {
            return Ok(ToolSchedule::default());
        };
        // 模型可把任意文字塞进工具名。只有本轮已经公开的注册名才可原样传入。
        let items: Vec<_> = calls
            .iter()
            .enumerate()
            .map(|(index, call)| {
                let tool = self.allows_tool(&call.name).then_some(call.name.as_str());
                json!({"index":index, "tool":tool})
            })
            .collect();
        let mut schedule = ToolSchedule {
            batches: vec![(0..calls.len()).collect()],
        };
        for target in targets {
            let input = json!({
                "event":EVENT,"phase":"schedule","mode":mode,"round":round,
                "calls":items,"batches":schedule.batches
            });
            let decision: Dispatch = Box::pin(hooks.control(target, EVENT, input, cancel)).await?;
            if let Some(batches) = decision.batches {
                schedule = ToolSchedule::checked(batches, calls.len()).ok_or_else(|| {
                    intercepted(format!(
                        "插件 {} 的工具分批无效，请确保每项调用恰好安排一次",
                        target.id
                    ))
                })?;
            }
        }
        self.verify_controls().await.map_err(intercepted)?;
        if *cancel.borrow() {
            return Err(LoopOutcome::Cancelled);
        }
        Ok(schedule)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_registry_cannot_restore_hidden_tools_or_introduce_duplicates() {
        let tools = ["bash", "read_file", "job_list"];
        let selected = select(&tools, vec!["job_list".into(), "read_file".into()]).unwrap();
        assert_eq!(selected, ["job_list", "read_file"]);
        assert!(select(&selected, vec!["bash".into()]).is_none());
        assert!(select(&selected, vec!["job_list".into(), "job_list".into()]).is_none());
        assert!(select(&selected, vec![]).unwrap().is_empty());
        for invalid in [
            json!({"tools":["job_list"],"allow":true}),
            json!({"tools":[{"name":"job_list"}]}),
            json!({"batches":[[0]]}),
        ] {
            assert!(serde_json::from_value::<Registration>(invalid).is_err());
        }
    }

    #[test]
    fn tool_registry_dispatch_requires_a_complete_permutation_and_nonempty_batches() {
        let plan = ToolSchedule::checked(vec![vec![2], vec![1, 0]], 3).unwrap();
        assert_eq!(
            plan.positions(3).collect::<Vec<_>>(),
            [(2, true), (1, true), (0, false)]
        );
        assert_eq!(
            ToolSchedule::default().positions(2).collect::<Vec<_>>(),
            [(0, true), (1, false)]
        );
        for invalid in [
            vec![],
            vec![vec![], vec![0, 1, 2]],
            vec![vec![0], vec![2]],
            vec![vec![1, 0, 1]],
            vec![vec![0, 1, 2], vec![0]],
            vec![vec![0, 1, 3]],
            vec![vec![0, 1, usize::MAX]],
        ] {
            assert!(ToolSchedule::checked(invalid, 3).is_none());
        }
        for invalid in [
            json!({"batches":[[-1,1]]}),
            json!({"batches":[[0.5,1]]}),
            json!({"batches":[[0,1]],"parallel":true}),
            json!({"tools":["bash"]}),
        ] {
            assert!(serde_json::from_value::<Dispatch>(invalid).is_err());
        }
    }
}
