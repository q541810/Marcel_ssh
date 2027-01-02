use super::*;
use crate::plugins::{test_plugin_bundle, Change};

#[test]
fn replace_only_the_typed_body_and_keep_attachment_metadata() {
    let question = "请选「原文」）\n还有一行";
    let prefix = format!("（这是对你刚才放的建议卡片「{question}」的回复；用户点选时已把运行模式切换为 Plan 模式）\n");
    let suffix = "\n\n===== 文件: a =====\n原文\n\n===== 用户指定使用的 Skill: 原文 =====\n原文";
    let mut message = LlmMessage::user(format!("{prefix}原文{suffix}"));
    message.image_paths = Some(vec!["cache.png".into()]);
    let mut input = Some(json!({
        "version":1, "text":"原文",
        "replyTo":{"question":question, "switchedTo":"plan"},
        "textAttachments":[{"name":"a", "content":"原文"}],
        "skills":[{"name":"原文","content":"原文"}],
        "imageOriginalPaths":["/private/cache.png"], "imagePathsOnlyThisTurn":true
    }));
    let range = text_range(&message.content, input.as_ref()).unwrap();
    assert_eq!(&message.content[range.clone()], "原文");
    apply_text(&mut message, &mut input, range, "新文本 🙂");
    assert_eq!(message.content, format!("{prefix}新文本 🙂{suffix}"));
    assert_eq!(message.image_paths.unwrap(), ["cache.png"]);
    let input = input.unwrap();
    assert_eq!(input["text"], "新文本 🙂");
    assert_eq!(input["pluginRewritten"], true);
    assert_eq!(input["textAttachments"][0]["content"], "原文");
    assert_eq!(input["skills"][0]["content"], "原文");
    assert_eq!(input["replyTo"]["question"], question);
    assert_eq!(input["imagePathsOnlyThisTurn"], true);
    assert!(text_range("不匹配的消息", Some(&input)).is_none());
    assert!(text_range("正文", Some(&json!({}))).is_none());
    assert!(text_range("前缀和未处理的正文", Some(&json!({"text":"前缀"}))).is_none());
    assert!(text_range("前缀\n\n第二段正文", Some(&json!({"text":"前缀"}))).is_none());
}

#[test]
fn malformed_veto_or_tool_mutation_never_becomes_permission() {
    for bad in [
        json!(null),
        json!(false),
        json!({"deny":false}),
        json!({"deny":""}),
        json!({"text":"修改命令"}),
        json!({"arguments":{"command":"替换"}}),
        json!({"allow":true}),
        json!({"deny":"拒绝","context":"附加内容"}),
    ] {
        assert!(parse_decision("check", HookEvent::BeforeTool, bad).is_err());
    }
    assert_eq!(
        parse_decision("check", HookEvent::BeforeTool, json!({})),
        Ok(None)
    );
    let denied = parse_decision("check", HookEvent::BeforeTool, json!({"deny":"请先检查"}));
    assert!(denied.unwrap_err().contains("请先检查"));
    assert!(parse_decision("check", HookEvent::BeforeModel, json!({"text":"改写"})).is_err());
    assert!(parse_decision("check", HookEvent::UserMessage, json!({"context":"附加"})).is_err());
}

#[test]
fn argument_projection_masks_nested_secrets_and_private_urls() {
    let mut arguments = json!({
        "command":"echo normal", "headers":{"Authorization":"Bearer never", "X-API-Key":"never"},
        "options":[{"refresh_token":"never","clientSecret":"never","password":"never"}],
        "dsn":"postgresql://user:never@example.com/db",
        "urls":["https://example.com/page","http://127.0.0.1/never",
                "https://user:never@example.com/","https://example.com/?access_token=never"]
    });
    conceal_private_fields(&mut arguments);
    assert_eq!(arguments["command"], "echo normal");
    assert_eq!(arguments["urls"][0], "https://example.com/page");
    assert_eq!(arguments["headers"]["Authorization"], "[已隐藏]");
    assert!(!arguments.to_string().contains("never"));
}

