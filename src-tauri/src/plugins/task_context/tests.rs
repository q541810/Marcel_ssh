//! 使用临时 JS 包、内存注册表和模拟的目标复核，不启动 Tauri、SSH、模型或网络服务。
use super::*;
use crate::plugins::{
    tests::{install_with_grants, javascript_bundle},
    AccountInfo, Change,
};
use serde_json::json;
use std::future::ready;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::task::JoinHandle;

const ID: &str = "test.task-context";
const SESSION: &str = "terminal";
const MAIN: &str = "main";
const GRANT: &str = "invoke:task.context";
const SET: &str = r#" { "directory": "\u002fwork/project", "context":"第一行\n第二行" } "#;
const CLEAR: &str = r#"{"clear":true}"#;
const ACK: &str = r#"{"ack":true}"#;
const SOURCE: &str = r#"
export async function run(op, raw, host) {
    const input = JSON.parse(raw).input;
    const response = await host.step({service:{host:{operation:"task.context", input}}});
    return {result:response.host.result};
}
"#;

#[test]
fn input_is_a_strict_named_object_and_preserves_remote_path_semantics() {
    assert!(Input::parse(CLEAR).unwrap().is_none());
    let path = "/a b/'$()`/符号链接/../实际目录/";
    let input = Input::parse(&json!({"directory":path}).to_string())
        .unwrap()
        .unwrap();
    assert_eq!(input.directory.as_deref(), Some(path));
    assert!(input.context.is_none());
    assert!(Input::parse(r#"{"directory":"/"}"#).unwrap().is_some());
    let text = Input::parse(r#"{"context":" 第一行\n第二行 "}"#)
        .unwrap()
        .unwrap();
    assert!(text.directory.is_none());
    assert_eq!(text.context.as_deref(), Some(" 第一行\n第二行 "));
    for raw in [
        "",
        "null",
        "{}",
        "[]",
        r#"["/work"]"#,
        r#"{"directory":"relative"}"#,
        r#"{"directory":"C:\\project"}"#,
        r#"{"directory":"/work\t"}"#,
        r#"{"directory":"/a\u0085b"}"#,
        r#"{"directory":null,"context":"a"}"#,
        r#"{"context":" \n\t"}"#,
        r#"{"context":"a\u0000b"}"#,
        r#"{"context":false}"#,
        r#"{"clear":false}"#,
        r#"{"clear":null}"#,
        r#"{"directory":"/x","clear":false}"#,
        r#"{"clear":true,"context":"a"}"#,
        r#"{"directory":"/x","directory":"/y"}"#,
        r#"{"context":"a","sessionId":"other"}"#,
    ] {
        assert!(Input::parse(raw).is_err(), "错误接受了 {raw:?}");
    }
}

#[test]
fn clearing_an_empty_scope_invalidates_an_earlier_writer_only_for_that_scope() {
    let contexts = Contexts::default();
    let scope = Scope::new(SESSION, MAIN);
    let slow = contexts.revision(&scope);
    contexts.replace(scope.clone(), slow, None).unwrap();
    assert!(contexts.replace(scope.clone(), slow, None).is_err());
    assert!(contexts.get(&scope).is_none());
    assert_eq!(contexts.revision(&Scope::new("other", MAIN)), 0);
    assert_eq!(contexts.revision(&Scope::new(SESSION, "other")), 0);
}

async fn isolated(dir: &tempfile::TempDir) -> (PluginManager, Installed) {
    let mut host = PluginManager::new(dir.path());
    Arc::get_mut(&mut host.registry).unwrap().simulation =
        Some(Arc::new(|_| panic!("上下文操作不得发出网络请求")));
    host.observe_invocations(|| {});
    let archive = javascript_bundle(ID, "1.0.0", SOURCE, |manifest| {
        manifest["api"] = json!("^2.16");
        manifest["actions"] = json!([{"id":"request","name":"请求","op":1}]);
        manifest["permissions"]["optional"] = json!([GRANT]);
        manifest["services"] = json!({"hostOperations":[OPERATION]});
    });
    let item = install_with_grants(&host, &archive, vec![GRANT.into()])
        .await
        .unwrap();
    (host, item)
}

struct Approval {
    approved: PluginManager,
    ticket: String,
    revision: String,
    run: JoinHandle<Result<String>>,
}

impl Approval {
    async fn request(host: &PluginManager, item: &Installed, input: &str) -> Self {
        let run = {
            let host = host.clone();
            let revision = item.revision.clone();
            let input = input.to_owned();
            tokio::spawn(async move {
                host.run(
                    ID.into(),
                    revision,
                    "request".into(),
                    input,
                    "action".into(),
                )
                .await
                .map(|result| result.output)
            })
        };
        let ticket = tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                if let Some(request) = host.service_requests().pop() {
                    break request.ticket.clone();
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("未收到上下文申请");
        let key = host
            .service_permit(ticket.clone(), MAIN.into())
            .await
            .unwrap();
        assert!(host.for_ui(Some(&key), "other").is_err());
        Self {
            approved: host.for_ui(Some(&key), MAIN).unwrap(),
            ticket,
            revision: item.revision.clone(),
            run,
        }
    }

    fn entry(&self) -> String {
        format!("{ENTRY_PREFIX}{}", self.ticket)
    }

    async fn apply(&self, input: &str) -> Result<()> {
        self.approved
            .apply_task_context(
                ID.into(),
                self.revision.clone(),
                self.entry(),
                input,
                (SESSION, MAIN),
                || ready(Ok(("server".into(), 7))),
            )
            .await
    }

    async fn confirm(self) {
        self.approved
            .service_reply(&self.ticket, Some(ACK.into()))
            .unwrap();
        assert_eq!(self.run.await.unwrap().unwrap(), ACK);
    }
}

fn snapshot(host: &PluginManager) -> TaskContextSnapshot {
    host.task_context_snapshot(SESSION, MAIN, |child| {
        assert!(child.is_none() || child.as_deref() == Some("child"));
        ready(Ok(("server".into(), 7)))
    })
    .unwrap()
}

#[tokio::test]
async fn exact_once_approval_replacement_and_clear_never_retarget_a_running_task() {
    let dir = tempfile::tempdir().unwrap();
    let (host, item) = isolated(&dir).await;
    let first = Approval::request(&host, &item, SET).await;
    assert!(first.apply(SET.trim()).await.is_err());
    assert!(first.apply(CLEAR).await.is_err());
    assert!(first
        .approved
        .apply_task_context(
            ID.into(),
            item.revision.clone(),
            "button".into(),
            SET,
            (SESSION, MAIN),
            || ready(Ok(("server".into(), 7))),
        )
        .await
        .is_err());
    assert!(host
        .registry
        .task_contexts
        .get(&Scope::new(SESSION, MAIN))
        .is_none());
    first.apply(SET).await.unwrap();
    assert!(first.apply(SET).await.is_err());
    first.confirm().await;

    let original = snapshot(&host);
    assert_eq!(original.directory(), Some("/work/project"));
    assert_eq!(original.context(), Some("第一行\n第二行"));
    original.verify().await.unwrap();
    assert!(host
        .task_context_snapshot("other", MAIN, |_| ready(Ok(("server".into(), 7))))
        .is_none());
    assert!(host
        .task_context_snapshot(SESSION, "other", |_| ready(Ok(("server".into(), 7))))
        .is_none());
    let separate = PluginManager::new(dir.path());
    assert!(separate
        .task_context_snapshot(SESSION, MAIN, |_| ready(Ok(("server".into(), 7))))
        .is_none());
    let child = original.clone().for_child(SESSION, "child", false).unwrap();
    child.verify().await.unwrap();
    assert!(original.clone().for_child(SESSION, "child", true).is_none());
    assert!(original
        .clone()
        .for_child("other", "child", false)
        .is_none());
    assert!(child.clone().for_child(SESSION, "nested", false).is_none());
    for (connection, generation) in [("other", 7), ("server", 8)] {
        let changed = host
            .task_context_snapshot(SESSION, MAIN, move |_| {
                ready(Ok((connection.into(), generation)))
            })
            .unwrap();
        assert!(changed.verify().await.is_err());
    }

    let second = Approval::request(&host, &item, SET).await;
    second.apply(SET).await.unwrap();
    second.confirm().await;
    assert!(original.verify_for_start().await.is_err());
    assert!(child.verify_for_start().await.is_err());
    let current = snapshot(&host);
    current.verify().await.unwrap();
    let clear = Approval::request(&host, &item, CLEAR).await;
    clear.apply(CLEAR).await.unwrap();
    clear.confirm().await;
    assert!(current.verify().await.is_err());
    assert!(host
        .registry
        .task_contexts
        .get(&Scope::new(SESSION, MAIN))
        .is_none());
}

#[tokio::test]
async fn reconnect_or_cancellation_during_approval_cannot_commit() {
    let dir = tempfile::tempdir().unwrap();
    let (host, item) = isolated(&dir).await;
    for cancel in [false, true] {
        let pending = Approval::request(&host, &item, SET).await;
        let calls = AtomicU64::new(0);
        let result = pending
            .approved
            .apply_task_context(
                ID.into(),
                item.revision.clone(),
                pending.entry(),
                SET,
                (SESSION, MAIN),
                || {
                    let call = calls.fetch_add(1, Ordering::Relaxed);
                    if cancel && call == 1 {
                        host.service_reply(&pending.ticket, None).unwrap();
                    }
                    ready(Ok(("server".into(), if cancel { 7 } else { 7 + call })))
                },
            )
            .await;
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert!(result.is_err());
        assert!(host
            .registry
            .task_contexts
            .get(&Scope::new(SESSION, MAIN))
            .is_none());
        if !cancel {
            host.service_reply(&pending.ticket, None).unwrap();
        }
        assert!(pending.run.await.unwrap().is_err());
    }
}

#[tokio::test]
async fn authority_requires_the_current_package_grant_revision_and_account() {
    let dir = tempfile::tempdir().unwrap();
    let (host, item) = isolated(&dir).await;
    let first = Approval::request(&host, &item, SET).await;
    first.apply(SET).await.unwrap();
    first.confirm().await;
    let current = snapshot(&host);
    current.verify().await.unwrap();
    let mut revoked = item.clone();
    revoked.grants.clear();
    assert!(Owner::from_item(&revoked).is_err());
    let mut switched = item.clone();
    let state = switched.services.as_mut().unwrap();
    state.active_account = Some("account".into());
    state.accounts.push(AccountInfo {
        id: "account".into(),
        label: "测试".into(),
        needs_login: false,
    });
    assert!(Owner::from_item(&switched).unwrap() != current.binding.owner);
    switched.services.as_mut().unwrap().accounts[0].needs_login = true;
    assert!(Owner::from_item(&switched).is_err());

    // 只有内存库：模拟另一进程损坏安装包，不依赖本进程的变更通知。
    let archive: Vec<u8> = host
        .registry
        .with_db(|db| {
            let archive = db.query_row("SELECT archive FROM plugins WHERE id=?1", [ID], |row| {
                row.get(0)
            })?;
            db.execute("UPDATE plugins SET archive=X'00' WHERE id=?1", [ID])?;
            Ok(archive)
        })
        .unwrap();
    assert!(current.verify().await.is_err());
    host.registry
        .with_db(|db| {
            db.execute(
                "UPDATE plugins SET archive=?2 WHERE id=?1",
                rusqlite::params![ID, archive],
            )?;
            Ok(())
        })
        .unwrap();
    current.verify().await.unwrap();
    let disabled = host
        .change(
            ID.into(),
            item.revision,
            Change::Disable,
            vec![],
            "disable".into(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(current.verify().await.is_err());
    assert!(snapshot(&host).verify_for_start().await.is_err());
    assert!(host
        .registry
        .task_contexts
        .get(&Scope::new(SESSION, MAIN))
        .is_none());
    let enabled = host
        .change(
            ID.into(),
            disabled.revision,
            Change::Enable,
            vec![GRANT.into()],
            "enable".into(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(current.verify().await.is_err());
    let second = Approval::request(&host, &enabled, SET).await;
    second.apply(SET).await.unwrap();
    second.confirm().await;
    let after_reapproval = snapshot(&host);
    after_reapproval.verify().await.unwrap();
    host.change(
        ID.into(),
        enabled.revision,
        Change::Permissions,
        vec![],
        "revoke".into(),
    )
    .await
    .unwrap();
    assert!(after_reapproval.verify_for_start().await.is_err());
    assert!(host
        .registry
        .task_contexts
        .get(&Scope::new(SESSION, MAIN))
        .is_none());
}

#[tokio::test]
async fn stale_root_releases_only_its_own_binding_and_transient_errors_keep_it() {
    let dir = tempfile::tempdir().unwrap();
    let (host, item) = isolated(&dir).await;
    let pending = Approval::request(&host, &item, SET).await;
    pending.apply(SET).await.unwrap();
    pending.confirm().await;
    let unavailable = host
        .task_context_snapshot(SESSION, MAIN, |_| {
            ready(Err(PluginError::Runtime("临时读取失败".into())))
        })
        .unwrap();
    assert!(unavailable.verify_for_start().await.is_err());
    let before = snapshot(&host);
    before.verify_for_start().await.unwrap();
    let reconnected = host
        .task_context_snapshot(SESSION, MAIN, |_| ready(Ok(("server".into(), 8))))
        .unwrap();
    let child = reconnected
        .clone()
        .for_child(SESSION, "child", false)
        .unwrap();
    assert!(child.verify_for_start().await.is_err());
    before.verify().await.unwrap();
    let scope = Scope::new(SESSION, MAIN);
    let revision = host.registry.task_contexts.revision(&scope);
    assert!(reconnected.verify_for_start().await.is_err());
    assert!(host.registry.task_contexts.get(&scope).is_none());
    assert_eq!(host.registry.task_contexts.revision(&scope), revision + 1);
    assert!(before.verify().await.is_err());
}
