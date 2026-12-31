//! 提交排队、会话组合以及手动和模型入口的隔离。与协议测试共用实际 WASM 夹具。
use super::*;

#[tokio::test]
async fn queued_manual_input_is_never_rerouted_to_a_new_implementation() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let original = echo(&host).await;
    let replacement = package(
        &host,
        "example.new",
        &script(2, &[(None, RETURN)]),
        offers_echo(),
        &["provide:echo"],
        &[],
    )
    .await;
    let c = caller(
        &host,
        "example.entry",
        &script(1, &[(None, CALL), (Some(ACK), DONE)]),
    )
    .await;
    select(&host, &c, "echo", &original).await;
    // 模拟前一次操作仍持有该插件的手动队列。等待第二次实际读取完本次快照再切换。
    let first = host
        .execution
        .start("first".into(), Some((&ExtensionTarget::from(&c)).into()))
        .unwrap();
    let lane = first.serialize().await.unwrap();
    let queued = host.run(
        c.manifest.id.clone(),
        c.revision.clone(),
        "execute".into(),
        "old".into(),
        "queued".into(),
    );
    let swap = async {
        while !host.execution.frozen("queued") {
            tokio::task::yield_now().await;
        }
        select(&host, &c, "echo", &replacement).await;
        drop(lane);
    };
    let (result, ()) = timeout(TIMEOUT, async { tokio::join!(queued, swap) })
        .await
        .unwrap();
    assert!(matches!(
        result,
        Err(PluginError::Cancelled | PluginError::Conflict)
    ));
    assert_eq!(host.execution.idle_programs(), 0);
    assert_eq!(run(&host, &c, "new").await.unwrap(), "done");
}

#[tokio::test]
async fn a_subscription_added_during_manual_queueing_only_receives_the_next_submission() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let emit = r#"{"emit":{"id":"saved","input":{"v":1}}}"#;
    let publisher = package(
        &host,
        "example.pub",
        &script(1, &[(None, emit), (None, DONE)]),
        json!({"publishes":[{"id":"saved","name":"记录","version":"1.0.0"}]}),
        &["publish:saved"],
        &[],
    )
    .await;
    let subscriber = package(
        &host,
        "example.sub",
        &script(2, &[(None, r#"{"result":{}}"#)]),
        json!({"subscribes":[{"id":"saved","name":"记录","version":"^1","op":2}]}),
        &["subscribe:saved"],
        &[],
    )
    .await;
    let first = host
        .execution
        .start(
            "first".into(),
            Some((&ExtensionTarget::from(&publisher)).into()),
        )
        .unwrap();
    let lane = first.serialize().await.unwrap();
    let queued = host.run(
        publisher.manifest.id.clone(),
        publisher.revision.clone(),
        "execute".into(),
        "old".into(),
        "queued".into(),
    );
    let add = async {
        while !host.execution.frozen("queued") {
            tokio::task::yield_now().await;
        }
        select(&host, &subscriber, "saved", &publisher).await;
        drop(lane);
    };
    let (result, ()) = timeout(TIMEOUT, async { tokio::join!(queued, add) })
        .await
        .unwrap();
    assert_eq!(result.unwrap().output, "done");
    assert_eq!(host.execution.idle_programs(), 0);
    assert_eq!(run(&host, &publisher, "new").await.unwrap(), "done");
    assert_eq!(host.execution.idle_programs(), 1);
}

#[tokio::test]
async fn a_profile_omits_outside_subscribers_and_optional_services_from_the_same_tool() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let service = echo(&host).await;
    let mut services = with_tool(needs_echo());
    services["publishes"] = json!([{"id":"saved","name":"保存","version":"1.0.0"}]);
    let sender = package(
        &host,
        "example.entry",
        &script(
            3,
            &[
                (None, r#"{"emit":{"id":"saved","input":{}}}"#),
                (None, CALL),
                (Some(ACK), r#"{"result":{"text":"done"}}"#),
            ],
        ),
        services,
        &["tool:run", "publish:saved"],
        &["require:echo"],
    )
    .await;
    let listener = package(
        &host,
        "example.listener",
        &script(
            2,
            &[
                (None, r#"{"progress":{"message":"received"}}"#),
                (None, r#"{"result":{}}"#),
            ],
        ),
        json!({"subscribes":[{"id":"saved","name":"保存","version":"^1","op":2}]}),
        &["subscribe:saved"],
        &[],
    )
    .await;
    select(&host, &sender, "echo", &service).await;
    select(&host, &listener, "saved", &sender).await;

    let providers = ProviderKind::ALL.map(|kind| json!({"kind":kind,"pluginId":null}));
    let save = serde_json::from_value(json!({"op":"save","profile":{
        "name":"仅工具","plugins":[{"id":sender.manifest.id,"revision":sender.revision}],
        "providers":providers
    }}))
    .unwrap();
    let saved =
        serde_json::to_value(host.change_profile("private".into(), save).await.unwrap()).unwrap();
    let profile = &saved["profiles"][0];
    let activate = serde_json::from_value(json!({"op":"select","id":profile["id"],
        "revision":profile["revision"],"selection":saved["selection"]}))
    .unwrap();
    host.change_profile("private".into(), activate)
        .await
        .unwrap();

    // 同一工具先广播、再调用可选服务。组合内两条边都必须不可达。
    let (private, members, _) = host.scoped_extensions("private").await.unwrap();
    assert_eq!(members.len(), 1);
    let (ctx, mut progress) = monitor();
    assert!(matches!(
        tool(&private, &sender, ctx).await,
        Err(PluginError::Denied(_))
    ));
    assert!(progress.try_recv().is_err());
    assert_eq!(host.execution.idle_programs(), 0);

    // 未选组合的另一会话仍能调用这两个全局接收方。
    let (global, _, _) = host.scoped_extensions("other").await.unwrap();
    let (ctx, mut progress) = monitor();
    assert_eq!(
        tool(&global, &sender, ctx).await.unwrap().result["text"],
        "done"
    );
    assert_eq!(progress.try_recv().unwrap(), "received");
}

#[tokio::test]
async fn contracts_do_not_enable_wait_or_progress_on_manual_or_model_entries() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    for (index, step) in [
        r#"{"progress":{"message":"waiting"}}"#,
        r#"{"wait":{"milliseconds":1}}"#,
    ]
    .into_iter()
    .enumerate()
    {
        for op in [1, 5, 6] {
            let done = if op == 1 { DONE } else { r#"{"result":{}}"# };
            let item = package(
                &host,
                &format!("example.entry{index}.{op}"),
                &script(op, &[(None, step), (None, done)]),
                json!({"publishes":[{"id":"saved","name":"记录","version":"1.0.0"}]}),
                &["publish:saved", MODEL_PROVIDER],
                &[],
            )
            .await;
            let output = if op == 1 {
                run(&host, &item, "test").await
            } else {
                let mut session = host.start_model(&item.manifest.id, None).await.unwrap();
                if op == 5 {
                    session.models().await
                } else {
                    session.request("{}").await
                }
            };
            assert!(
                matches!(output, Err(PluginError::Runtime(_))),
                "op={op}, step={step}"
            );
        }
    }
}
