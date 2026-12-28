//! `hand_back` —— 子 agent 把情况交回主 agent（任务没能做完时）。
//!
//! # 为什么是「交回并结束这一轮」
//!
//! `subagent` / `local_subagent` 对主 agent 是**同步**调用：主 agent 在 `join` 上等着
//! 子 agent 的结果。子 agent 做不下去时，唯一能做的就是把情况交回去、由主 agent
//! 决定下一步。所以这个工具不产出工具结果：agent loop 在落库**之前**拦下它，把
//! `report` 当作子 agent 这一轮的最终回复，走与「模型直接给出结论」完全相同的收尾
//! （落库 → 自然结束守卫 → 交回主 agent 那次派发调用）。
//!
//! 主 agent 之后用普通的 `continue_id` 续派把下一步指令交回来，子 agent 带着已有进度
//! 接着干。**没有「提问—回答」这层配对，续派只有一条路径**——这是它取代旧
//! `ask_parent`（暂停等回答、回答被写成那次调用的工具结果）的全部差别。
//!
//! 两处小差异，都从任务上的「这次是交回」标记（[`AgentTask::handed_back`]）读出来：
//! - 收尾时这一轮记成 `awaiting_parent`（界面据此显示「已交回、等主 agent」，不折叠）；
//! - 主 agent 收到的工具正文标明「已交回（未完成）」和续派编号，界面保留原报告。
//!
//! 同一轮里模型如果还调用了别的工具，那些调用照常执行并落结果，只有 `hand_back`
//! 自己不落——它在子 agent 的对话历史里从不出现，历史看到的就像模型直接写下了这段
//! 汇报。流式阶段前端已经画出的那张调用卡，由收尾事件
//! [`StreamEvent::AwaitingParent`] 带着调用 id 通知前端撤掉。
//!
//! 本工具只给子 agent（声明表 `ToolRoles::SubsOnly`）。用法规则（什么时候该交回、
//! 先自己查什么）的唯一来源是提示词片段 `templates/agent/子agent_交回.hbs`，这里的
//! 工具描述只说「它做什么」。
//!
//! [`AgentTask::handed_back`]: crate::agent::task::AgentTask::handed_back
//! [`StreamEvent::AwaitingParent`]: crate::llm::streaming::StreamEvent::AwaitingParent

use async_trait::async_trait;
use serde_json::json;

use crate::agent::risk::Disposition;
use crate::agent::tools::{AgentTool, ToolContext, ToolOutput};
use crate::error::AppError;

pub(crate) const HAND_BACK_TOOL: &str = "hand_back";

/// 一次被拦下的交回。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HandBack {
    /// `hand_back` 这次调用的 id：前端据此撤掉流式阶段出现的那张调用卡。
    pub tool_call_id: String,
    /// 给主 agent 的汇报；它就是子 agent 这一轮的最终回复。
    pub report: String,
}

