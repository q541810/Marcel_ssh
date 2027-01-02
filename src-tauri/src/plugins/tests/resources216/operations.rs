//! 模拟用户选定目标和前端的对象操作结果；真实走插件申请、许可、回执与撤权。
use super::*;
use std::future::ready;

const SCOPE: &str = "main";
const SOURCE: &str = r#"
export async function run(op, raw, host) {
    const intent = JSON.parse(JSON.parse(raw).input);
    const reply = await host.step({service:{host:intent}});
    return {result:JSON.stringify(reply)};
}
"#;

async fn approve(
    host: &PluginManager,
    item: &Installed,
    operation: &str,
    input: &str,
) -> (String, String) {
    let pending = loop {
        if let Some(pending) = host.service_requests().pop() {
            break pending;
        }
        tokio::task::yield_now().await;
    };
    let prompt = serde_json::to_value(&pending).unwrap();
    assert_eq!(prompt["pluginId"], item.manifest.id);
    assert_eq!(prompt["revision"], item.revision);
    assert_eq!(prompt["operation"], operation);
    assert_eq!(prompt["input"], input);
    let ticket = pending.ticket.clone();
    let key = host
        .service_permit(ticket.clone(), SCOPE.into())
        .await
        .unwrap();
    assert!(host
        .service_permit(ticket.clone(), SCOPE.into())
        .await
        .is_err());
    assert!(host.for_ui(Some(&key), "other").is_err());
    let approved = host.for_ui(Some(&key), SCOPE).unwrap();
    let entry = format!("@invoke:{ticket}");
    approved
        .check_ui_host(
            item.manifest.id.clone(),
            item.revision.clone(),
            entry.clone(),
            operation.into(),
        )
        .await
        .unwrap();
    approved.check_invoke_input(&entry, input).unwrap();
    assert!(approved.check_invoke_input(&entry, "edited").is_err());
    (ticket, key)
}

#[tokio::test]
async fn each_operation_needs_its_own_grant_and_a_live_scoped_approval() {
    let connection = json!({"kind":"connection","id":"offline"});
    let conversation = json!({"kind":"conversation","id":"next"});
    let current = json!({"kind":"conversation","id":SCOPE});
    let cases = [
        (
            "objects.current",
            "",
            json!({"connection":connection,"conversation":current,"task":null}),
        ),
        (
            "objects.list",
            r#"{"offset":0,"limit":1}"#,
            json!({"connection":connection,"items":[{"conversation":conversation,"title":"离线"}],"nextOffset":1}),
        ),
        (
            "objects.open",
            r#"{"conversation":{"kind":"conversation","id":"next"}}"#,
            json!({"connection":connection,"conversation":conversation}),
        ),
        (
            "objects.create",
            "",
            json!({"connection":connection,"conversation":{"kind":"conversation","id":"new"}}),
        ),
        (
            "task.context",
            r#" { "directory":"/work", "context":"离线上下文" } "#,
            json!({"ack":true}),
        ),
    ];
    let operations = cases.each_ref().map(|(op, _, _)| *op);
    let bytes = package("offline.objects", "1.0.0", SOURCE, |m| {
        m["services"] = json!({"hostOperations":operations});
        m["permissions"]["optional"] = json!(operations.map(|op| format!("invoke:{op}")));
    });
    for slots in devices() {
        let dir = tempfile::tempdir().unwrap();
        let host = offline(&dir, slots);
        host.observe_invocations(|| {});
        let mut item = install(&host, &bytes).await.unwrap();
        for &(operation, input, ref reply) in &cases {
            let intent = json!({"operation":operation,"input":input}).to_string();
            assert!(matches!(
                timeout(WAIT, run(&host, &item, &intent)).await.unwrap(),
                Err(PluginError::Denied(_))
            ));
            assert!(host.service_requests().is_empty());
            item = grant(&host, &item, vec![format!("invoke:{operation}")]).await;
            let (output, ()) = timeout(WAIT, async {
                tokio::try_join!(run(&host, &item, &intent), async {
                    let (ticket, key) = approve(&host, &item, operation, input).await;
                    if operation == "task.context" {
                        let approved = host.for_ui(Some(&key), SCOPE)?;
                        approved
                            .apply_task_context(
                                item.manifest.id.clone(),
                                item.revision.clone(),
                                format!("@invoke:{ticket}"),
                                input,
                                ("terminal", SCOPE),
                                || ready(Ok(("offline".into(), 1))),
                            )
                            .await?;
                    }
                    host.service_reply(&ticket, Some(reply.to_string()))?;
                    assert!(host
                        .service_reply(&ticket, Some(reply.to_string()))
                        .is_err());
                    assert!(host.for_ui(Some(&key), SCOPE).is_err());
                    Ok(())
                })
            })
            .await
            .unwrap()
            .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&output).unwrap(),
                json!({"host":{"operation":operation,"result":reply.to_string()}})
            );
            let snapshot =
                host.task_context_snapshot("terminal", SCOPE, |_| ready(Ok(("offline".into(), 1))));
            if operation == "task.context" {
                let context = snapshot.as_ref().unwrap();
                context.verify().await.unwrap();
                assert_eq!(context.directory(), Some("/work"));
                assert_eq!(context.context(), Some("离线上下文"));
            }

            // 第二次停在已获许可、尚未回执的时刻撤权，旧票据和许可都不能再用。
            let (cancelled, (revoked, ticket, key)) = timeout(WAIT, async {
                tokio::join!(run(&host, &item, &intent), async {
                    let (ticket, key) = approve(&host, &item, operation, input).await;
                    (grant(&host, &item, vec![]).await, ticket, key)
                })
            })
            .await
            .unwrap();
            assert!(cancelled.is_err());
            assert!(host.service_requests().is_empty());
            assert!(host
                .service_reply(&ticket, Some(reply.to_string()))
                .is_err());
            assert!(host.for_ui(Some(&key), SCOPE).is_err());
            if let Some(context) = snapshot {
                assert!(context.verify().await.is_err());
            }
            item = revoked;
        }
    }
}