async fn install(host: &PluginManager, id: &str, text: &str, grant: bool) -> Installed {
    let response = json!({"result":{"text":text}}).to_string();
    let wat = format!(
        r#"(data (i32.const 8192) {response:?})
        (func (export "run") (param i32 i32) (result i32)
           i32.const 0 i32.const 8192 i32.const {len} memory.copy i32.const {len})"#,
        len = response.len()
    );
    // 此夹具验证 2.3 原有事件，只声明不依赖显式组合的入口。
    let events = HookEvent::ALL
        .into_iter()
        .filter(|event| !event.profile_only());
    let permissions: Vec<_> = events
        .clone()
        .map(|event| format!("hook:{}", event.as_str()))
        .collect();
    let declarations: Vec<_> = events
        .enumerate()
        .map(|(i, event)| json!({"event":event,"op":i+11}))
        .collect();
    let package = test_plugin_bundle(id, "1.0.0", &wat, |manifest| {
        manifest["api"] = json!("^2.3");
        manifest["actions"] = json!([]);
        manifest["permissions"] = json!({"required":[],"optional":permissions});
        manifest["services"] = json!({"hooks":declarations});
    });
    let preview = host
        .inspect(async { Ok(package.clone()) }, "preview".into())
        .await
        .unwrap();
    let grants = if grant { permissions } else { vec![] };
    host.install(
        async { Ok(package) },
        preview.digest,
        None,
        grants,
        "install".into(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn background_notice_stays_silent_until_a_checked_interjection_is_committed() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let item = install(&host, "hooks.wake", "检查后插话", true).await;
    let hooks = PluginHooks::dormant(&host, &[item]);
    let observer = hooks.clone();
    let (tx, mut events) = mpsc::channel(QUEUE_CAPACITY);
    hooks
        .0
        .as_ref()
        .unwrap()
        .observers
        .lock()
        .insert("hooks.wake".into(), tx);
    let (_stop, mut cancel) = watch::channel(false);
    assert!(matches!(hooks.before_model(&mut cancel).await, Ok(None)));
    assert!(!hooks.checks_tools());
    hooks.after_tool("job_output", true);
    assert!(hooks
        .finish(&LoopOutcome::Completed("自动结算".into()))
        .is_none());
    let mut messages = [LlmMessage::user("原始插话")];
    let mut input = None;
    let checked = hooks
        .user_message(&mut messages, &mut input, &mut cancel)
        .await
        .ok()
        .unwrap();
    assert_eq!(messages[0].content, "检查后插话");
    assert!(!observer.checks_tools());
    assert!(events.try_recv().is_err());
    hooks.accept(checked);
    assert!(observer.checks_tools());
    let end = observer
        .finish(&LoopOutcome::Completed("用户回复".into()))
        .unwrap();
    end();
    assert_eq!(events.try_recv().unwrap().event, HookEvent::TaskFinished);
    assert_eq!(events.try_recv().unwrap().input["text"], "检查后插话");
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn ordered_package_rewrites_are_atomic_on_cancellation_or_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let second = install(&host, "hooks.b", "终稿", true).await;
    let first = install(&host, "hooks.a", "中间稿", true).await;
    let ungranted = install(&host, "hooks.c", "未授权", false).await;
    assert!(!PluginHooks::new(&host, std::slice::from_ref(&ungranted)).checks_user_message());
    let hooks = PluginHooks::new(&host, &[second.clone(), first, ungranted]);
    let (stop, mut cancel) = watch::channel(false);
    let mut messages = [LlmMessage::user("原稿")];
    let mut input = None;
    let checked = hooks
        .user_message(&mut messages, &mut input, &mut cancel)
        .await
        .ok()
        .unwrap();
    assert_eq!(hooks.accept(checked).as_deref(), Some("终稿"));
    assert_eq!(messages[0].content, "终稿");
    assert_eq!(
        input.unwrap(),
        json!({
            "version":1, "text":"终稿", "textAttachments":[], "pluginRewritten":true
        })
    );

    let mut messages = [LlmMessage::user("不能改一半")];
    let mut input = None;
    host.change(
        second.manifest.id,
        second.revision,
        Change::Disable,
        vec![],
        "disable".into(),
    )
    .await
    .unwrap();
    assert!(matches!(
        hooks
            .user_message(&mut messages, &mut input, &mut cancel)
            .await,
        Err(LoopOutcome::Failed { .. })
    ));
    assert_eq!(messages[0].content, "不能改一半");
    assert_eq!(input, None);
    stop.send(true).unwrap();
    assert!(matches!(
        hooks
            .user_message(&mut messages, &mut input, &mut cancel)
            .await,
        Err(LoopOutcome::Cancelled)
    ));
}

#[tokio::test]
async fn profile_order_drives_model_and_tool_hooks_and_is_frozen_per_task() {
    use crate::plugins::ProviderKind;
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let mut members = Vec::new();
    for id in ["order.z", "order.a", "order.outside"] {
        let reply = json!({"result":{"text":id}}).to_string();
        let note = json!({"result":{"append":id}}).to_string();
        let wat = format!(
            r#"(data (i32.const 8192) {reply:?})
               (data (i32.const 12288) {note:?})
               (func (export "run") (param i32 i32) (result i32)
                 local.get 0 i32.const 2 i32.eq if
                   i32.const 0 i32.const 12288 i32.const {b} memory.copy i32.const {b} return
                 end
                 i32.const 0 i32.const 8192 i32.const {a} memory.copy i32.const {a})"#,
            a = reply.len(),
            b = note.len(),
        );
        let package = test_plugin_bundle(id, "1.0.0", &wat, |manifest| {
            manifest["api"] = json!("^2.7");
            manifest["actions"] = json!([]);
            manifest["permissions"] =
                json!({"required":["hook:replyTransform","hook:toolResult"],"optional":[]});
            manifest["services"] = json!({"hooks":[
                {"event":"replyTransform","op":1}, {"event":"toolResult","op":2}
            ]});
        });
        let preview = host
            .inspect(async { Ok(package.clone()) }, "preview".into())
            .await
            .unwrap();
        let item = host
            .install(
                async { Ok(package) },
                preview.digest,
                None,
                preview.manifest.permissions.required,
                "install".into(),
            )
            .await
            .unwrap();
        if id != "order.outside" {
            members.push(json!({"id":id,"revision":item.revision}));
        }
    }
    let providers: Vec<_> = ProviderKind::ALL
        .into_iter()
        .map(|kind| json!({"kind":kind,"pluginId":null}))
        .collect();
    let mut save = json!({"op":"save","profile":{
        "id":null,"name":"处理顺序","revision":null,"modelId":null,"plugins":members,"providers":providers
    }});
    let saved = serde_json::to_value(
        host.change_profile("chat".into(), serde_json::from_value(save.clone()).unwrap())
            .await
            .unwrap(),
    )
    .unwrap();
    let profile = &saved["profiles"][0];
    let select = json!({"op":"select","id":profile["id"],"revision":profile["revision"],"selection":saved["selection"]});
    host.change_profile("chat".into(), serde_json::from_value(select).unwrap())
        .await
        .unwrap();
    let (first, items, _) = host.scoped_extensions("chat").await.unwrap();
    let original = PluginHooks::new(&first, &items);
    save["profile"]["id"] = profile["id"].clone();
    save["profile"]["revision"] = profile["revision"].clone();
    save["profile"]["plugins"].as_array_mut().unwrap().reverse();
    host.change_profile("chat".into(), serde_json::from_value(save).unwrap())
        .await
        .unwrap();
    let (next, items, _) = host.scoped_extensions("chat").await.unwrap();
    let changed = PluginHooks::new(&next, &items);
    for (hooks, a, b) in [
        (&original, "order.z", "order.a"),
        (&changed, "order.a", "order.z"),
    ] {
        let mut message = LlmMessage::assistant("初稿");
        let (_stop, mut cancel) = watch::channel(false);
        assert!(hooks
            .transform_reply(&mut message, &mut cancel)
            .await
            .is_ok());
        assert_eq!(message.content, b);
        let notes = hooks
            .annotate_tool("example", true, false, false)
            .await
            .unwrap();
        assert_eq!(
            notes,
            format!("[插件 {a} 的补充说明]\n{a}\n\n[插件 {b} 的补充说明]\n{b}")
        );
        assert!(!hooks.for_child().transforms_reply());
    }
    let (global, items, _) = host.scoped_extensions("other").await.unwrap();
    assert!(!PluginHooks::new(&global, &items).transforms_reply());
}

fn observers() -> (PluginHooks, mpsc::Receiver<Notification>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel(QUEUE_CAPACITY);
    let host = PluginManager::new(dir.path());
    let targets = [
        HookEvent::AfterTool,
        HookEvent::TaskFinished,
        HookEvent::ConversationEnd,
    ]
    .into_iter()
    .map(|event| {
        (
            event,
            vec![ExtensionTarget {
                id: "hooks.test".into(),
                revision: "test".into(),
                selection: None,
            }],
        )
    })
    .collect();
    let hooks = Hooks {
        host,
        output_tools: BTreeMap::new(),
        chain_tools: BTreeMap::new(),
        processed_tools: Mutex::default(),
        active: AtomicBool::new(true),
        targets,
        controls: Arc::default(),
        mode_tools: Mutex::default(),
        workflow_call: Mutex::default(),
        engine_access: None,
        latest: Mutex::new(Some(AcceptedText {
            text: Arc::from("最后提交的用户正文"),
            start: 0,
            sent_at: None,
        })),
        observers: Mutex::new(BTreeMap::from([("hooks.test".into(), tx)])),
        finished: AtomicBool::new(false),
    };
    (PluginHooks(Some(Arc::new(hooks))), rx, dir)
}

#[test]
fn plugin_denial_cannot_reveal_user_content_on_the_lock_screen() {
    for event in [HookEvent::BeforeModel, HookEvent::UserMessage] {
        let reason =
            parse_decision("hooks.test", event, json!({"deny":"检测到敏感原文"})).unwrap_err();
        let LoopOutcome::Failed {
            message,
            notification: Some(notification),
            timed_out: false,
        } = intercepted(reason)
        else {
            panic!("插件拒绝必须有单独的通知文案")
        };
        assert!(message.contains("敏感原文"));
        assert!(!notification.contains("敏感原文"));
    }
}

#[tokio::test(start_paused = true)]
async fn a_stalled_observer_cannot_starve_fast_notifications_or_fill_terminal_slots() {
    let (mut hooks, slow_queue, _dir) = observers();
    let inner = Arc::get_mut(hooks.0.as_mut().unwrap()).unwrap();
    let (fast, fast_queue) = mpsc::channel(QUEUE_CAPACITY);
    inner.observers.lock().insert("hooks.zfast".into(), fast);
    for targets in inner.targets.values_mut() {
        targets.push(ExtensionTarget {
            id: "hooks.zfast".into(),
            revision: "test".into(),
            selection: None,
        });
    }
    let (slow_seen, mut slow) = mpsc::unbounded_channel();
    let (fast_seen, mut fast) = mpsc::unbounded_channel();
    let slow_task = tokio::spawn(drain_observer("slow", slow_queue, move |event, _| {
        slow_seen.send(event).unwrap();
        async move {
            if event == HookEvent::AfterTool {
                std::future::pending::<()>().await;
            }
            true
        }
    }));
    let fast_task = tokio::spawn(drain_observer("fast", fast_queue, move |event, _| {
        fast_seen.send(event).unwrap();
        async { true }
    }));
    let started = Instant::now();
    for _ in 0..QUEUE_CAPACITY * 3 {
        hooks.after_tool("probe", true);
        assert_eq!(fast.recv().await, Some(HookEvent::AfterTool));
    }
    assert_eq!(slow.try_recv().unwrap(), HookEvent::AfterTool);
    let end = hooks
        .finish(&LoopOutcome::Completed("完成".into()))
        .unwrap();
    end();
    drop(hooks);
    assert_eq!(fast.recv().await, Some(HookEvent::TaskFinished));
    assert_eq!(fast.recv().await, Some(HookEvent::ConversationEnd));
    assert_eq!(started.elapsed(), Duration::ZERO);
    assert_eq!(slow.recv().await, Some(HookEvent::TaskFinished));
    assert_eq!(slow.recv().await, Some(HookEvent::ConversationEnd));
    assert!(started.elapsed() <= OBSERVER_TIMEOUT + Duration::from_millis(1));
    slow_task.await.unwrap();
    fast_task.await.unwrap();
}

#[test]
fn task_and_idle_callbacks_expose_only_public_content_once() {
    let (hooks, mut queue, _dir) = observers();
    hooks.after_tool("bash", false);
    let outcome = LoopOutcome::Completed("<think>内部思考</think>公开回复".into());
    let end = hooks.finish(&outcome).unwrap();
    assert!(hooks.clone().finish(&LoopOutcome::Cancelled).is_none());
    assert_eq!(
        queue.try_recv().unwrap().input,
        json!({
            "event":"afterTool","tool":"bash","success":false
        })
    );
    assert_eq!(
        queue.try_recv().unwrap().input,
        json!({
            "event":"taskFinished","status":"completed","reply":"公开回复"
        })
    );
    assert!(queue.try_recv().is_err());
    end();
    assert_eq!(
        queue.try_recv().unwrap().input,
        json!({
            "event":"conversationEnd","status":"completed","reply":"公开回复","text":"最后提交的用户正文"
        })
    );
    assert!(queue.try_recv().is_err());
}

#[test]
fn forced_cancellation_and_failures_never_publish_ids_or_diagnostics() {
    for (outcome, status) in [
        (LoopOutcome::Forced("private-id".into()), "cancelled"),
        (LoopOutcome::Cancelled, "cancelled"),
        (
            LoopOutcome::model_failed("private details".into(), false),
            "failed",
        ),
    ] {
        let (hooks, mut queue, _dir) = observers();
        drop(hooks.finish(&outcome));
        assert_eq!(
            queue.try_recv().unwrap().input,
            json!({
                "event":"taskFinished","status":status,"reply":""
            })
        );
        assert!(queue.try_recv().is_err());
    }
}
