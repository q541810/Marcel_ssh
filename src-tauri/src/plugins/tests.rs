use super::*;
use std::io::{Cursor, Write};
use uuid::Uuid;
use zip::{write::SimpleFileOptions, ZipWriter};

mod assembly_sessions;
mod composition_examples;
mod exchange_sessions;
mod extension_examples;
mod extension_sessions;
#[cfg(any(target_os = "windows", target_os = "android"))]
mod magpie_example;
mod model_sessions;
mod resources216;
mod service_sessions;
mod tool_sessions;
mod ui_only;
mod ui_sessions;

fn request() -> String {
    Uuid::new_v4().to_string()
}

fn bundle(id: &str, version: &str, code: &str) -> Vec<u8> {
    bundle_with(id, version, code, |_| {})
}

pub(crate) fn bundle_with(
    id: &str,
    version: &str,
    code: &str,
    customize: impl FnOnce(&mut serde_json::Value),
) -> Vec<u8> {
    let wasm = wat::parse_str(format!(
        r#"(module
        (memory (export "memory") 1)
        (global $count (mut i32) (i32.const 48))
        (func (export "buf") (result i32) i32.const 0)
        {code}
    )"#
    ))
    .unwrap();
    let mut manifest = serde_json::json!({
        "formatVersion":1, "id":id, "version":version, "name":"本机测试",
        "platforms":[std::env::consts::OS], "runtime":"wasm32-wasip1", "api":"^2.0",
        "actions":[{"id":"execute","name":"运行","op":1}],
        "permissions":{"required":[],"optional":["host.info"]},
        "bufferBytes": 4096, "moduleSha256":package::digest(&wasm)
    });
    customize(&mut manifest);
    archive_with(manifest, wasm)
}

/// 单文件脚本夹具同样走清单检查、安装和实际 QuickJS 执行。
pub(crate) fn javascript_bundle(
    id: &str,
    version: &str,
    source: &str,
    customize: impl FnOnce(&mut serde_json::Value),
) -> Vec<u8> {
    let mut manifest = serde_json::json!({
        "formatVersion":1, "id":id, "version":version, "name":"本机测试",
        "platforms":[std::env::consts::OS], "runtime":"javascript", "api":"^2.9",
        "permissions":{"required":[],"optional":[]},
        "bufferBytes":65536, "moduleSha256":package::digest(source.as_bytes())
    });
    customize(&mut manifest);
    archive_with(manifest, source.as_bytes().to_vec())
}

pub(super) fn archive_with(manifest: serde_json::Value, module: Vec<u8>) -> Vec<u8> {
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    let filename = if manifest["runtime"] == package::RUNTIME_JS {
        package::JS_MAIN
    } else {
        "plugin.wasm"
    };
    for (name, bytes) in [
        ("manifest.json", manifest.to_string().into_bytes()),
        (filename, module),
    ] {
        archive
            .start_file(name, SimpleFileOptions::default())
            .unwrap();
        archive.write_all(&bytes).unwrap();
    }
    archive.finish().unwrap().into_inner()
}

pub(super) const ECHO: &str = r#"(func (export "run") (param i32 i32) (result i32) local.get 1)"#;
const COUNT: &str = r#"(func (export "run") (param i32 i32) (result i32)
    global.get $count i32.const 1 i32.add global.set $count
    i32.const 0 global.get $count i32.store8 i32.const 1)"#;
const LOOP: &str = r#"(func (export "run") (param i32 i32) (result i32)
    (loop br 0) unreachable)"#;

async fn install(manager: &PluginManager, bytes: &[u8]) -> Result<Installed> {
    install_with_grants(manager, bytes, vec![]).await
}

pub(super) async fn install_with_grants(
    manager: &PluginManager,
    bytes: &[u8],
    grants: Vec<String>,
) -> Result<Installed> {
    let preview = manager
        .inspect(async { Ok(bytes.to_vec()) }, request())
        .await?;
    manager
        .install(
            async { Ok(bytes.to_vec()) },
            preview.digest,
            preview.current.map(|p| p.revision),
            grants,
            request(),
        )
        .await
}

async fn run(manager: &PluginManager, p: &Installed, input: &str) -> Result<String> {
    Ok(manager
        .run(
            p.manifest.id.clone(),
            p.revision.clone(),
            "execute".into(),
            input.to_owned(),
            request(),
        )
        .await?
        .output)
}

async fn change(manager: &PluginManager, p: &Installed, op: Change) -> Result<Option<Installed>> {
    manager
        .change(
            p.manifest.id.clone(),
            p.revision.clone(),
            op,
            vec![],
            request(),
        )
        .await
}

