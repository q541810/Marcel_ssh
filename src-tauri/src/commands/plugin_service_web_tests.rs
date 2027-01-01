//! 使用临时目录、内存配置和本地 WASM 桩，不读取服务密钥，不访问真实服务。
use super::*;
use crate::plugins::{ExtensionOutput, PluginFile};

fn request() -> ServiceRequest {
    ServiceRequest {
        id: "demo.requester".into(),
        revision: "caller-revision".into(),
        entry: "@invoke:ticket".into(),
        permit: "one-use".into(),
        request_id: uuid::Uuid::new_v4().to_string(),
        conversation_id: "conversation".into(),
        connection_id: "test-host".into(),
        operation: "web.search".into(),
        input: "Marcel".into(),
        expected: None,
    }
}

fn builtin(kind: ProviderKind) -> ProviderBinding {
    ProviderBinding {
        kind,
        selection: "selection".into(),
        plugin_id: None,
        name: None,
        revision: None,
        changed_at: 0,
    }
}

#[test]
fn approval_binds_the_full_configuration_and_input_but_only_displays_origin() {
    let mut req = request();
    let binding = builtin(ProviderKind::WebSearch);
    let mut exp = ExperimentalSettings::default();
    exp.web_search_v2.mode = WebSearchMode::Api;
    exp.web_search_v2.provider = WebSearchApiProvider::Custom;
    exp.web_search_custom.url = "https://service.example/private?param=one".into();
    let target = req.confirm_target(&binding, &exp).unwrap();
    let old = req.confirm_with(&binding, &exp, &[4]).unwrap();
    assert!(req.confirm_with(&binding, &exp, &[5]).unwrap() != old);
    assert_eq!(target.name, "自定义搜索 · https://service.example");
    assert!(!serde_json::to_string(&target).unwrap().contains("private"));
    exp.http_fetch_mode = HttpFetchMode::Tavily;
    assert!(req.confirm_target(&binding, &exp).unwrap() == target);
    exp.web_search_custom.url.push('2');
    assert!(req.confirm_target(&binding, &exp).unwrap() != target);
    exp.web_search_custom.url.pop();
    req.input.push('2');
    assert!(req.confirm_target(&binding, &exp).unwrap() != target);
    exp.enable_web_search = false;
    assert!(req.confirm_target(&binding, &exp).is_err());
    exp.enable_http_fetch = false;
    assert!(req
        .confirm_target(&builtin(ProviderKind::WebFetch), &exp)
        .is_err());
    assert!(req
        .confirm_target(&builtin(ProviderKind::ImageGeneration), &exp)
        .is_err());
}

#[test]
fn web_service_validates_both_sides_and_only_forwards_public_text() {
    let fetch = |url| WebRequest::parse(ProviderKind::WebFetch, url);
    for url in [
        "http://10.2.3.4/path",
        "http://user:pass@public.example/",
        "https://public.example/?access_token=secret",
    ] {
        assert!(fetch(url).is_err());
    }
    let page = fetch("https://public.example/article#topic").unwrap();
    assert_eq!(
        page.parameters(),
        json!({"url":"https://public.example/article"})
    );
    assert!(page
        .plugin_text(json!({"title":"文章","text":"转到 http://localhost/test"}))
        .is_err());
    let text = page
        .plugin_text(json!({"title":"文章","text":"公开正文","debug":"hidden"}))
        .unwrap();
    assert!(text.contains("公开正文"));
    assert!(!text.contains("hidden"));
    let query = WebRequest::parse(ProviderKind::WebSearch, "  白色   手机  ").unwrap();
    assert_eq!(query.parameters(), json!({"query":"白色 手机","count":8}));
    assert!(query
        .plugin_text(
            json!({"results":[{"title":"文档","snippet":"结果","url":"file:///not-public"}]})
        )
        .is_err());
}

