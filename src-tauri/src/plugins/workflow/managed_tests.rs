//! 仅使用内存插件库、合成 HTTP 消息和内存双向管道。没有真实地址、网络或密钥链。
use super::super::{
    accept_response, bad_step, receive_text, too_long, Bytes, EchoGuard, Message, Role,
    WebSocketStream,
};
use super::*;
use crate::plugins::{
    jobs::JobAttempt, package, tests::archive_with, AccountCredential, ExtensionTarget,
};
use futures::{FutureExt, SinkExt, StreamExt};
use serde_json::json;
use std::{io, task::Poll};
use tokio::sync::Notify;
use zeroize::Zeroizing;

fn access() -> (Access, watch::Sender<bool>) {
    let dir = tempfile::tempdir().unwrap();
    let mut registry = Registry::new(dir.path());
    registry.simulation = Some(Arc::new(|_| panic!("不应发送网络请求")));
    let registry = Arc::new(registry);
    let authority = Authority {
        registry: registry.clone(),
        target: ExtensionTarget {
            id: "test.managed".into(),
            revision: "rev".into(),
            selection: None,
        },
        kind: None,
        chain: None,
        memory: None,
        job_attempt: Some(Arc::new(JobAttempt {
            job_id: "listen".into(),
            attempt: "attempt".into(),
        })),
    };
    let grants = json!([
        ACCOUNT_USE,
        STORAGE_LOCAL,
        "job:listen",
        "network:feed",
        "network:other"
    ]);
    let module = b"export function run() { return {result:{done:true}}; }";
    let manifest = json!({
        "formatVersion":1,"id":"test.managed","version":"1.0.0","name":"离线测试",
        "api":"^2.13","runtime":"javascript","platforms":[std::env::consts::OS],
        "permissions":{"required":[ACCOUNT_USE],"optional":[STORAGE_LOCAL,"job:listen","network:feed","network:other"]},
        "bufferBytes":4096,"moduleSha256":package::digest(module),
        "services":{"accounts":{},
            "routes":[
                {"id":"feed","name":"消息","method":"GET","stream":"http","useAccount":true,"endpoint":"https://example.invalid/feed"},
                {"id":"other","name":"其他","method":"GET","stream":"websocket","endpoint":"https://example.invalid/other"}
            ],
            "jobs":[{"id":"listen","name":"监听","op":1,"service":{"start":"manual","route":"feed"}}]
        }
    });
    let archive = archive_with(manifest.clone(), module.to_vec());
    let binding = registry
        .with_db(|db| {
            db.execute(
                "INSERT INTO plugins(id,revision,enabled,grants,digest,manifest,archive)
                 VALUES('test.managed','rev',1,?1,?2,?3,?4)",
                rusqlite::params![grants.to_string(), package::digest(&archive), manifest.to_string(), archive],
            )?;
            db.execute_batch(
                "INSERT INTO plugin_jobs(revision,job_id,attempt,status,owner,updated_at,bindings)
                 VALUES('rev','listen','attempt','running',1,0,'test');
                 INSERT INTO plugin_accounts(plugin_id,revision,account_id,label,active,access_slot)
                 VALUES('test.managed','rev','00000000-0000-0000-0000-000000000001','测试',1,'offline');",
            )?;
            let current = active_services(db, "test.managed", "rev")?;
            Binding::resolve(&current, &authority, "feed")
        })
        .unwrap();
    let (stop, cancel) = watch::channel(false);
    (
        Access {
            authority,
            binding: Arc::new(binding),
            cancel,
        },
        stop,
    )
}

fn http(access: Access, body: reqwest::Body) -> ManagedStream {
    let guard = EchoGuard::new(Some(&AccountCredential {
        header: "Authorization".into(),
        prefix: "Bearer ".into(),
        secret: Zeroizing::new("synthetic-token".into()),
    }));
    ManagedStream {
        access,
        connection: Some(Box::new(Connection {
            guard,
            transport: Transport::Http {
                response: axum::http::Response::new(body).into(),
                pending: Bytes::new(),
            },
        })),
    }
}

