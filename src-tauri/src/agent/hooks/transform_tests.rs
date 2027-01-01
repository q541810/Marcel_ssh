//! 测试用 WAT 在内存中逐字节核对收到的 input，遇到额外字段或原文直接失败。
//! 只装入本测试的空目录，历史使用内存库，不创建模型、网络、账号或密钥。
use std::sync::Arc;

use super::*;
use crate::agent::context::meter::{self, ToolSchema};
use crate::agent::conversation::ConversationDb;
use crate::agent::system_prompt::build_system_prompt;
use crate::agent::task::{AgentMode, TurnState};
use crate::agent::templates::TemplateManager;
use crate::agent::tools::{PromptSection, ToolAudience};
use crate::llm::provider::ToolCall;
use crate::plugins::{test_plugin_bundle, Change, Installed, PluginManager, ProviderKind};

fn prompt(mode: &AgentMode, image: bool) -> String {
    let mut tools = std::collections::BTreeSet::new();
    if image {
        tools.insert(PromptSection::ViewImage);
    }
    build_system_prompt(
        &TemplateManager,
        "private-session",
        false,
        &tools,
        "用户附加指令-121\n## 风格\n正文中的标题",
        mode,
        ToolAudience::Main,
        &[],
        "记忆-161\n## 语言\n另一个同名标题",
    )
    .unwrap()
}

#[test]
fn only_builtin_style_can_be_reordered_or_removed_on_each_mode() {
    let parse = |value| serde_json::from_value::<PromptDecision>(value).unwrap();
    for mode in [AgentMode::Agent, AgentMode::Plan, AgentMode::Auto] {
        for image in [false, true] {
            let original = prompt(&mode, image);
            let style = StyleSections::in_prompt(&original).unwrap();
            assert!(StyleSections::in_prompt(&format!("## 语言\n冒充\n{original}")).is_none());
            let template = &original[style.range];
            assert!(template.contains("## 语言") && template.contains("## 风格"));
            for protected in [
                "规则优先级",
                "主动性",
                "风险分级",
                "查看图片",
                "附加指令",
                "记忆-161",
            ] {
                assert!(!template.contains(protected));
            }
        }
    }
    let available = || {
        vec![
            Section {
                id: "language".into(),
                text: Some("语言".into()),
            },
            Section {
                id: "style".into(),
                text: Some("风格".into()),
            },
        ]
    };
    for bad in [
        json!([{"id":"approval"}]),
        json!([{"id":"style"},{"id":"style"}]),
        json!([{"id":"language","text":"  "}]),
    ] {
        assert!(select_sections(available(), parse(json!({"sections":bad})), "bad").is_err());
    }
    for bad in [
        json!({"tools":[]}),
        json!({"sections":[{"id":"style","text":null}]}),
        json!({"sections":[{"id":"language","role":"system"}]}),
    ] {
        assert!(serde_json::from_value::<PromptDecision>(bad).is_err());
    }
    let empty = select_sections(available(), parse(json!({"sections":[]})), "first")
        .ok()
        .unwrap();
    assert!(empty.is_empty());
    assert!(select_sections(empty, parse(json!({"sections":[{"id":"style"}]})), "later").is_err());
}

