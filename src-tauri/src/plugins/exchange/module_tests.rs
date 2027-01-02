//! 只在临时库安装测试插件。内置端从契约表读取，不应出现在安装记录里。
use super::*;
use crate::plugins::ExtensionTarget;

fn module_id() -> &'static str {
    native::CONTRACTS[0].id
}

async fn host_binding(host: &PluginManager) -> ExchangeBinding {
    host.exchange_bindings()
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.consumer_id == native::ID && row.id == module_id())
        .unwrap()
}

fn selected(host: &PluginManager) -> Result<Option<ExchangeRoute>> {
    host.registry.with_db(|db| module_route(db, module_id()))
}

fn use_native(row: &ExchangeBinding) -> ExchangeChange {
    ExchangeChange {
        plugin_id: Some(native::ID.into()),
        revision: Some(native::REVISION.into()),
        ..change(row, None)
    }
}

async fn provider(host: &PluginManager, name: &str, version: &str, granted: bool) -> Installed {
    let permission = format!("provide:{}", module_id());
    let permissions = [permission.as_str()];
    let bundle = declarations(
        name,
        &[],
        &permissions,
        json!({"provides":[{"id":module_id(),"name":"替代实现","version":version,"op":2}]}),
    );
    install(host, &bundle, if granted { &permissions } else { &[] }).await
}

#[test]
fn built_in_default_needs_no_installation_scan_and_rejects_unknown_contracts() {
    // 只有选择表可读。未做过选择和主动恢复内置都不应查询安装清单。
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE plugins(id TEXT PRIMARY KEY,revision TEXT);")
        .unwrap();
    storage::init(&db).unwrap();
    db.execute_batch("DROP TABLE plugins;").unwrap();
    assert!(module_route(&db, module_id()).unwrap().is_none());
    let disconnect = ExchangeChange {
        consumer_id: native::ID.into(),
        consumer_revision: native::REVISION.into(),
        kind: Capability,
        id: module_id().into(),
        selection: String::new(),
        plugin_id: None,
        revision: None,
    };
    storage::save(&db, &disconnect, Peer::native(), None).unwrap();
    assert!(module_route(&db, module_id()).unwrap().is_none());
    assert!(module_route(&db, "native:unknown").is_err());
}

#[tokio::test]
async fn host_only_offers_matching_exports_and_never_falls_back_after_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    install(&host, &exporter("unrelated", "1.0.0"), EXPORTS).await;
    assert!(host.exchange_bindings().await.unwrap().is_empty());
    let denied = provider(&host, "locked", "1.3.0", false).await;
    let incompatible = provider(&host, "wrong", "2.0.0", true).await;
    let active = provider(&host, "ready", "1.3.0", true).await;
    let rows = host.exchange_bindings().await.unwrap();
    assert_eq!(rows.len(), 1);
    let first = &rows[0];
    assert_eq!(first.consumer_id, native::ID);
    assert_eq!(first.consumer_name, native::NAME);
    assert_eq!(first.consumer_revision, native::REVISION);
    assert_eq!(first.kind, Capability);
    assert_eq!(first.id, module_id());
    assert_eq!(first.name, native::CONTRACTS[0].name);
    assert_eq!(first.version, native::RANGE);
    assert!(!first.required && first.granted && first.problem.is_none());
    assert_eq!(first.candidates.len(), 3);
    assert!(selected(&host).unwrap().is_none());
    for invalid in [&denied, &incompatible] {
        assert!(matches!(
            host.select_exchange(change(first, Some(invalid))).await,
            Err(PluginError::Denied(_))
        ));
    }
    let valid = change(first, Some(&active));
    for forged in [
        use_native(first),
        ExchangeChange {
            consumer_id: "native:other".into(),
            ..valid.clone()
        },
        ExchangeChange {
            consumer_revision: "old".into(),
            ..valid.clone()
        },
        ExchangeChange {
            kind: Event,
            ..valid.clone()
        },
        ExchangeChange {
            id: "demo.transform".into(),
            ..valid.clone()
        },
    ] {
        assert!(host.select_exchange(forged).await.is_err());
    }
    host.select_exchange(valid.clone()).await.unwrap();
    assert!(host.select_exchange(valid).await.is_err());
    let before = selected(&host).unwrap().unwrap();
    assert_eq!(before.module_id(), module_id());
    assert_eq!(before.version, "1.3.0");
    assert_eq!(before.source().id, native::ID);
    assert_eq!(before.target.id, active.manifest.id);
    verify(&host, &before).unwrap();
    let next = host
        .configure(
            active.manifest.id.clone(),
            active.revision.clone(),
            ServiceChange::ClearData,
            request(),
        )
        .await
        .unwrap();
    assert!(verify(&host, &before).is_err());
    let migrated = selected(&host).unwrap().unwrap();
    assert_eq!(migrated.selection, before.selection);
    assert_eq!(migrated.target.revision, next.revision);
    for item in [denied, incompatible, next] {
        host.change(
            item.manifest.id,
            item.revision,
            Change::Remove,
            vec![],
            request(),
        )
        .await
        .unwrap();
    }
    assert!(verify(&host, &migrated).is_err());
    let restored = PluginManager::new(dir.path());
    let stale = host_binding(&restored).await;
    assert!(stale.candidates.is_empty());
    assert_eq!(stale.plugin_id.as_deref(), Some("ready"));
    assert_eq!(stale.selection, before.selection);
    assert!(stale.problem.is_some() && stale.revision.is_none());
    assert!(selected(&restored).is_err());
    provider(&restored, "ready", "1.3.0", true).await;
    assert!(selected(&restored).is_err());
    restored
        .select_exchange(change(&stale, None))
        .await
        .unwrap();
    assert!(selected(&restored).unwrap().is_none());
}

