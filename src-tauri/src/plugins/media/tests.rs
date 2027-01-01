use super::*;
use crate::plugins::{AccountCredential, Installed, ServiceState};
use std::sync::Arc;

fn raw(value: Value) -> Box<RawValue> {
    serde_json::value::to_raw_value(&value).unwrap()
}

async fn step(media: &mut Media, value: Value) -> Result<Value> {
    let reply = media.file(&raw(value)).await?;
    Ok(serde_json::from_str(&reply).unwrap())
}

fn input(host: &PluginManager, bytes: &[u8]) -> PluginFile {
    let mut file = host.new_temp_file().unwrap();
    file.write_all(bytes).unwrap();
    PluginFile::finish(file, "测试.txt", "text/plain").unwrap()
}

fn rights() -> Vec<String> {
    vec![FILES_READ.into(), FILES_WRITE.into()]
}

fn sharing() -> Vec<String> {
    vec![FILES_READ.into(), FILES_WRITE.into(), FILES_SHARE.into()]
}

#[tokio::test]
async fn handoff_reissues_only_selected_handles_and_does_not_copy_or_leak_the_picker() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let original = input(&host, b"first");
    let other = input(&host, b"hidden");
    let ids = [original.id.clone()];
    let other_id = other.id.clone();
    let path = original.path().to_owned();
    let mut context = ExtensionContext {
        files: vec![original, other],
        pick: Some(Arc::new(|| panic!("下游不能使用上游的文件选择器"))),
        ..Default::default()
    };
    let mut parent = Media::new(host.clone(), &mut context, &sharing()).unwrap();
    let remaining = parent.remaining;
    let mut child = parent.child(&ids, &rights()).unwrap();
    let child_id = child.files[0].id.clone();
    assert_eq!(child.remaining, remaining);
    assert_eq!(child.files[0].path(), path);
    assert_ne!(child_id, ids[0]);
    assert_eq!(
        child.inputs(),
        [json!({"id":child_id,"name":"测试.txt","mime":"text/plain","size":5})]
    );
    assert!(matches!(
        step(&mut child, json!({"op":"pick"})).await,
        Err(PluginError::Denied(_))
    ));
    assert!(parent.picker.is_some());
    assert!(parent
        .child(&[ids[0].clone(), ids[0].clone()], &rights())
        .is_err());
    assert!(parent
        .child(&[path.to_string_lossy().into_owned()], &rights())
        .is_err());
    assert!(child.file_for_read(&ids[0]).is_err());
    assert!(child.file_for_read(&other_id).is_err());
    assert!(parent.file_for_read(&child_id).is_err());
    let sibling = parent.child(&ids, &rights()).unwrap();
    assert!(sibling.file_for_read(&child_id).is_err());
    assert!(sibling.finish(&mut json!({"files":[child_id]})).is_err());
    assert_eq!(
        step(
            &mut child,
            json!({"op":"read","id":child_id,"offset":0,"length":5})
        )
        .await
        .unwrap(),
        json!({"chunk":{"base64":"Zmlyc3Q=","eof":true}})
    );

    let created = step(
        &mut child,
        json!({"op":"create","name":"out.txt","base64":"aGVsbG8="}),
    )
    .await
    .unwrap();
    let mut result = json!({"count":5,"files":[created["file"]["id"],child_id]});
    let output = child.finish(&mut result).unwrap();
    assert_eq!(result, json!({"count":5}));
    let output_path = output[0].path().to_owned();
    let reply = parent.accept(output).unwrap();
    assert_ne!(reply[0]["id"], created["file"]["id"]);
    assert_eq!(reply[1]["id"], ids[0]);
    assert_eq!(parent.files.len(), 3);
    assert_eq!(parent.remaining, remaining - 5);
    let received = reply[0]["id"].as_str().unwrap();
    assert_eq!(parent.file_for_read(received).unwrap().path(), output_path);
    let next = parent
        .child(&[received.to_owned()], &[FILES_READ.into()])
        .unwrap();
    assert!(next.file_for_read(received).is_err());
    assert_eq!(next.files[0].path(), output_path);
    drop(next);
    let delivered = parent.finish(&mut json!({"files":[received]})).unwrap();
    assert!(!path.exists());
    let artifacts = host.publish_artifacts(delivered).unwrap();
    let (_, saved) = host.artifact(&artifacts[0].id).unwrap();
    assert_eq!(std::fs::read(saved).unwrap(), b"hello");
    assert!(!output_path.exists());
}