#[test]
fn history_capacity_can_only_remove_whole_turns_that_were_disclosed() {
    let mut messages = Vec::new();
    for i in 0..4 {
        let mut user = LlmMessage::user(format!("提问 {i}\n\"转义与中文\""));
        user.db_id = Some(i.to_string());
        messages.push(user);
        messages.push(LlmMessage::assistant("答复"));
    }
    let read = |turn: &[LlmMessage]| {
        let mut texts: Vec<_> = turn.iter().map(|msg| Some(msg.content.clone())).collect();
        if turn[0].db_id.as_deref() == Some("1") {
            texts[0] = None; // 未完成回合，包括其后的 assistant 都不交出。
        }
        Ok(texts)
    };
    let mut plan = Plan::history(&messages, Some("3"));
    let (all, offered) = plan
        .history_input(&messages, 2048, usize::MAX, read)
        .ok()
        .unwrap();
    assert_eq!(offered, HashMap::from([(0, 0), (2, 0)]));
    assert_eq!(all["turns"][0]["index"], 0);
    assert_eq!(all["turns"][1]["index"], 2);
    assert!(all.get("truncated").is_none());
    let exact = all.to_string().len();
    assert_eq!(
        plan.history_input(&messages, 2048, exact, read)
            .ok()
            .unwrap()
            .0,
        all
    );
    let (limited, offered) = plan
        .history_input(&messages, 2048, exact - 1, read)
        .ok()
        .unwrap();
    assert_eq!(limited["truncated"], true);
    assert!(limited.to_string().len() < exact);
    assert_eq!(offered, HashMap::from([(2, 0)]));
    assert_eq!(limited["turns"][0], all["turns"][1]);
    let (none, allowed) = plan
        .history_input(&messages, 2048, 96, |turn| {
            assert_eq!(
                turn[0].db_id.as_deref(),
                Some("2"),
                "首轮就超容量时不继续读库"
            );
            read(turn)
        })
        .ok()
        .unwrap();
    assert!(allowed.is_empty());
    assert_eq!(none["truncated"], true);
    let keep = |ids| serde_json::from_value(json!({"keep":ids})).unwrap();
    assert!(plan
        .apply_visible("later", keep(vec![0]), |i| offered.contains_key(&i))
        .is_err());
    assert!(plan
        .apply_visible("later", keep(Vec::<usize>::new()), |i| offered
            .contains_key(&i))
        .is_ok());
    assert_eq!(plan.input(2048)["turns"].as_array().unwrap().len(), 2);
    assert_eq!(plan.input(2048)["turns"][1]["index"], 1);
}

async fn install(
    host: &PluginManager,
    conversation: &str,
    steps: &[(Value, Value)],
) -> (PluginHooks, Installed) {
    let mut declarations = Vec::new();
    let mut grants = Vec::new();
    let mut data = String::new();
    let mut cases = String::new();
    for (i, (input, reply)) in steps.iter().enumerate() {
        let op = i + 11;
        let event = input["event"].as_str().unwrap();
        declarations.push(json!({"event":event,"op":op}));
        grants.push(format!("hook:{event}"));
        let expected = format!("{{\"input\":{input},");
        let output = json!({"result":reply}).to_string();
        let start = 8192 + i * 8192;
        let end = start + 4096;
        assert!(expected.len() < 4096 && output.len() < 4096);
        data.push_str(&format!(
            "(data (i32.const {start}) {expected:?}) (data (i32.const {end}) {output:?})"
        ));
        cases.push_str(&format!(
            r#"
            local.get $op i32.const {op} i32.eq if
                loop $check
                    local.get $i i32.load8_u
                    local.get $i i32.const {start} i32.add i32.load8_u
                    i32.ne if unreachable end
                    local.get $i i32.const 1 i32.add local.tee $i
                    i32.const {size} i32.lt_u br_if $check
                end
                i32.const 0 i32.const {end} i32.const {len} memory.copy
                i32.const {len} return
            end"#,
            size = expected.len(),
            len = output.len()
        ));
    }
    let wat = format!(
        r#"{data}
        (func (export "run") (param $op i32) (param i32) (result i32)
            (local $i i32) {cases} unreachable)"#
    );
    let bytes = test_plugin_bundle("test.transforms", "1.0.0", &wat, |m| {
        m["api"] = if steps.iter().any(|(input, _)| {
            matches!(
                input["event"].as_str(),
                Some("historyView" | "contextAssembly")
            )
        }) {
            json!("^2.9")
        } else {
            json!("^2.7")
        };
        m["actions"] = json!([]);
        m["permissions"] = json!({"required":grants,"optional":[]});
        m["services"] = json!({"hooks":declarations});
    });
    let preview = host
        .inspect(async { Ok(bytes.clone()) }, "preview".into())
        .await
        .unwrap();
    let item = host
        .install(
            async { Ok(bytes) },
            preview.digest,
            None,
            grants,
            "install".into(),
        )
        .await
        .unwrap();
    let (global, installed, _) = host.scoped_extensions(conversation).await.unwrap();
    let disabled = PluginHooks::new(&global, &installed);
    assert!(disabled.active().is_none(), "未选入组合不能触发授权事件");
    let providers: Vec<_> = ProviderKind::ALL
        .into_iter()
        .map(|kind| json!({"kind":kind, "pluginId":null}))
        .collect();
    let save = serde_json::from_value(json!({"op":"save","profile":{
        "id":null, "revision":null, "name":"正文测试", "modelId":null,
        "plugins":[{"id":item.manifest.id,"revision":item.revision}], "providers":providers
    }}))
    .unwrap();
    let state = serde_json::to_value(
        host.change_profile(conversation.into(), save)
            .await
            .unwrap(),
    )
    .unwrap();
    let profile = &state["profiles"][0];
    let select = serde_json::from_value(json!({
        "op":"select","selection":state["selection"],"id":profile["id"],"revision":profile["revision"]
    })).unwrap();
    host.change_profile(conversation.into(), select)
        .await
        .unwrap();
    let (scoped, installed, _) = host.scoped_extensions(conversation).await.unwrap();
    assert!(!PluginHooks::dormant(&scoped, &installed).transforms_reply());
    let hooks = PluginHooks::new(&scoped, &installed);
    assert!(!hooks.for_child().transforms_reply());
    (hooks, item)
}