#[tokio::test]
async fn local_install_is_lazy_and_survives_restart_without_sharing_instances() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let path = crate::data::DataSourceId::PluginRegistry.path(dir.path());
    assert!(!path.exists());
    let pkg = bundle("demo.one", "1.0.0", COUNT);
    let one = install(&manager, &pkg).await.unwrap();
    assert!(path.exists());
    assert_eq!(manager.counts(), (0, 0));
    assert_eq!(run(&manager, &one, "").await.unwrap(), "1");
    assert_eq!(run(&manager, &one, "").await.unwrap(), "2");
    let two = install(&manager, &bundle("demo.two", "1.0.0", COUNT))
        .await
        .unwrap();
    assert_eq!(run(&manager, &two, "").await.unwrap(), "1");
    assert_eq!(manager.counts(), (0, 2));
    manager.shutdown();
    assert_eq!(manager.counts(), (0, 0));
    assert!(matches!(
        run(&manager, &one, "").await,
        Err(PluginError::Cancelled)
    ));
    drop(manager);
    let manager = PluginManager::new(dir.path());
    let restored = manager.list().await.unwrap();
    assert_eq!(restored.len(), 2);
    assert_eq!(restored[0].manifest.id, "demo.two");
    assert_eq!(restored[1].manifest.id, "demo.one");
    assert_eq!(manager.counts(), (0, 0));
    assert_eq!(run(&manager, &one, "").await.unwrap(), "1");
}

#[tokio::test]
async fn validation_is_inert_and_unusable_replacement_never_displaces_current() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let v1 = install(&manager, &bundle("demo", "1.0.0", ECHO))
        .await
        .unwrap();
    let bad = bundle(
        "demo",
        "2.0.0",
        &format!(r#"(func (export "_initialize") unreachable) {ECHO}"#),
    );
    let preview = manager
        .inspect(async { Ok(bad.clone()) }, request())
        .await
        .unwrap();
    assert_eq!(preview.current.unwrap().revision, v1.revision);
    let trial = manager
        .install(
            async { Ok(bad) },
            preview.digest,
            Some(v1.revision.clone()),
            vec![],
            request(),
        )
        .await;
    assert!(matches!(trial, Err(PluginError::Runtime(_))));
    let newer = bundle("demo", "2.0.0", COUNT);
    let substitution = manager
        .install(
            async { Ok(newer) },
            v1.digest.clone(),
            Some(v1.revision.clone()),
            vec![],
            request(),
        )
        .await;
    assert!(matches!(substitution, Err(PluginError::Conflict)));
    assert_eq!(run(&manager, &v1, "中文 🦀").await.unwrap(), "中文 🦀");
    assert!(manager.list().await.unwrap()[0].previous.is_none());
}

#[tokio::test]
async fn permissions_are_bound_to_one_local_revision_and_never_resurrect() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let first = install(&manager, &bundle("demo", "1.0.0", COUNT))
        .await
        .unwrap();
    assert_eq!(run(&manager, &first, "").await.unwrap(), "1");
    let authorize = |grant: &str| {
        manager.change(
            "demo".into(),
            first.revision.clone(),
            Change::Enable,
            vec![grant.to_string()],
            request(),
        )
    };
    assert!(matches!(
        authorize("ssh").await,
        Err(PluginError::Denied(_))
    ));
    let enabled = authorize("host.info").await.unwrap().unwrap();
    assert_eq!(enabled.grants, ["host.info"]);
    assert_eq!(run(&manager, &enabled, "").await.unwrap(), "1");
    assert!(matches!(
        run(&manager, &first, "").await,
        Err(PluginError::Conflict)
    ));
    assert!(matches!(
        manager
            .run(
                "demo".into(),
                enabled.revision.clone(),
                "private".into(),
                "".into(),
                request()
            )
            .await,
        Err(PluginError::Denied(_))
    ));
    let bytes = bundle("demo", "2.0.0", ECHO);
    let second = install(&manager, &bytes).await.unwrap();
    assert!(second.grants.is_empty());
    assert!(matches!(
        change(&manager, &enabled, Change::Remove).await,
        Err(PluginError::Conflict)
    ));
    let reinstalled = install(&manager, &bytes).await.unwrap();
    assert_eq!(reinstalled.previous.as_ref().unwrap().version, "1.0.0");
    let old = change(&manager, &reinstalled, Change::Rollback)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old.digest, first.digest);
    assert_ne!(old.revision, first.revision);
    assert_eq!(old.previous.as_ref().unwrap().version, "2.0.0");
    assert!(old.grants.is_empty());
    assert_eq!(run(&manager, &old, "").await.unwrap(), "1");
    let disabled = change(&manager, &old, Change::Disable)
        .await
        .unwrap()
        .unwrap();
    assert!(disabled.grants.is_empty() && !disabled.enabled);
    assert_eq!(manager.counts(), (0, 0));
    assert!(matches!(
        run(&manager, &disabled, "").await,
        Err(PluginError::Denied(_))
    ));
    assert!(change(&manager, &disabled, Change::Remove)
        .await
        .unwrap()
        .is_none());
    assert!(manager.list().await.unwrap().is_empty());
    assert_eq!(manager.counts(), (0, 0));
}

