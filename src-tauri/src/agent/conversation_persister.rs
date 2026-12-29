use chrono::Utc;

use crate::agent::context::CompactionOutcome;
use crate::agent::conversation::ConversationDb;
use crate::agent::task::TurnState;
use crate::llm::provider::{LlmMessage, LlmRole};

pub use crate::conversation_rows::COMPACTION_CARD_PREFIX;

/// 会话库里「后台作业结算告知」的 role（`messages.role`）。
///
/// 它**不是用户打的字**：系统替作业写的一句话，交给模型是为了让它把作业的结局
/// 读进结论。之所以单独给一个 role（而不是继续混在 `user` 里）：
/// - 界面上要一眼分清「我说的」和「系统告诉模型的」（否则用户会以为那是自己
///   发过的消息，甚至会因为它而以为自己说过话）；
/// - 自动继续的预算只由真正的用户输入重置，系统通知不重置额度。
///
/// 前端按同一套字符串渲染与切回合（`AgentMessage.role`、`agentTurnFold`
/// 的回合边界判定）——改这里必须同步那两处。
pub const ROLE_NOTICE: &str = "notice";

/// 只约束这次新输入，历史重放仍由后续任务自己的模型决定是否附图。
pub(super) fn image_paths_only_this_turn(user_input: Option<&serde_json::Value>) -> bool {
    user_input.is_some_and(|input| input["imagePathsOnlyThisTurn"] == true)
}

/// 这一轮 prompt 是谁产生的 —— 决定它落库时的 role，也就是它在会话里的身份。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PromptOrigin {
    /// 用户在界面里打的字（含图片附件）。
    #[default]
    User,
    /// 后台作业的结算告知：系统写的，不是用户输入。
    JobNotice,
}

impl PromptOrigin {
    /// 落库 role。match 不写 `_ =>`：新增来源时必须回答「它在会话里长什么样」。
    pub fn db_role(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::JobNotice => ROLE_NOTICE,
        }
    }

    /// 这一轮的 prompt 算不算「用户输入」（自动继续的预算据此重置）。
    pub fn is_user_input(self) -> bool {
        match self {
            Self::User => true,
            Self::JobNotice => false,
        }
    }

    /// 从 IPC 字符串解析。**认不出来一律回落到 [`Self::User`]**：旧前端不传、
    /// 将来新增来源都可能读到别的值，而"认不出来"绝不能变成「把用户打的字悄悄
    /// 标成系统告知」——那会让用户的消息在界面上换个样子、还不再重置预算。
    pub fn from_ipc(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some("job_notice") => Self::JobNotice,
            _ => Self::User,
        }
    }
}

pub(crate) struct ConversationPersister {
    pub conv_db: std::sync::Arc<ConversationDb>,
    pub conversation_id: String,
    /// 本任务这一轮 prompt 的来源（决定 `begin_turn` 落库的 role）。
    prompt_origin: PromptOrigin,
}

impl ConversationPersister {
    pub fn new(conv_db: std::sync::Arc<ConversationDb>, conversation_id: String) -> Self {
        Self {
            conv_db,
            conversation_id,
            prompt_origin: PromptOrigin::User,
        }
    }

    /// 换掉本轮 prompt 的来源（只有「唤醒轮」会用到：它的 prompt 是作业告知）。
    pub fn with_prompt_origin(mut self, origin: PromptOrigin) -> Self {
        self.prompt_origin = origin;
        self
    }

    /// Auto-update conversation title from the first user message if title is still default or empty.
    pub fn update_title_from_first_user_msg(
        &self,
        messages: &[LlmMessage],
        user_input: Option<&serde_json::Value>,
    ) {
        // 先检查当前会话标题，如果不是默认名（如 "新会话" 或空），说明已经被设置过或用户自定义过，不覆盖
        if let Ok(Some(conv)) = self.conv_db.get_conversation(&self.conversation_id) {
            let trimmed = conv.title.trim();
            if !trimmed.is_empty() && trimmed != "新会话" {
                return;
            }
        }

        if let Some(index) = messages.iter().position(|m| {
            m.role == LlmRole::User && (!m.content.is_empty() || m.image_paths.is_some())
        }) {
            // 只有首条恰为本轮输入时才可用它的元数据。标题不应取卡片引用、
            // Skill 全文、文本附件正文或本机原图路径，也不能预先保存插件改写前的原文。
            let input = user_input.filter(|_| index + 1 == messages.len());
            let seed = if let Some(input) = input {
                [
                    input["text"].as_str(),
                    input["textAttachments"][0]["name"].as_str(),
                    input["skills"][0]["name"].as_str(),
                ]
                .into_iter()
                .flatten()
                .map(str::trim)
                .find(|value| !value.is_empty())
                .unwrap_or("[image]")
            } else {
                let plain = messages[index].content.trim();
                if plain.is_empty() {
                    "[image]"
                } else {
                    plain
                }
            };
            let title = seed.chars().take(30).collect::<String>();
            let _ = self
                .conv_db
                .update_conversation_title(&self.conversation_id, &title);
        }
    }

