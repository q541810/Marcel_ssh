//! 插件服务的完整操作流程，覆盖登录、撤权和离线存储。
use super::*;
use serde_json::json;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::timeout;

async fn login_plugin(manager: &PluginManager) -> Installed {
    let bytes = bundle_with("login.test", "1.0.0", ECHO, |manifest| {
        manifest["api"] = json!("^2.2");
        manifest["permissions"]["required"] = json!([ACCOUNT_USE, "network:profile"]);
        manifest["services"] = json!({
            "accounts":{"oauth":{"authorizationEndpoint":"https://example.invalid/authorize",
                "tokenEndpoint":"https://example.invalid/token","clientId":"example"}},
            "routes":[{"id":"profile","name":"查询","endpoint":"https://example.invalid/me",
                "method":"GET","useAccount":true}]
        });
    });
    install_with_grants(
        manager,
        &bytes,
        vec![ACCOUNT_USE.into(), "network:profile".into()],
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn cancelling_login_or_disabling_plugin_closes_only_the_pending_callback() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let item = login_plugin(&manager).await;
    for disable in [false, true] {
        let (opened, browser) = oneshot::channel();
        let login = manager.login(
            item.manifest.id.clone(),
            item.revision.clone(),
            "账号".into(),
            "login".into(),
            move |url| {
                opened.send(url).unwrap();
                Ok(())
            },
        );
        let revoke = async {
            let url = url::Url::parse(&browser.await.unwrap()).unwrap();
            assert_eq!(url.host_str(), Some("example.invalid"));
            let redirect = url
                .query_pairs()
                .find(|(k, _)| k == "redirect_uri")
                .unwrap()
                .1;
            let callback = url::Url::parse(&redirect).unwrap();
            assert_eq!(callback.host_str(), Some("127.0.0.1"));
            assert_eq!(callback.path(), "/oauth/callback");
            if disable {
                change(&manager, &item, Change::Disable).await.unwrap();
            } else {
                assert!(manager.cancel("login"));
            }
            callback.port().unwrap()
        };
        let (result, port) = timeout(Duration::from_secs(10), async {
            tokio::join!(login, revoke)
        })
        .await
        .unwrap();
        assert!(matches!(result, Err(PluginError::Cancelled)));
        assert!(!manager.cancel("login"));
        assert_eq!(manager.counts(), (0, 0));
        assert!(tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err());
        let current = manager.list().await.unwrap().pop().unwrap();
        assert_eq!(current.enabled, !disable);
        if !disable {
            assert_eq!(current.revision, item.revision);
            assert!(current.services.unwrap().accounts.is_empty());
        }
    }
}

#[tokio::test]
async fn stale_corrupt_or_invalid_login_never_launches_the_browser() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let item = login_plugin(&manager).await;
    let attempt = |revision: String, label: &str| {
        manager.login(
            item.manifest.id.clone(),
            revision,
            label.into(),
            request(),
            |_| panic!("不可打开浏览器"),
        )
    };
    assert!(matches!(
        attempt(request(), "个人").await,
        Err(PluginError::Conflict)
    ));
    assert!(attempt(item.revision.clone(), "  ").await.is_err());
    let db = rusqlite::Connection::open(crate::data::DataSourceId::PluginRegistry.path(dir.path()))
        .unwrap();
    db.execute("UPDATE plugins SET archive=x'00'", []).unwrap();
    assert!(attempt(item.revision.clone(), "个人").await.is_err());
    assert_eq!(manager.counts(), (0, 0));
}

/// 从安装包到 SQLite，再重建管理器。验证宿主的设置、存储回传与隔离，
/// 避免只测示例内部生成的 JSON，漏掉 Rust 编译产物和宿主协议不兼容。
#[cfg(target_os = "windows")]
#[tokio::test]
#[ignore = "先在仓库根目录执行 python examples/plugins/build.py notebook-rust --test"]
async fn notebook_rust_over_restart() {
    async fn edit(manager: &PluginManager, p: &Installed, change: ServiceChange) -> Installed {
        manager
            .configure(p.manifest.id.clone(), p.revision.clone(), change, request())
            .await
            .unwrap()
    }
    async fn call(
        manager: &PluginManager,
        p: &Installed,
        action: &str,
        input: &str,
    ) -> Result<String> {
        let result = manager
            .run(
                p.manifest.id.clone(),
                p.revision.clone(),
                action.into(),
                input.into(),
                request(),
            )
            .await?;
        Ok(result.output)
    }
    let settings = |page: &str, title: &str| ServiceChange::Settings {
        values: json!({"page": page, "title": title})
            .as_object()
            .unwrap()
            .clone(),
    };
    let dir = tempfile::tempdir().unwrap();
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../scratch/v2-p3/notebook-rust.marcel-plugin");
    let bytes = std::fs::read(file).expect("请先构建离线便签示例");
    let body = "周三 🌏\n带上会议记录";
    {
        let manager = PluginManager::new(dir.path());
        let initial = install_with_grants(&manager, &bytes, vec![STORAGE_LOCAL.into()])
            .await
            .unwrap();
        let p = edit(&manager, &initial, settings("工作", "日程")).await;
        assert!(matches!(
            call(&manager, &initial, "write", "旧页").await,
            Err(PluginError::Conflict)
        ));
        assert_eq!(
            call(&manager, &p, "write", body).await.unwrap(),
            "已保存「工作」便签。"
        );
        let p = edit(&manager, &p, settings("生活", "")).await;
        assert_eq!(
            call(&manager, &p, "read", "").await.unwrap(),
            "「生活」暂无便签。"
        );
        call(&manager, &p, "write", "买菜").await.unwrap();
    }
    let manager = PluginManager::new(dir.path());
    let p = manager.list().await.unwrap().pop().unwrap();
    assert_eq!(call(&manager, &p, "read", "").await.unwrap(), "买菜");
    call(&manager, &p, "delete", "").await.unwrap();
    assert_eq!(
        call(&manager, &p, "read", "").await.unwrap(),
        "「生活」暂无便签。"
    );
    let p = edit(&manager, &p, settings("工作", "新标题")).await;
    assert_eq!(
        call(&manager, &p, "read", "").await.unwrap(),
        format!("日程\n{body}")
    );
    let p = edit(&manager, &p, ServiceChange::ClearData).await;
    assert_eq!(
        call(&manager, &p, "read", "").await.unwrap(),
        "「工作」暂无便签。"
    );
    let disabled = change(&manager, &p, Change::Disable)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        call(&manager, &disabled, "write", "停用后写入").await,
        Err(PluginError::Denied(_))
    ));
}