#[tokio::test]
async fn racing_installs_of_same_id_cannot_silently_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let a = bundle("demo", "1.0.0", COUNT);
    let b = bundle("demo", "2.0.0", ECHO);
    let import = |bytes: Vec<u8>| {
        let digest = package::digest(&bytes);
        manager.install(async move { Ok(bytes) }, digest, None, vec![], request())
    };
    let result = tokio::join!(import(a), import(b));
    assert!(matches!(
        result,
        (Ok(_), Err(PluginError::Conflict)) | (Err(PluginError::Conflict), Ok(_))
    ));
    let all = manager.list().await.unwrap();
    assert_eq!(all.len(), 1);
    assert!(all[0].previous.is_none());
    assert_eq!(manager.counts(), (0, 0));
}

#[tokio::test]
async fn cancelled_read_keeps_no_registration_or_half_install() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let id = request();
    let bytes = bundle("demo", "1.0.0", ECHO);
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let read = async {
        let _ = tx.send(());
        std::future::pending().await
    };
    let operation = manager.install(read, package::digest(&bytes), None, vec![], id.clone());
    let stop = async {
        rx.await.unwrap();
        let same = manager
            .install(
                async { Ok(bytes.clone()) },
                package::digest(&bytes),
                None,
                vec![],
                id.clone(),
            )
            .await;
        assert!(matches!(same, Err(PluginError::Invalid(_))));
        assert!(manager.cancel(&id));
        assert!(!manager.cancel(&id));
    };
    let (result, ()) = tokio::join!(operation, stop);
    assert!(matches!(result, Err(PluginError::Cancelled)));
    assert!(manager.list().await.unwrap().is_empty());
    assert_eq!(manager.counts(), (0, 0));
    install(&manager, &bytes).await.unwrap();
}

async fn until_running(manager: &PluginManager, count: usize) {
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while manager.counts().0 < count {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn disable_interrupts_inflight_and_queued_but_other_plugin_keeps_state() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let slow = install(&manager, &bundle("slow", "1.0.0", LOOP))
        .await
        .unwrap();
    let other = install(&manager, &bundle("other", "1.0.0", COUNT))
        .await
        .unwrap();
    assert_eq!(run(&manager, &other, "").await.unwrap(), "1");
    let disable = async {
        until_running(&manager, 2).await;
        assert_eq!(run(&manager, &other, "").await.unwrap(), "2");
        change(&manager, &slow, Change::Disable).await.unwrap();
    };
    let (a, b, ()) = tokio::join!(run(&manager, &slow, ""), run(&manager, &slow, ""), disable);
    assert!(matches!(a, Err(PluginError::Cancelled)));
    assert!(matches!(b, Err(PluginError::Cancelled)));
    assert_eq!(run(&manager, &other, "").await.unwrap(), "3");
    assert_eq!(manager.counts(), (0, 1));
}

#[tokio::test]
async fn guest_failures_and_cancellation_do_not_poison_retries() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let code = r#"(func (export "run") (param i32 i32) (result i32)
        local.get 1 i32.const 1 i32.eq if unreachable end
        local.get 1 i32.const 2 i32.eq if (loop br 0) end
        local.get 1)"#;
    let p = install(&manager, &bundle("demo", "1.0.0", code))
        .await
        .unwrap();
    assert!(matches!(
        run(&manager, &p, "1").await,
        Err(PluginError::Runtime(_))
    ));
    assert_eq!(manager.counts(), (0, 0));
    let id = request();
    let task = manager.run(
        "demo".into(),
        p.revision.clone(),
        "execute".into(),
        "22".into(),
        id.clone(),
    );
    let stop = async {
        until_running(&manager, 1).await;
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        assert!(manager.cancel(&id));
    };
    let (result, ()) = tokio::join!(task, stop);
    assert!(matches!(result, Err(PluginError::Cancelled)));
    assert_eq!(manager.counts(), (0, 0));
    assert_eq!(run(&manager, &p, "重试").await.unwrap(), "重试");
}