    /// Persist the last user message；成功时把 DB row id 回填到该消息的 `db_id`
    /// （压缩的 `tail_db_id` 指针依赖它——用户消息必须能作为卡片定位锚点）。
    ///
    /// **落库 role 取自 `prompt_origin`**（默认 `user`）：唤醒轮的 prompt 是作业
    /// 结算告知，落成 [`ROLE_NOTICE`] 而不是冒充用户消息。role 不同不影响它是
    /// 回合锚点——锚点是按 LLM 角色找的（这条消息在请求里就是一条 user 消息）。
    ///
    /// 返回落库行的 id（没有可落的 user 消息 → `None`）。
    fn save_last_user_msg(
        &self,
        messages: &mut [LlmMessage],
        user_input: Option<&serde_json::Value>,
    ) -> Option<String> {
        if let Some(idx) = messages.iter().rposition(|m| m.role == LlmRole::User) {
            let has_images = messages[idx]
                .image_paths
                .as_ref()
                .map(|p| !p.is_empty())
                .unwrap_or(false);
            if messages[idx].content.is_empty() && !has_images {
                return None;
            }
            let image_paths_json = messages[idx].image_paths.as_ref().and_then(|paths| {
                if paths.is_empty() {
                    None
                } else {
                    serde_json::to_string(paths).ok()
                }
            });
            // 普通开轮、插话共用此处。历史和前端回执保留快照，但当前任务的每一次
            // 模型请求（含重试、压缩）只看到正文中的原件路径。写库失败也不能放宽。
            if image_paths_only_this_turn(user_input) {
                messages[idx].image_paths = None;
            }
            let user_input_json = user_input
                .filter(|_| self.prompt_origin.is_user_input())
                .and_then(|input| serde_json::to_string(input).ok());
            let saved = self
                .conv_db
                .insert_message(
                    &self.conversation_id,
                    self.prompt_origin.db_role(),
                    &messages[idx].content,
                    // 发给模型的时间标记与落库时刻必须是同一个值：下一轮从库里
                    // 读回来重算标记时才逐字节一致，提示词缓存不会在分钟边界上失效。
                    &messages[idx].sent_at.unwrap_or_else(Utc::now).to_rfc3339(),
                    None,
                    None,
                    image_paths_json.as_deref(),
                    user_input_json.as_deref(),
                )
                .ok();
            if let Some((id, _)) = saved {
                messages[idx].db_id = Some(id.clone());
                return Some(id);
            }
        }
        None
    }

    /// 回合开始：落库最后一条 user 消息（= 回合锚点）并把该行标成 `running`。
    ///
    /// 锚点行的 role 由 `prompt_origin` 决定（用户消息 / 作业告知），不影响它
    /// 作为锚点：`turn_state` 就写在这一行上，前端靠它判定这一轮该不该折叠。
    ///
    /// 返回锚点行 id，调用方（agent loop）要把它记在任务上，收尾时才知道往
    /// 哪一行写终态（`end_turn`）。`None` = 没有可锚定的 user 行（正常不会发生
    /// ——空 prompt 且无图），本回合不记录收尾状态，前端回落按形态判定。
    pub fn begin_turn(
        &self,
        messages: &mut [LlmMessage],
        user_input: Option<&serde_json::Value>,
    ) -> Option<String> {
        // 展示快照只在这里借用一次，避免整轮执行都保留文本附件。
        let anchor_id = self.save_last_user_msg(messages, user_input)?;
        if let Err(e) = self
            .conv_db
            .begin_turn_state(&self.conversation_id, &anchor_id)
        {
            // 记录失败不阻断任务：只是这一回合没有收尾状态可查（前端回落按
            // 形态判定，与改动前一致）。
            log::warn!(
                "begin_turn: failed to mark turn state for {} ({}): {}",
                self.conversation_id,
                anchor_id,
                e
            );
        }
        Some(anchor_id)
    }

    /// 回合收尾：把终态写到锚点行上。
    ///
    /// `anchor_id` = `begin_turn` 返回的行 id（任务上记的那个）。锚点行可能
    /// 已被回滚删除 → 无操作（回合都没了）。写失败只记日志：库问题不该改变
    /// 任务的终态与界面表现。
    pub fn end_turn(&self, anchor_id: &str, state: TurnState) {
        match self.conv_db.set_message_turn_state(anchor_id, state) {
            Ok(true) => {}
            Ok(false) => log::debug!(
                "end_turn: anchor row {} 已不存在（会话 {}），跳过写入 {:?}",
                anchor_id,
                self.conversation_id,
                state
            ),
            Err(e) => log::warn!(
                "end_turn: failed to record {:?} for {} ({}): {}",
                state,
                self.conversation_id,
                anchor_id,
                e
            ),
        }
    }