#[tokio::test]
async fn granted_route_must_belong_to_this_service_and_be_a_fixed_stream_get() {
    let (access, _stop) = access();
    let registry = &access.authority.registry;
    let item = registry.current("test.managed").unwrap().unwrap();
    for route in ["other", "missing"] {
        assert!(matches!(
            Binding::resolve(&item, &access.authority, route),
            Err(PluginError::Denied(_))
        ));
    }
    for (field, value) in [
        ("method", json!("POST")),
        ("pathKeys", json!(["part"])),
        ("headerKeys", json!(["X-Trace-Id"])),
        ("queryKeys", json!(["q"])),
        ("cookies", json!(true)),
        ("stream", json!(null)),
    ] {
        let mut raw = serde_json::to_value(&item.manifest).unwrap();
        raw["services"]["routes"][0][field] = value;
        let mut invalid = item.clone();
        invalid.manifest = serde_json::from_value(raw).unwrap();
        assert!(
            Workflow::new(registry.clone(), &invalid).is_err(),
            "{field}"
        );
    }
    // 合法路由也不能绕过离线宿主，尤其不能从测试槽尝试读取系统凭据。
    assert!(matches!(
        ManagedStream::open(
            registry.clone(),
            &item,
            "feed",
            access.authority.clone(),
            access.cancel.clone(),
        )
        .await,
        Err(PluginError::Denied(_))
    ));
}

#[tokio::test]
async fn each_open_checks_the_whole_package_but_idle_verification_does_not_unpack_it() {
    let (permit, _stop) = access();
    let registry = &permit.authority.registry;
    let item = registry.current("test.managed").unwrap().unwrap();
    let open = |snapshot| {
        ManagedStream::open(
            registry.clone(),
            snapshot,
            "feed",
            permit.authority.clone(),
            permit.cancel.clone(),
        )
    };
    // 正常记录能抵达离线宿主的拦截点。只改快照中不属于 Binding 的字段也须拒绝。
    assert!(matches!(open(&item).await, Err(PluginError::Denied(_))));
    let mut renamed = item.clone();
    renamed.manifest.name.push('2');
    assert!(matches!(open(&renamed).await, Err(PluginError::Conflict)));
    let mut stale = item.clone();
    stale.digest = "b".repeat(64);
    assert!(matches!(open(&stale).await, Err(PluginError::Conflict)));

    // 整包摘要和库内清单均相符，只有模块正文与清单不符。只核对 ZIP 摘要不能发现。
    let broken = archive_with(
        serde_json::to_value(&item.manifest).unwrap(),
        b"changed".to_vec(),
    );
    registry
        .with_db(|db| {
            db.execute(
                "UPDATE plugins SET digest=?1,archive=?2",
                rusqlite::params![package::digest(&broken), broken],
            )?;
            Ok(())
        })
        .unwrap();
    let changed = registry.current("test.managed").unwrap().unwrap();
    assert!(matches!(open(&changed).await, Err(PluginError::Invalid(_))));
    registry
        .with_db(|db| {
            db.execute("UPDATE plugins SET digest=?1,archive=X''", [&item.digest])?;
            Ok(())
        })
        .unwrap();
    permit.verify().await.unwrap();
    assert!(matches!(open(&item).await, Err(PluginError::Invalid(_))));
}

#[tokio::test]
async fn rejected_responses_and_invalid_upgrades_are_terminal_only_for_managed_streams() {
    for status in [301u16, 307, 400, 401, 403, 429, 503] {
        for nonce in [None, Some("nonce")] {
            let response = || {
                axum::http::Response::builder()
                    .status(status)
                    .header("Location", "https://example.invalid/private")
                    .body(reqwest::Body::from("private"))
                    .unwrap()
                    .into()
            };
            let short = accept_response(response(), nonce, 64)
                .await
                .err()
                .unwrap()
                .short();
            let managed = accept_response(response(), nonce, 64)
                .await
                .err()
                .unwrap()
                .managed();
            assert!(matches!(short, PluginError::Runtime(_)));
            assert_eq!(short.to_string(), managed.to_string());
            assert!(!managed.to_string().contains("private"));
            if matches!(status, 401 | 403) {
                assert!(matches!(managed, PluginError::Denied(_)));
            } else {
                assert!(matches!(managed, PluginError::Invalid(_)));
            }
        }
    }
    for status in [101u16, 200] {
        let response = || {
            axum::http::Response::builder()
                .status(status)
                .header("Upgrade", "websocket")
                .header("Connection", "Upgrade")
                .header("Sec-WebSocket-Accept", "private-echo")
                .body(reqwest::Body::from(""))
                .unwrap()
                .into()
        };
        let short = accept_response(response(), Some("nonce"), 64)
            .await
            .err()
            .unwrap()
            .short();
        let managed = accept_response(response(), Some("nonce"), 64)
            .await
            .err()
            .unwrap()
            .managed();
        assert!(matches!(short, PluginError::Runtime(_)));
        assert!(matches!(managed, PluginError::Invalid(_)));
        assert_eq!(short.to_string(), managed.to_string());
        assert!(!managed.to_string().contains("private-echo"));
    }
}