async fn install_relay(host: &PluginManager) -> Installed {
    let id = module_id();
    let provide = format!("provide:{id}");
    let require = format!("require:{id}");
    let permissions = [provide.as_str(), require.as_str()];
    install(
        host,
        &declarations(
            "relay",
            &permissions,
            &[],
            json!({
                "provides":[{"id":id,"name":"定制","version":"1.5.0","op":2}],
                "requires":[{"id":id,"name":"原版","version":"^1"}]
            }),
        ),
        &permissions,
    )
    .await
}

#[tokio::test]
async fn module_plan_pins_the_required_provider_before_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let relay = install_relay(&host).await;
    let first = provider(&host, "first", "1.0.0", true).await;
    let second = provider(&host, "second", "1.0.0", true).await;
    choose(&host, &relay, Capability, &first).await;
    let setting = host_binding(&host).await;
    host.select_exchange(change(&setting, Some(&relay)))
        .await
        .unwrap();

    let plan = || {
        host.registry
            .with_db(|db| {
                let tx = db.transaction()?;
                let plan = module_plan(&tx, module_id())?;
                tx.commit()?;
                Ok(plan)
            })
            .unwrap()
            .unwrap()
    };
    let check = |snapshot: &ExchangeSnapshot| {
        snapshot.visit_required("relay", &relay.revision, |route| verify(&host, &route))
    };
    let (outer, frozen) = plan();
    check(&frozen).unwrap();

    // 只在宿主选定入口与插件实际调度之间换绑下游，入口本身仍然有效。
    choose(&host, &relay, Capability, &second).await;
    verify(&host, &outer).unwrap();
    let dependency = |snapshot: &ExchangeSnapshot| {
        snapshot
            .call("relay", &relay.revision, module_id())
            .unwrap()
            .unwrap()
    };
    assert_eq!(dependency(&frozen).target.id, first.manifest.id);
    assert!(matches!(check(&frozen), Err(PluginError::Conflict)));
    let (_, current) = plan();
    assert_eq!(dependency(&current).target.id, second.manifest.id);
    check(&current).unwrap();
}

