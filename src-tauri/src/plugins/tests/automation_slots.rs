//! 复用离线依赖与 WASM 夹具，模拟 Android 两个实例名额和桌面四个名额。
use super::*;
use crate::plugins::execution::{Execution, Target};

async fn automatic(host: &PluginManager, provider: &Installed, id: &str, code: &str) -> Installed {
    let mut services = needs_echo();
    services["automations"] = json!([{
        "id":"check","name":"通知","event":"connected","op":3
    }]);
    let item = package(
        host,
        id,
        code,
        services,
        &["automation:check", "require:echo"],
        &[],
    )
    .await;
    select(host, &item, "echo", provider).await;
    item
}

async fn invoke(
    host: &PluginManager,
    item: &Installed,
    context: ExtensionContext,
) -> Result<ExtensionOutput> {
    host.invoke_extension(
        &item.into(),
        ExtensionCall::Automation("check"),
        json!({"event":"connected"}),
        context,
    )
    .await
}

#[tokio::test]
async fn an_automation_waiting_on_mobile_cannot_reserve_both_slots_for_its_dependency() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let provider = echo(&host).await;
    let source = automatic(
        &host,
        &provider,
        "example.monitor",
        &script(
            3,
            &[
                (None, r#"{"progress":{"message":"waiting"}}"#),
                (None, WAIT),
            ],
        ),
    )
    .await;
    let other = install(&host, &bundle("example.foreground", "1.0.0", ECHO))
        .await
        .unwrap();
    let (context, mut observed) = monitor();
    let foreground = async {
        assert_eq!(observed.recv().await.as_deref(), Some("waiting"));
        assert_eq!(run(&host, &other, "前台操作").await.unwrap(), "前台操作");
        change(&host, &source, Change::Disable).await.unwrap();
    };
    let (result, ()) = timeout(TIMEOUT, async {
        tokio::join!(invoke(&host, &source, context), foreground)
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(PluginError::Cancelled)));
    assert_eq!(host.counts().0, 0);
}

#[tokio::test]
async fn mobile_automation_reuses_one_slot_with_resume_and_never_waits_for_a_second() {
    let dir = tempfile::tempdir().unwrap();
    let host = phone(dir.path());
    let provider = echo(&host).await;
    let caller = automatic(&host, &provider, "example.yielding", &resume_to(RETURN)).await;
    let direct = automatic(
        &host,
        &provider,
        "example.direct",
        &script(3, &[(None, CALL), (Some(ACK), RETURN)]),
    )
    .await;
    let _foreground = host.execution.reserve(None).await.unwrap();
    timeout(TIMEOUT, async {
        let out = invoke(&host, &caller, Default::default()).await.unwrap();
        assert_eq!(out.result, json!({"v":8}));
        assert!(matches!(
            invoke(&host, &direct, Default::default()).await,
            Err(PluginError::Limit(_))
        ));
    })
    .await
    .unwrap();
    assert_eq!(host.counts().0, 0);
}

#[tokio::test]
async fn borrowed_slot_retains_the_automation_budget_after_parent_release() {
    let execution = Execution::with_slots(2);
    let key = Target {
        id: "test.parent".into(),
        revision: "one".into(),
    };
    let mut parent = execution.reserve_automation(&key, 2).await.unwrap();
    let pool = parent.pool().unwrap();
    drop(parent);
    let nested = execution.borrow_slot(&pool, None, true).unwrap();
    drop(pool);
    let queued = execution.reserve_automation(&key, 1);
    tokio::pin!(queued);
    assert!(futures::poll!(&mut queued).is_pending());
    let _foreground = timeout(TIMEOUT, execution.reserve(None))
        .await
        .unwrap()
        .unwrap();
    drop(nested);
    timeout(TIMEOUT, queued).await.unwrap().unwrap();
}

#[cfg(not(mobile))]
#[tokio::test]
async fn desktop_budget_counts_all_reserved_instances_across_jobs_and_stops_waiters() {
    let execution = Execution::with_slots(4);
    let key = Target {
        id: "test.monitor".into(),
        revision: "one".into(),
    };
    let _first = execution.reserve_automation(&key, 2).await.unwrap();
    let _second = execution.reserve_automation(&key, 1).await.unwrap();
    let third = execution.reserve_automation(&key, 1);
    tokio::pin!(third);
    assert!(futures::poll!(&mut third).is_pending());
    let _foreground = timeout(TIMEOUT, execution.reserve(None))
        .await
        .unwrap()
        .unwrap();
    execution.close();
    assert!(matches!(third.await, Err(PluginError::Cancelled)));
}