#[tokio::test]
async fn credential_and_preparation_failures_cannot_be_mistaken_for_disconnects() {
    let (permit, _stop) = access();
    let invalid = AccountCredential {
        header: "Authorization".into(),
        prefix: "Bearer ".into(),
        secret: Zeroizing::new("synthetic\ninvalid".into()),
    };
    for error in [
        invalid.http_header().unwrap_err(),
        bad_step(),
        PluginError::Runtime("凭据不可用".into()),
    ] {
        let result: Result<()> = permit.guard(async { Err(error.into()) }).await;
        assert!(matches!(result, Err(PluginError::Invalid(_))));
    }
    permit
        .authority
        .registry
        .with_db(|db| {
            db.execute("UPDATE plugin_accounts SET active=0", [])?;
            Ok(())
        })
        .unwrap();
    let result: Result<()> = permit.guard(async { panic!("账号失效不得建连") }).await;
    assert!(matches!(result, Err(PluginError::Denied(_))));
}

#[tokio::test]
async fn only_disconnects_and_timeouts_in_http_bodies_allow_reconnect() {
    for (kind, retry) in [
        (io::ErrorKind::ConnectionReset, true),
        (io::ErrorKind::TimedOut, true),
        (io::ErrorKind::InvalidData, false),
        (io::ErrorKind::PermissionDenied, false),
    ] {
        let (permit, _stop) = access();
        let body = futures::stream::iter([Err::<Vec<u8>, _>(io::Error::from(kind))]);
        let mut stream = http(permit, reqwest::Body::wrap_stream(body));
        let error = stream.read().await.unwrap_err();
        if retry {
            assert!(matches!(error, PluginError::Runtime(_)), "{kind:?}");
        } else {
            assert!(matches!(error, PluginError::Invalid(_)), "{kind:?}");
        }
        assert!(stream.connection.is_none());
        assert!(matches!(stream.read().await, Err(PluginError::Conflict)));
    }
}

#[tokio::test]
async fn one_line_per_wake_with_backpressure_unicode_and_last_unterminated_line() {
    let (access, _stop) = access();
    let (mut tx, rx) = futures::channel::mpsc::channel::<io::Result<Vec<u8>>>(4);
    let mut stream = http(access, reqwest::Body::wrap_stream(rx));
    let full = "你🌲\r\n\n尾行";
    for chunk in [
        &full.as_bytes()[..2],
        &full.as_bytes()[2..5],
        &full.as_bytes()[5..],
    ] {
        tx.send(Ok(chunk.to_vec())).await.unwrap();
    }
    for expected in ["你🌲\r\n", "\n"] {
        let message = timeout(Duration::from_secs(2), stream.read())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(message.as_deref(), Some(expected));
    }
    drop(tx);
    assert_eq!(stream.read().await.unwrap().as_deref(), Some("尾行"));
    assert_eq!(stream.read().await.unwrap(), None);
    assert!(stream.connection.is_none());
}

#[tokio::test]
async fn http_limits_and_split_echo_close_the_connection_without_delivering_the_rest() {
    let (permit, _stop) = access();
    let mut stream = http(
        permit,
        "data: synthe\\u00\r\n\ndata: 74ic-token\nrest\n".into(),
    );
    assert!(stream.read().await.unwrap().is_some());
    assert_eq!(stream.read().await.unwrap().as_deref(), Some("\n"));
    let error = stream.read().await.unwrap_err();
    assert!(matches!(error, PluginError::Denied(_)));
    assert!(!error.to_string().contains("synthetic"));
    assert!(stream.connection.is_none());
    assert!(stream.read().await.is_err());

    let (permit, _stop) = access();
    let mut stream = http(permit, "\0".repeat(1024).into());
    assert!(matches!(stream.read().await, Err(PluginError::Limit(_))));
    assert!(stream.connection.is_none());
    let (permit, _stop) = access();
    let mut stream = http(permit, "not writable".into());
    assert!(stream.send("not sent").await.is_err());
    assert!(stream.connection.is_none());
}