#[test]
fn each_handoff_checks_read_share_and_return_grants_independently() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let mut parent = Media::new(host.clone(), &mut ExtensionContext::default(), &rights()).unwrap();
    let source = input(&host, b"private");
    let ids = [source.id.clone()];
    parent.insert(source).unwrap();
    assert!(matches!(
        parent.validate_share(&ids),
        Err(PluginError::Denied(_))
    ));
    assert!(parent.validate_share(&[]).is_ok());
    assert!(matches!(
        parent.child(&ids, &rights()),
        Err(PluginError::Denied(_))
    ));
    assert!(parent.child(&[], &[]).is_ok());
    parent.share = true;
    assert!(parent.validate_share(&ids).is_ok());
    assert!(parent.validate_share(&["missing".into()]).is_err());
    assert!(matches!(
        parent.child(&ids, &[FILES_WRITE.into()]),
        Err(PluginError::Denied(_))
    ));
    let reader = parent.child(&ids, &[FILES_READ.into()]).unwrap();
    let id = reader.files[0].id.clone();
    assert!(matches!(
        reader.child(std::slice::from_ref(&id), &rights()),
        Err(PluginError::Denied(_))
    ));
    assert!(matches!(
        reader.finish(&mut json!({"files":[id]})),
        Err(PluginError::Denied(_))
    ));
    parent.read = false;
    assert!(matches!(
        parent.child(&ids, &rights()),
        Err(PluginError::Denied(_))
    ));
    let output = input(&host, b"secret");
    let path = output.path().to_owned();
    assert!(matches!(
        parent.accept(vec![output]),
        Err(PluginError::Denied(_))
    ));
    assert!(!path.exists());
    assert!(parent.accept(vec![]).unwrap().is_empty());
}

#[tokio::test]
async fn child_keeps_parent_work_budget_and_failed_receipts_are_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let mut parent =
        Media::new(host.clone(), &mut ExtensionContext::default(), &sharing()).unwrap();
    let file = input(&host, b"existing");
    let ids = [file.id.clone()];
    parent.insert(file).unwrap();
    parent.remaining = 2;
    let mut child = parent.child(&ids, &sharing()).unwrap();
    let new_file = json!({"op":"create","name":"out.txt","base64":"YWJj"});
    assert!(matches!(
        step(&mut child, new_file).await,
        Err(PluginError::Limit(_))
    ));
    child.insert(input(&host, b"xy")).unwrap();
    let nested = child
        .child(&[child.files[1].id.clone()], &rights())
        .unwrap();
    assert_eq!(nested.remaining, 0);
    let path = nested.files[0].path().to_owned();
    drop(nested);
    drop(child);
    assert!(!path.exists());
    assert_eq!(parent.remaining, 2);

    let first = input(&host, b"1");
    let first_path = first.path().to_owned();
    assert!(matches!(
        parent.accept(vec![first, input(&host, b"23")]),
        Err(PluginError::Limit(_))
    ));
    assert!(!first_path.exists());
    let duplicate = input(&host, b"1");
    assert!(matches!(
        parent.accept(vec![duplicate.clone(), duplicate]),
        Err(PluginError::Denied(_))
    ));
    assert_eq!(parent.remaining, 2);
    assert_eq!(parent.files.len(), 1);
    let returned = parent.accept(vec![input(&host, b"ok")]).unwrap();
    assert_eq!(returned[0]["size"], 2);
    assert_eq!(parent.remaining, 0);
}

