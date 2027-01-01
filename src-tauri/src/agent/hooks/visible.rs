//! 只为获得独立正文授权的组合构造快照。输入只取编辑框正文，助手只取已上屏文字。
//! 没有可核验来源的行保留空位，调用方无需按内容猜原始下标。

use serde::{de::IgnoredAny, Deserialize};

use super::{intercepted, strip_thinking_tags, typed_range, LlmMessage, LlmRole, LoopOutcome};
use crate::agent::conversation::ConversationDb;

/// 与前端 userInput.hasUserInputSection 对齐。老版本会把附件/卡片直接拼入正文；
/// 没有元数据时只可整体排除，不从标记推断附件结束位置。
fn has_sections(text: &str) -> bool {
    text.lines().any(|line| {
        [
            "===== 文件名: ",
            "===== 文件: ",
            "===== 本机文件（仅路径）: ",
            "===== 本机文件夹（仅路径）: ",
            "===== 用户指定使用的 Skill: ",
            "[image] 图片 ",
            "（这是对你刚才放的建议卡片「",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix))
    })
}

/// 宿主凭据、句柄等字段从未加入投影。另行拦住正文中可识别的凭据格式，
/// 但无法从普通自然语言中判断一段任意字符是否为用户自己输入的密码。
pub(in crate::agent) fn shareable(text: &str) -> bool {
    if has_sections(text) || super::contains_credentials_or_private_address(text) {
        return false;
    }
    !text.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        if lower.contains("-----begin ") && lower.contains("private key-----")
            || lower.contains("bearer ")
            || lower.contains("data:") && lower.contains(";base64,")
            || lower
                .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
                .any(|word| {
                    ["sk-", "ghp_", "github_pat_", "xoxb-", "xoxp-"]
                        .iter()
                        .any(|prefix| word.starts_with(prefix) && word.len() >= prefix.len() + 8)
                })
        {
            return true;
        }
        lower.split_inclusive([':', '=']).any(|part| {
            if !part.ends_with([':', '=']) {
                return false;
            }
            let field = part[..part.len() - 1]
                .trim_end_matches([' ', '\t', '\'', '"'])
                .rsplit(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
                .next()
                .unwrap_or_default();
            super::private_field(field)
        })
    })
}

/// 同一份公开正文供改写和引擎判断。整段检查后才能截断或分配插件输入。
pub(super) fn public_input(text: &str) -> (&str, bool) {
    if shareable(text) {
        (text, true)
    } else {
        ("[已隐藏]", false)
    }
}

// UTF-8 缓冲区按 JSON 编码计费，跨字符切分或用原字节数会把引号和换行切坏。
pub(super) fn prefix_len(text: &str, budget: usize) -> usize {
    let mut left = budget;
    for (start, ch) in text.char_indices() {
        let cost = match ch {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{0008}' | '\u{000c}' => 2,
            '\u{0000}'..='\u{001f}' => 6,
            _ => ch.len_utf8(),
        };
        if cost > left {
            return start;
        }
        left -= cost;
    }
    text.len()
}

/// 展示快照可能带有很大的附件。这里只核对边界，附件对象直接跳过，
/// 不为其中的文件、路径和技能内容再分配一份内存。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InputBounds {
    version: u32,
    text: String,
    reply_to: Option<Reply>,
    #[serde(default)]
    text_attachments: Vec<IgnoredAny>,
    #[serde(default)]
    image_original_paths: Vec<IgnoredAny>,
    #[serde(default)]
    skills: Vec<IgnoredAny>,
}

#[derive(Deserialize)]
struct Reply {
    question: String,
}

fn user_text<'a>(prompt: &'a str, metadata: Option<&[u8]>) -> Option<&'a str> {
    let text = if let Some(raw) = metadata {
        let bounds: InputBounds = serde_json::from_slice(raw).ok()?;
        if bounds.version != 1 {
            return None;
        }
        let sections = !bounds.text_attachments.is_empty()
            || !bounds.image_original_paths.is_empty()
            || !bounds.skills.is_empty();
        let question = bounds.reply_to.as_ref().map(|r| r.question.as_str());
        &prompt[typed_range(prompt, &bounds.text, question, sections)?]
    } else {
        prompt
    };
    (!text.trim().is_empty() && shareable(text)).then_some(text)
}