#[tokio::test]
async fn idle_instances_expire_and_active_plugins_rebuild_on_demand() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let p = install(&manager, &bundle("demo", "1.0.0", COUNT))
        .await
        .unwrap();
    assert_eq!(run(&manager, &p, "").await.unwrap(), "1");
    assert_eq!(manager.counts(), (0, 1));
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(65)).await;
    tokio::task::yield_now().await;
    tokio::time::resume();
    assert_eq!(manager.counts(), (0, 0));
    assert_eq!(run(&manager, &p, "").await.unwrap(), "1");
}

#[tokio::test]
async fn pending_inspection_neither_holds_runtime_slots_nor_blocks_exit() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let one = install(&manager, &bundle("demo", "1.0.0", ECHO))
        .await
        .unwrap();
    let id = request();
    let read = manager.inspect(std::future::pending(), id.clone());
    let waiting = manager.inspect(std::future::pending(), request());
    let run_and_exit = async {
        until_running(&manager, 2).await;
        assert_eq!(run(&manager, &one, "继续").await.unwrap(), "继续");
        assert!(manager.cancel(&id));
        manager.shutdown();
    };
    let (a, b, ()) = tokio::join!(read, waiting, run_and_exit);
    assert!(matches!(a, Err(PluginError::Cancelled)));
    assert!(matches!(b, Err(PluginError::Cancelled)));
    assert_eq!(manager.counts(), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn inspection_timeout_releases_reader_and_metadata_is_not_written() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    assert!(matches!(
        manager.inspect(std::future::pending(), request()).await,
        Err(PluginError::Runtime(_))
    ));
    assert_eq!(manager.counts(), (0, 0));
    assert!(!crate::data::DataSourceId::PluginRegistry
        .path(dir.path())
        .exists());
}

#[tokio::test]
async fn preview_compares_prereleases_and_ignores_build_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    install(&manager, &bundle("demo", "2.0.0+build.12", ECHO))
        .await
        .unwrap();
    for (version, expected) in [
        ("1.9.0+new", true),
        ("2.0.0-beta.1", true),
        ("2.0.0+build.7", false),
        ("2.0.1-beta.1", false),
    ] {
        let preview = manager
            .inspect(async { Ok(bundle("demo", version, ECHO)) }, request())
            .await
            .unwrap();
        assert_eq!(preview.downgrade, expected, "{version}");
    }
}

#[tokio::test]
async fn tampered_package_never_runs_and_cannot_break_other_entries() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let old = install(&manager, &bundle("demo", "1.0.0", COUNT))
        .await
        .unwrap();
    let current = install(&manager, &bundle("demo", "1.1.0", ECHO))
        .await
        .unwrap();
    let other = install(&manager, &bundle("other", "1.0.0", COUNT))
        .await
        .unwrap();
    let db = rusqlite::Connection::open(crate::data::DataSourceId::PluginRegistry.path(dir.path()))
        .unwrap();
    db.execute(
        "UPDATE plugins SET archive=previous_archive WHERE id='demo'",
        [],
    )
    .unwrap();
    assert!(matches!(
        run(&manager, &current, "").await,
        Err(PluginError::Invalid(_))
    ));
    db.execute(
        "UPDATE plugins SET manifest=CAST(X'80' AS TEXT) WHERE id='demo'",
        [],
    )
    .unwrap();
    let all = manager.list().await.unwrap();
    assert_eq!(all.len(), 2);
    assert!(all
        .iter()
        .any(|p| p.manifest.id == "demo" && p.problem.is_some()));
    assert_eq!(run(&manager, &other, "").await.unwrap(), "1");
    let back = change(&manager, &current, Change::Rollback)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(back.digest, old.digest);
    assert_eq!(run(&manager, &back, "").await.unwrap(), "1");
}