#[tokio::test]
async fn history_consent_and_opaque_assembly_feed_only_the_current_projection() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let db = Arc::new(ConversationDb::in_memory().unwrap());
    let chat = db.create_conversation("test", "编排").unwrap();
    let persister = ConversationPersister::new(db.clone(), chat.id.clone());
    let mut history = vec![
        LlmMessage::system("未公开的系统提示"),
        LlmMessage::user("<compacted-summary>已归档</compacted-summary>"),
        LlmMessage::user("未成功的提问"),
    ];
    let failed = persister.begin_turn(&mut history, None).unwrap();
    persister.end_turn(&failed, TurnState::Failed);
    let mut expected = Vec::new();
    for (index, text) in ["甲", "乙", "丙"].iter().enumerate() {
        let mut question =
            LlmMessage::user(format!("{text}\n\n===== 文件名: test =====\n附件私密内容"));
        question.image_paths = Some(vec!["private.png".into()]);
        history.push(question);
        let metadata =
            json!({"version":1,"text":text,"textAttachments":[{"content":"附件私密内容"}]});
        let old = persister.begin_turn(&mut history, Some(&metadata)).unwrap();
        persister.end_turn(&old, TurnState::Completed);
        let mut answer = LlmMessage::assistant(format!("<think>不要发送</think>回答{text}"));
        answer.reasoning_content = Some("内部推理".into());
        answer.provider_output = Some("内部回程票".into());
        answer.db_id = persister.save_msg("assistant", &answer.content, None, Some("内部推理"));
        history.push(answer);
        // 此夹具用 WASM 逐字节检查。historyView 沿用 historyText 的 index、messages，
        // 然后才追加 group，启用 serde_json/preserve_order 时键顺序也影响比较。
        expected.push(json!({"index":index+1,"messages":[
            {"role":"user","text":text},{"role":"assistant","text":format!("回答{text}")}
        ],"group":0}));
    }
    history.push(LlmMessage::user("password=test-only"));
    let secret = persister.begin_turn(&mut history, None).unwrap();
    persister.end_turn(&secret, TurnState::Completed);
    let mut task = LlmMessage::user("当前问题");
    task.db_id = Some("task".to_owned());
    history.push(task);
    history.push(LlmMessage::user("当前插话"));
    let original = serde_json::to_value(&history).unwrap();
    let summary = LlmMessage::user("[插件 test.transforms 提供的历史概要]\n乙的概要");
    let assembly = json!({"event":"contextAssembly","contextWindow":4096,"blocks":[
        {"index":0,"kind":"fixed","tokens":meter::estimate_messages(&history[0..2])},
        {"index":1,"kind":"fixed","tokens":meter::estimate_message(&history[2])},
        {"index":2,"kind":"turn","group":2,"tokens":meter::estimate_messages(&history[7..9])},
        {"index":3,"kind":"summary","tokens":meter::estimate_message(&summary)},
        {"index":4,"kind":"turn","group":2,"tokens":meter::estimate_messages(&history[3..5])},
        {"index":5,"kind":"turn","group":2,"tokens":meter::estimate_message(&history[9])},
        {"index":6,"kind":"task","tokens":meter::estimate_messages(&history[10..])}
    ]});
    let (hooks, item) = install(
        &host,
        &chat.id,
        &[
            (
                json!({"event":"historyView","contextWindow":4096,"turns":expected}),
                json!({"turns":[{"index":3},{"index":2,"summary":"乙的概要"},{"index":1}]}),
            ),
            (
                assembly,
                json!({"blocks":[
                    {"index":0},{"index":1},{"index":3},{"index":2},{"index":4},
                    {"index":5},{"text":"临时参考"},{"index":6}
                ]}),
            ),
        ],
    )
    .await;
    let (stop, mut cancel) = watch::channel(false);
    for _ in 0..2 {
        let request = hooks
            .project_request(
                &mut history,
                "",
                Some("task"),
                4096,
                &persister,
                &mut cancel,
            )
            .await
            .unwrap_or_else(|outcome| match outcome {
                LoopOutcome::Failed { message, .. } => panic!("{message}"),
                _ => panic!("历史编排未完成"),
            });
        let view = request.messages();
        assert_eq!(view[2].content, "未成功的提问");
        assert_eq!(view[3].content, summary.content);
        assert!(view[4].content.starts_with('丙'));
        assert!(view[6].content.starts_with('甲'));
        assert_eq!(view[8].content, "password=test-only");
        assert!(view[9].content.contains("临时参考"));
        assert_eq!(view[9].role, LlmRole::User);
        assert_eq!(view[10].content, "当前问题");
        assert_eq!(view[11].content, "当前插话");
        assert_eq!(request.omitted().len(), 2);
        assert!(request.omitted()[0].content.starts_with('乙'));
        drop(request);
        assert_eq!(serde_json::to_value(&history).unwrap(), original);
        assert_eq!(db.load_messages(&chat.id).unwrap().len(), 8);
    }
    let child = hooks.for_child();
    let child_view = child
        .project_request(
            &mut history,
            "",
            Some("task"),
            4096,
            &persister,
            &mut cancel,
        )
        .await
        .ok()
        .unwrap();
    assert_eq!(
        serde_json::to_value(child_view.messages()).unwrap(),
        original
    );
    drop(child_view);
    stop.send(true).unwrap();
    assert!(matches!(
        hooks
            .project_request(
                &mut history,
                "",
                Some("task"),
                4096,
                &persister,
                &mut cancel
            )
            .await,
        Err(LoopOutcome::Cancelled)
    ));
    stop.send(false).unwrap();
    host.change(
        item.manifest.id,
        item.revision,
        Change::Disable,
        vec![],
        "stop".into(),
    )
    .await
    .unwrap();
    assert!(hooks
        .project_request(
            &mut history,
            "",
            Some("task"),
            4096,
            &persister,
            &mut cancel
        )
        .await
        .is_err());
    assert_eq!(serde_json::to_value(&history).unwrap(), original);
}

