//! 直接安装示例构建出的 WASM，验证真实编译产物与宿主协议。只替换系统选择器和外部服务地址，
//! 测试目录内的插件、授权、服务绑定、文件与普通存储均使用生产实现。
#![cfg(any(target_os = "windows", target_os = "android"))]

use super::*;
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc};

fn example_bytes(name: &str) -> Vec<u8> {
    let dir = std::env::var_os("MARCEL_P4_PLUGIN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/v2-p4"));
    std::fs::read(dir.join(format!("{name}.marcel-plugin")))
        .unwrap_or_else(|e| panic!("请先构建 {name} 示例包，或指定 MARCEL_P4_PLUGIN_DIR。{e}"))
}

async fn example(manager: &PluginManager, name: &str, grants: &[&str]) -> Installed {
    let bytes = example_bytes(name);
    let grants = grants.iter().map(|&s| s.to_owned()).collect();
    let item = install_with_grants(manager, &bytes, grants).await.unwrap();
    assert_eq!(item.manifest.id, format!("example.{name}"));
    assert!(item.enabled && !item.needs_regrant);
    item
}

async fn choose(manager: &PluginManager, kind: ProviderKind, item: &Installed) -> ExtensionTarget {
    let binding = manager.provider_binding(kind).await.unwrap();
    assert!(binding.plugin_id.is_none(), "安装或授权不应自动切换服务");
    let current = manager
        .select_provider(kind, binding.selection, Some(ExtensionTarget::from(item)))
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.kind == kind)
        .unwrap();
    assert_eq!(current.revision.as_ref(), Some(&item.revision));
    current.target().unwrap()
}

async fn invoke(
    manager: &PluginManager,
    target: &ExtensionTarget,
    call: ExtensionCall<'_>,
    input: Value,
) -> Value {
    let output = manager
        .invoke_extension(target, call, input, ExtensionContext::default())
        .await
        .unwrap();
    assert!(output.files.is_empty());
    output.result
}

#[tokio::test]
#[ignore = "先在仓库根目录执行 python examples/plugins/build.py studio-rust --test"]
async fn studio_rust_delivers_a_report_and_a_decodable_png() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let grants = [
        "tool:text-stats",
        "tool:file-report",
        "provider:imageGeneration",
    ];
    let limited = example(&manager, "studio-rust", &grants).await;
    let target = ExtensionTarget::from(&limited);
    let stats = invoke(
        &manager,
        &target,
        ExtensionCall::Tool("text-stats"),
        json!({"arguments":{"text":"你好 Marcel 🌏"}}),
    )
    .await;
    let text = stats["text"].as_str().unwrap();
    assert!(text.contains("2 个汉字") && text.contains("1 个其他词"));
    assert!(!text.contains("Marcel"));
    let report = ExtensionCall::Tool("file-report");
    let args = json!({"arguments":{}});
    let denied = invoke(&manager, &target, report, args.clone()).await;
    assert!(denied["text"].as_str().unwrap().contains("files.read"));

    let enabled = manager
        .change(
            limited.manifest.id,
            limited.revision,
            Change::Enable,
            grants
                .into_iter()
                .chain([FILES_READ, FILES_WRITE])
                .map(str::to_owned)
                .collect(),
            request(),
        )
        .await
        .unwrap()
        .unwrap();
    let source = "不应出现在报告中的原文";
    let mut temp = manager.new_temp_file().unwrap();
    temp.write_all(source.as_bytes()).unwrap();
    let input = PluginFile::finish(temp, "周报.txt", "text/plain").unwrap();
    let source_path = input.path().to_owned();
    let progress = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let context = || {
        let log = progress.clone();
        ExtensionContext {
            progress: Some(Arc::new(move |event| {
                assert!(!event.message.is_empty());
                log.lock().push(event.percent.unwrap());
            })),
            ..Default::default()
        }
    };
    let picker = ExtensionContext {
        pick: Some(Arc::new(move || {
            let file = input.clone();
            Box::pin(async move { Ok(file) })
        })),
        ..context()
    };
    let report = manager
        .invoke_extension(
            &ExtensionTarget::from(&enabled),
            ExtensionCall::Tool("file-report"),
            args,
            picker,
        )
        .await
        .unwrap();
    assert_eq!(&*progress.lock(), &[10, 75]);
    assert!(!source_path.exists());
    assert_eq!(report.files.len(), 1);
    assert_eq!(report.files[0].name, "report.txt");
    let content = std::fs::read_to_string(report.files[0].path()).unwrap();
    for message in [report.result["text"].as_str().unwrap(), &content] {
        assert!(message.contains("周报.txt") && message.contains(&source.len().to_string()));
        assert!(!message.contains(source));
    }
    let image_kind = ProviderKind::ImageGeneration;
    let provider = choose(&manager, image_kind, &enabled).await;
    progress.lock().clear();
    let image = manager
        .invoke_extension(
            &provider,
            ExtensionCall::Provider(image_kind),
            json!({"prompt":"山湖星夜"}),
            context(),
        )
        .await
        .unwrap();
    assert_eq!(&*progress.lock(), &[10, 75]);
    assert_eq!(image.files.len(), 1);
    assert_eq!(image.files[0].mime, "image/png");
    assert!(image.result.get("files").is_none() && report.result.get("files").is_none());
    let temp_id = image.files[0].id.clone();
    let saved = manager.publish_artifacts(image.files).unwrap().remove(0);
    assert_ne!(saved.id, temp_id);
    assert_eq!(saved.kind, "image");
    change(&manager, &enabled, Change::Remove).await.unwrap();
    drop(manager);

    // 已交付的附件归用户所有，卸载插件和重启都不能把它一起清除。
    let manager = PluginManager::new(dir.path());
    let (info, path) = manager.artifact(&saved.id).unwrap();
    assert_eq!(info, saved);
    let pixels = image::open(&path).unwrap().to_rgb8();
    assert_eq!(pixels.dimensions(), (384, 240));
    assert!(pixels.pixels().any(|p| p != pixels.get_pixel(0, 0)));
    manager.remove_artifact(&saved.id).unwrap();
    assert!(!path.exists());
    assert!(manager.artifact(&saved.id).is_err());
}