#[tokio::test]
async fn persistence_error_keeps_previous_permissions_and_running_state() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let first = install(&manager, &bundle("demo", "1.0.0", COUNT))
        .await
        .unwrap();
    let old = manager
        .change(
            first.manifest.id,
            first.revision,
            Change::Enable,
            vec!["host.info".into()],
            request(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run(&manager, &old, "").await.unwrap(), "1");
    let db = rusqlite::Connection::open(crate::data::DataSourceId::PluginRegistry.path(dir.path()))
        .unwrap();
    db.execute_batch("CREATE TRIGGER fail_install BEFORE UPDATE ON plugins BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    let result = install(&manager, &bundle("demo", "2.0.0", ECHO)).await;
    assert!(matches!(result, Err(PluginError::Storage)));
    assert_eq!(run(&manager, &old, "").await.unwrap(), "2");
    let current = manager.list().await.unwrap().remove(0);
    assert!(current.previous.is_none());
    assert_eq!(current.revision, old.revision);
    assert_eq!(current.grants, ["host.info"]);
}

#[tokio::test]
async fn damaged_grants_are_recoverable_without_reimporting_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let current = install(&manager, &bundle("demo", "1.0.0", ECHO))
        .await
        .unwrap();
    let db = rusqlite::Connection::open(crate::data::DataSourceId::PluginRegistry.path(dir.path()))
        .unwrap();
    db.execute(
        "UPDATE plugins SET grants=CAST(X'80' AS TEXT) WHERE id='demo'",
        [],
    )
    .unwrap();
    let damaged = manager.list().await.unwrap().remove(0);
    assert!(damaged.problem.is_some() && damaged.needs_regrant && damaged.grants.is_empty());
    assert!(run(&manager, &current, "").await.is_err());
    let fixed = change(&manager, &damaged, Change::Enable)
        .await
        .unwrap()
        .unwrap();
    assert!(fixed.problem.is_none() && !fixed.needs_regrant);
    assert_eq!(run(&manager, &fixed, "完成").await.unwrap(), "完成");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_pool_preserves_warm_state_when_every_slot_runs_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let mut clients = vec![];
    for i in 0..super::execution::SLOTS {
        let p = install(&manager, &bundle(&format!("counter{i}"), "1.0.0", COUNT))
            .await
            .unwrap();
        assert_eq!(run(&manager, &p, "").await.unwrap(), "1");
        clients.push(p);
    }
    for n in 2..=8 {
        let mut callers = tokio::task::JoinSet::new();
        for client in &clients {
            let p = client.clone();
            let m = manager.clone();
            callers.spawn(async move { run(&m, &p, "").await.unwrap() });
        }
        while let Some(output) = callers.join_next().await {
            assert_eq!(output.unwrap(), n.to_string());
        }
    }
    assert_eq!(manager.counts(), (0, super::execution::SLOTS));
    let extra = install(&manager, &bundle("extra", "1.0.0", COUNT))
        .await
        .unwrap();
    assert_eq!(run(&manager, &extra, "").await.unwrap(), "1");
    assert_eq!(manager.counts(), (0, super::execution::SLOTS));
}

/// 标准 Go 的初始化与重复 WASI 导入、小栈下的解释器分派等，微型 WAT
/// 不能完整覆盖。普通单测不依赖开发者额外安装两个交叉编译工具链。
#[cfg(target_os = "windows")]
#[tokio::test]
#[ignore = "先在仓库根目录执行 python examples/plugins/build.py --test"]
async fn real_wasi_examples_through_plugin_manager() {
    let samples = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../scratch/v2-p1/samples");
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let sample = |name: &str| {
        std::fs::read(samples.join(format!("{name}.marcel-plugin"))).expect("请先构建插件示例")
    };
    let go = install(&manager, &sample("model-go")).await.unwrap();
    let rust = install(&manager, &sample("memory-rust")).await.unwrap();
    let call = |plugin: &Installed, action: &str, input: &str| {
        manager.run(
            plugin.manifest.id.clone(),
            plugin.revision.clone(),
            action.into(),
            input.into(),
            request(),
        )
    };
    let prompt = "你好，世界 🌏";
    let response = call(&go, "request", prompt).await.unwrap();
    let json: serde_json::Value = serde_json::from_str(&response.output).unwrap();
    assert_eq!(json["messages"][0]["content"], prompt);
    assert_eq!(json["stream"], true);
    let models = call(&go, "models", "").await.unwrap();
    assert!(models.output.contains("example-local"));
    call(&rust, "remember", "会议改到周三").await.unwrap();
    let found = call(&rust, "search", "周三").await.unwrap();
    assert_eq!(found.output, "会议改到周三");
    let denied = call(&rust, "environment", "").await.unwrap();
    assert!(denied.output.contains("未授权"));
    let granted = manager
        .change(
            rust.manifest.id,
            rust.revision,
            Change::Enable,
            vec!["host.info".into()],
            request(),
        )
        .await
        .unwrap()
        .unwrap();
    let status = call(&granted, "environment", "").await.unwrap();
    let info: serde_json::Value = serde_json::from_str(&status.output).unwrap();
    assert_eq!(info["platform"], std::env::consts::OS);
    let reset = call(&granted, "search", "周三").await.unwrap();
    assert!(!reset.output.contains("会议改到周三"));
}