#[tokio::test]
async fn override_can_call_original_as_a_required_leaf_without_inheriting_host_choices() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let id = module_id();
    let relay = install_relay(&host).await;
    let draft = host
        .dependency_plan("relay".into(), relay.revision.clone())
        .await
        .unwrap();
    let draft = serde_json::to_value(draft).unwrap();
    assert_eq!(draft["ready"], true);
    assert_eq!(draft["steps"].as_array().unwrap().len(), 1);
    assert_eq!(draft["steps"][0]["status"], "connect");
    assert_eq!(draft["steps"][0]["target"]["pluginId"], native::ID);
    assert!(host
        .dependency_plan(native::ID.into(), native::REVISION.into())
        .await
        .is_err());
    let setting = host_binding(&host).await;
    host.select_exchange(change(&setting, Some(&relay)))
        .await
        .unwrap();
    let waiting = host_binding(&host).await;
    assert!(waiting.waiting_for_dependencies && waiting.revision.is_none());
    assert!(selected(&host).is_err());
    // 单插件计划的指纹不依赖宿主选择；确认也不能覆盖宿主选择。
    host.apply_dependencies(
        "relay".into(),
        relay.revision.clone(),
        draft["fingerprint"].as_str().unwrap().into(),
    )
    .await
    .unwrap();
    let outer = selected(&host).unwrap().unwrap();
    assert_eq!(outer.selection, waiting.selection);
    let root = ExtensionTarget::from(&relay);
    let snap = host
        .registry
        .with_db(|db| {
            let count: usize = db.query_row("SELECT count(*) FROM plugins", [], |r| r.get(0))?;
            assert_eq!(count, 1);
            assert!(component_bindings(db, std::slice::from_ref(&relay))?.is_empty());
            snapshot(db, Some(std::slice::from_ref(&relay)))
        })
        .unwrap();
    let original = snap.call("relay", &relay.revision, id).unwrap().unwrap();
    assert_eq!(original.target.id, native::ID);
    assert_eq!(original.target.revision, native::REVISION);
    assert_eq!(original.version, native::VERSION);
    let mut forged = original.clone();
    forged.target.id = "native:other".into();
    assert!(verify(&host, &forged).is_err());
    forged = original.clone();
    forged.target.revision = "old".into();
    assert!(verify(&host, &forged).is_err());
    assert_ne!(outer.scope(), original.scope());
    assert!(snap.call(native::ID, native::REVISION, id).is_err());
    assert!(snap
        .required_routes(native::ID, native::REVISION)
        .unwrap()
        .is_empty());
    assert!(snap.required_routes(native::ID, "old").is_err());
    assert!(snap.targets("relay", &relay.revision).unwrap().is_empty());
    assert_eq!(snap.available("relay", &relay.revision).unwrap(), [id]);
    assert_eq!(
        snap.dependency_selections("relay", &relay.revision)
            .unwrap(),
        [original.selection.clone()]
    );
    let mut visited = Vec::new();
    snap.visit_required("relay", &relay.revision, |route| {
        verify(&host, &route)?;
        visited.push(route.selection);
        Ok(())
    })
    .unwrap();
    assert_eq!(visited, [original.selection.clone()]);
    let job = snap.job_routes(&root).unwrap();
    assert_eq!(job.len(), 1);
    assert_eq!(job[0].selection, original.selection);
    assert!(graph(&host).reach("relay", None).is_empty());

    // 持久选择中任何一端的修订或摘要改变，旧票据和下一次装配都必须拒绝。
    host.registry
        .with_db(|db| {
            for route in [&outer, &original] {
                for field in ["consumer_revision", "consumer_digest", "revision", "digest"] {
                    let tx = db.transaction()?;
                    let sql = format!(
                        "UPDATE plugin_exchange_bindings SET {field}='stale' WHERE selection=?1"
                    );
                    tx.execute(&sql, [&route.selection])?;
                    assert!(route.check(&tx).is_err());
                    assert!(module_route(&tx, id).is_err());
                    tx.rollback()?;
                }
                route.check(db)?;
            }
            Ok(())
        })
        .unwrap();
    let monitor = |route: &ExchangeRoute| {
        host.execution
            .start(
                request(),
                Some(Target {
                    id: route.scope(),
                    revision: route.selection.clone(),
                }),
            )
            .unwrap()
    };
    let outer_ticket = monitor(&outer);
    let original_ticket = monitor(&original);
    let active = host_binding(&host).await;
    host.select_exchange(change(&active, Some(&relay)))
        .await
        .unwrap();
    assert!(outer_ticket.cancelled() && !original_ticket.cancelled());
    assert!(verify(&host, &outer).is_err());
    verify(&host, &original).unwrap();
    let link = row(&host, &relay, Capability).await;
    host.select_exchange(change(&link, None)).await.unwrap();
    assert!(original_ticket.cancelled());
    assert!(verify(&host, &original).is_err());
    assert!(selected(&host).is_err());
}