#[tokio::test]
async fn selected_files_and_created_files_live_only_until_handed_back() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let first = input(&host, b"first");
    let initial = first.descriptor();
    let path = first.path().to_owned();
    let picked = input(&host, "中文".as_bytes());
    let picked_path = picked.path().to_owned();
    let mut context = ExtensionContext {
        files: vec![first],
        pick: Some(Arc::new(move || {
            let picked = picked.clone();
            Box::pin(async move { Ok(picked) })
        })),
        ..Default::default()
    };
    let mut media = Media::new(host, &mut context, &rights()).unwrap();
    assert!(context.files.is_empty() && context.pick.is_none());
    assert_eq!(media.inputs(), [initial]);
    assert!(step(&mut media, json!({"op":"pick","path":"bad.txt"}))
        .await
        .is_err());
    let selected = step(&mut media, json!({"op":"pick"})).await.unwrap();
    assert_eq!(selected["file"]["size"], 6);
    assert_eq!(selected["file"].as_object().unwrap().len(), 4);
    let id = &selected["file"]["id"];
    assert!(step(&mut media, json!({"op":"pick"})).await.is_err());
    for (offset, length, data, eof) in [(0, 3, "中", false), (3, 5, "文", true), (6, 1, "", true)]
    {
        let read = json!({"op":"read","id":id,"offset":offset,"length":length});
        assert_eq!(
            step(&mut media, read).await.unwrap(),
            json!({"chunk":{"base64":STANDARD.encode(data),"eof":eof}})
        );
    }
    let created = step(
        &mut media,
        json!({"op":"create","name":"out.txt","base64":"aGVsbG8="}),
    )
    .await
    .unwrap();
    let mut result = json!({"text":"已完成","files":[created["file"]["id"],id]});
    let files = media.finish(&mut result).unwrap();
    assert_eq!(result, json!({"text":"已完成"}));
    assert!(!path.exists());
    assert_eq!(files.len(), 2);
    assert_eq!(std::fs::read(files[0].path()).unwrap(), b"hello");
    assert_eq!(files[1].path(), picked_path);
    drop(files);
    assert!(!picked_path.exists());
}

#[tokio::test]
async fn grants_are_checked_before_picker_read_create_or_output() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let mut context = ExtensionContext {
        pick: Some(Arc::new(|| panic!("未授权时不得打开选择器"))),
        ..Default::default()
    };
    let mut media = Media::new(host.clone(), &mut context, &[]).unwrap();
    for value in [
        json!({"op":"pick"}),
        json!({"op":"read","id":"file","offset":0,"length":1}),
        json!({"op":"create","name":"a.txt","base64":"YQ=="}),
    ] {
        assert!(matches!(
            step(&mut media, value).await,
            Err(PluginError::Denied(_))
        ));
    }
    assert!(media.finish(&mut json!({"files":[]})).unwrap().is_empty());
    context.files.push(input(&host, b"data"));
    assert!(matches!(
        Media::new(host.clone(), &mut context, &[FILES_WRITE.into()]),
        Err(PluginError::Denied(_))
    ));
    context.files.push(input(&host, b"data"));
    let id = context.files[0].id.clone();
    context.pick = Some(Arc::new(|| Box::pin(async { Err(PluginError::Cancelled) })));
    let mut media = Media::new(host, &mut context, &[FILES_READ.into()]).unwrap();
    assert!(matches!(
        step(&mut media, json!({"op":"pick"})).await,
        Err(PluginError::Cancelled)
    ));
    assert!(matches!(
        media.finish(&mut json!({"files":[id]})),
        Err(PluginError::Denied(_))
    ));
}

