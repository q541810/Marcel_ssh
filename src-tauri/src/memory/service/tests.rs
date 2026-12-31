use super::*;
use crate::memory::model::MemoryPatch;
use crate::plugins::{test_plugin_bundle, Change, Installed};

const ID: &str = "test.memory-services";

impl PluginMemory {
    async fn apply(
        &self,
        scopes: &[ScopeRef],
        source: Source,
        ops: &[WriteOp],
    ) -> Result<Vec<String>> {
        self.apply_checked(scopes, source, ops, std::future::ready(Ok(())))
            .await
    }
}

fn target() -> ScopeContext {
    ScopeContext {
        connection_id: Some("private-host".into()),
        group: Some("private-group".into()),
        connection_name: Some("private-name".into()),
    }
}

fn entry() -> Value {
    json!({
        "id":"m1", "scope":opaque(ID,&ScopeRef::host("private-host")), "kind":"fact",
        "title":"维护窗口", "content":"周三下午", "inject":"full","pinned":false,
        "version":1, "source":"user"
    })
}

fn add(scope: ScopeRef, title: &str) -> NewMemory {
    NewMemory {
        scope: scope.scope,
        scope_key: scope.key,
        kind: Kind::Fact,
        title: title.into(),
        content: "周三下午".into(),
        pinned: false,
        inject: Inject::Full,
        source_conversation_id: Some("private-conversation".into()),
        source_message_id: Some("private-message".into()),
    }
}

fn change(id: &str, version: i64, patch: MemoryPatch) -> WriteOp {
    WriteOp::Update {
        id: id.to_owned(),
        expected_version: Some(version),
        patch,
    }
}

#[test]
fn scopes_are_private_and_only_issued_keys_can_be_returned() {
    let scopes = target().scopes();
    let allowed = Allowed::new(ID, &scopes).unwrap();
    assert_eq!(allowed.keys, super::scopes(ID, &target()));
    assert!(!json!(allowed.keys).to_string().contains("private-"));
    let memory = add(ScopeRef::host("private-host"), "维护窗口");
    let encoded = allowed.add(&memory).unwrap();
    assert_eq!(encoded["scope"], entry()["scope"]);
    assert!(!encoded.to_string().contains("private-"));
    assert!(allowed.add(&add(ScopeRef::host("other"), "其他")).is_err());
    for invalid in [
        json!({"scope":"host","key":"private-host"}),
        json!({"scope":"user","key":"private-host"}),
        json!(opaque("other", &ScopeRef::host("private-host"))),
        json!(opaque(ID, &ScopeRef::host("other"))),
        json!(["user", ""]),
    ] {
        let mut data = entry();
        data["scope"] = invalid;
        assert!(Pages::default()
            .push(json!({"items":[data],"more":false}), &allowed)
            .is_err());
    }
    let mut page = Pages::default();
    assert!(!page
        .push(json!({"items":[entry()],"more":false}), &allowed)
        .unwrap());
    assert_eq!(page.items[0].scope_ref(), scopes[2]);
    assert!(page.items[0].source_conversation_id.is_none());
    assert!(page.items[0].source_message_id.is_none());
}

#[test]
fn pages_cannot_repeat_stall_or_smuggle_local_metadata() {
    let allowed = Allowed::new(ID, &target().scopes()).unwrap();
    let mut page = Pages::default();
    let entries = json!({"items":[entry()],"more":true});
    assert!(page.push(entries.clone(), &allowed).unwrap());
    assert!(page.push(entries, &allowed).is_err());
    for body in [
        json!({"items":[],"more":true}),
        json!({"items":[],"more":false,"error":"extra"}),
        json!({"items":[]}),
        json!({"items":[entry(),entry()],"more":false}),
    ] {
        assert!(Pages::default().push(body, &allowed).is_err());
    }
    for (name, value) in [
        ("sourceMessageId", json!("local")),
        ("id", json!("bad\nidentifier")),
        ("updatedAt", json!("not-a-date")),
        ("version", json!(0)),
        ("version", json!(9_007_199_254_740_992_i64)),
        ("title", json!(" ")),
        ("content", json!("x".repeat(601))),
    ] {
        let mut value_entry = entry();
        value_entry[name] = value;
        assert!(Pages::default()
            .push(json!({"items":[value_entry],"more":false}), &allowed)
            .is_err());
    }
}

