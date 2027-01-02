//! 主任务和子任务共用的收尾策略。独立引擎不消费只供模型处理的补问。
use super::super::build_job_settlement_notice;
use super::{is_task_cancelled, FinishPolicy, TextReplyOutcome};
use crate::agent::completion::LoopOutcome;
use crate::agent::conversation_persister::{ConversationPersister, ROLE_NOTICE};
use crate::agent::plan_handler::plan_finish_reminder;
use crate::agent::tools::hand_back::HandBack;
use crate::llm::provider::LlmMessage;
use crate::AppState;

/// 回合收尾守卫（自然结束、子 agent 交回与「只放了建议卡片」三条结束路径共用）：
/// 作业结算告知注入 → 计划收尾提醒 → 取消兜底 → 返回完成或交回。
/// 调用前这一轮的消息必须已经落库并进了消息链。
///
/// `hand_back` = 这一轮是子 agent 交回：守卫全部照常，只有最后的收尾不同——
/// 任务记下「这次是交回」，前端收到的是 `AwaitingParent` 而不是 `Done`（见
/// `tools/hand_back.rs`）。
pub(in crate::agent::agent_loop) async fn finish_turn(
    state: &AppState,
    task_id: &str,
    messages: &mut Vec<LlmMessage>,
    persister: &ConversationPersister,
    policy: FinishPolicy,
    final_text: String,
    hand_back: Option<&HandBack>,
) -> TextReplyOutcome {
    // (a) 已结算待通知的作业：注入为一条通知，然后 continue 'round——
    //     回 for round 下一轮，让模型看到 notice 并 job_output 收集
    //     （不能 break 走 Done，那会把结局丢掉）。
    //     本机作业与远端作业同构、同属这套「跑完再开一轮」的语义，所以
    //     两边的结算**并进同一个列表**（各自的 `take_...` 只在自己的
    //     在册表里置「已播报」，合起来不会重复告知同一条作业）；按启动
    //     时间重排一次，通知里的先后与实际发生顺序一致。
    // 独立引擎的结论不接受模型补问。不能先 take 再跳过，否则通知已被标为已读。
    // 只跳过这两类内部补问，真实插话和取消仍走同一套收尾守卫。
    let independent = state
        .agent_tasks
        .read()
        .get(task_id)
        .and_then(|task| task.extensions.as_ref())
        .is_some_and(|ext| ext.hooks().independent_engine());
    let mut settled_jobs = Vec::new();
    if !independent {
        settled_jobs = state.command_exec.take_settled_jobs_for_task(task_id);
        settled_jobs.extend(state.local_command_exec.take_settled_jobs_for_task(task_id));
        settled_jobs.sort_by_key(|job| job.started_at_millis);
    }
    if !settled_jobs.is_empty() {
        let still_running = super::super::count_running_jobs(
            &state.command_exec,
            &state.local_command_exec,
            &persister.conversation_id,
            Some(task_id),
        )
        .await;
        let notice = build_job_settlement_notice(&settled_jobs, still_running);
        log::info!(
            "Agent {} job settled notice: {}",
            task_id,
            notice.lines().next().unwrap_or_default()
        );
        // 落库 role=notice（不是 user）：它是系统写的告知，不是用户打的
        // 字 —— 回读时显示成「系统告知」，与跨轮唤醒那条同一个身份。
        if let Some(db_id) = persister.save_msg(ROLE_NOTICE, &notice, None, None) {
            let mut m = LlmMessage::user(notice);
            m.db_id = Some(db_id);
            messages.push(m);
        } else {
            messages.push(LlmMessage::user(notice));
        }
        return TextReplyOutcome::Continue;
    }

    // 最后一次请求已给出完整结论时正常收尾，选中的消息由队列开新任务。
    // 不能为了插话让已完成的任务撞上轮数上限。
    if policy.can_continue && crate::agent::interjection::reserve(state, task_id) {
        return TextReplyOutcome::Continue;
    }

    // (b) 结束前再看一眼计划：还有非终态项就先把模型叫回来收尾。
    if !independent && !policy.is_notice_turn {
        if let Some(reminder) = plan_finish_reminder(state, task_id) {
            log::info!(
                "Agent {} plan has unfinished items; asking the model to wrap up",
                task_id
            );
            // 落库再进消息链：与作业结算通知同一条生命周期。
            if let Some(db_id) = persister.save_msg("user", &reminder, None, None) {
                let mut m = LlmMessage::user(reminder);
                m.db_id = Some(db_id);
                messages.push(m);
            } else {
                messages.push(LlmMessage::user(reminder));
            }
            return TextReplyOutcome::Continue;
        }
    }

    // (c) 收尾兜底：取消的任务不得走 Done/Completed 路径。
    if is_task_cancelled(state, task_id) {
        log::info!("Agent {} cancelled at finish guard, exiting", task_id);
        return TextReplyOutcome::Stop(LoopOutcome::Cancelled);
    }
    TextReplyOutcome::Stop(match hand_back {
        Some(hand_back) => LoopOutcome::HandedBack {
            tool_call_id: hand_back.tool_call_id.clone(),
            report: final_text,
        },
        None => LoopOutcome::Completed(final_text),
    })
}
