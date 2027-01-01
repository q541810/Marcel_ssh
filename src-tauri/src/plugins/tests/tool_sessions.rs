//! 真实的脚本工作流与安装库，工具执行端只用本地回调。
use super::*;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;

const TOOL: &str = "tool:review";
const GRANT: &str = "invoke:tool.job_list";
const FLOW: &str = r#"
    let count=0;
    export function run(op,raw) {
        const input=JSON.parse(raw);
        if (++count !== 1) throw Error('caller was not released');
        if(input.resume) return {result:{text:input.resume.title+input.tool.text}};
        return {tool:{name:'job_list',arguments:{status:'running'},resume:{title:'结果：'}}};
    }
"#;

async fn fixture(host: &PluginManager, js: &str, grants: &[&str]) -> Installed {
    let bytes = javascript_bundle("tests.caller", "1.0.0", js, |m| {
        m["api"] = json!("^2.11");
        m["permissions"] =
            json!({"required":[TOOL],"optional":[GRANT,"output.share","invoke:task.status"]});
        m["services"] = json!({
            "callTools":["job_list"], "hostOperations":["task.status"], "shareOutput":true,
            "tools":[{"id":"review","name":"检查","description":"本地测试","op":2,
                "parameters":{"type":"object","properties":{}}}]
        });
    });
    let grants = std::iter::once(TOOL)
        .chain(grants.iter().copied())
        .map(str::to_owned)
        .collect();
    install_with_grants(host, &bytes, grants).await.unwrap()
}

async fn invoke(
    host: &PluginManager,
    item: &Installed,
    context: ExtensionContext,
) -> Result<ExtensionOutput> {
    host.invoke_extension(
        &item.into(),
        ExtensionCall::Tool("review"),
        json!({"arguments":{}}),
        context,
    )
    .await
}

#[tokio::test]
async fn tool_request_releases_the_only_slot_and_returns_to_a_fresh_instance() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = PluginManager::new(dir.path());
    host.execution = execution::Execution::with_slots(1);
    let item = fixture(&host, FLOW, &[GRANT]).await;
    let execution = host.execution.clone();
    let context = ExtensionContext {
        invoke_tool: Some(Arc::new(move |name, args, restore| {
            let execution = execution.clone();
            Box::pin(async move {
                let borrowed = execution.reserve(None).await?;
                assert_eq!(name, "job_list");
                assert_eq!(args, json!({"status":"running"}));
                drop(borrowed);
                restore.await?;
                Ok(json!({"success":true,"text":"两项"}))
            })
        })),
        ..Default::default()
    };
    let result = timeout(Duration::from_secs(12), invoke(&host, &item, context))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.result, json!({"text":"结果：两项"}));
    assert_eq!(host.counts(), (0, 0));
}

#[tokio::test]
async fn tool_callback_needs_an_explicit_current_authority_and_valid_parameters() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let forbidden = || ExtensionContext {
        invoke_tool: Some(Arc::new(|_, _, _| {
            panic!("an invalid step reached the agent")
        })),
        ..Default::default()
    };
    let no_grant = fixture(&host, FLOW, &[]).await;
    assert!(invoke(&host, &no_grant, forbidden()).await.is_err());
    let item = fixture(&host, FLOW, &[GRANT]).await;
    assert!(invoke(&host, &item, Default::default()).await.is_err());
    for bad in [
        FLOW.replace("job_list", "read_file"),
        FLOW.replace("resume:{title:'结果：'}", "resume:null"),
        FLOW.replace("arguments:{status:'running'}", "arguments:[]"),
        FLOW.replace(",resume:{title:'结果：'}", ""),
        FLOW.replace(
            "tool:{name:'job_list',arguments:{status:'running'},resume:{title:'结果：'}}",
            "host:{operation:'tool.job_list'}",
        ),
    ] {
        let item = fixture(&host, &bad, &[GRANT]).await;
        assert!(invoke(&host, &item, forbidden()).await.is_err());
    }
    assert_eq!(host.counts(), (0, 0));
}