#[tokio::test]
async fn malformed_steps_foreign_ids_and_quota_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let mut context = ExtensionContext::default();
    let mut media = Media::new(host.clone(), &mut context, &rights()).unwrap();
    let file = input(&host, b"a");
    let id = file.id.clone();
    let path = file.path().to_owned();
    media.insert(file).unwrap();
    for value in [
        json!({"op":"pick","path":"private.txt"}),
        json!({"op":"read","id":path,"offset":0,"length":1}),
        json!({"op":"read","id":id,"offset":0,"length":MAX_CHUNK+1}),
        json!({"op":"read","id":id,"offset":2,"length":1}),
        json!({"op":"read","id":id,"offset":0,"length":0}),
        json!({"op":"create","name":"a.txt","base64":"$$"}),
        json!({"op":"create","name":"../private","base64":"YQ=="}),
        json!({"op":"create","name":"a.png","mime":"image/png","base64":"YQ=="}),
    ] {
        assert!(step(&mut media, value).await.is_err());
    }
    assert!(media
        .file(serde_json::from_str(r#"{"op":"pick","op":"read"}"#).unwrap())
        .await
        .is_err());
    media.remaining = 1;
    assert!(matches!(
        step(
            &mut media,
            json!({"op":"create","name":"a.txt","base64":"YWI="})
        )
        .await,
        Err(PluginError::Limit(_))
    ));
    media.insert(input(&host, b"b")).unwrap();
    assert!(media.finish(&mut json!({"files":[id,id]})).is_err());
    assert!(!path.exists());

    for files in [json!([id]), json!(null), json!("file"), json!([{"id":id}])] {
        let mut other = Media::new(host.clone(), &mut context, &rights()).unwrap();
        other.insert(input(&host, b"c")).unwrap();
        assert!(other.finish(&mut json!({"files":files})).is_err());
    }
}

fn credential(secret: &str, prefix: &str) -> AccountCredential {
    AccountCredential {
        header: "X-Api-Key".into(),
        prefix: prefix.into(),
        secret: Zeroizing::new(secret.to_owned()),
    }
}

#[test]
fn binary_reflection_protection_survives_every_packet_boundary() {
    for (key, prefix, body) in [
        ("abababac", "", b"\x00\xffababababac\xee".as_slice()),
        ("synthetic", "", br#"{"data":"synt\u0068etic"}"#),
        ("x", "Bearer ", b"auth: Bearer x"),
        ("a", "", b"x-API-Key \t:  a"),
        ("a", "", br#"{"field":"\u0061"}"#),
        ("a", "", b"  a\n"),
    ] {
        for split in 0..=body.len() {
            let mut guard = EchoGuard::new(Some(&credential(key, prefix)));
            let result = guard
                .check(&body[..split])
                .and_then(|_| guard.check(&body[split..]))
                .and_then(|_| guard.finish());
            assert!(matches!(result, Err(PluginError::Denied(_))));
        }
    }
    let mut guard = EchoGuard::new(Some(&credential("a", "")));
    for bytes in [b"data".as_slice(), b"a", b"\xff\x00abc"] {
        guard.check(bytes).unwrap();
    }
    guard.finish().unwrap();
}

#[test]
fn encoded_json_reads_only_requested_data_respects_limits_and_blocks_echoes() {
    let (tx, cancel) = watch::channel(false);
    let decode = |doc: &str, path: &str, remaining: u64, key: Option<&AccountCredential>| {
        let mut file = Vec::new();
        encoded::decode(doc.as_bytes(), path, &mut file, remaining, key, &cancel)?;
        Ok::<_, PluginError>(file)
    };
    let doc = r#"{"a/b":[0,{"~1":"aGVsbG8\u003d"},false],"ignore":[{},null]}"#;
    assert_eq!(decode(doc, "/a~1b/1/~01", 5, None).unwrap(), b"hello");
    assert_eq!(decode(r#""YQ==""#, "", 1, None).unwrap(), b"a");
    assert!(matches!(
        decode(doc, "/a~1b/1/~01", 4, None),
        Err(PluginError::Limit(_))
    ));
    for (doc, path) in [
        (doc, "/a~1b/01/~01"),
        (doc, "/a~1b/+1/~01"),
        (doc, "/a~1b/0"),
        (doc, "/a~1b/3"),
        (doc, "/a~1b/1/~2"),
        (doc, "missing-slash"),
        (r#"{"a":"YQ==","a":"Yg=="}"#, "/a"),
        (r#"{"a":null}"#, "/a"),
        (r#""YQ==YQ==""#, ""),
        (r#""YQ==" true"#, ""),
    ] {
        assert!(decode(doc, path, 100, None).is_err(), "{doc} {path}");
    }
    let secret = credential("synthetic-key", "");
    let body = format!(
        r#"{{"data":"{}"}}"#,
        STANDARD.encode(secret.secret.as_bytes())
    );
    for doc in [&body, r#"{"other":"synthe\u0074ic-key","data":"YQ=="}"#] {
        assert!(matches!(
            decode(doc, "/data", 128, Some(&secret)),
            Err(PluginError::Denied(_))
        ));
    }
    tx.send(true).unwrap();
    assert!(matches!(
        decode(doc, "/a~1b/1/~01", 5, None),
        Err(PluginError::Cancelled)
    ));
}

fn workflow(host: &PluginManager, base: &str) -> Workflow {
    let ids = [
        "upload", "render", "raw", "blocked", "redirect", "stall", "large",
    ];
    let routes: Vec<_> = ids
        .iter()
        .map(|id| {
            let method = if matches!(*id, "upload" | "render") {
                "POST"
            } else {
                "GET"
            };
            json!({"id":id,"name":id,"method":method,"endpoint":format!("{base}/{id}")})
        })
        .collect();
    let optional: Vec<_> = ids.iter().map(|id| format!("network:{id}")).collect();
    let mut grants = rights();
    grants.push("provider:imageGeneration".into());
    grants.extend(optional.iter().filter(|p| *p != "network:blocked").cloned());
    let manifest = serde_json::from_value(json!({
        "formatVersion":1, "id":"test.media", "version":"1.0.0", "name":"媒体测试",
        "platforms":[std::env::consts::OS], "runtime":"wasm32-wasip1", "api":"^2.3",
        "permissions":{"required":["provider:imageGeneration",FILES_READ,FILES_WRITE],"optional":optional},
        "services":{"providers":[{"kind":"imageGeneration","op":1}],"routes":routes},
        "bufferBytes":4096,"moduleSha256":"0".repeat(64)
    })).unwrap();
    let item = Installed {
        manifest,
        digest: "0".repeat(64),
        revision: "1".into(),
        enabled: true,
        grants,
        needs_regrant: false,
        has_model_key: false,
        model_key_unavailable: false,
        dynamic_permissions: vec![],
        has_catalog: false,
        services: Some(ServiceState {
            settings: Default::default(),
            accounts: Vec::new(),
            active_account: None,
            has_data: false,
        }),
        previous: None,
        problem: None,
    };
    Workflow::new(host.registry.clone(), &item).unwrap()
}

async fn server() -> (String, tokio::task::JoinHandle<()>) {
    use axum::{
        body::{Body, Bytes},
        http::HeaderMap,
        response::Redirect,
        routing::{get, post},
        Router,
    };
    use futures::{stream, StreamExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/raw",
            get(|| async {
                Body::from_stream(stream::iter(
                    (0..5u8).map(|i| Ok::<_, std::io::Error>(vec![i; 65536])),
                ))
            }),
        )
        .route(
            "/upload",
            post(|headers: HeaderMap, body: Bytes| async move {
                assert_eq!(headers["content-type"], "text/plain");
                assert_eq!(headers["content-length"], "65536");
                assert!(!headers.contains_key("content-disposition"));
                assert_eq!(&body[..], &vec![88; 65536]);
                r#"{"ok":true}"#
            }),
        )
        .route(
            "/render",
            post(|headers: HeaderMap, body: Bytes| async move {
                assert_eq!(headers["content-type"], "application/json");
                assert_eq!(&body[..], b"null");
                json!({"data":[{"b64_json":STANDARD.encode(vec![31;65536])}]}).to_string()
            }),
        )
        .route("/redirect", get(|| async { Redirect::temporary("/raw") }))
        .route(
            "/large",
            get(|| async {
                // 不发送 Content-Length，模拟分块或解压后才超出上限的服务响应。
                let chunk = Bytes::from(vec![b' '; 65536]);
                Body::from_stream(stream::iter(
                    (0..=encoded::MAX_JSON / chunk.len())
                        .map(move |_| Ok::<_, std::io::Error>(chunk.clone())),
                ))
            }),
        )
        .route(
            "/stall",
            get(|| async {
                let first = stream::once(async { Ok::<_, std::io::Error>(vec![0u8; 262144]) });
                Body::from_stream(first.chain(stream::pending()))
            }),
        );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, task)
}

#[tokio::test]
async fn transfer_streams_beyond_wasm_capacity_and_returns_only_handles_or_json() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let (base, server) = server().await;
    let workflow = workflow(&host, &base);
    let (_tx, cancel) = watch::channel(false);
    let file = input(&host, &vec![88; 65536]);
    let upload = raw(json!({"route":"upload","input":file.id}));
    let mut context = ExtensionContext {
        files: vec![file],
        ..Default::default()
    };
    let mut media = Media::new(host, &mut context, &rights()).unwrap();
    let receipt = media
        .transfer(&workflow, &upload, &cancel, None)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&receipt).unwrap(),
        json!({
            "response":{"status":200,"route":"upload","body":{"ok":true}}
        })
    );
    let download = raw(json!({"route":"raw","output":{"name":"raw.bin"}}));
    let data = media
        .transfer(&workflow, &download, &cancel, None)
        .await
        .unwrap();
    assert!(data.len() < 512);
    let info: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(info["file"]["size"], 5 * 65536);
    let render = raw(json!({"route":"render","body":null,
        "output":{"name":"test.bin","mime":"application/octet-stream","base64Path":"/data/0/b64_json"}
    }));
    let data = media
        .transfer(&workflow, &render, &cancel, None)
        .await
        .unwrap();
    let generated: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(generated["file"]["size"], 65536);
    let files = media
        .finish(&mut json!({"files":[info["file"]["id"],generated["file"]["id"]]}))
        .unwrap();
    let bytes = std::fs::read(files[0].path()).unwrap();
    for (i, chunk) in bytes.chunks(65536).enumerate() {
        assert!(chunk.iter().all(|&byte| byte == i as u8));
    }
    assert_eq!(std::fs::read(files[1].path()).unwrap(), vec![31; 65536]);
    server.abort();
}

#[tokio::test]
async fn slow_file_transfers_outlive_json_requests_but_still_time_out() {
    use axum::{routing::post, Router};
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let workflow = workflow(&host, &format!("http://{}", socket.local_addr().unwrap()));
    let app = Router::new().route(
        "/render",
        post(|axum::Json(seconds): axum::Json<u64>| async move {
            // 收到请求后再推进时钟，避免暂停期间把真实网络建连也算进等待时间。
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(seconds)).await;
            tokio::time::resume();
            tokio::time::sleep(Duration::from_millis(10)).await;
            r#"{"data":"cG5n"}"#
        }),
    );
    let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let (_tx, cancel) = watch::channel(false);
    let mut media = Media::new(host, &mut ExtensionContext::default(), &rights()).unwrap();
    let transfer = |delay| {
        raw(json!({
            "route":"render","body":delay,
            "output":{"name":"render.bin","base64Path":"/data"}
        }))
    };

    let short = raw(json!(35));
    let ordinary = workflow
        .request_http(
            "render",
            Some(&short),
            None,
            RequestMode::Json { query: None },
            &cancel,
            None,
        )
        .await;
    assert!(matches!(ordinary, Err(PluginError::Runtime(msg)) if msg.contains("超时")));
    let response = media
        .transfer(&workflow, &transfer(35), &cancel, None)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&response).unwrap()["file"]["size"],
        3
    );
    let timeout = media
        .transfer(&workflow, &transfer(301), &cancel, None)
        .await;
    assert!(matches!(timeout, Err(PluginError::Runtime(msg)) if msg.contains("超时")));
    assert_eq!(media.files.len(), 1);
    server.abort();
}

#[tokio::test]
async fn transfer_denies_new_targets_invalid_shapes_and_ungranted_capabilities() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let workflow = workflow(&host, "http://127.0.0.1:1");
    let mut media = Media::new(host.clone(), &mut ExtensionContext::default(), &rights()).unwrap();
    let file = input(&host, b"private");
    let id = file.id.clone();
    media.insert(file).unwrap();
    let (_tx, cancel) = watch::channel(false);
    let output = json!({"name":"out.bin"});
    for value in [
        json!({"route":"raw","output":output,"endpoint":"https://example.invalid"}),
        json!({"route":"raw","output":output,"headers":{}}),
        json!({"route":"raw","input":id}),
        json!({"route":"raw","body":null,"output":output}),
        json!({"route":"raw","output":{"name":"out.bin","base64Path":"bad"}}),
        json!({"route":"raw","output":{"name":"out.bin","base64Path":null}}),
        json!({"route":"raw","output":["out.bin","text/plain"]}),
        json!({"route":"render","output":{"name":"../out.bin"},"body":{}}),
        json!({"route":"render","output":output}),
        json!({"route":"upload","input":id,"body":null}),
        json!({"route":"upload","input":id,"output":null}),
        json!({"route":"upload","input":null,"body":{},"output":output}),
    ] {
        let error = media
            .transfer(&workflow, &raw(value), &cancel, None)
            .await
            .unwrap_err();
        assert!(!error.to_string().contains("网络请求失败"));
    }
    for value in [
        json!({"route":"blocked","output":output}),
        json!({"route":"https://example.invalid","output":output}),
        json!({"route":"upload","input":"file:///x"}),
    ] {
        assert!(matches!(
            media.transfer(&workflow, &raw(value), &cancel, None).await,
            Err(PluginError::Denied(_))
        ));
    }
    for value in [
        json!({"route":"raw","output":output}),
        json!({"route":"upload","input":id}),
    ] {
        let mut blocked = Media::new(host.clone(), &mut ExtensionContext::default(), &[]).unwrap();
        assert!(matches!(
            blocked
                .transfer(&workflow, &raw(value), &cancel, None)
                .await,
            Err(PluginError::Denied(_))
        ));
    }
}

#[tokio::test]
async fn modified_input_cannot_be_read_or_uploaded() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let workflow = workflow(&host, "http://127.0.0.1:1");
    let file = input(&host, b"selected");
    let id = file.id.clone();
    std::fs::write(file.path(), b"edited").unwrap();
    let mut context = ExtensionContext {
        files: vec![file],
        ..Default::default()
    };
    let mut media = Media::new(host, &mut context, &rights()).unwrap();
    let (_tx, cancel) = watch::channel(false);
    let read = json!({"op":"read","id":id,"offset":0,"length":1});
    assert!(matches!(
        step(&mut media, read).await,
        Err(PluginError::Conflict)
    ));
    let upload = raw(json!({"route":"upload","input":id}));
    assert!(matches!(
        media.transfer(&workflow, &upload, &cancel, None).await,
        Err(PluginError::Conflict)
    ));
}