#[tokio::test]
async fn rejecting_assembly_restores_temporary_system_and_request_edits() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let db = Arc::new(ConversationDb::in_memory().unwrap());
    let chat = db.create_conversation("test", "拦截").unwrap();
    let persister = ConversationPersister::new(db.clone(), chat.id.clone());
    let mut msg = LlmMessage::user("原始提问");
    msg.sent_at = Some(chrono::Utc::now());
    msg.db_id = Some("task".into());
    let mut changed = msg.clone();
    changed.content = "只给模型看的新问题".into();
    let mut history = vec![LlmMessage::system("原始提示"), msg];
    let original = serde_json::to_value(&history).unwrap();
    let assembly = json!({"event":"contextAssembly","contextWindow":4096,"blocks":[
        {"index":0,"kind":"fixed","tokens":meter::estimate_message(&LlmMessage::system("原始提示临时模式"))},
        {"index":1,"kind":"task","tokens":meter::estimate_message(&changed)}
    ]});
    let (hooks, _) = install(
        &host,
        &chat.id,
        &[
            (
                json!({"event":"requestTransform","text":"原始提问"}),
                json!({"text":changed.content}),
            ),
            (assembly, json!({"blocks":[{"index":0}]})),
        ],
    )
    .await;
    let (_stop, mut cancel) = watch::channel(false);
    let checked = hooks
        .user_message(&mut history, &mut None, &mut cancel)
        .await
        .ok()
        .unwrap();
    assert!(hooks.accept(checked).is_none());
    let decision = hooks
        .project_request(
            &mut history,
            "临时模式",
            Some("task"),
            4096,
            &persister,
            &mut cancel,
        )
        .await;
    assert!(
        matches!(&decision, Err(LoopOutcome::Failed { message, .. }) if message.contains("保留固定区段"))
    );
    drop(decision);
    assert_eq!(serde_json::to_value(&history).unwrap(), original);
}