#[test]
fn edits_recheck_previous_version_move_target_and_user_protection() {
    let allowed = Allowed::new(ID, &target().scopes()).unwrap();
    let mut page = Pages::default();
    page.push(json!({"items":[entry()],"more":false}), &allowed)
        .unwrap();
    let encode = |source, ops: &[WriteOp]| allowed.changes(page.items.clone(), source, ops);
    let to_group = MemoryPatch {
        scope: Some(ScopeRef::group("private-group")),
        ..Default::default()
    };
    let to_other = MemoryPatch {
        scope: Some(ScopeRef::host("another")),
        ..Default::default()
    };
    let demote = MemoryPatch {
        inject: Some(Inject::Title),
        ..Default::default()
    };
    for op in [
        change("m1", 1, to_other),
        change("m1", 2, to_group.clone()),
        change("m1", 1, MemoryPatch::default()),
        WriteOp::Delete {
            id: "unknown".into(),
            expected_version: None,
        },
        WriteOp::Delete {
            id: "m1".into(),
            expected_version: Some(2),
        },
    ] {
        assert!(encode(Source::User, &[op]).is_err());
    }
    assert!(encode(Source::Reflection, &[change("m1", 1, demote.clone())]).is_err());
    let edits = encode(
        Source::User,
        &[
            change("m1", 1, to_group),
            change("m1", 2, demote),
            WriteOp::Delete {
                id: "m1".into(),
                expected_version: None,
            },
        ],
    )
    .unwrap();
    assert!(!json!(edits).to_string().contains("private-"));
    assert_eq!(edits[0]["scope"], json!(allowed.keys[1]));
    assert_eq!(edits[1]["inject"], "title");
    assert_eq!(edits[2]["expectedVersion"], 3);
    let update = change(
        "m1",
        1,
        MemoryPatch {
            pinned: Some(true),
            ..Default::default()
        },
    );
    for result in [
        json!({"ids":[]}),
        json!({"ids":["other"]}),
        json!({"ids":["m1"],"text":"hidden"}),
    ] {
        assert!(applied(result, std::slice::from_ref(&update)).is_err());
    }
    assert_eq!(applied(json!({"ids":["m1"]}), &[update]).unwrap(), ["m1"]);
}

async fn install(host: &PluginManager, bytes: Vec<u8>, grants: &[&str]) -> Installed {
    let preview = host
        .inspect(async { Ok(bytes.clone()) }, "inspect".into())
        .await
        .unwrap();
    host.install(
        async { Ok(bytes) },
        preview.digest,
        None,
        grants.iter().map(|g| g.to_string()).collect(),
        "install".into(),
    )
    .await
    .unwrap()
}

async fn select(host: &PluginManager, item: Option<&Installed>) -> ProviderBinding {
    let kind = ProviderKind::Memory;
    let old = host.provider_binding(kind).await.unwrap();
    host.select_provider(kind, old.selection, item.map(ExtensionTarget::from))
        .await
        .unwrap()
        .into_iter()
        .find(|binding| binding.kind == kind)
        .unwrap()
}

async fn fixture(host: &PluginManager, grants: &[&str]) -> (Installed, ProviderBinding) {
    with_items(host, grants, &[]).await
}

async fn with_items(
    host: &PluginManager,
    grants: &[&str],
    items: &[Value],
) -> (Installed, ProviderBinding) {
    let raw = json!({"result":{"items":items,"more":false}}).to_string();
    let wat = format!(
        r#"
        (data (i32.const 8192) {raw:?})
        (func (export "run") (param i32 i32) (result i32)
          i32.const 0 i32.const 8192 i32.const {n} memory.copy i32.const {n})"#,
        n = raw.len()
    );
    let bytes = test_plugin_bundle(ID, "1.0.0", &wat, |manifest| {
        manifest["api"] = json!("^2.5");
        manifest["actions"] = json!([]);
        manifest["permissions"] = json!({"required":["provider:memory"],"optional":[MEMORY_MANAGE,MEMORY_REFLECT,MEMORY_EXTERNAL]});
        manifest["services"] = json!({"providers":[{"kind":"memory","op":1}]});
    });
    let item = install(host, bytes, grants).await;
    let binding = select(host, Some(&item)).await;
    (item, binding)
}