pub(in crate::agent) fn messages(
    db: &ConversationDb,
    conversation_id: &str,
    messages: &[LlmMessage],
    completed_only: bool,
) -> Result<Vec<Option<String>>, LoopOutcome> {
    if messages.is_empty() {
        return Ok(Vec::new());
    }
    let mut visible = db
        .projected_text(conversation_id, messages, completed_only, user_text)
        .map_err(|_| intercepted("无法核对可分享的对话正文，请重试".into()))?;
    for (slot, message) in visible.iter_mut().zip(messages) {
        if message.role == LlmRole::Assistant {
            if let Some(text) = slot.take() {
                let text = strip_thinking_tags(&text);
                *slot = (!text.trim().is_empty() && shareable(&text)).then_some(text);
            }
        }
    }
    Ok(visible)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::task::TurnState;
    use serde_json::json;

    #[test]
    fn attachments_and_obvious_credentials_are_not_ordinary_text() {
        for text in [
            "Authorization: Bearer test-only",
            "password = local-test",
            r#"{"api_key":"test-only"}"#,
            "连接 postgres://user:pass@example.invalid/path",
            "OPENAI_API_KEY=test-only",
            "sk-test-123456",
            "-----BEGIN OPENSSH PRIVATE KEY-----\nnot-a-key",
            "data:image/png;base64,ZmFrZQ==",
            "正文\n\n===== 文件名: old.txt =====\n旧版内联附件",
            "正文\n\n===== 用户指定使用的 Skill: old =====\n旧版技能",
            "正文\n\n[image] 图片 1：本机原始路径：private.png",
        ] {
            assert!(user_text(text, None).is_none());
        }
        assert_eq!(
            user_text("请给我看说明文档", None),
            Some("请给我看说明文档")
        );
        let mut input = json!({"version":1,"text":"问题", "textAttachments":[{"name":"data"}]});
        let prompt = "问题\n\n===== 文件名: data =====\n附件里的 password = fake";
        assert_eq!(
            user_text(prompt, Some(&serde_json::to_vec(&input).unwrap())),
            Some("问题")
        );
        input["text"] = json!("错误");
        assert!(user_text(prompt, Some(&serde_json::to_vec(&input).unwrap())).is_none());
        input["text"] = json!("问题");
        input["version"] = json!(2);
        assert!(user_text(prompt, Some(&serde_json::to_vec(&input).unwrap())).is_none());
    }

    #[test]
    fn history_requires_verified_roles_turns_and_snapshot_content_without_tool_rows() {
        let db = ConversationDb::in_memory().unwrap();
        let chat = db.create_conversation("local", "test").unwrap();
        let other = db.create_conversation("local", "private").unwrap();
        let row = |role: &str, text: &str, state: Option<TurnState>, metadata: Option<&str>| {
            let (id, _) = db
                .insert_message(
                    &chat.id,
                    role,
                    text,
                    "2026-01-01T00:00:00Z",
                    None,
                    Some("隐藏推理"),
                    None,
                    metadata,
                )
                .unwrap();
            if let Some(state) = state {
                db.set_message_turn_state(&id, state).unwrap();
            }
            let mut message = match role {
                "assistant" => LlmMessage::assistant(text),
                _ => LlmMessage::user(text),
            };
            message.db_id = Some(id);
            message.provider_output = Some("private-ticket".into());
            message
        };
        let mut fixture = vec![
            row("user", "已完成问题", Some(TurnState::Completed), None),
            row("assistant", "可见<think>不可见</think>回答", None, None),
            row("user", "未完成问题", Some(TurnState::Running), None),
            row("user", "补问", None, None),
            row("notice", "作业通知", Some(TurnState::Completed), None),
            row("user", "错误元数据", Some(TurnState::Completed), Some("{")),
            row("tool", "工具输出", None, None),
            LlmMessage::user("没有来源"),
            LlmMessage::system("私有配置"),
            row("assistant", "原内容", None, None),
        ];
        fixture.last_mut().unwrap().content = "篡改的消息".into();
        let old = messages(&db, &chat.id, &fixture, true).ok().unwrap();
        assert_eq!(old.len(), fixture.len());
        assert_eq!(old[0].as_deref(), Some("已完成问题"));
        assert_eq!(old[1].as_deref(), Some("可见回答"));
        assert!(old[2..].iter().all(Option::is_none));
        let latest = messages(&db, &chat.id, &fixture, false).ok().unwrap();
        assert_eq!(latest[2].as_deref(), Some("未完成问题"));
        assert!(latest[3..].iter().all(Option::is_none));
        let absent = messages(&db, &other.id, &fixture, false).ok().unwrap();
        assert!(absent.iter().all(Option::is_none));
    }
}
