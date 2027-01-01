use super::*;
use std::cell::Cell;
use std::future::ready;

#[test]
fn only_host_queries_can_opt_in_to_retry_or_deadline() {
    let registry = crate::agent::tools::ToolRegistry::with_builtins();
    let queries: Vec<_> = registry
        .definitions()
        .into_iter()
        .filter_map(|def| {
            let tool = registry.get(&def.name).unwrap();
            if !tool.supports_query_policy() {
                return None;
            }
            assert!(tool.command_host().is_none() && tool.plugin_extension().is_none());
            Some(def.name)
        })
        .collect();
    assert_eq!(queries, ["job_list", "plugin_capabilities"]);
}

#[test]
fn policy_replies_must_be_explicit_and_cannot_multiply_attempts() {
    let mut policy = QueryPolicy::default();
    for bad in [
        json!(null),
        json!([]),
        json!({"retry":1}),
        json!({"timeoutMs":0}),
        json!({"timeoutMs": -1}),
        json!({"timeoutMs":1.5}),
        json!({"timeoutMs":null}),
        json!({"retries":2}),
        json!({"retries":true}),
        json!({"retries":null}),
    ] {
        assert!(policy.combine(bad).is_none());
    }
    for decision in [
        json!({"timeoutMs":500, "retries":1}),
        json!({"timeoutMs":200, "retries":0}),
        json!({}),
        json!({"timeoutMs":300, "retries":1}),
    ] {
        policy.combine(decision).unwrap();
    }
    assert_eq!(policy.timeout_ms, Some(200));
    assert_eq!(policy.retries, Some(0));
}

fn retry() -> QueryPolicy {
    QueryPolicy {
        timeout_ms: Some(100),
        retries: Some(1),
    }
}

#[tokio::test]
async fn query_retries_only_transient_errors_and_rechecks_the_revision() {
    for revoke in [false, true] {
        let calls = Cell::new(0);
        let result = retry()
            .query(
                || {
                    calls.set(calls.get() + 1);
                    ready(if calls.get() == 1 {
                        Err(AppError::Io(std::io::ErrorKind::Interrupted.into()))
                    } else {
                        Ok(ToolOutput::ok("查询完成", "test"))
                    })
                },
                || {
                    ready(if revoke && calls.get() > 0 {
                        Err("已撤权".to_owned())
                    } else {
                        Ok(())
                    })
                },
            )
            .await;
        if revoke {
            assert_eq!(result.err().as_deref(), Some("已撤权"));
            assert_eq!(calls.get(), 1);
        } else {
            let result = result.unwrap();
            assert_eq!(result.output, "test");
            assert!(result.summary.contains("重试一次"));
            assert_eq!(calls.get(), 2);
        }
    }
    for error in [
        AppError::Io(std::io::ErrorKind::PermissionDenied.into()),
        AppError::Cancelled("cancel".into()),
        AppError::Agent("blocked".into()),
        AppError::PluginConflict("expired".into()),
    ] {
        let mut error = Some(error);
        let result = retry()
            .query(
                || ready(Err(error.take().expect("非瞬时错误不应重试"))),
                || ready(Ok(())),
            )
            .await
            .unwrap();
        assert!(!result.success);
        assert!(!result.summary.contains("重试一次"));
    }
    let mut calls = 0;
    let result = retry()
        .query(
            || {
                calls += 1;
                ready(Ok(ToolOutput::fail("failed", "refused")))
            },
            || ready(Ok(())),
        )
        .await
        .unwrap();
    assert_eq!(calls, 1);
    assert_eq!(result.output, "refused");
}

#[tokio::test]
async fn deadline_never_leaves_an_unowned_attempt_or_retries_forever() {
    let mut attempts = 0;
    let mut policy = retry();
    policy.timeout_ms = Some(1);
    let result = policy
        .query(
            || {
                attempts += 1;
                std::future::pending()
            },
            || ready(Ok(())),
        )
        .await
        .unwrap();
    assert_eq!(attempts, 2);
    assert!(!result.success);
    assert_eq!(result.metadata.unwrap()["was_timeout"], true);
}