#[tokio::test]
async fn generated_image_is_delivered_to_host_and_only_metadata_returns_to_caller() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let mut temp = host.new_temp_file().unwrap();
    image::DynamicImage::new_rgba8(1, 1)
        .write_to(temp.as_file_mut(), image::ImageFormat::Png)
        .unwrap();
    let file = PluginFile::finish(temp, "private-name.png", "image/png").unwrap();
    let original = file.id.clone();
    let response = ExtensionOutput {
        result: json!({"text":"服务私有文本"}),
        files: vec![file],
        receipt: None,
    };
    let pending = prepare_images(&host, response, async { Ok(()) })
        .await
        .unwrap();
    let delivered = PendingReply::Images(pending).finish();
    assert_eq!(delivered.files.len(), 1);
    let artifact = &delivered.files[0];
    assert_ne!(artifact.id, original);
    assert_eq!(artifact.kind, "image");
    assert_eq!(
        serde_json::from_str::<Value>(&delivered.text).unwrap(),
        json!({"images":[{"mime":"image/png","size":artifact.size}]})
    );
    let empty = ExtensionOutput {
        result: json!({"text":"没有文件"}),
        files: vec![],
        receipt: None,
    };
    assert!(prepare_images(&host, empty, async { Ok(()) })
        .await
        .is_err());
}

#[cfg(target_os = "windows")]
mod commands {
    use super::*;
    use crate::agent::agent_loop::isolated_test_state;
    use crate::plugins::{test_plugin_bundle, ExchangeChange, Installed};
    use base64::{engine::general_purpose::STANDARD, Engine};
    use std::{sync::Arc, time::Duration};
    use tauri::Manager;
    use tokio::{sync::Notify, time::timeout};

    const FILE_ID: &str = "00000000-0000-0000-0000-000000000000";

    async fn install(
        host: &PluginManager,
        id: &str,
        permissions: &[&str],
        services: Value,
        steps: [Value; 2],
    ) -> Installed {
        let [first, last] = steps.map(|step| step.to_string());
        // 图片桩只复述宿主刚分配的临时文件 ID。无需固定真实编号或读取任何测试目录外的文件。
        let copy_file_id = last
            .find(FILE_ID)
            .map(|offset| {
                let from = r#"{"file":{"id":""#.len();
                let into = 12288 + offset;
                format!("i32.const {into} i32.const {from} i32.const 36 memory.copy")
            })
            .unwrap_or_default();
        let wat = format!(
            r#"
            (data (i32.const 8192) {first:?})
            (data (i32.const 12288) {last:?})
            (func (export "run") (param i32 i32) (result i32)
              global.get $count i32.const 48 i32.eq if
                i32.const 49 global.set $count
                i32.const 0 i32.const 8192 i32.const {a} memory.copy
                i32.const {a} return
              end
              {copy_file_id}
              i32.const 0 i32.const 12288 i32.const {b} memory.copy
              i32.const {b})
        "#,
            a = first.len(),
            b = last.len()
        );
        let bytes = test_plugin_bundle(id, "1.0.0", &wat, |manifest| {
            manifest["api"] = json!("^2.8");
            manifest["permissions"] = json!({"required":permissions,"optional":[]});
            manifest["services"] = services;
        });
        let grants = permissions.iter().map(|s| s.to_string()).collect();
        let preview = host
            .inspect(async { Ok(bytes.clone()) }, "preview".into())
            .await
            .unwrap();
        host.install(
            async { Ok(bytes) },
            preview.digest,
            None,
            grants,
            "install".into(),
        )
        .await
        .unwrap()
    }

    async fn start(
        host: &PluginManager,
        req: &mut ServiceRequest,
    ) -> (
        String,
        tokio::task::JoinHandle<Result<crate::plugins::RunResult>>,
    ) {
        req.request_id = uuid::Uuid::new_v4().to_string();
        req.expected = None;
        let signal = Arc::new(Notify::new());
        let notify = signal.clone();
        host.observe_invocations(move || notify.notify_one());
        let run = host.clone();
        let id = req.id.clone();
        let revision = req.revision.clone();
        let mut task = tokio::spawn(async move {
            run.run(
                id,
                revision,
                "execute".into(),
                String::new(),
                uuid::Uuid::new_v4().to_string(),
            )
            .await
        });
        tokio::select! {
            result = &mut task => panic!("本地桩未申请宿主服务：{result:?}"),
            result = timeout(Duration::from_secs(10), signal.notified()) => result.unwrap(),
        }
        let queued = serde_json::to_value(host.service_requests()).unwrap();
        let ticket = queued[0]["ticket"].as_str().unwrap().to_owned();
        req.permit = host
            .service_permit(ticket.clone(), req.conversation_id.clone())
            .await
            .unwrap();
        req.entry = format!("@invoke:{ticket}");
        (ticket, task)
    }