#[tokio::test]
async fn nested_guards_do_not_embed_the_wasm_call_in_every_future() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let (_, binding) = fixture(&host, &["provider:memory", MEMORY_MANAGE]).await;
    let service = PluginMemory::bound(&host, &binding, MemoryUse::Manage)
        .await
        .unwrap();
    let context = target();
    let scopes = context.scopes();
    // MCP 和助手会给操作再套一层取消守卫。最外层 Future 不应随任务大小增长。
    let nested = service.while_current(service.while_current(service.list(&scopes)));
    let empty = service.while_current(std::future::ready(()));
    assert_eq!(
        std::mem::size_of_val(&nested),
        std::mem::size_of_val(&empty)
    );
    let entries = nested.await.unwrap().unwrap().unwrap();
    assert!(entries.is_empty());
    // 只检查编译后的异步状态体积，避免数据量、设备速度影响测试结果。
    // 每个入口可能被多次包装、传递，不能把整个 WASM 执行状态内嵌到其中。
    let item = add(scopes[0].clone(), "测试");
    let inputs = [WriteOp::Add {
        memory: item.clone(),
    }];
    let before = std::future::ready(Ok(()));
    for (name, bytes) in [
        (
            "bound",
            std::mem::size_of_val(&PluginMemory::bound(&host, &binding, MemoryUse::Manage)),
        ),
        ("list", std::mem::size_of_val(&service.list(&scopes))),
        (
            "search",
            std::mem::size_of_val(&service.search(&context, "测试", std::future::ready(Ok(())))),
        ),
        (
            "add",
            std::mem::size_of_val(&service.add(&context, &item, std::future::ready(Ok(())))),
        ),
        (
            "apply",
            std::mem::size_of_val(&service.apply_checked(&scopes, Source::User, &inputs, before)),
        ),
    ] {
        assert!(bytes < 32 * 1024, "{name} future 占用 {bytes} 字节");
    }
}

#[tokio::test]
async fn each_privileged_surface_needs_its_own_permission_and_never_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let builtin = host.provider_binding(ProviderKind::Memory).await.unwrap();
    assert!(PluginMemory::bound(&host, &builtin, MemoryUse::Manage)
        .await
        .is_err());
    let (item, binding) = fixture(&host, &["provider:memory", MEMORY_MANAGE]).await;
    for role in [MemoryUse::Reflect, MemoryUse::External] {
        assert!(matches!(
            PluginMemory::bound(&host, &binding, role).await,
            Err(PluginError::Denied(_))
        ));
    }
    let click = PluginMemory::bound(&host, &binding, MemoryUse::Interactive)
        .await
        .unwrap();
    assert!(click.list(&target().scopes()).await.is_err());
    let manager = PluginMemory::bound(&host, &binding, MemoryUse::Manage)
        .await
        .unwrap();
    assert!(manager.list(&target().scopes()).await.unwrap().is_empty());
    assert!(manager
        .apply(&target().scopes(), Source::Reflection, &[])
        .await
        .is_err());
    host.change(
        item.manifest.id,
        item.revision,
        Change::Disable,
        vec![],
        "disable".into(),
    )
    .await
    .unwrap();
    assert!(manager.verify().await.is_err());
    let stale = host.provider_binding(ProviderKind::Memory).await.unwrap();
    assert!(stale.plugin_id.is_some() && stale.revision.is_none());
    assert!(PluginMemory::bound(&host, &stale, MemoryUse::Manage)
        .await
        .is_err());
}

