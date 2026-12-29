use super::*;

#[test]
fn public_web_addresses_only_and_no_fragment_sent() {
    for blocked in [
        "file:///tmp/a",
        "ftp://example.com/",
        "https://user:password@example.com/",
        "https://user@example.com/",
        "https:////example.com/",
        "http://@example.com/",
        "https://example.com/?access%5Ftoken=private",
        "https://example.com/?x-amz-signature=private",
        "https://example.com/?redirect=http%3A%2F%2Frouter.local%2F",
        "http://localhost/",
        "http://nas/",
        "http://db.internal/",
        "http://127.1/",
        "http://10.2.3.4:90/",
        "http://169.254.169.254/",
        "http://[::ffff:192.168.1.1]/",
        "http://[::127.0.0.1]/",
        "https://example.com\\@192.168.1.1/a",
        "https://example.com/\r\nx",
    ] {
        assert!(public_url(blocked).is_none(), "{blocked}");
    }
    assert_eq!(
        public_url("https://Example.COM/article?q=rust#access_token=private").as_deref(),
        Some("https://example.com/article?q=rust")
    );
    assert!(!public_address(
        "https://example.com/a#access_token=private"
    ));
    assert!(public_address("HTTPS://EXAMPLE.COM/path"));
    assert!(public_address("https://example.com/docs#topic"));
    assert!(contains_private_address(
        "curl 'https://svc.local' --retry 2"
    ));
    assert!(contains_private_address("参考 (HTTP://192.168.5.1)"));
    assert!(!contains_private_address(
        "curl https://a.example/path https://b.example/q"
    ));
}

#[test]
fn nested_callback_links_are_checked_after_decoding_without_matching_query_words() {
    let wrap = |url: &str| {
        let mut target = url::Url::parse("https://login.example.com/start").unwrap();
        target.query_pairs_mut().append_pair("continue", url);
        target.to_string()
    };
    for unsafe_url in [
        "HtTp://127.0.0.1/private",
        "//user:secret@example.com/account",
        "/callback?access_token=secret",
        "https://example.com/callback?client%5Fsecret=hidden",
        "HTTPS://Example.com/callback#access_token=hidden",
        "https://example.com/#/login?id_token=hidden",
        "https%3A%2F%2Fexample.com%2Fcallback%3Ftoken%3Dprivate",
    ] {
        let encoded = wrap(&wrap(unsafe_url));
        assert!(public_url(&encoded).is_none(), "{unsafe_url}");
        assert!(contains_private_address(&format!("查看 {encoded}")));
    }
    let nested = wrap("https://example.com/docs?q=how+to+use+access_token#section");
    assert!(public_url(&nested).is_some());
    assert!(public_url(&wrap(&wrap(&wrap(&nested)))).is_none());
    assert!(public_url("https://example.com/search?q=token%20password&sort=date").is_some());
    assert!(public_url("https://example.com/search?code=123").is_some());
    assert!(public_url("https://example.com/callback?code=secret").is_none());
}

#[test]
fn accepts_one_normalized_search_and_applies_the_same_result_budget() {
    assert_eq!(
        search_request(&json!({"query":"  白色\t  手机 \u{200B} ","max_results":777})).unwrap(),
        ("白色 手机".to_owned(), 10)
    );
    assert_eq!(search_request(&json!({"query":"x"})).unwrap().1, 8);
    for bad in [
        json!({"query":"\u{200B}"}),
        json!({"queries":["x"],"query":"x"}),
        json!({"query":"查找 https://nas.local/test 的文档"}),
        json!({"query":"site:https://user:secret@host.test/"}),
        json!({"query":"https://example.com/a,http://127.1/"}),
    ] {
        assert!(search_request(&bad).is_err());
    }
}