    #[tokio::test]
    async fn fetch_cannot_reuse_a_cancelled_confirmation_or_expose_private_reply_fields() {
        let dir = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        let state = isolated_test_state(dir.path());
        let host = PluginManager::new(dir.path());
        let mut req = request();
        req.operation = "web.fetch".into();
        req.input = "https://public.example/article#topic".into();
        req.conversation_id = state
            .conversation_db
            .create_conversation(&req.connection_id, "主对话")
            .unwrap()
            .id;
        req.revision = install(
            &host,
            &req.id,
            &["invoke:web.fetch"],
            json!({"hostOperations":[req.operation]}),
            [
                json!({"host":{"operation":req.operation,"input":req.input}}),
                json!({"result":"收到"}),
            ],
        )
        .await
        .revision;
        let page =
            json!({"result":{"title":"文档","text":"正文","debug":"不对外","hostId":"隐藏"}});
        let provider = install(
            &host,
            "demo.pages",
            &["provider:webFetch"],
            json!({"providers":[{"kind":"webFetch","op":2}]}),
            [page.clone(), page],
        )
        .await;
        host.select_provider(
            ProviderKind::WebFetch,
            String::new(),
            Some((&provider).into()),
        )
        .await
        .unwrap();
        assert!(app.manage(state));
        assert!(app.manage(host.clone()));
        for cancelled in [true, false] {
            let (ticket, task) = start(&host, &mut req).await;
            req.expected = Some(
                plugin_service_web_target(app.state(), app.state(), req.clone())
                    .await
                    .unwrap(),
            );
            if cancelled {
                host.service_reply(&ticket, None).unwrap();
                assert!(task.await.unwrap().is_err());
                assert!(
                    plugin_service_web_run(app.state(), app.state(), req.clone())
                        .await
                        .is_err()
                );
            } else {
                let reply = plugin_service_web_run(app.state(), app.state(), req.clone())
                    .await
                    .unwrap();
                assert_eq!(reply.text, "文档\n\n正文");
                assert!(reply.files.is_empty());
                host.service_reply(&ticket, Some(reply.text)).unwrap();
                assert_eq!(task.await.unwrap().unwrap().output, "收到");
            }
        }
    }

    #[tokio::test]
    async fn image_service_requires_publication_access_before_work_and_sends_only_size_and_mime() {
        let dir = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        let state = isolated_test_state(dir.path());
        let host = PluginManager::new(dir.path());
        let mut req = request();
        req.operation = "image.generate".into();
        req.conversation_id = state
            .conversation_db
            .create_conversation(&req.connection_id, "主对话")
            .unwrap()
            .id;
        let caller = install(
            &host,
            &req.id,
            &["invoke:image.generate"],
            json!({"hostOperations":[req.operation]}),
            [
                json!({"host":{"operation":req.operation,"input":req.input}}),
                json!({"result":"收到"}),
            ],
        )
        .await;
        req.revision = caller.revision;
        let mut pixel = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(1, 1)
            .write_to(&mut pixel, image::ImageFormat::Png)
            .unwrap();
        let bytes = pixel.into_inner();
        let steps = [
            json!({"file":{"op":"create","name":"test.png","mime":"image/png","base64":STANDARD.encode(&bytes)}}),
            json!({"result":{"text":"提供方原文","files":[FILE_ID]}}),
        ];
        let service = json!({"providers":[{"kind":"imageGeneration","op":2}]});
        let denied = install(
            &host,
            "demo.nofiles",
            &["provider:imageGeneration"],
            service.clone(),
            steps.clone(),
        )
        .await;
        let valid = install(
            &host,
            "demo.images",
            &["provider:imageGeneration", FILES_WRITE],
            service,
            steps,
        )
        .await;
        let kind = ProviderKind::ImageGeneration;
        host.select_provider(kind, String::new(), Some((&denied).into()))
            .await
            .unwrap();
        assert!(app.manage(state));
        assert!(app.manage(host.clone()));
        let (ticket, task) = start(&host, &mut req).await;
        assert!(
            plugin_service_web_target(app.state(), app.state(), req.clone())
                .await
                .is_err()
        );
        let binding = host.provider_binding(kind).await.unwrap();
        host.select_provider(kind, binding.selection, Some((&valid).into()))
            .await
            .unwrap();
        req.expected = Some(
            plugin_service_web_target(app.state(), app.state(), req.clone())
                .await
                .unwrap(),
        );
        let reply = plugin_service_web_run(app.state(), app.state(), req)
            .await
            .unwrap();
        assert_eq!(reply.files, host.list_artifacts().unwrap());
        assert_eq!(reply.files.len(), 1);
        assert_eq!(
            serde_json::from_str::<Value>(&reply.text).unwrap(),
            json!({"images":[{"mime":"image/png","size":bytes.len()}]})
        );
        host.service_reply(&ticket, Some(reply.text)).unwrap();
        assert_eq!(task.await.unwrap().unwrap().output, "收到");
    }