#[tokio::test]
async fn reflection_claims_only_after_preflight_and_does_not_retry_a_bad_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let (_, binding) = fixture(&host, &["provider:memory", MEMORY_REFLECT]).await;
    let service = PluginMemory::bound(&host, &binding, MemoryUse::Reflect)
        .await
        .unwrap();
    let scopes = target().scopes();
    let missing = WriteOp::Delete {
        id: "missing".into(),
        expected_version: Some(1),
    };
    let mut claims = 0;
    assert!(service
        .apply_checked(&scopes, Source::Reflection, &[missing], async {
            claims += 1;
            Ok(())
        })
        .await
        .is_err());
    // 测试模块始终只返回空列表。提交成功与否无法从回包判断，此时游标已经认领。
    let insert = WriteOp::Add {
        memory: add(scopes[0].clone(), "示例"),
    };
    assert!(service
        .apply_checked(&scopes, Source::Reflection, &[insert], async {
            claims += 1;
            Ok(())
        })
        .await
        .is_err());
    assert_eq!(claims, 1);
    let empty = service
        .apply_checked(&scopes, Source::Reflection, &[], async {
            claims += 1;
            Ok(())
        })
        .await
        .unwrap();
    assert!(empty.is_empty());
    assert_eq!(claims, 2);
    select(&host, None).await;
    let stale = service
        .apply_checked(&scopes, Source::Reflection, &[], async {
            panic!("切换后不应提交")
        })
        .await;
    assert!(stale.is_err());
}

#[tokio::test]
async fn policy_rechecked_after_the_provider_returns_old_data() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let (_, binding) = with_items(&host, &["provider:memory", MEMORY_EXTERNAL], &[entry()]).await;
    let service = PluginMemory::bound(&host, &binding, MemoryUse::External)
        .await
        .unwrap();
    let remove = WriteOp::Delete {
        id: "m1".into(),
        expected_version: Some(1),
    };
    let result = service
        .apply_checked(&target().scopes(), Source::Mcp, &[remove], async {
            tokio::task::yield_now().await;
            Err(PluginError::Denied("已切换到只读".into()))
        })
        .await;
    assert!(matches!(result, Err(PluginError::Denied(message)) if message=="已切换到只读"));
}

pub(crate) async fn while_memory_queued<T>(
    host: &PluginManager,
    queued: impl Future<Output = T>,
    change: impl Future<Output = ()>,
) -> T {
    // 真实调用先取得该修订的串行锁及 WASM 名额，停在第一次交付给插件之前。
    let target = host
        .provider_binding(ProviderKind::Memory)
        .await
        .unwrap()
        .target()
        .unwrap();
    let (entered, held) = tokio::sync::oneshot::channel();
    let (release, released) = tokio::sync::oneshot::channel();
    let blocker = host.invoke_extension_checked(
        &target,
        ExtensionCall::Provider(ProviderKind::Memory),
        json!({"action":"inject","scopes":[ScopeRef::user()],"readOnly":true}),
        ExtensionContext::default(),
        Some(Box::pin(async {
            entered.send(()).unwrap();
            released.await.unwrap();
            Err(PluginError::Cancelled)
        })),
    );
    tokio::pin!(blocker);
    tokio::select! {
        result = &mut blocker => panic!("未取得记忆服务执行权 {:?}", result.err()),
        ready = held => ready.unwrap(),
    }

    let mut queued = Box::pin(queued);
    // 让第二个请求实际轮询，直到策略发生变化时仍被第一个请求阻挡。
    assert!(
        tokio::time::timeout(Duration::from_millis(150), &mut queued)
            .await
            .is_err()
    );
    change.await;
    release.send(()).unwrap();
    assert!(matches!(blocker.await, Err(PluginError::Cancelled)));
    tokio::time::timeout(Duration::from_secs(5), queued)
        .await
        .unwrap()
}