#[test]
fn plugins_supply_data_but_never_status_or_file_metadata() {
    let hit =
        json!({"title":"结果","url":"https://example.com/p","snippet":"摘要","date":"伪造值"});
    let output = search_output(
        "词",
        1,
        json!({
            "results":[hit,hit],
            "provider":"html",
            "metadata":{"kind":"pluginArtifacts","files":["forged"]},
            "interception":{"kind":"challenge"},
        }),
    )
    .unwrap();
    assert!(output.success && output.image_paths.is_none());
    let meta = output.metadata.unwrap();
    assert_eq!(meta["provider"], "plugin");
    assert_eq!(meta["requested_mode"], "plugin");
    assert_eq!(meta["total_results"], 1);
    assert!(meta["results"][0]["date"].is_null());
    for field in ["files", "kind", "fallback", "interception"] {
        assert!(meta.get(field).is_none());
    }
    for bad in [
        json!({"results":[{"title":"t","url":"javascript:alert(1)","snippet":"s"}]}),
        json!({"results":[{"title":"t","url":"https://intranet.local/","snippet":"s"}]}),
        json!({"results":[{"title":"t","url":"https://example.com"}]}),
        json!({"results":"not an array"}),
    ] {
        assert!(search_output("词", 8, bad).is_err());
    }
    assert!(
        search_output("词", 8, json!({"results":[]}))
            .unwrap()
            .success
    );
    let page = parse_page(
        "https://example.com/p".to_owned(),
        json!({"title":"标题","text":"正文","url":"file:///private","status":200}),
    )
    .unwrap();
    assert_eq!(page.url, "https://example.com/p");
    assert_eq!(page.text, "正文");
    assert!(parse_page(page.url, json!({"title":"x","text":{}})).is_err());
}

fn enabled_web_tools() -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(web_search::WebSearchTool::new()));
    registry.register(Arc::new(http_get::HttpGetTool::new()));
    registry
}

#[tokio::test]
async fn selection_never_enables_a_tool_and_missing_revision_never_reverts_to_builtin() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let mut bindings = host.provider_bindings().await.unwrap();
    let mut registry = enabled_web_tools();
    let schema = registry.get("web_search").unwrap().parameters_schema();
    register_web_providers(&mut registry, &host, &[], &bindings);
    let default = registry.get("web_search").unwrap();
    assert_eq!(default.disposition(), Disposition::Allow);
    assert!(!default.requires_approval_by_default());
    for binding in &mut bindings {
        binding.plugin_id = Some("demo.absent".into());
    }
    let mut disabled = ToolRegistry::new();
    register_web_providers(&mut disabled, &host, &[], &bindings);
    assert!(disabled.get("web_search").is_none() && disabled.get("http_get").is_none());
    let mut selected = enabled_web_tools();
    register_web_providers(&mut selected, &host, &[], &bindings);
    assert_eq!(
        selected.get("web_search").unwrap().parameters_schema(),
        schema
    );
    for name in ["web_search", "http_get"] {
        let tool = selected.get(name).unwrap();
        assert_eq!(tool.disposition(), Disposition::ForceApproval);
        assert!(tool.requires_approval_by_default());
        assert!(tool.approval_metadata().is_none());
        assert_eq!(
            tool.validate_arguments(&json!({})).unwrap_err(),
            UNAVAILABLE
        );
    }
}

#[cfg(target_os = "windows")]
#[test]
fn installed_services_execute_once_per_public_page_and_stale_tasks_cannot_change_channels() {
    let dir = tempfile::tempdir().unwrap();
    let app = crate::test_app_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let ctx = ToolContext::new(
        crate::ssh::connection::SshManager::new(),
        "web-test",
        "isolated",
        app.handle().clone(),
    );
    let host = PluginManager::new(dir.path());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(exercise_services(host, ctx));
}