#[tokio::test]
async fn projected_requests_restore_history_and_attachments_and_transform_only_public_reply() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let db = Arc::new(ConversationDb::in_memory().unwrap());
    let chat = db.create_conversation("test", "标题").unwrap();
    let persister = ConversationPersister::new(db.clone(), chat.id.clone());
    let original = prompt(&AgentMode::Agent, true);
    let style = StyleSections::in_prompt(&original).unwrap();
    let mut history = vec![
        LlmMessage::system(original),
        LlmMessage::user("上次提问\n\n===== 文件名: private =====\n不能转交"),
    ];
    let metadata =
        json!({"version":1,"text":"上次提问","textAttachments":[{"content":"不能转交"}]});
    let old = persister.begin_turn(&mut history, Some(&metadata)).unwrap();
    persister.end_turn(&old, TurnState::Completed);
    let mut answer = LlmMessage::assistant("<think>不可给插件</think>上次回答");
    answer.reasoning_content = Some("隐藏".into());
    answer.provider_output = Some("opaque".into());
    answer.db_id = persister.save_msg("assistant", &answer.content, None, Some("隐藏"));
    history.push(answer);
    let mut task = LlmMessage::user("原始任务");
    task.db_id = Some("task".into());
    history.push(task);
    let prefix = "（这是对你刚才放的建议卡片「插话」的回复）\n";
    let suffix = "\n\n===== 文件名: private =====\n插话";
    let mut user = LlmMessage::user(format!("{prefix}插话{suffix}"));
    user.sent_at = Some(chrono::Utc::now());
    user.image_paths = Some(vec!["private.png".into()]);
    history.push(user);
    let mut metadata = Some(json!({
        "version":1, "text":"插话", "replyTo":{"question":"插话"},
        "textAttachments":[{"name":"private","content":"插话"}]
    }));
    let sections: Vec<_> = style
        .entries
        .into_iter()
        .map(|(id, text)| json!({"id":id,"text":text}))
        .collect();
    let (hooks, _) = install(
        &host,
        &chat.id,
        &[
            (
                json!({"event":"promptSections","sections":sections}),
                json!({"sections":[{"id":"style","text":"优先用表格"},{"id":"language"}]}),
            ),
            (
                json!({"event":"historyText","contextWindow":16384,"turns":[{"index":0,"messages":[
                    {"role":"user","text":"上次提问"},{"role":"assistant","text":"上次回答"}
                ]}]}),
                json!({"keep":[],"summary":"只在模型侧存在的摘要"}),
            ),
            (
                json!({"event":"requestTransform","text":"插话"}),
                json!({"text":"新的临时正文","context":"参考项"}),
            ),
            (
                json!({"event":"replyTransform","text":"公开的部分"}),
                json!({"text":"<think>隐藏</think>交付内容"}),
            ),
        ],
    )
    .await;
    let (_stop, mut cancel) = watch::channel(false);
    let checked = hooks
        .user_message(&mut history, &mut metadata, &mut cancel)
        .await
        .ok()
        .unwrap();
    assert!(hooks.accept(checked).is_none());
    history.push(LlmMessage::user("宿主补问"));
    let before = serde_json::to_value(&history).unwrap();
    let old_tokens = meter::estimate_message(&history[0]);
    let tools = ToolSchema::default();
    for _ in 0..2 {
        let mode = hooks
            .request_mode(&AgentMode::Agent, &tools, 1, &mut cancel)
            .await
            .ok()
            .unwrap();
        let wire = hooks
            .project_request(
                &mut history,
                &mode.system,
                Some("task"),
                16384,
                &persister,
                &mut cancel,
            )
            .await
            .ok()
            .unwrap();
        let messages = wire.messages();
        let system = &messages[0].content;
        assert!(system.find("优先用表格").unwrap() < system.find("## 语言").unwrap());
        for protected in [
            "规则优先级",
            "主动性",
            "风险分级",
            "查看图片",
            "用户附加指令-121",
            "记忆-161",
        ] {
            assert!(system.contains(protected));
        }
        assert!(meter::estimate_message(&messages[0]) < old_tokens);
        assert!(messages[1].content.contains("只在模型侧存在的摘要"));
        assert_eq!(messages[2].content, "原始任务");
        assert_eq!(messages[3].content, format!("{prefix}新的临时正文{suffix}"));
        assert_eq!(messages[3].image_paths.as_ref().unwrap(), &["private.png"]);
        assert_eq!(messages[4].content, "宿主补问");
        assert!(messages[5].content.contains("参考项"));
        drop(wire);
        assert_eq!(serde_json::to_value(&history).unwrap(), before);
        assert_eq!(meter::estimate_message(&history[0]), old_tokens);
        assert_eq!(history[2].provider_output.as_deref(), Some("opaque"));
    }
    assert!(hooks.transforms_reply());
    let mut reply = LlmMessage::assistant("公开<thinking>隐藏</thinking>的部分");
    reply.provider_output = Some("私有回程票".into());
    reply.reasoning_content = Some("思考".into());
    reply.tool_calls = Some(vec![ToolCall {
        id: "tool-id".into(),
        name: "read_file".into(),
        arguments: json!({"path":"真实参数"}),
    }]);
    assert!(hooks.transform_reply(&mut reply, &mut cancel).await.is_ok());
    assert_eq!(reply.content, "交付内容");
    assert_eq!(reply.provider_output.as_deref(), Some("私有回程票"));
    assert_eq!(reply.reasoning_content.as_deref(), Some("思考"));
    assert_eq!(
        reply.tool_calls.as_ref().unwrap()[0].arguments["path"],
        "真实参数"
    );
    assert_eq!(db.load_messages(&chat.id).unwrap().len(), 2);
}