#[tokio::test]
async fn queued_write_checks_the_latest_policy_after_acquiring_the_memory_lane() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let (_, binding) = fixture(&host, &["provider:memory", MEMORY_EXTERNAL]).await;
    let service = PluginMemory::bound(&host, &binding, MemoryUse::External)
        .await
        .unwrap();
    let scopes = target().scopes();
    let changes = [WriteOp::Add {
        memory: add(scopes[0].clone(), "排队中"),
    }];
    let writable = AtomicBool::new(true);
    let queued = service.apply_checked(&scopes, Source::Mcp, &changes, async {
        if writable.load(Ordering::SeqCst) {
            panic!("仍在等待串行锁时提前放行了写入")
        }
        Err(PluginError::Denied("只读".into()))
    });
    let result = while_memory_queued(&host, queued, async {
        writable.store(false, Ordering::SeqCst)
    })
    .await;
    assert!(matches!(result, Err(PluginError::Denied(message)) if message=="只读"));
}

#[tokio::test]
async fn provider_switch_while_waiting_for_final_policy_check_cancels_without_submission() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let (item, binding) = fixture(&host, &["provider:memory", MEMORY_MANAGE]).await;
    let service = PluginMemory::bound(&host, &binding, MemoryUse::Manage)
        .await
        .unwrap();
    let scopes = target().scopes();
    let changes = [WriteOp::Add {
        memory: add(scopes[0].clone(), "待提交"),
    }];
    let (start, ready) = tokio::sync::oneshot::channel();
    let write = service.apply_checked(&scopes, Source::User, &changes, async {
        start.send(()).unwrap();
        std::future::pending().await
    });
    tokio::pin!(write);
    tokio::select! {
        result = &mut write => panic!("未等到最终核验 {result:?}"),
        signal = ready => signal.unwrap(),
    }
    select(&host, None).await;
    select(&host, Some(&item)).await;
    let result = tokio::time::timeout(Duration::from_secs(3), write)
        .await
        .unwrap();
    assert!(matches!(result, Err(PluginError::Cancelled)));
}

#[tokio::test]
async fn other_process_reselection_is_checked_before_releasing_a_result() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let (item, binding) = fixture(&host, &["provider:memory", MEMORY_EXTERNAL]).await;
    let external = PluginMemory::bound(&host, &binding, MemoryUse::External)
        .await
        .unwrap();
    let other = PluginManager::new(dir.path());
    let result = external
        .while_current(async {
            select(&other, None).await;
            select(&other, Some(&item)).await;
            "这个结果不应交给客户端"
        })
        .await;
    assert!(matches!(result, Err(PluginError::Conflict)));
}

#[tokio::test]
async fn switch_or_revoke_stops_waiting_for_model_and_old_selection_never_resumes() {
    for disable in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let (item, binding) = fixture(&host, &["provider:memory", MEMORY_REFLECT]).await;
        let manager = PluginMemory::bound(&host, &binding, MemoryUse::Reflect)
            .await
            .unwrap();
        let (started, signal) = tokio::sync::oneshot::channel();
        let pending = manager.while_current(async {
            started.send(()).unwrap();
            std::future::pending::<()>().await
        });
        tokio::pin!(pending);
        tokio::select! {
            value = &mut pending => panic!("服务提前结束 {value:?}"),
            ready = signal => ready.unwrap(),
        }
        if disable {
            host.change(
                item.manifest.id,
                item.revision,
                Change::Disable,
                vec![],
                "disable".into(),
            )
            .await
            .unwrap();
        } else {
            select(&host, None).await;
            select(&host, Some(&item)).await;
        }
        let result = tokio::time::timeout(Duration::from_secs(3), pending)
            .await
            .unwrap();
        assert!(matches!(result, Err(PluginError::Cancelled)));
        assert!(manager.verify().await.is_err());
    }
}