#[cfg(target_os = "windows")]
async fn exercise_services(host: PluginManager, ctx: ToolContext) {
    let search = json!({"result":{"results":[{"title":"文档","url":"https://example.com/p","snippet":"第一项"}]}}).to_string();
    let fetch = json!({"result":{"title":"网页","text":"中文正文","status":200,"provider":"html"}})
        .to_string();
    // 插件检查自己实际收到的字节。若把原始参数或 URL 片段交给它，立即 trap。
    let wat = format!(
        r#"
            (data (i32.const 8192) {search:?})
            (data (i32.const 12288) {fetch:?})
            (func (export "run") (param $op i32) (param $len i32) (result i32)
                (local $i i32)
                block $done
                    loop $scan
                        local.get $i i32.const 8 i32.add local.get $len i32.gt_u br_if $done
                        local.get $i i64.load i64.const {marker} i64.eq if unreachable end
                        local.get $i i32.const 1 i32.add local.set $i
                        br $scan
                    end
                end
                local.get $op i32.const 2 i32.eq if
                    i32.const 0 i32.const 8192 i32.const {s} memory.copy
                    i32.const {s} return
                end
                local.get $op i32.const 3 i32.ne if unreachable end
                i32.const 0 i32.const 12288 i32.const {f} memory.copy
                i32.const {f})
        "#,
        s = search.len(),
        f = fetch.len(),
        marker = i64::from_le_bytes(*b"should_n")
    );
    let grants = vec![
        "provider:webSearch".to_owned(),
        "provider:webFetch".to_owned(),
    ];
    let bytes = crate::plugins::test_plugin_bundle("demo.web", "1.0.0", &wat, |manifest| {
        manifest["api"] = json!("^2.3");
        manifest["actions"] = json!([]);
        manifest["permissions"] = json!({"required":grants,"optional":[]});
        manifest["services"] =
            json!({"providers":[{"kind":"webSearch","op":2},{"kind":"webFetch","op":3}]});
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
    let mut initial = enabled_web_tools();
    register_web_providers(
        &mut initial,
        &host,
        &[],
        &host.provider_bindings().await.unwrap(),
    );
    host.select_provider(ProviderKind::WebSearch, String::new(), Some((&item).into()))
        .await
        .unwrap();
    let rows = host
        .select_provider(ProviderKind::WebFetch, String::new(), Some((&item).into()))
        .await
        .unwrap();
    let mut selected = enabled_web_tools();
    register_web_providers(&mut selected, &host, std::slice::from_ref(&item), &rows);
    // A stale builtin must fail before reaching any external search engine.
    let stale = initial
        .get("web_search")
        .unwrap()
        .execute(json!({}), &ctx)
        .await
        .unwrap();
    assert!(!stale.success && !stale.output.contains("missing 'query'"));
    let search = selected.get("web_search").unwrap();
    let metadata = search.approval_metadata().unwrap();
    assert_eq!(metadata["pluginId"], "demo.web");
    assert_eq!(metadata["filesRead"], false);
    assert_eq!(metadata["filesWrite"], false);
    let found = search
        .execute(json!({"query":"资料","extra":"should_not_escape"}), &ctx)
        .await
        .unwrap();
    assert!(found.success && found.output.contains("第一项"));
    let fetch = selected.get("http_get").unwrap();
    assert!(fetch
        .validate_arguments(&json!({"url":"https://nas.local/"}))
        .is_err());
    let batch = fetch
        .execute(
            json!({"urls":[
                "https://a.example.com/p#access_token=should_not_escape",
                "https://u:should_not_escape@host.local/",
                "https://b.example.com/p"
            ]}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(batch.success && batch.output.contains(UNSAFE_URL));
    assert!(!batch.output.contains("should_not_escape"));
    let meta = batch.metadata.unwrap();
    assert_eq!(meta["provider"], "plugin");
    assert_eq!(meta["degraded"], false);
    assert_eq!(meta["success"], 2);
    assert_eq!(meta["failed"], 1);
    assert_eq!(meta["pages"][0]["url"], "https://a.example.com/p");
    assert_eq!(meta["pages"][1]["url"], "https://b.example.com/p");
    assert!(meta["pages"][0]["status"].is_null());
    let urls: Vec<_> = (0..7).map(|i| format!("https://example.com/{i}")).collect();
    let pages = fetch.execute(json!({"urls":urls}), &ctx).await.unwrap();
    assert!(pages.success);
    let metadata = pages.metadata.unwrap();
    assert_eq!(metadata["success"], urls.len());
    for (i, url) in urls.iter().enumerate() {
        assert_eq!(metadata["pages"][i]["url"], url.as_str());
    }
    // 出现在路径中的标记确实会触发插件 trap，失败仍归属原插件，不能改走 HTML。
    let failed = fetch
        .execute(
            json!({"url":"https://example.invalid/should_not_escape"}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!failed.success);
    let meta = failed.metadata.unwrap();
    assert_eq!(meta["provider"], "plugin");
    assert_eq!(meta["failed"], 1);
    assert!(meta.get("fallback").is_none());
    let active = rows
        .iter()
        .find(|r| r.kind == ProviderKind::WebSearch)
        .unwrap();
    host.select_provider(active.kind, active.selection.clone(), Some((&item).into()))
        .await
        .unwrap();
    let stale = search.execute(json!({"query":"资料"}), &ctx).await.unwrap();
    assert!(!stale.success && !stale.output.contains("第一项"));
    let continued = fetch
        .execute(json!({"url":"https://example.com/p","offset":6}), &ctx)
        .await
        .unwrap();
    assert!(
        continued.success
            && continued.output.contains("正文")
            && !continued.output.contains("中文正文")
    );
}