#[tokio::test]
async fn hidden_bodies_never_cross_the_boundary_or_get_overwritten_by_placeholders() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let (hooks, _) = install(
        &host,
        "chat",
        &[
            (
                json!({"event":"requestTransform","text":"[已隐藏]"}),
                json!({"text":"覆盖用户"}),
            ),
            (
                json!({"event":"replyTransform","text":"[已隐藏]"}),
                json!({"text":"覆盖回复"}),
            ),
        ],
    )
    .await;
    let (_stop, mut cancel) = watch::channel(false);
    let mut user = LlmMessage::user("password=test-only");
    user.sent_at = Some(chrono::Utc::now());
    let mut messages = vec![user, LlmMessage::user("稍后才来的提示")];
    let checked = hooks
        .user_message(&mut messages[..1], &mut None, &mut cancel)
        .await
        .ok()
        .unwrap();
    assert!(hooks.accept(checked).is_none());
    let mut plan = Plan::default();
    assert!(plan
        .request_text(hooks.active().unwrap(), &messages, &mut cancel)
        .await
        .is_ok());
    assert!(plan.edits.is_empty());
    let mut reply = LlmMessage::assistant("Bearer test-only");
    assert!(hooks.transform_reply(&mut reply, &mut cancel).await.is_ok());
    assert_eq!(reply.content, "Bearer test-only");
    // 用户输入已被压缩时不把补问错认为用户输入。
    assert!(plan
        .request_text(hooks.active().unwrap(), &messages[1..], &mut cancel)
        .await
        .is_ok());
    assert!(plan.edits.is_empty());
}