    /// 快照引用只存到消息图片列，保证分叉、同步和撤回都沿用同一份引用。
    pub fn save_tool_msg(&self, message: &LlmMessage, result: Option<&str>) -> Option<String> {
        let images = message
            .image_paths
            .as_ref()
            .and_then(|p| serde_json::to_string(p).ok());
        self.conv_db
            .insert_message(
                &self.conversation_id,
                "tool",
                &message.content,
                &Utc::now().to_rfc3339(),
                result,
                None,
                images.as_deref(),
                None,
            )
            .ok()
            .map(|(id, _)| id)
    }

    /// 持久化一条消息；返回 DB row id（`messages.id`，压缩定位锚点）。
    /// 调用方负责把它回填到对应 `LlmMessage.db_id`。
    pub fn save_msg(
        &self,
        role: &str,
        content: &str,
        tool_result_json: Option<&str>,
        reasoning: Option<&str>,
    ) -> Option<String> {
        self.conv_db
            .insert_message(
                &self.conversation_id,
                role,
                content,
                &Utc::now().to_rfc3339(),
                tool_result_json,
                reasoning,
                None,
                None,
            )
            .ok()
            .map(|(id, _)| id)
    }

    /// 把 Responses 协议的「回程票」挂到刚落库的助手消息上（没有票就什么都不做）。
    /// 写失败只记日志：丢一张票只是让模型接不上那一步的思考，不该改变任务走向。
    pub fn attach_provider_output(&self, message: &LlmMessage) {
        let (Some(db_id), Some(output)) =
            (message.db_id.as_deref(), message.provider_output.as_deref())
        else {
            return;
        };
        if let Err(e) = self.conv_db.set_message_provider_output(db_id, output) {
            log::warn!("写入回程票失败（消息 {}）: {}", db_id, e);
        }
    }

    /// 作废回程票（密文被服务端拒绝后）：内存里的与库里的都清掉。不清的话，之后
    /// 每个请求都会把同一批被拒的票再发一遍、再被拒一次。
    pub fn invalidate_provider_outputs(&self, messages: &mut [LlmMessage], db_ids: &[String]) {
        if db_ids.is_empty() {
            return;
        }
        for message in messages.iter_mut() {
            if message.db_id.as_ref().is_some_and(|id| db_ids.contains(id)) {
                message.provider_output = None;
            }
        }
        if let Err(e) = self.conv_db.clear_provider_outputs(db_ids) {
            log::warn!("作废回程票失败: {}", e);
        }
    }