#[cfg(any(target_os = "windows", target_os = "android"))]
#[tokio::test]
#[ignore = "先在仓库根目录执行 python examples/plugins/build.py persistent-memory-rust --test"]
async fn offline_example_works_across_real_roles_and_restart() {
    let folder = std::env::var_os("MARCEL_P6_PLUGIN_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/v2-p6/packages")
        });
    let bytes = std::fs::read(folder.join("persistent-memory-rust.marcel-plugin")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let item = install(
        &host,
        bytes,
        &[
            "provider:memory",
            "storage.local",
            MEMORY_MANAGE,
            MEMORY_EXTERNAL,
            MEMORY_REFLECT,
        ],
    )
    .await;
    let binding = select(&host, Some(&item)).await;
    let scopes = target().scopes();
    let memory = PluginMemory::bound(&host, &binding, MemoryUse::Manage)
        .await
        .unwrap();
    let new_items: Vec<_> = (0..=PAGE)
        .map(|i| WriteOp::Add {
            memory: add(scopes[2].clone(), &format!("维护窗口{i}")),
        })
        .collect();
    let ids = memory
        .apply(&scopes, Source::User, &new_items)
        .await
        .unwrap();
    let loaded = memory.list(&scopes).await.unwrap();
    assert_eq!(loaded.len(), PAGE + 1);
    assert!(loaded
        .iter()
        .all(|item| item.scope_ref() == scopes[2] && item.version == 1));
    assert!(memory.list(&scopes[..2]).await.unwrap().is_empty());
    let edit = change(
        &ids[0],
        1,
        MemoryPatch {
            scope: Some(scopes[1].clone()),
            title: Some("新时间".into()),
            ..Default::default()
        },
    );
    let denied = memory
        .apply_checked(
            &scopes,
            Source::Assistant,
            std::slice::from_ref(&edit),
            async {
                tokio::task::yield_now().await;
                Err(PluginError::Conflict)
            },
        )
        .await;
    assert!(matches!(denied, Err(PluginError::Conflict)));
    assert!(memory.list(&scopes[..2]).await.unwrap().is_empty());
    memory
        .apply(&scopes, Source::Assistant, std::slice::from_ref(&edit))
        .await
        .unwrap();
    assert!(memory
        .apply(&scopes, Source::Assistant, &[edit])
        .await
        .is_err());
    let updated = memory.list(&scopes[..2]).await.unwrap();
    assert_eq!(updated.len(), 1);
    assert_eq!(updated[0].version, 2);
    assert_eq!(updated[0].source, Source::Assistant);
    drop(memory);
    drop(host);
    let host = PluginManager::new(dir.path());
    let auto = PluginMemory::bound(&host, &binding, MemoryUse::Reflect)
        .await
        .unwrap();
    let remembered = WriteOp::Add {
        memory: add(scopes[0].clone(), "其他提醒"),
    };
    let new_id = auto
        .apply(&scopes, Source::Reflection, &[remembered])
        .await
        .unwrap();
    let mcp = PluginMemory::bound(&host, &binding, MemoryUse::External)
        .await
        .unwrap();
    assert!(mcp
        .inject(&target(), true)
        .await
        .unwrap()
        .contains("新时间"));
    assert!(mcp
        .list(&scopes)
        .await
        .unwrap()
        .iter()
        .any(|entry| entry.id == new_id[0] && entry.title == "其他提醒"));
    mcp.apply(
        &scopes,
        Source::Mcp,
        &[WriteOp::Delete {
            id: new_id[0].clone(),
            expected_version: Some(1),
        }],
    )
    .await
    .unwrap();
    let ui = PluginMemory::bound(&host, &binding, MemoryUse::Interactive)
        .await
        .unwrap();
    assert!(ui
        .add(
            &target(),
            &add(scopes[2].clone(), "已取消的笔记"),
            std::future::ready(Err(PluginError::Conflict)),
        )
        .await
        .is_err());
    ui.add(
        &target(),
        &add(scopes[2].clone(), "按钮添加"),
        std::future::ready(Ok(())),
    )
    .await
    .unwrap();
    assert!(ui
        .search(&target(), "按钮添加", std::future::ready(Ok(())))
        .await
        .unwrap()
        .contains("按钮添加"));
    assert!(ui
        .add(
            &target(),
            &add(ScopeRef::host("another"), "越界"),
            std::future::ready(Ok(()))
        )
        .await
        .is_err());
    let all = mcp.list(&scopes).await.unwrap();
    assert!(!all.iter().any(|item| item.title == "已取消的笔记"));
    assert!(!all.iter().any(|item| item.id == new_id[0]));
}