    #[tokio::test]
    async fn request_uses_confirmed_provider_and_cannot_reenter_or_change_input() {
        let dir = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        let state = isolated_test_state(dir.path());
        let host = PluginManager::new(dir.path());
        let mut req = request();
        let conversation = state
            .conversation_db
            .create_conversation(&req.connection_id, "主对话")
            .unwrap();
        req.conversation_id = conversation.id;
        let caller = install(&host, &req.id, &["invoke:web.search","provide:demo.callback"],
            json!({"hostOperations":["web.search"],"provides":[{"id":"demo.callback","version":"1.0.0","name":"回调","op":2}]}),
            [json!({"host":{"operation":req.operation,"input":req.input}}),json!({"result":"完成"})]).await;
        req.revision = caller.revision.clone();
        let output = json!({"result":{"results":[{"url":"https://public.example/","title":"文档","snippet":"已找到"}]}});
        let service = json!({"providers":[{"kind":"webSearch","op":2}]});
        let provider = install(
            &host,
            "demo.provider",
            &["provider:webSearch"],
            service.clone(),
            [output.clone(), output.clone()],
        )
        .await;
        let mut with_callback = service;
        with_callback["requires"] = json!([{"id":"demo.callback","name":"回调","version":"^1"}]);
        let other = install(
            &host,
            "demo.recursive",
            &["provider:webSearch", "require:demo.callback"],
            with_callback,
            [output.clone(), output],
        )
        .await;
        let row = host
            .exchange_bindings()
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.consumer_id == other.manifest.id)
            .unwrap();
        host.select_exchange(ExchangeChange {
            consumer_id: row.consumer_id,
            consumer_revision: row.consumer_revision,
            kind: row.kind,
            id: row.id,
            selection: row.selection,
            plugin_id: Some(caller.manifest.id.clone()),
            revision: Some(caller.revision.clone()),
        })
        .await
        .unwrap();
        let kind = ProviderKind::WebSearch;
        host.select_provider(kind, String::new(), Some((&provider).into()))
            .await
            .unwrap();
        assert!(app.manage(state));
        assert!(app.manage(host.clone()));

        let (ticket, task) = start(&host, &mut req).await;
        assert!(matches!(
            host.check_invocation_target(&req.entry, &(&caller).into())
                .await,
            Err(PluginError::Denied(_))
        ));
        assert!(matches!(
            host.check_invocation_target(&req.entry, &(&other).into())
                .await,
            Err(PluginError::Denied(_))
        ));
        let mut altered = req.clone();
        altered.input.push('2');
        assert!(plugin_service_web_target(app.state(), app.state(), altered)
            .await
            .is_err());
        req.expected = Some(
            plugin_service_web_target(app.state(), app.state(), req.clone())
                .await
                .unwrap(),
        );
        let reply = plugin_service_web_run(app.state(), app.state(), req.clone())
            .await
            .unwrap();
        assert!(reply.text.contains("已找到"));
        assert!(!reply.text.contains("http_get"));
        assert!(reply.files.is_empty());
        assert!(
            plugin_service_web_run(app.state(), app.state(), req.clone())
                .await
                .is_err()
        );
        host.service_reply(&ticket, Some(reply.text)).unwrap();
        assert_eq!(task.await.unwrap().unwrap().output, "完成");
        let (ticket, task) = start(&host, &mut req).await;
        req.expected = Some(
            plugin_service_web_target(app.state(), app.state(), req.clone())
                .await
                .unwrap(),
        );
        // 重新选择同一服务，旧确认也失效。即使校验回归，所有目标仍然只会运行本地桩。
        let binding = host.provider_binding(kind).await.unwrap();
        host.select_provider(kind, binding.selection, Some((&provider).into()))
            .await
            .unwrap();
        assert!(plugin_service_web_run(app.state(), app.state(), req)
            .await
            .is_err());
        host.service_reply(&ticket, None).unwrap();
        assert!(task.await.unwrap().is_err());
    }
}