#[test]
fn public_projection_never_forwards_arbitrary_metadata_or_tool_records() {
    let jobs = json!({"count":500,"jobs":[
        {"command":"dont-forward", "status":"running", "job_id":"job_34", "description":"dont-forward"},
        {"status":"running", "detail":"dont-forward"},
        {"status":"failed", "host":"dont-forward"}
    ]});
    let visible: Value =
        serde_json::from_str(&projection("job_list", &jobs, false).unwrap()).unwrap();
    assert_eq!(
        visible,
        json!({"count":3,"statuses":{"running":2,"failed":1}})
    );
    let bad = json!({"jobs":[{"status":"private"}]});
    assert_eq!(projection("job_list", &bad, false), None);
    let web = json!({"results":[
        {"query":"do not disclose", "title":"公开标题", "snippet":"公开摘要","url":"https://example.com/news"},
        {"title":"private", "url":"https://127.0.0.1/x"},
        {"title":"private", "url":"https://example.com/x?token=private"},
        {"title":"private", "url":"https://user:pw@example.com"},
        {"title":"<think>private</think>title", "url":"https://example.com/blog"},
    ]});
    assert_eq!(
        projection("web_search", &web, false).as_deref(),
        Some("公开标题\n公开摘要")
    );
    let pages = json!({"pages":[
        {"url":"https://example.com", "final_url":"http://192.168.0.1", "title":"private","status":200, "http_error":false},
        {"url":"https://example.com", "final_url":"https://example.com/1", "title":"公开页面","status":200, "http_error":false, "page":"private"},
        {"url":"https://example.com", "final_url":"https://example.com/2", "title":"公开标题","status":null,"http_error":false,"status_text":"private"},
        {"url":"https://example.com", "final_url":"https://example.com/3", "title":"private","status":"bad","http_error":false},
        {"url":"https://example.com", "title":"private","status":null,"http_error":false},
        {"url":"https://example.com", "final_url":"https://example.com/verify", "title":"private","status":200, "http_error":false,"challenge":"blocked"},
        {"url":"https://example.com", "final_url":"https://example.com/2", "title":"private","status":403, "http_error":true},
    ]});
    assert_eq!(
        projection("http_get", &pages, false).as_deref(),
        Some("公开页面\nHTTP 200\n\n公开标题\n未提供 HTTP 状态")
    );
    for name in [
        "bash",
        "local_bash",
        "job_output",
        "read_file",
        "local_read_file",
        "view_image",
        "plugin__unverified",
        "generate_image",
        "mcp__unverified",
    ] {
        assert_eq!(
            projection(name, &json!({"publicText":"unauthorized"}), false),
            None
        );
    }
}

#[test]
fn plugin_text_excludes_files_private_addresses_credentials_and_paths() {
    for private in [
        "Bearer hidden",
        "token: private",
        "ssh://private.example",
        "file:///tmp/key",
        "https://localhost/private",
        "https://example.com/?key=private",
        "data:application/test;base64,QQ==",
        "文件 /Users/lyc/private",
        "path:/home/private",
        "log ~/test",
        "C:/private/key",
        r"D:\my\private",
        "附件 12218ad5-241c-40ad-b53b-5218b13ca494",
        "===== 文件: 记录",
        "<think>private</think>answer",
        "sk-privatevalue",
        "non\0text",
    ] {
        assert!(
            projection("plugin__tool", &json!({"publicText":private}), true).is_none(),
            "{private}"
        );
    }
    let label = json!({"publicText":"可分享的标题", "kind":"pluginCard", "card":{"private":"do not forward"}});
    assert_eq!(
        projection("plugin__tool", &label, true).as_deref(),
        Some("可分享的标题")
    );
    assert!(projection("plugin__tool", &json!({"files":[],"publicText":"no"}), true).is_none());
    assert!(projection("plugin__tool", &json!({"text":"only model"}), true).is_none());
    assert!(projection(
        "plugin__tool",
        &json!({"pluginOutput":{},"publicText":"fake"}),
        true
    )
    .is_none());
}