/// 交回的内容：`report` 去掉首尾空白后非空才算有效（空的不拦截，走工具自己的报错）。
pub(crate) fn parse_hand_back(args: &serde_json::Value) -> Option<String> {
    args.get("report")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// 从这一轮的工具调用里摘出交回：摘掉第一条有效的 `hand_back`，返回它的内容。
/// 没有有效的 `hand_back` 时返回 `None`，调用列表原样不动。
pub(crate) fn take_hand_back(calls: &mut Vec<crate::llm::provider::ToolCall>) -> Option<HandBack> {
    let index = calls.iter().position(|call| {
        call.name == HAND_BACK_TOOL && parse_hand_back(&call.arguments).is_some()
    })?;
    let call = calls.remove(index);
    Some(HandBack {
        report: parse_hand_back(&call.arguments)?,
        tool_call_id: call.id,
    })
}

pub struct HandBackTool;

impl HandBackTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for HandBackTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentTool for HandBackTool {
    fn name(&self) -> &str {
        HAND_BACK_TOOL
    }

    fn description(&self) -> &str {
        "Hand the situation back to the agent that dispatched you when you cannot finish the \
         task. Calling it ends your turn immediately: `report` is all that agent will read, so \
         make it self-contained — what you have found or done so far, where you are stuck, \
         the options, your recommendation, and what you need from it. That agent decides the \
         next step and may continue you with a follow-up instruction; you then resume with \
         everything you already know."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "report": {
                    "type": "string",
                    "description": "给主 agent 的汇报，脱离上文也能读懂：已经查到或完成了什么、卡在哪里、有哪些做法可选、你建议怎么做、需要它提供什么或决定什么。"
                }
            },
            "required": ["report"]
        })
    }

    fn disposition(&self) -> Disposition {
        Disposition::Allow
    }

    /// 真正的交回由 agent loop 在落库之前拦下（见 `agent_loop::run_agent_loop`），
    /// 走到这里说明没被拦：`report` 为空，或同一轮里的第二个有效交回。两种都只是
    /// 给模型一句明确的报错，让它改正。
    async fn execute(
        &self,
        params: serde_json::Value,
        _ctx: &ToolContext,
    ) -> Result<ToolOutput, AppError> {
        if parse_hand_back(&params).is_none() {
            return Ok(ToolOutput::fail(
                "hand_back: report 不能为空",
                "请把要交给主 agent 的汇报写进 report：已经查到或完成了什么、卡在哪里、\
                 有哪些做法可选、你建议怎么做、需要它提供什么或决定什么。",
            ));
        }
        Ok(ToolOutput::fail(
            "hand_back: 同一轮只能交回一次",
            "同一轮里只处理第一个 hand_back，它已经交回并结束了这一轮。",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::provider::ToolCall;

    fn call(id: &str, name: &str, arguments: serde_json::Value) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: name.into(),
            arguments,
        }
    }

    #[test]
    fn report_is_trimmed_and_must_not_be_empty() {
        assert_eq!(
            parse_hand_back(&json!({"report": "  卡在构建上  "})),
            Some("卡在构建上".to_string())
        );
        assert_eq!(parse_hand_back(&json!({"report": "  "})), None);
        assert_eq!(parse_hand_back(&json!({})), None);
        assert_eq!(parse_hand_back(&json!({"question": "旧参数不算"})), None);
    }

    /// 只摘第一条有效的交回；空的 hand_back、别的工具、别的名字一律不动。
    #[test]
    fn take_removes_only_the_first_valid_hand_back() {
        let mut calls = vec![
            call("a", "read_file", json!({"path": "/x"})),
            call("b", HAND_BACK_TOOL, json!({"report": "  "})),
            call("c", HAND_BACK_TOOL, json!({"report": "缺依赖"})),
            call("d", "ask_parent", json!({"question": "旧工具"})),
            call("e", HAND_BACK_TOOL, json!({"report": "第二次"})),
        ];
        let taken = take_hand_back(&mut calls).expect("应摘出第一条有效交回");
        assert_eq!(
            taken,
            HandBack {
                tool_call_id: "c".into(),
                report: "缺依赖".into(),
            }
        );
        let ids: Vec<&str> = calls.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b", "d", "e"]);
        assert!(take_hand_back(&mut Vec::new()).is_none());
    }

    #[test]
    fn schema_only_requires_report() {
        let schema = HandBackTool::new().parameters_schema();
        assert_eq!(schema["required"], json!(["report"]));
        assert!(schema["properties"]["report"].is_object());
    }

    /// 描述必须说清「调用即结束这一轮」与「主 agent 会决定下一步」——模型据此知道
    /// 交回不是失败，也不必等一个「回答」。
    #[test]
    fn description_says_handing_back_ends_the_turn() {
        let tool = HandBackTool::new();
        let desc = tool.description();
        assert!(desc.contains("ends your turn immediately"), "{desc}");
        assert!(desc.contains("decides the next step"), "{desc}");
        assert!(desc.contains("self-contained"), "{desc}");
    }
}