#[tokio::test]
#[ignore = "先在仓库根目录执行 python examples/plugins/build.py image-service-rust --test"]
async fn image_service_rust_uses_the_selected_account_and_returns_only_the_png() {
    use axum::{http::HeaderMap, routing::post, Json, Router};
    use base64::{engine::general_purpose::STANDARD, Engine};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const KEY: &str = "synthetic-p4-image-account";
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(3, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let encoded = STANDARD.encode(&png);
    let received = Arc::new(AtomicUsize::new(0));
    let calls = received.clone();
    let router = Router::new().route(
        "/v1/images/generations",
        post(
            move |headers: HeaderMap, Json(body): Json<Value>| async move {
                assert_eq!(headers["authorization"], format!("Bearer {KEY}"));
                assert_eq!(body, json!({"model":"image-model", "prompt":"雨后山谷"}));
                calls.fetch_add(1, Ordering::SeqCst);
                Json(json!({"data":[{"b64_json":encoded}]}))
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    // 保留构建出的模块、默认模型和权限，仅把示例域名改到临时回环地址。
    let mut pkg = package::parse(&example_bytes("image-service-rust")).unwrap();
    pkg.manifest.services.as_mut().unwrap().routes[0].endpoint =
        format!("http://{addr}/v1/images/generations");
    let grants = pkg.manifest.permissions.required.clone();
    let bytes = archive_with(json!(pkg.manifest), pkg.wasm);
    let installed = install_with_grants(&manager, &bytes, grants).await.unwrap();
    let configured = manager
        .configure(
            installed.manifest.id,
            installed.revision,
            ServiceChange::AddKey {
                label: "本机联调".into(),
                key: zeroize::Zeroizing::new(KEY.into()),
            },
            request(),
        )
        .await
        .unwrap();
    let kind = ProviderKind::ImageGeneration;
    let provider = choose(&manager, kind, &configured).await;
    let response = manager
        .invoke_extension(
            &provider,
            ExtensionCall::Provider(kind),
            json!({"prompt":"雨后山谷"}),
            ExtensionContext::default(),
        )
        .await
        .unwrap();
    assert_eq!(received.load(Ordering::SeqCst), 1);
    assert_eq!(response.result, json!({"text":"图片已生成。"}));
    assert_eq!(response.files.len(), 1);
    let file = &response.files[0];
    assert_eq!(file.name, "generated.png");
    assert_eq!(file.mime, "image/png");
    assert_eq!(std::fs::read(file.path()).unwrap(), png);
    server.abort();
    change(&manager, &configured, Change::Remove).await.unwrap();
}

async fn memory(
    manager: &PluginManager,
    target: &ExtensionTarget,
    key: &str,
    mut data: Value,
) -> Value {
    let scope = json!({"scope":"host","key":key});
    data["scopes"] = json!([{"scope":"user","key":""}, scope]);
    if data["action"] == "add" {
        data["scope"] = scope;
    }
    let result = invoke(
        manager,
        target,
        ExtensionCall::Provider(ProviderKind::Memory),
        data,
    )
    .await;
    assert!(!result.to_string().contains(key));
    result
}

#[tokio::test]
#[ignore = "先在仓库根目录执行 python examples/plugins/build.py persistent-memory-rust --test"]
async fn persistent_memory_rust_keeps_concurrent_writes_and_isolates_hosts() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let plugin = example(
        &manager,
        "persistent-memory-rust",
        &["provider:memory", STORAGE_LOCAL],
    )
    .await;
    let kind = ProviderKind::Memory;
    let target = choose(&manager, kind, &plugin).await;
    let first = "1".repeat(64);
    let other = "2".repeat(64);
    let add = |title, content| {
        json!({
            "action":"add", "kind":"fact", "title":title, "content":content, "inject":"title"
        })
    };
    // 两次写入共用插件的一份记忆库，交错的读取、修改、保存会丢失其中一条。
    let (a, b) = tokio::join!(
        memory(&manager, &target, &first, add("工作日", "周三")),
        memory(&manager, &target, &other, add("值班表", "周日")),
    );
    assert!(b["text"].as_str().unwrap().contains("新增"));
    let id = a["text"]
        .as_str()
        .unwrap()
        .split_once('[')
        .unwrap()
        .1
        .split_once(']')
        .unwrap()
        .0;
    drop(manager);
    let manager = PluginManager::new(dir.path());
    let current = manager.provider_binding(kind).await.unwrap();
    assert_eq!(current.target().unwrap().selection, target.selection);
    let inject = json!({"action":"inject","readOnly":true});
    let result = memory(&manager, &target, &first, inject.clone()).await;
    let visible = result["text"].as_str().unwrap();
    assert!(visible.contains("工作日") && visible.contains(id));
    assert!(!visible.contains("值班表") && !visible.contains("周三"));
    let search = memory(
        &manager,
        &target,
        &first,
        json!({"action":"search","query":"周三"}),
    )
    .await;
    let hits = search["text"].as_str().unwrap();
    assert!(hits.contains(id) && !hits.contains("周三"));
    let get = json!({"action":"get","ids":[id]});
    let retrieved = memory(&manager, &target, &first, get.clone()).await;
    assert!(retrieved["text"].as_str().unwrap().contains("周三"));
    let hidden = memory(&manager, &target, &other, get).await;
    assert!(!hidden["text"].as_str().unwrap().contains("周三"));
    let delete = json!({"action":"delete","id":id});
    let blocked = memory(&manager, &target, &other, delete.clone()).await;
    assert!(blocked["error"].is_string());
    let update = json!({"action":"update","id":id,"content":"周五","inject":"full"});
    assert!(memory(&manager, &target, &first, update).await["text"].is_string());

    manager
        .select_provider(kind, current.selection, None)
        .await
        .unwrap();
    let active = choose(&manager, kind, &plugin).await;
    // 即使重新选回同一插件，原任务的选择也已失效，不能删除这条记录。
    let stale = manager
        .invoke_extension(
            &target,
            ExtensionCall::Provider(kind),
            json!({"action":"delete","id":id,"scopes":[{"scope":"host","key":first}]}),
            ExtensionContext::default(),
        )
        .await;
    assert!(matches!(stale, Err(PluginError::Conflict)));
    let updated = memory(&manager, &active, &first, inject.clone()).await;
    assert!(updated["text"].as_str().unwrap().contains("周五"));
    assert!(memory(&manager, &active, &first, delete).await["text"].is_string());
    assert_eq!(
        memory(&manager, &active, &first, inject.clone()).await["text"],
        ""
    );
    let remaining = memory(&manager, &active, &other, inject).await;
    assert!(remaining["text"].as_str().unwrap().contains("值班表"));
}

async fn hook(
    manager: &PluginManager,
    target: &ExtensionTarget,
    event: HookEvent,
    mut input: Value,
) -> Value {
    input["event"] = json!(event);
    invoke(manager, target, ExtensionCall::Hook(event), input).await
}

#[tokio::test]
#[ignore = "先在仓库根目录执行 python examples/plugins/build.py automation-go --test"]
async fn automation_go_runs_hooks_and_independent_offline_web_services() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let plugin = example(
        &manager,
        "automation-go",
        &[
            "hook:userMessage",
            "hook:beforeModel",
            "hook:beforeTool",
            "hook:afterTool",
            "hook:taskFinished",
            "hook:conversationEnd",
            "provider:webSearch",
            "provider:webFetch",
            STORAGE_LOCAL,
        ],
    )
    .await;
    let target = ExtensionTarget::from(&plugin);
    let edited = hook(
        &manager,
        &target,
        HookEvent::UserMessage,
        json!({
            "text":"/brief 请检查 DEMO-PRIVATE 🌏"
        }),
    )
    .await;
    assert_eq!(edited, json!({"text":"/brief 请检查 [已隐藏] 🌏"}));
    let model = hook(&manager, &target, HookEvent::BeforeModel, edited).await;
    assert!(model["context"].as_str().unwrap().contains("一句话"));
    // 只把模拟工具参数给插件，不执行任何命令。
    let check = hook(
        &manager,
        &target,
        HookEvent::BeforeTool,
        json!({
            "tool":"bash","arguments":{"command":"echo MARCEL_HOOK_DENY"}
        }),
    )
    .await;
    assert!(check["deny"].is_string());
    let observe = [
        (
            HookEvent::AfterTool,
            json!({"tool":"demo_tool","success":false}),
        ),
        (
            HookEvent::TaskFinished,
            json!({"status":"cancelled","reply":"测试回复"}),
        ),
        (
            HookEvent::ConversationEnd,
            json!({"status":"completed","text":"测试正文","reply":"测试回复"}),
        ),
    ];
    for (event, input) in observe {
        assert_eq!(hook(&manager, &target, event, input).await, json!({}));
    }
    let status = manager
        .run(
            plugin.manifest.id.clone(),
            plugin.revision.clone(),
            "status".into(),
            String::new(),
            request(),
        )
        .await
        .unwrap();
    assert_eq!(
        status.output,
        "工具执行 失败\n任务结束 已取消\n对话结束时的任务 已完成"
    );

    let search = choose(&manager, ProviderKind::WebSearch, &plugin).await;
    let results = invoke(
        &manager,
        &search,
        ExtensionCall::Provider(ProviderKind::WebSearch),
        json!({"query":"插件","count":1}),
    )
    .await;
    let hits = results["results"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["url"], "https://example.com/marcel/plugins");
    let input = json!({"url":hits[0]["url"]});
    // 同一插件的搜索和读取仍需独立选择，不能拿搜索授权代替读取授权。
    let fetch = choose(&manager, ProviderKind::WebFetch, &plugin).await;
    let mismatched = manager
        .invoke_extension(
            &search,
            ExtensionCall::Provider(ProviderKind::WebFetch),
            input.clone(),
            ExtensionContext::default(),
        )
        .await;
    assert!(matches!(mismatched, Err(PluginError::Conflict)));
    let page = invoke(
        &manager,
        &fetch,
        ExtensionCall::Provider(ProviderKind::WebFetch),
        input,
    )
    .await;
    assert_eq!(page["title"], hits[0]["title"]);
    assert!(page["text"].as_str().unwrap().contains("离线示例"));
}