#[tokio::test]
async fn idle_read_is_interrupted_by_cancellation_authority_account_or_route_revocation() {
    for change in [
        None,
        Some("UPDATE plugin_jobs SET status='cancelled'"),
        Some("UPDATE plugin_accounts SET access_slot=NULL"),
        Some("UPDATE plugin_accounts SET active=0"),
        Some("UPDATE plugins SET grants='[\"account.use\",\"storage.local\",\"network:other\"]'"),
        Some("UPDATE plugins SET revision='another'"),
    ] {
        let (permit, stop) = access();
        let registry = permit.authority.registry.clone();
        let pending = Arc::new(Notify::new());
        let notify = pending.clone();
        let body = futures::stream::poll_fn(move |_| {
            notify.notify_one();
            Poll::Pending::<Option<io::Result<Vec<u8>>>>
        });
        let mut stream = http(permit, reqwest::Body::wrap_stream(body));
        tokio::time::pause();
        let result = {
            let reading = stream.read();
            tokio::pin!(reading);
            tokio::select! {
                _ = pending.notified() => {},
                result = &mut reading => panic!("未进入读取等待：{result:?}"),
            }
            if let Some(change) = change {
                registry
                    .with_db(|db| Ok(db.execute_batch(change)?))
                    .unwrap();
            } else {
                stop.send(true).unwrap();
            }
            tokio::time::advance(Duration::from_secs(2)).await;
            tokio::time::resume();
            timeout(Duration::from_secs(2), reading).await.unwrap()
        };
        assert!(matches!(
            result,
            Err(PluginError::Cancelled | PluginError::Denied(_) | PluginError::Conflict)
        ));
        assert!(stream.connection.is_none());
    }
}

#[tokio::test]
async fn revocation_before_dispatch_or_during_io_blocks_both_send_and_delivery() {
    let (permit, _stop) = access();
    let registry = &permit.authority.registry;
    let result = permit
        .guard(async {
            registry.with_db(|db| {
                db.execute("UPDATE plugin_jobs SET attempt='replacement'", [])?;
                Ok(())
            })?;
            Ok("不能交给新任务")
        })
        .await;
    assert!(matches!(result, Err(PluginError::Cancelled)));
    let result: Result<()> = permit.guard(async { panic!("不得执行过期的写入") }).await;
    assert!(matches!(result, Err(PluginError::Cancelled)));
}

#[tokio::test]
async fn duplex_text_send_is_not_replayed_and_binary_does_not_reach_the_guest() {
    let (client, server) = tokio::io::duplex(1024);
    let mut client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
    let mut peer = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
    let mut guard = EchoGuard::new(None);
    let mut budget = Budget::default();
    send_text(&mut client, "一条消息".into()).await.unwrap();
    assert_eq!(
        peer.next().await.unwrap().unwrap(),
        Message::text("一条消息")
    );
    assert!(peer.next().now_or_never().is_none());
    peer.send(Message::Ping(Bytes::new())).await.unwrap();
    peer.send(Message::text("一条回复")).await.unwrap();
    let reply = receive_text(&mut client, &mut guard, &mut budget, 64)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.as_str(), "一条回复");
    peer.send(Message::text("\t\t")).await.unwrap();
    let error = receive_text(&mut client, &mut guard, &mut budget, 3)
        .await
        .unwrap_err();
    assert_eq!(error.managed().to_string(), too_long().to_string());
    for managed in [false, true] {
        peer.send(Message::Binary(Bytes::new())).await.unwrap();
        let error = receive_text(&mut client, &mut guard, &mut budget, 64)
            .await
            .unwrap_err();
        if managed {
            assert!(matches!(error.managed(), PluginError::Invalid(_)));
        } else {
            assert!(matches!(error.short(), PluginError::Runtime(_)));
        }
    }
    // 客户端会自动回应 Ping，但不能重放最初发送的业务文本。
    while let Some(message) = peer.next().now_or_never() {
        assert!(matches!(message, Some(Ok(Message::Pong(_)))));
    }
    drop(peer);
    let error = send_text(&mut client, "只尝试一次".into())
        .await
        .unwrap_err();
    assert!(matches!(error.managed(), PluginError::Runtime(_)));
}

#[tokio::test]
async fn malformed_socket_frames_and_policy_closes_are_not_disconnects() {
    use tokio::io::AsyncWriteExt;
    for (frame, retry) in [
        (&[0x81, 1, 0xff][..], false),       // 非 UTF-8 文本
        (&[0xc1, 0][..], false),             // 未协商的扩展位
        (&[0x88, 2, 0x03, 0xf0][..], false), // 1008：策略拒绝
        (&[0x88, 2, 0x03, 0xf4][..], true),  // 1012：服务重启
        (&[][..], true),                     // 未发送关闭帧即断线
    ] {
        let (client, mut peer) = tokio::io::duplex(128);
        let mut client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
        peer.write_all(frame).await.unwrap();
        peer.shutdown().await.unwrap();
        let error = receive_text(
            &mut client,
            &mut EchoGuard::new(None),
            &mut Budget::default(),
            64,
        )
        .await
        .unwrap_err()
        .managed();
        if retry {
            assert!(matches!(error, PluginError::Runtime(_)), "{frame:?}");
        } else {
            assert!(matches!(error, PluginError::Invalid(_)), "{frame:?}");
        }
    }
}