#[tokio::test]
async fn nested_tool_only_releases_public_text_and_cannot_open_assisted_operations() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let shared = "export function run(){return {result:{text:'仅本机',publicText:'可以分享'}}}";
    let nested = || ExtensionContext {
        nested: true,
        ..Default::default()
    };
    let private = fixture(&host, shared, &[]).await;
    assert!(invoke(&host, &private, nested()).await.is_err());
    let enabled = fixture(&host, shared, &["output.share"]).await;
    let result = invoke(&host, &enabled, nested()).await.unwrap();
    assert_eq!(result.result, json!({"publicText":"可以分享"}));
    for script in [
        FLOW,
        "export function run(){return {host:{operation:'task.status'}}}",
        "export function run(){return {file:{op:'pick'}}}",
        "export function run(){return {result:{text:'不公开'}}}",
    ] {
        let item = fixture(
            &host,
            script,
            &["output.share", GRANT, "invoke:task.status"],
        )
        .await;
        assert!(
            timeout(Duration::from_secs(10), invoke(&host, &item, nested()))
                .await
                .unwrap()
                .is_err()
        );
    }
}

#[tokio::test]
async fn revoking_the_sender_while_the_caller_waits_for_a_slot_cancels_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = PluginManager::new(dir.path());
    host.execution = execution::Execution::with_slots(1);
    let caller = fixture(&host, FLOW, &[GRANT]).await;
    let bytes = javascript_bundle(
        "tests.sender",
        "1.0.0",
        "export function run(){return {result:{text:'ok',publicText:'ok'}}}",
        |m| {
            m["api"] = json!("^2.11");
            m["permissions"] = json!({"required":[TOOL,"output.share"],"optional":[]});
            m["services"] = json!({"shareOutput":true,"tools":[{
                "id":"review","name":"发布","description":"分享测试","op":2,
                "parameters":{"type":"object","properties":{}}
            }]});
        },
    );
    let sender = install_with_grants(&host, &bytes, vec![TOOL.into(), "output.share".into()])
        .await
        .unwrap();
    let target: ExtensionTarget = (&sender).into();
    let entered = Arc::new(tokio::sync::Notify::new());
    let callback_host = host.clone();
    let signal = entered.clone();
    let context = ExtensionContext {
        invoke_tool: Some(Arc::new(move |_, _, mut restore| {
            let manager = callback_host.clone();
            let signal = signal.clone();
            let target = target.clone();
            Box::pin(async move {
                let _busy = manager.execution.reserve(None).await?;
                manager
                    .while_tool(&target, "review", async move {
                        // 确认已经开始恢复，唯一名额仍由本测试占用。
                        assert!(futures::poll!(&mut restore).is_pending());
                        signal.notify_one();
                        restore.await
                    })
                    .await??;
                panic!("revoked sender must not deliver a result")
            })
        })),
        ..Default::default()
    };
    let disable = async {
        entered.notified().await;
        change(&host, &sender, Change::Disable).await.unwrap();
    };
    let (result, ()) = timeout(Duration::from_secs(12), async {
        tokio::join!(invoke(&host, &caller, context), disable)
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(PluginError::Cancelled)));
    assert_eq!(host.counts(), (0, 0));
}

#[tokio::test]
async fn disabling_either_side_interrupts_pending_tool_approval() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    for requester in [true, false] {
        let item = fixture(&host, FLOW, &[GRANT]).await;
        let entered = Arc::new(tokio::sync::Notify::new());
        let signal = entered.clone();
        let wait = async {
            if requester {
                let context = ExtensionContext {
                    invoke_tool: Some(Arc::new(move |_, _, _| {
                        signal.notify_one();
                        Box::pin(std::future::pending())
                    })),
                    ..Default::default()
                };
                invoke(&host, &item, context).await.map(|_| ())
            } else {
                host.while_tool(&(&item).into(), "review", async {
                    signal.notify_one();
                    std::future::pending::<()>().await
                })
                .await
            }
        };
        let disable = async {
            entered.notified().await;
            change(&host, &item, Change::Disable).await.unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(12), async {
            tokio::join!(wait, disable)
        })
        .await
        .unwrap();
        assert!(matches!(result, Err(PluginError::Cancelled)));
        assert_eq!(host.counts(), (0, 0));
    }
}