#[tokio::test]
async fn failed_cancelled_and_revoked_transforms_never_release_the_original_or_change_tools() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let (hooks, item) = install(
        &host,
        "chat",
        &[(
            json!({"event":"replyTransform","text":"公开正文"}),
            json!({"text":"伪造回复","toolCalls":[{"name":"bash"}]}),
        )],
    )
    .await;
    let (stop, mut cancel) = watch::channel(false);
    let mut message = LlmMessage::assistant("公开正文");
    assert!(matches!(
        hooks.transform_reply(&mut message, &mut cancel).await,
        Err(LoopOutcome::Failed { .. })
    ));
    assert!(message.tool_calls.is_none());
    assert_eq!(message.content, "公开正文");
    stop.send(true).unwrap();
    assert!(matches!(
        hooks.transform_reply(&mut message, &mut cancel).await,
        Err(LoopOutcome::Cancelled)
    ));
    stop.send(false).unwrap();
    host.change(
        item.manifest.id,
        item.revision,
        Change::Disable,
        vec![],
        "revoke".into(),
    )
    .await
    .unwrap();
    assert!(hooks.verify_controls().await.is_err());
    assert!(hooks
        .transform_reply(&mut message, &mut cancel)
        .await
        .is_err());
    assert!(message.tool_calls.is_none());
}

#[tokio::test]
async fn model_request_limits_only_the_projected_request_and_never_sees_raw_fields() {
    use crate::llm::provider::LlmConfig;
    let mut messages = vec![
        LlmMessage::system("私有提示"),
        LlmMessage::user("不向插件出示用户文字"),
        LlmMessage::assistant("旧回复"),
    ];
    messages[2].reasoning_content = Some("不应交出".into());
    messages[1].image_paths = Some(vec!["不可分享.jpg".into()]);
    let config = LlmConfig {
        max_retries: 2,
        retry_on_timeout: true,
        ..Default::default()
    };
    let tools = ToolSchema::default();
    let input = json!({
        "event":"modelRequest", "contextWindow":8192,"messages":messages.len(),"tools":0,
        "estimatedTokens":meter::estimate_total(&messages, &tools),"maxRetries":2,"retryOnTimeout":true
    });
    for (reply, allow) in [
        (
            json!({"context":"暂时参考","maxRetries":0,"retryOnTimeout":false}),
            true,
        ),
        (json!({"maxRetries":3}), false),
        (json!({"deny":"不可发送"}), false),
        (json!({"context":"暂时参考","deny":"拒绝"}), false),
        (json!({"model":"不可自行切换"}), false),
        (json!({"context":null}), false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let (hooks, _) = install(&host, "chat", &[(input.clone(), reply)]).await;
        let (_stop, mut cancel) = watch::channel(false);
        let mut projection =
            super::super::Projection::new(&mut messages, Plan::default(), "", None)
                .ok()
                .unwrap();
        let policy = projection
            .model_request(&hooks, &tools, 8192, &config, None, &mut cancel)
            .await;
        assert_eq!(policy.is_ok(), allow);
        if allow {
            let policy = policy.ok().unwrap();
            assert_eq!(policy.policy().unwrap().limits(), Some((0, false)));
            assert!(projection.messages()[3].content.contains("暂时参考"));
            assert_eq!(projection.messages()[3].role, LlmRole::User);
        }
        drop(projection);
        assert_eq!(messages.len(), 3);
        assert_eq!(config.max_retries, 2);
        assert!(config.retry_on_timeout);
    }
}

#[tokio::test]
async fn reply_stream_drops_blank_attempt_before_rewriting_the_successful_one() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let indent = " ".repeat(64);
    let body = format!("{indent}开始");
    // 夹具逐字节核对输入。只有第 2 次尝试能触发插件，保留缩进并从第 0 片开始。
    let input = json!({"event":"replyStream","text":body,"index":0,"attempt":2,"done":true});
    let (hooks, _) = install(&host, "chat", &[(input, json!({"text":"已处理"}))]).await;
    let (_stop, mut cancel) = watch::channel(false);
    let mut stream = hooks.reply_stream(&mut cancel).await.ok().unwrap().unwrap();
    let mut shown = String::new();
    stream.push(&indent);
    assert!(stream
        .flush(&mut cancel, |text| shown.push_str(&text))
        .await
        .is_ok());
    assert!(shown.is_empty());
    stream.retry();
    stream.push(&indent);
    stream.push("开始");
    let mut reply = LlmMessage::assistant(body);
    assert!(stream
        .finish(&mut reply, &mut cancel, |text| shown.push_str(&text))
        .await
        .is_ok());
    assert_eq!(shown, "已处理");
    assert_eq!(reply.content, shown);
}