#[tokio::test]
async fn rejected_redirects_actual_quota_and_mid_download_revocation_leave_no_files() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let work = host
        .new_temp_file()
        .unwrap()
        .path()
        .parent()
        .unwrap()
        .to_owned();
    let (base, server) = server().await;
    let workflow = workflow(&host, &base);
    let (tx, cancel) = watch::channel(false);
    let mut media = Media::new(host, &mut ExtensionContext::default(), &rights()).unwrap();
    let download = |route: &str| raw(json!({"route":route,"output":{"name":"file.bin"}}));
    let err = media
        .transfer(&workflow, &download("redirect"), &cancel, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("重定向"));
    let too_large = raw(json!({"route":"large","output":{"name":"data.bin","base64Path":"/data"}}));
    let err = media
        .transfer(&workflow, &too_large, &cancel, None)
        .await
        .unwrap_err();
    assert!(matches!(err, PluginError::Limit(_)));
    assert!(err.to_string().contains("原始二进制"));
    media.remaining = 70000;
    assert!(matches!(
        media
            .transfer(&workflow, &download("raw"), &cancel, None)
            .await,
        Err(PluginError::Limit(_))
    ));
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
    media.remaining = MAX_PLUGIN_FILE_BYTES;
    let stall = download("stall");
    let revoke = async {
        loop {
            if std::fs::read_dir(&work)
                .unwrap()
                .flatten()
                // Windows 的目录项长度可能要等所有写句柄关闭才刷新，直接读首字节。
                .any(|entry| {
                    std::fs::File::open(entry.path())
                        .and_then(|mut f| f.read_exact(&mut [0]))
                        .is_ok()
                })
            {
                tx.send(true).unwrap();
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    let (result, _) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(media.transfer(&workflow, &stall, &cancel, None), revoke)
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(PluginError::Cancelled)));
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
    assert!(media.files.is_empty());
    server.abort();
}