#[tokio::test]
async fn host_checks_transitive_required_plugins_without_replacing_a_broken_selection() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let provide = format!("provide:{}", module_id());
    let mut downstream = install(&host, &exporter("leaf", "1.2.0"), EXPORTS).await;
    for (name, id, dependency, grants) in [
        (
            "middle",
            "demo.middle",
            "demo.transform",
            ["provide:demo.middle", "require:demo.transform"],
        ),
        (
            "adapter",
            module_id(),
            "demo.middle",
            [provide.as_str(), "require:demo.middle"],
        ),
    ] {
        let plugin = install(
            &host,
            &declarations(
                name,
                &grants,
                &[],
                json!({
                    "provides":[{"id":id,"name":"提供","version":"1.0.0","op":2}],
                    "requires":[{"id":dependency,"name":"下游","version":"^1"}]
                }),
            ),
            &grants,
        )
        .await;
        choose(&host, &plugin, Capability, &downstream).await;
        downstream = plugin;
    }
    let setting = host_binding(&host).await;
    host.select_exchange(change(&setting, Some(&downstream)))
        .await
        .unwrap();
    let before = selected(&host).unwrap().unwrap();
    assert_eq!(before.target.id, "adapter");
    let rows = host.exchange_bindings().await.unwrap();
    let middle = rows.iter().find(|r| r.consumer_id == "middle").unwrap();
    host.select_exchange(change(middle, None)).await.unwrap();
    let waiting = host_binding(&host).await;
    assert!(waiting.waiting_for_dependencies && waiting.revision.is_none());
    assert_eq!(waiting.selection, before.selection);
    assert!(selected(&host).is_err());
    host.select_exchange(change(&waiting, None)).await.unwrap();
    assert!(selected(&host).unwrap().is_none());
}

#[tokio::test]
async fn native_provider_requires_a_compatible_authorized_declaration_in_the_right_scope() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let id = module_id();
    let require = format!("require:{id}");
    let subscribe = format!("subscribe:{id}");
    let permissions = [require.as_str(), subscribe.as_str()];
    for (name, range, granted) in [
        ("locked", "^1", false),
        ("wrong", "^2", true),
        ("client", "^1", true),
    ] {
        let client = install(
            &host,
            &declarations(
                name,
                &[],
                &permissions,
                json!({
                    "requires":[{"id":id,"name":"使用","version":range}],
                    "subscribes":[{"id":id,"name":"订阅","version":"^1","op":2}]
                }),
            ),
            if granted {
                &permissions
            } else {
                &permissions[1..]
            },
        )
        .await;
        let event = row(&host, &client, Event).await;
        assert!(event.candidates.is_empty());
        assert!(host.select_exchange(use_native(&event)).await.is_err());
        let call = row(&host, &client, Capability).await;
        assert_eq!(call.candidates.len(), 1);
        assert_eq!(call.candidates[0].plugin_id, native::ID);
        assert_eq!(call.candidates[0].problem.is_none(), range == "^1");
        let attempt = host.select_exchange(use_native(&call)).await;
        if !granted || range != "^1" {
            assert!(matches!(attempt, Err(PluginError::Denied(_))));
            continue;
        }
        attempt.unwrap();
        let snapshot = host.exchange_snapshot().await.unwrap();
        let leaf = snapshot.call(name, &client.revision, id).unwrap().unwrap();
        verify(&host, &leaf).unwrap();
        assert_eq!(
            snapshot
                .job_routes(&ExtensionTarget::from(&client))
                .unwrap()
                .len(),
            1
        );
        assert!(snapshot
            .required_routes(name, &client.revision)
            .unwrap()
            .is_empty());
        assert!(selected(&host).unwrap().is_none());
    }
}