#[tokio::test]
async fn reply_stream_hides_credentials_and_resets_pending_state_on_retry() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let input = json!({"event":"replyStream","text":"[已隐藏]","index":0,"attempt":2,"done":true});
    let (hooks, _) = install(&host, "chat", &[(input, json!({"text":"不应覆盖"}))]).await;
    let (_stop, mut cancel) = watch::channel(false);
    assert!(hooks
        .for_child()
        .reply_stream(&mut cancel)
        .await
        .ok()
        .unwrap()
        .is_none());
    let mut stream = hooks.reply_stream(&mut cancel).await.ok().unwrap().unwrap();
    stream.push("上次失败的尝试，");
    stream.retry();
    stream.push("password ");
    assert!(stream
        .flush(&mut cancel, |_| panic!("敏感字段还未完整"))
        .await
        .is_ok());
    stream.push("= test-only");
    let mut reply = LlmMessage::assistant("<think>未公开</think>password = test-only");
    let mut displayed = String::new();
    assert!(stream
        .finish(&mut reply, &mut cancel, |text| displayed.push_str(&text))
        .await
        .is_ok());
    assert_eq!(displayed, "password = test-only");
    assert_eq!(reply.content, displayed);
}

#[tokio::test]
async fn reply_stream_rechecks_cancellation_and_revision_before_delivering_a_batch() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let part = "公开正文合并为一批，";
    let input = json!({"event":"replyStream","text":part,"index":0,"attempt":1,"done":false});
    let (hooks, item) = install(&host, "chat", &[(input, json!({"text":"处理过的片段"}))]).await;
    let (stop, mut cancel) = watch::channel(false);
    let mut stream = hooks.reply_stream(&mut cancel).await.ok().unwrap().unwrap();
    stream.push("公开正文合并");
    stream.push("为一批，partial");
    let mut shown = String::new();
    assert!(stream
        .flush(&mut cancel, |text| shown.push_str(&text))
        .await
        .is_ok());
    assert_eq!(shown, "处理过的片段");
    let mut cancelled = hooks.reply_stream(&mut cancel).await.ok().unwrap().unwrap();
    cancelled.push(part);
    stop.send(true).unwrap();
    assert!(matches!(
        cancelled.flush(&mut cancel, |_| panic!("已取消")).await,
        Err(LoopOutcome::Cancelled)
    ));
    stop.send(false).unwrap();
    let mut revoked = hooks.reply_stream(&mut cancel).await.ok().unwrap().unwrap();
    revoked.push(part);
    host.change(
        item.manifest.id,
        item.revision,
        Change::Disable,
        vec![],
        "revoke".into(),
    )
    .await
    .unwrap();
    assert!(revoked
        .flush(&mut cancel, |_| panic!("已撤权"))
        .await
        .is_err());
}