    /// 提交一次上下文压缩到会话库（压缩由 LLM 完成后、splice 之外的结构化落库）。
    ///
    /// 算法（统一 id 指针 / 手动队尾，取代位置数数与指纹验证）：
    /// 1. 定位（[`ConversationDb::locate_compaction_tail`] 单事务完成，不读
    ///    全量历史正文）：`tail_db_id` 有值（自动压缩）按 id 查被压区间末条；
    ///    `None`（**手动压缩 = 队尾语义**，本会话消息可能没有 db_id）取最后一行
    ///    （卡片 = 对话末尾，与前端队尾追加位置严格一致）；
    /// 2. 吸收：定位行**之前最近一张**压缩卡（恒单卡——旧卡已被吸收）删除；
    /// 3. 提交：插入新卡片，`created_at` / `timestamp` 取**定位行**的值 →
    ///    `load_messages` 行序 = 原文 + 卡片紧贴被压区间末尾（保留尾部之前 /
    ///    手动为对话末尾），前端按"最后一张卡之前"屏蔽请求。
    ///
    /// 返回是否真正提交（false = 行不存在 / 库为空 / 失败；**不落任何卡片**，
    /// 原文完整保留）。
    pub fn persist_compaction(&self, outcome: &CompactionOutcome) -> bool {
        let located = match self.conv_db.locate_compaction_tail(
            &self.conversation_id,
            outcome.tail_db_id.as_deref(),
            COMPACTION_CARD_PREFIX,
        ) {
            Ok(r) => r,
            Err(e) => {
                log::warn!(
                    "persist_compaction: locate failed for {}: {}",
                    self.conversation_id,
                    e
                );
                return false;
            }
        };
        let Some((created_at, timestamp, remove_card_id)) = located else {
            log::warn!(
                "persist_compaction: tail row {:?} not found for {} (empty conversation?); skipping persist",
                outcome.tail_db_id,
                self.conversation_id,
            );
            return false;
        };
        // 吸收：定位行之前最近一张旧压缩卡（恒单卡——只留最新一张）
        let remove_card_ids: Vec<String> = remove_card_id.into_iter().collect();

        let card_content = format!(
            "{COMPACTION_CARD_PREFIX}已整理 {} 条历史消息（约 {} tokens）\n\n{}",
            outcome.shadowed_messages, outcome.shadowed_tokens, outcome.summary
        );

        if let Err(e) = self.conv_db.commit_compaction(
            &self.conversation_id,
            &remove_card_ids,
            &card_content,
            &created_at,
            &timestamp,
        ) {
            log::warn!(
                "persist_compaction: commit failed for {}: {}",
                self.conversation_id,
                e
            );
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::context::CompactionOutcome;
    use crate::agent::conversation::StoredMessage;

    /// 构造 outcome：`tail_db_id` 指向 DB 中最后保存的（第 `shadowed_messages` 条）
    /// 消息行 id——模拟压缩"被压区间末条"。
    fn outcome_with_tail(shadowed_messages: usize, rows: &[StoredMessage]) -> CompactionOutcome {
        CompactionOutcome {
            shadowed_messages,
            shadowed_tokens: 100,
            tail_db_id: Some(rows[shadowed_messages - 1].id.clone()),
            summary: "## Primary Request\n- s".into(),
        }
    }

    fn tool_result_json(id: &str) -> Option<String> {
        Some(
            serde_json::json!({
                "id": id, "name": "cmd", "arguments": {},
                "risk_level": "LowRisk", "summary": "s", "success": true, "blocked": false
            })
            .to_string(),
        )
    }

    #[test]
    fn id_only_saves_preserve_output_metadata_and_snapshot_paths() {
        let db = std::sync::Arc::new(ConversationDb::in_memory().unwrap());
        let conv = db.create_conversation("conn", "output").unwrap();
        let persister = ConversationPersister::new(db.clone(), conv.id.clone());
        let calls = tool_result_json("cmd").unwrap();
        let body = "完整命令输出🙂\r\n".repeat(64 * 1024) + "末行无换行";
        let assistant = persister
            .save_msg("assistant", "准备", Some(&calls), Some("思考"))
            .unwrap();
        let mut tool = LlmMessage::assistant(body);
        tool.role = LlmRole::Tool;
        tool.image_paths = Some(vec!["conv/original.png".into()]);
        let result = persister.save_tool_msg(&tool, Some(&calls)).unwrap();
        let rows = db.load_messages(&conv.id).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, assistant);
        assert_eq!(rows[0].reasoning_content.as_deref(), Some("思考"));
        assert_eq!(rows[0].tool_calls_json.as_ref(), Some(&calls));
        assert_eq!(rows[1].id, result);
        assert_eq!(rows[1].role, "tool");
        assert_eq!(rows[1].content.as_bytes(), tool.content.as_bytes());
        assert_eq!(rows[1].tool_calls_json.as_ref(), Some(&calls));
        assert_eq!(
            rows[1].image_paths_json.as_deref(),
            Some(r#"["conv/original.png"]"#)
        );
    }

    /// Responses 的回程票：落库后挂上去、再读回来还在；被拒作废后内存与库里都没了。
    /// 没落库（没有 `db_id`）的消息挂不上去，是空操作。
    #[test]
    fn provider_output_attaches_after_save_and_is_invalidated_on_demand() {
        let db = std::sync::Arc::new(ConversationDb::in_memory().expect("db"));
        let conv = db.create_conversation("conn_1", "Ticket").expect("create");
        let persister = ConversationPersister::new(db.clone(), conv.id.clone());

        let mut msg = LlmMessage::assistant("我看看");
        msg.provider_output = Some(r#"{"model":"m","items":[]}"#.into());
        persister.attach_provider_output(&msg);
        {
            let rows = db.load_messages(&conv.id).expect("load");
            assert!(rows.is_empty(), "没落库就没有行可写");
        }

        msg.db_id = persister.save_msg("assistant", &msg.content, None, None);
        persister.attach_provider_output(&msg);
        let row = db.load_messages(&conv.id).expect("load").remove(0);
        assert_eq!(row.provider_output_json, msg.provider_output);

        // 作废：内存里的票清掉，库里的也清掉
        let mut messages = vec![msg];
        persister.invalidate_provider_outputs(&mut messages, std::slice::from_ref(&row.id));
        assert!(messages[0].provider_output.is_none());
        let row = db.load_messages(&conv.id).expect("load").remove(0);
        assert!(row.provider_output_json.is_none());
        // 没有票的消息：空操作，不报错
        persister.attach_provider_output(&messages[0]);
    }

    /// 回合开始/收尾这一对：落库 user 消息 → 锚点标 running → 收尾写终态。
    /// 顺带钉住两个边界：没有可锚定的 user 消息（空 prompt 且无图）不记录状态；
    /// 锚点行被删（回滚）后收尾不炸。
    #[test]
    fn begin_and_end_turn_record_state_on_the_user_row() {
        let db = std::sync::Arc::new(ConversationDb::in_memory().expect("db"));
        let conv = db.create_conversation("conn_1", "Test").expect("create");
        let persister = ConversationPersister::new(db.clone(), conv.id.clone());

        let mut messages = vec![
            LlmMessage::user("第一轮"),
            LlmMessage::assistant("好的"),
            LlmMessage::user("第二轮"),
        ];
        let anchor = persister.begin_turn(&mut messages, None).expect("anchor");
        // 锚点 = 落库的最后一条 user 消息（回合首条 user），并回填 db_id
        assert_eq!(messages[2].db_id.as_deref(), Some(anchor.as_str()));
        let rows = db.load_messages(&conv.id).expect("load");
        assert_eq!(rows.len(), 1, "只落最后一条 user 消息");
        assert_eq!(rows[0].content, "第二轮");
        assert_eq!(rows[0].turn_state.as_deref(), Some("running"));

        persister.end_turn(&anchor, TurnState::Cancelled);
        let rows = db.load_messages(&conv.id).expect("load");
        assert_eq!(rows[0].turn_state.as_deref(), Some("cancelled"));

        // 锚点被回滚删除 → 收尾静默跳过（不 panic、不影响其它行）
        db.delete_messages_from_timestamp(&conv.id, &rows[0].timestamp)
            .expect("rollback");
        persister.end_turn(&anchor, TurnState::Completed);
        assert!(db.load_messages(&conv.id).expect("load").is_empty());
    }

    #[test]
    fn paths_only_this_turn_keeps_cached_images_out_of_requests_even_if_saving_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cached-images.db");
        let db = std::sync::Arc::new(ConversationDb::new(&path).unwrap());
        let conv = db.create_conversation("conn", "仅路径").unwrap();
        let persister = ConversationPersister::new(db.clone(), conv.id.clone());
        let input = serde_json::json!({
            "imageOriginalPaths": ["/tmp/a.png"], "imagePathsOnlyThisTurn": true
        });
        let with_image = || {
            let mut msg = LlmMessage::user("[image] 图片 1：本机原始路径：/tmp/a.png");
            msg.image_paths = Some(vec!["conv/cache.webp".into()]);
            msg
        };
        let mut messages = [with_image(), LlmMessage::assistant("收到"), with_image()];
        persister.begin_turn(&mut messages, Some(&input)).unwrap();
        assert!(messages[0].image_paths.is_some());
        let rows = db.load_messages(&conv.id).unwrap();
        assert_eq!(
            rows[0].image_paths_json.as_deref(),
            Some(r#"["conv/cache.webp"]"#)
        );
        assert!(
            messages[2].image_paths.is_none(),
            "重载历史不能改变执行中的请求"
        );

        rusqlite::Connection::open(path)
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER reject_insert BEFORE INSERT ON messages
                BEGIN SELECT RAISE(ABORT, 'write failed'); END;",
            )
            .unwrap();
        let mut retry = [with_image()];
        assert!(persister.begin_turn(&mut retry, Some(&input)).is_none());
        assert!(retry[0].image_paths.is_none());
    }

    #[test]
    fn user_input_metadata_is_saved_with_the_turn_and_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("attachments.db");
        let db = std::sync::Arc::new(ConversationDb::new(&path).unwrap());
        let conv = db.create_conversation("conn_1", "附件").unwrap();
        let content = "分析\n\n===== 文件名: app.log =====\n完整日志\n\n";
        let input = serde_json::json!({
            "version": 1, "text": "分析", "textAttachments": [
                {"id": "f1", "name": "app.log", "content": "完整日志\n\n", "size": 14}
            ]
        });
        let persister = ConversationPersister::new(db.clone(), conv.id.clone());
        let mut message = LlmMessage::user(content);
        message.image_paths = Some(vec!["images/one.png".into()]);
        let mut messages = vec![
            LlmMessage::user("旧轮"),
            LlmMessage::assistant("好的"),
            message,
        ];
        let anchor = persister.begin_turn(&mut messages, Some(&input)).unwrap();
        persister.end_turn(&anchor, TurnState::Completed);
        // 元数据不参与模型文本拼装，文件全文仍在 user.content，且只保存本轮 user。
        assert_eq!(messages[2].content, content);
        let rows = db.load_messages(&conv.id).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].content, content);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(rows[0].user_input_json.as_deref().unwrap())
                .unwrap(),
            input
        );
        assert_eq!(
            rows[0].image_paths_json.as_deref(),
            Some(r#"["images/one.png"]"#)
        );
        drop(persister);
        drop(db);

        let reopened = ConversationDb::new(&path).unwrap();
        let rows = reopened.load_messages(&conv.id).unwrap();
        assert_eq!(rows[0].content, content);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(rows[0].user_input_json.as_deref().unwrap())
                .unwrap(),
            input
        );
        assert_eq!(rows[0].turn_state.as_deref(), Some("completed"));
    }

    #[test]
    fn job_notices_do_not_inherit_user_attachment_metadata() {
        let db = std::sync::Arc::new(ConversationDb::in_memory().unwrap());
        let conv = db.create_conversation("conn_1", "作业").unwrap();
        let persister = ConversationPersister::new(db.clone(), conv.id.clone())
            .with_prompt_origin(PromptOrigin::JobNotice);
        let input = serde_json::json!({"version":1,"text":"旧草稿","textAttachments":[]});
        let mut messages = vec![LlmMessage::user("作业完成")];
        persister.begin_turn(&mut messages, Some(&input)).unwrap();
        let rows = db.load_messages(&conv.id).unwrap();
        assert_eq!(rows[0].role, ROLE_NOTICE);
        assert_eq!(rows[0].content, "作业完成");
        assert!(rows[0].user_input_json.is_none());
    }

    /// 没有可锚定的 user 消息（空 prompt 且无图）→ 不记录收尾状态，
    /// 前端回落按消息形态判定（与改动前完全一致）。
    #[test]
    fn begin_turn_without_user_message_records_nothing() {
        let db = std::sync::Arc::new(ConversationDb::in_memory().expect("db"));
        let conv = db.create_conversation("conn_1", "Test").expect("create");
        let persister = ConversationPersister::new(db.clone(), conv.id.clone());

        let mut messages = vec![LlmMessage::assistant("上一轮的收尾文本")];
        assert!(persister.begin_turn(&mut messages, None).is_none());
        assert!(db.load_messages(&conv.id).expect("load").is_empty());

        let mut empty = vec![LlmMessage::user("")];
        assert!(persister.begin_turn(&mut empty, None).is_none());
        assert!(db.load_messages(&conv.id).expect("load").is_empty());
    }

    #[test]
    fn persist_compaction_locates_by_tail_id_and_keeps_originals() {
        let db = std::sync::Arc::new(ConversationDb::in_memory().expect("db"));
        let conv = db.create_conversation("conn_1", "Test").expect("create");
        db.save_message(&conv.id, "user", "u1", "2026-01-01T00:00:00Z", None, None)
            .expect("m1");
        db.save_message(
            &conv.id,
            "assistant",
            "a1",
            "2026-01-01T00:00:01Z",
            None,
            None,
        )
        .expect("m2");
        db.save_message(
            &conv.id,
            "tool",
            "out",
            "2026-01-01T00:00:02Z",
            tool_result_json("X1").as_deref(),
            None,
        )
        .expect("m3");
        db.save_message(&conv.id, "user", "u2", "2026-01-01T00:00:03Z", None, None)
            .expect("m4");

        let rows = db.load_messages(&conv.id).expect("load");
        let persister = ConversationPersister::new(db.clone(), conv.id.clone());
        let ok = persister.persist_compaction(&outcome_with_tail(3, &rows));
        assert!(ok, "id 指针命中 → 应提交");

        // 原文全保留；卡片紧贴被压区间末条（第 3 条）之后、保留尾部之前
        let after = db.load_messages(&conv.id).expect("load");
        assert_eq!(after.len(), 5);
        assert_eq!(after[0].content, "u1");
        assert_eq!(after[1].content, "a1");
        assert_eq!(after[2].content, "out");
        assert!(after[3].content.starts_with(COMPACTION_CARD_PREFIX));
        assert_eq!(after[3].content.contains("3 条历史消息"), true);
        assert_eq!(after[4].content, "u2");
    }

    #[test]
    fn persist_compaction_manual_tail_none_anchors_to_last_row() {
        // 手动压缩（tail_db_id = None）→ 队尾语义：卡片插在最后一行之后；
        // 全新会话（本会话消息无 db_id）也能落库。
        let db = std::sync::Arc::new(ConversationDb::in_memory().expect("db"));
        let conv = db.create_conversation("conn_1", "Test").expect("create");
        db.save_message(&conv.id, "user", "u1", "2026-01-01T00:00:00Z", None, None)
            .expect("m1");
        db.save_message(
            &conv.id,
            "assistant",
            "a1",
            "2026-01-01T00:00:01Z",
            None,
            None,
        )
        .expect("m2");
        db.save_message(&conv.id, "user", "u2", "2026-01-01T00:00:02Z", None, None)
            .expect("m3");

        let persister = ConversationPersister::new(db.clone(), conv.id.clone());
        let outcome = CompactionOutcome {
            shadowed_messages: 3,
            shadowed_tokens: 100,
            tail_db_id: None, // 手动队尾
            summary: "## Primary Request\n- s".into(),
        };
        let ok = persister.persist_compaction(&outcome);
        assert!(ok, "手动队尾 → 应提交");

        let after = db.load_messages(&conv.id).expect("load");
        assert_eq!(after.len(), 4);
        assert_eq!(after[0].content, "u1");
        assert_eq!(after[1].content, "a1");
        assert_eq!(after[2].content, "u2");
        assert!(
            after[3].content.starts_with(COMPACTION_CARD_PREFIX),
            "卡片在队尾"
        );
    }

    #[test]
    fn persist_compaction_manual_tail_absorbs_previous_card() {
        // 手动二次压缩：吸收最后一行之前最近一张旧卡（恒单卡）
        let db = std::sync::Arc::new(ConversationDb::in_memory().expect("db"));
        let conv = db.create_conversation("conn_1", "Test").expect("create");
        db.save_message(&conv.id, "user", "u1", "2026-01-01T00:00:00Z", None, None)
            .expect("m1");
        db.save_message(
            &conv.id,
            "assistant",
            "a1",
            "2026-01-01T00:00:01Z",
            None,
            None,
        )
        .expect("m2");
        db.save_message(&conv.id, "user", "u2", "2026-01-01T00:00:02Z", None, None)
            .expect("m3");

        // 第一次手动压缩 → [u1, a1, u2, 卡]
        let persister = ConversationPersister::new(db.clone(), conv.id.clone());
        let first = CompactionOutcome {
            shadowed_messages: 3,
            shadowed_tokens: 100,
            tail_db_id: None,
            summary: "s1".into(),
        };
        assert!(persister.persist_compaction(&first));
        let mid = db.load_messages(&conv.id).expect("load");
        assert_eq!(mid.len(), 4);
        let first_card_id = mid[3].id.clone();

        // 第二次手动压缩（又有新消息）→ [u1, a1, u2, 新卡]（旧卡被吸收）
        db.save_message(&conv.id, "user", "u3", "2026-01-01T00:00:03Z", None, None)
            .expect("m4");
        let second = CompactionOutcome {
            shadowed_messages: 4,
            shadowed_tokens: 200,
            tail_db_id: None,
            summary: "s2".into(),
        };
        assert!(persister.persist_compaction(&second));
        let after = db.load_messages(&conv.id).expect("load");
        assert_eq!(after.len(), 5); // 原文 4 + 新卡
        assert!(!after.iter().any(|r| r.id == first_card_id), "旧卡被吸收");
        assert!(after[4].content.starts_with(COMPACTION_CARD_PREFIX));
        assert!(after[4].content.contains("4 条历史消息"));
    }

    #[test]
    fn persist_compaction_empty_db_manual_tail_skips() {
        // 防御：库为空时手动队尾无锚点 → 跳过落库
        let db = std::sync::Arc::new(ConversationDb::in_memory().expect("db"));
        let conv = db.create_conversation("conn_1", "Test").expect("create");

        let persister = ConversationPersister::new(db.clone(), conv.id.clone());
        let outcome = CompactionOutcome {
            shadowed_messages: 1,
            shadowed_tokens: 100,
            tail_db_id: None,
            summary: "s".into(),
        };
        let ok = persister.persist_compaction(&outcome);
        assert!(!ok);
        assert!(db.load_messages(&conv.id).expect("load").is_empty());
    }

    #[test]
    fn persist_compaction_unknown_tail_id_skips() {
        let db = std::sync::Arc::new(ConversationDb::in_memory().expect("db"));
        let conv = db.create_conversation("conn_1", "Test").expect("create");
        db.save_message(&conv.id, "user", "u1", "2026-01-01T00:00:00Z", None, None)
            .expect("m1");

        let persister = ConversationPersister::new(db.clone(), conv.id.clone());
        // tail id 指向不存在的行（如被回滚删除）→ 跳过落库，原文保留
        let outcome = CompactionOutcome {
            shadowed_messages: 1,
            shadowed_tokens: 100,
            tail_db_id: Some("ghost-row".into()),
            summary: "s".into(),
        };
        let ok = persister.persist_compaction(&outcome);
        assert!(!ok);
        let after = db.load_messages(&conv.id).expect("load");
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].content, "u1");
    }

    #[test]
    fn persist_compaction_absorbs_previous_card() {
        let db = std::sync::Arc::new(ConversationDb::in_memory().expect("db"));
        let conv = db.create_conversation("conn_1", "Test").expect("create");
        db.save_message(&conv.id, "user", "u1", "2026-01-01T00:00:00Z", None, None)
            .expect("m1");
        db.save_message(
            &conv.id,
            "assistant",
            "a1",
            "2026-01-01T00:00:01Z",
            None,
            None,
        )
        .expect("m2");
        db.save_message(&conv.id, "user", "u2", "2026-01-01T00:00:02Z", None, None)
            .expect("m3");
        db.save_message(
            &conv.id,
            "assistant",
            "a2",
            "2026-01-01T00:00:03Z",
            None,
            None,
        )
        .expect("m4");

        // 第一次压缩：压 2 条（u1, a1），卡片插在 a1 后
        let rows = db.load_messages(&conv.id).expect("load");
        let persister = ConversationPersister::new(db.clone(), conv.id.clone());
        assert!(persister.persist_compaction(&outcome_with_tail(2, &rows)));
        let mid = db.load_messages(&conv.id).expect("load");
        assert_eq!(mid.len(), 5); // u1 a1 卡 u2 a2
        let card_id = mid[2].id.clone();

        // 第二次压缩：压到 a2（含旧卡）→ 旧卡被吸收，新卡在 a2 后
        let rows2 = db.load_messages(&conv.id).expect("load");
        let ok = persister.persist_compaction(&outcome_with_tail(5, &rows2));
        assert!(ok);
        let after = db.load_messages(&conv.id).expect("load");
        // u1 a1 u2 a2 卡（旧卡被删除）
        assert_eq!(after.len(), 5);
        assert!(after[4].content.starts_with(COMPACTION_CARD_PREFIX));
        assert!(!after.iter().any(|r| r.id == card_id), "旧卡应被吸收删除");
    }

    #[test]
    fn persist_compaction_row_shortage_no_longer_needed() {
        // 回归锚点：旧 count-walk 的"行数不足"防御已由 tail_db_id 定位取代——
        // 只要 id 指向存在的行，即使 shadowed_messages 描述与实际行数不一致也照常落库。
        let db = std::sync::Arc::new(ConversationDb::in_memory().expect("db"));
        let conv = db.create_conversation("conn_1", "Test").expect("create");
        db.save_message(&conv.id, "user", "u1", "2026-01-01T00:00:00Z", None, None)
            .expect("m1");
        db.save_message(&conv.id, "user", "u2", "2026-01-01T00:00:01Z", None, None)
            .expect("m2");

        let rows = db.load_messages(&conv.id).expect("load");
        let persister = ConversationPersister::new(db.clone(), conv.id.clone());
        let ok = persister.persist_compaction(&outcome_with_tail(2, &rows));
        assert!(ok);
        let after = db.load_messages(&conv.id).expect("load");
        assert_eq!(after.len(), 3);
        assert!(after[2].content.starts_with(COMPACTION_CARD_PREFIX));
    }

    #[test]
    fn first_title_uses_checked_body_without_quoted_text_or_files() {
        let db = std::sync::Arc::new(ConversationDb::in_memory().unwrap());
        for (input, expected) in [
            (
                serde_json::json!({"text":"  改写后  ", "pluginRewritten":true}),
                "改写后",
            ),
            (
                serde_json::json!({"text":"", "textAttachments":[{"name":"说明.txt","content":"正文"}]}),
                "说明.txt",
            ),
            (
                serde_json::json!({"text":"", "skills":[{"name":"调研"}]}),
                "调研",
            ),
            (
                serde_json::json!({"text":"", "imageOriginalPaths":["/private/image.png"]}),
                "[image]",
            ),
        ] {
            let conv = db.create_conversation("host", "新会话").unwrap();
            let persister = ConversationPersister::new(db.clone(), conv.id.clone());
            persister.update_title_from_first_user_msg(
                &[LlmMessage::user("卡片引用及文件信息")],
                Some(&input),
            );
            assert_eq!(
                db.get_conversation(&conv.id).unwrap().unwrap().title,
                expected
            );
        }
    }

    #[test]
    fn update_title_from_first_user_msg_only_updates_when_default() {
        let db = std::sync::Arc::new(ConversationDb::in_memory().expect("db"));
        let conv = db.create_conversation("conn_1", "新会话").expect("create");
        let persister = ConversationPersister::new(db.clone(), conv.id.clone());

        let messages = vec![
            LlmMessage::user("第一句话，应该作为会话名"),
            LlmMessage::assistant("回复"),
            LlmMessage::user("第二句话，不应该覆盖会话名"),
        ];

        persister.update_title_from_first_user_msg(
            &messages,
            Some(&serde_json::json!({"text":"最后一条"})),
        );
        let loaded = db.get_conversation(&conv.id).unwrap().unwrap();
        assert_eq!(loaded.title, "第一句话，应该作为会话名");

        // 再次触发（包含更多用户消息），标题保持第一句，不会被最后一句覆盖
        persister.update_title_from_first_user_msg(&messages, None);
        let loaded2 = db.get_conversation(&conv.id).unwrap().unwrap();
        assert_eq!(loaded2.title, "第一句话，应该作为会话名");
    }
}
