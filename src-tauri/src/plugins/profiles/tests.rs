use super::*;
use crate::plugins::{
    tests::bundle_with, Change, ExtensionCall, ExtensionContext, ExtensionTarget,
};
use serde_json::json;

async fn install(host: &PluginManager, id: &str) -> Installed {
    let code = r#"(data (i32.const 0x2000) "{\22result\22:{\22text\22:\22saved\22}}")
      (func (export "run") (param i32 i32) (result i32)
       i32.const 0 i32.const 0x2000 i32.const 27 memory.copy i32.const 27)"#;
    assert_eq!(r#"{"result":{"text":"saved"}}"#.len(), 27);
    let data = bundle_with(id, "1.0.0", code, |m| {
        m["api"] = json!("^2.3");
        m["services"] = json!({"providers":[{"kind":"memory","op":2}]});
        m["permissions"]["required"] = json!(["provider:memory"]);
    });
    activate(host, data).await
}

async fn activate(host: &PluginManager, data: Vec<u8>) -> Installed {
    let preview = host
        .inspect(async { Ok(data.clone()) }, new_id())
        .await
        .unwrap();
    host.install(
        async { Ok(data) },
        preview.digest,
        preview.current.map(|i| i.revision),
        preview
            .manifest
            .permissions
            .required
            .into_iter()
            .chain(preview.manifest.permissions.optional)
            .collect(),
        new_id(),
    )
    .await
    .unwrap()
}

fn draft(name: &str, item: Option<&Installed>) -> ProfileSave {
    ProfileSave {
        id: None,
        revision: None,
        name: name.into(),
        model_id: None,
        plugins: item
            .into_iter()
            .map(|i| ProfileTarget {
                id: i.manifest.id.clone(),
                revision: i.revision.clone(),
            })
            .collect(),
        providers: ProviderKind::ALL
            .into_iter()
            .map(|kind| ProviderChoice {
                kind,
                plugin_id: item
                    .filter(|_| kind == ProviderKind::Memory)
                    .map(|i| i.manifest.id.clone()),
            })
            .collect(),
    }
}

async fn create(host: &PluginManager, name: &str, item: Option<&Installed>) -> Profile {
    host.change_profile(
        "one".into(),
        ProfileChange::Save {
            profile: draft(name, item),
        },
    )
    .await
    .unwrap()
    .profiles
    .into_iter()
    .find(|p| p.name == name)
    .unwrap()
}

async fn choose(
    host: &PluginManager,
    conversation: &str,
    profile: Option<&Profile>,
) -> Result<ProfileState> {
    let selection = host.profiles(conversation.into()).await?.selection;
    host.change_profile(
        conversation.into(),
        ProfileChange::Select {
            id: profile.map(|p| p.id.clone()),
            revision: profile.map(|p| p.revision.clone()),
            selection,
        },
    )
    .await
}

async fn memory(host: &PluginManager, conversation: &str) -> ProviderBinding {
    let row = host
        .conversation_binding(conversation, ProviderKind::Memory)
        .await
        .unwrap();
    let from_task = host
        .scoped_extensions(conversation)
        .await
        .unwrap()
        .2
        .into_iter()
        .find(|p| p.kind == ProviderKind::Memory)
        .unwrap();
    assert_eq!(row, from_task);
    row
}

async fn invoke(host: &PluginManager, target: &ExtensionTarget) -> Result<String> {
    let out = host
        .invoke_extension(
            target,
            ExtensionCall::Provider(ProviderKind::Memory),
            json!({"action":"search","query":"笔记"}),
            ExtensionContext::default(),
        )
        .await?;
    Ok(out.result["text"].as_str().unwrap().to_string())
}

#[tokio::test]
async fn profile_order_survives_restart_and_reordering_does_not_interrupt_the_same_service() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let first = install(&host, "profile.z").await;
    let last = install(&host, "profile.a").await;
    let _outside = install(&host, "profile.b").await;
    let save = |current: Option<&Profile>, reverse: bool, switch: bool| {
        let mut profile = draft("排序组合", Some(if switch { &last } else { &first }));
        if let Some(old) = current {
            profile.id = Some(old.id.clone());
            profile.revision = Some(old.revision.clone());
        }
        profile.plugins = [&first, &last]
            .into_iter()
            .map(|item| ProfileTarget {
                id: item.manifest.id.clone(),
                revision: item.revision.clone(),
            })
            .collect();
        if reverse {
            profile.plugins.reverse();
        }
        ProfileChange::Save { profile }
    };
    let profile = host
        .change_profile("one".into(), save(None, false, false))
        .await
        .unwrap()
        .profiles
        .remove(0);
    choose(&host, "one", Some(&profile)).await.unwrap();
    let target = memory(&host, "one").await.target().unwrap();
    let snapshot = host.scoped_extensions("one").await.unwrap().1;
    let other = PluginManager::new(dir.path());
    let saved = other.profiles("one".into()).await.unwrap();
    let ids = |items: &[Installed]| {
        items
            .iter()
            .map(|i| i.manifest.id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(saved.profiles[0].plugins[0].id, "profile.z");
    assert_eq!(
        ids(&other.scoped_extensions("one").await.unwrap().1),
        ["profile.z", "profile.a"]
    );
    let updated = other
        .change_profile("one".into(), save(Some(&profile), true, false))
        .await
        .unwrap();
    assert_ne!(updated.profiles[0].revision, profile.revision);
    assert_eq!(updated.selection, saved.selection);
    assert_eq!(invoke(&host, &target).await.unwrap(), "saved");
    assert!(matches!(
        host.change_profile("one".into(), save(Some(&profile), false, false))
            .await,
        Err(PluginError::Conflict)
    ));
    assert_eq!(ids(&snapshot), ["profile.z", "profile.a"]);
    assert_eq!(
        ids(&host.scoped_extensions("one").await.unwrap().1),
        ["profile.a", "profile.z"]
    );
    assert_eq!(
        ids(&host.scoped_extensions("global").await.unwrap().1),
        ["profile.a", "profile.b", "profile.z"]
    );
    // 同时改顺序和服务仍须作废旧服务，不能因成员相同放行。
    let changed = host
        .change_profile("one".into(), save(Some(&updated.profiles[0]), false, true))
        .await
        .unwrap();
    assert_ne!(changed.selection, updated.selection);
    assert!(invoke(&host, &target).await.is_err());
    assert_eq!(
        memory(&host, "one").await.plugin_id.as_deref(),
        Some("profile.a")
    );
}

#[test]
fn profile_order_migrates_old_members_and_accepts_older_writers() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE plugins (id TEXT,enabled INTEGER,revision TEXT,grants TEXT,digest TEXT,manifest TEXT,archive BLOB);
         CREATE TABLE plugin_profile_members (
            profile_id TEXT NOT NULL, plugin_id TEXT NOT NULL, name TEXT NOT NULL,
            revision TEXT, digest TEXT NOT NULL, PRIMARY KEY(profile_id,plugin_id)
         );
         INSERT INTO plugin_profile_members VALUES ('p','b','B','r','d'), ('p','a','A','r','d');"
    ).unwrap();
    storage::init(&db).unwrap();
    db.execute_batch(
        "INSERT INTO plugin_profiles(id,name,revision) VALUES ('p','组合','r');
         INSERT INTO plugin_profile_members(profile_id,plugin_id,name,revision,digest)
         VALUES ('p','aa','AA','r','d');",
    )
    .unwrap();
    storage::init(&db).unwrap();
    let profile = storage::read(&db, "p").unwrap();
    assert_eq!(
        profile
            .plugins
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        ["a", "aa", "b"]
    );
}

#[tokio::test]
async fn legacy_profiles_keep_their_four_rows_and_use_builtin_for_new_services() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let mut profile = draft("旧组合", None);
    profile.providers.retain(|p| !p.kind.needs_27());
    assert_eq!(profile.providers.len(), 4);
    let created = host
        .change_profile("one".into(), ProfileChange::Save { profile })
        .await
        .unwrap()
        .profiles
        .remove(0);
    assert!(created.problem.is_none());
    assert_eq!(created.providers.len(), profile_kinds().count());
    choose(&host, "one", Some(&created)).await.unwrap();
    for kind in profile_kinds().filter(|kind| kind.needs_27()) {
        let binding = host.conversation_binding("one", kind).await.unwrap();
        assert!(binding.plugin_id.is_none());
        assert!(host.while_builtin(&binding, async {}).await.is_ok());
        assert!(host.commit_builtin(&binding, || ()).is_ok());
    }
    // 缺旧项或重复项仍须拒绝，不能把受损的原服务当作有意使用内置。
    let mut missing = draft("缺少原记忆库", None);
    missing.providers.retain(|p| p.kind != ProviderKind::Memory);
    let mut duplicate = draft("重复标题", None);
    duplicate.providers.push(ProviderChoice {
        kind: ProviderKind::ConversationTitle,
        plugin_id: None,
    });
    for profile in [missing, duplicate] {
        assert!(host
            .change_profile("one".into(), ProfileChange::Save { profile })
            .await
            .is_err());
    }
}

#[tokio::test]
async fn conversation_can_choose_a_different_replacement_and_survive_reset_or_restart() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let replacement = |id: &str| {
        bundle_with(id, "1.0.0", crate::plugins::tests::ECHO, |m| {
            m["api"] = json!("^2.10");
            m["permissions"]["required"] = json!(["provider:tool.search_files"]);
            m["services"] = json!({"providers":[{"kind":"tool.search_files","op":2}]});
        })
    };
    let global = activate(&host, replacement("global.search")).await;
    let local = activate(&host, replacement("profile.search")).await;
    let kind = ProviderKind::ToolSearchFiles;
    let rows = host
        .select_provider(kind, String::new(), Some((&global).into()))
        .await
        .unwrap();
    let mut profile = draft("只替换文件搜索", None);
    profile.plugins = [&global, &local]
        .into_iter()
        .map(|item| ProfileTarget {
            id: item.manifest.id.clone(),
            revision: item.revision.clone(),
        })
        .collect();
    let pick = profile
        .providers
        .iter_mut()
        .find(|p| p.kind == kind)
        .unwrap();
    pick.plugin_id = Some(local.manifest.id.clone());
    let saved = host
        .change_profile("one".into(), ProfileChange::Save { profile })
        .await
        .unwrap()
        .profiles
        .remove(0);
    choose(&host, "one", Some(&saved)).await.unwrap();
    let scoped = host.conversation_binding("one", kind).await.unwrap();
    let followed = host.conversation_binding("two", kind).await.unwrap();
    assert_eq!(scoped.target().unwrap().id, local.manifest.id);
    assert_eq!(followed.target().unwrap().id, global.manifest.id);
    let call = host
        .provider_guard(kind, &scoped.target().unwrap())
        .await
        .unwrap();
    let other = host
        .provider_guard(kind, &followed.target().unwrap())
        .await
        .unwrap();
    host.reset_providers(rows.into_iter().map(|b| (b.kind, b.selection)).collect())
        .await
        .unwrap();
    assert!(call.check().is_ok());
    assert!(other.check().is_err());
    let restarted = PluginManager::new(dir.path());
    assert_eq!(
        restarted.conversation_binding("one", kind).await.unwrap(),
        scoped
    );
    assert!(restarted
        .conversation_binding("two", kind)
        .await
        .unwrap()
        .plugin_id
        .is_none());
    choose(&restarted, "one", None).await.unwrap();
    assert!(restarted
        .provider_guard(kind, &scoped.target().unwrap())
        .await
        .is_err());
}

#[tokio::test]
async fn profile_services_remain_distinct_from_device_choices_after_downgrade_or_reinstall() {
    use ProviderKind::{ConversationTitle, FileTransfer, HistorySummary, ModelRouting};
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let package = || {
        bundle_with("demo.services", "1.0.0", crate::plugins::tests::ECHO, |m| {
            m["api"] = json!("^2.7");
            m["permissions"]["required"] = json!([
                "provider:conversationTitle",
                "provider:historySummary",
                "provider:modelRouting",
                "provider:fileTransfer"
            ]);
            m["services"] = json!({"providers":[
                {"kind":"conversationTitle","op":2},{"kind":"historySummary","op":3},
                {"kind":"modelRouting","op":4},{"kind":"fileTransfer","op":5}
            ]});
        })
    };
    let item = activate(&host, package()).await;
    let select = |kinds: &[ProviderKind]| {
        let mut profile = draft("标题和摘要", Some(&item));
        for p in &mut profile.providers {
            p.plugin_id = kinds.contains(&p.kind).then(|| item.manifest.id.clone());
        }
        ProfileChange::Save { profile }
    };
    assert!(host
        .change_profile("one".into(), select(&[FileTransfer]))
        .await
        .is_err());
    let profile = host
        .change_profile("one".into(), select(&[ConversationTitle, HistorySummary]))
        .await
        .unwrap()
        .profiles
        .remove(0);
    host.registry
        .with_db(|db| {
            // 旧版逐行解析原表。新选择绝不能让无关组合一并无法打开。
            let keys = db
                .prepare("SELECT kind FROM plugin_profile_services ORDER BY kind")?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(keys, ["imageGeneration", "memory", "webFetch", "webSearch"]);
            Ok(())
        })
        .unwrap();
    for kind in [FileTransfer, ModelRouting] {
        host.select_provider(kind, String::new(), Some((&item).into()))
            .await
            .unwrap();
    }
    // 旧组合没有声明替换项。跟随本机与重新打开组合都应包含全部对话服务，
    // 五个新增工具必须各出现一次，且本例中都保留内置实现。
    let check_bindings = |rows: &[ProviderBinding]| {
        assert_eq!(rows.len(), profile_kinds().count());
        for kind in profile_kinds() {
            let mut bindings = rows.iter().filter(|b| b.kind == kind);
            let binding = bindings.next().unwrap();
            assert!(bindings.next().is_none());
            if kind.replaced_tool().is_some() {
                assert!(binding.plugin_id.is_none());
            }
        }
    };
    let follow = host.scoped_extensions("one").await.unwrap().2;
    check_bindings(&follow);
    let route = follow.iter().find(|b| b.kind == ModelRouting).unwrap();
    let pending = host
        .provider_guard(ModelRouting, &route.target().unwrap())
        .await
        .unwrap();
    let global = host.provider_binding(FileTransfer).await.unwrap();
    let transfer = host
        .provider_guard(FileTransfer, &global.target().unwrap())
        .await
        .unwrap();
    choose(&host, "one", Some(&profile)).await.unwrap();
    assert!(pending.cancelled());
    assert!(!transfer.cancelled());
    assert_eq!(
        host.conversation_binding("one", FileTransfer)
            .await
            .unwrap(),
        global
    );
    // 即便全局选了模型路由，未指定该项的组合仍使用内置。
    let route = host
        .conversation_binding("one", ModelRouting)
        .await
        .unwrap();
    assert!(route.plugin_id.is_none());
    assert!(host.while_builtin(&route, async {}).await.is_ok());
    assert!(host
        .while_builtin(
            &ProviderBinding {
                kind: FileTransfer,
                ..route.clone()
            },
            async {}
        )
        .await
        .is_err());
    let reopened = PluginManager::new(dir.path());
    let scoped = reopened.scoped_extensions("one").await.unwrap().2;
    check_bindings(&scoped);
    for kind in [ConversationTitle, HistorySummary] {
        let binding = reopened.conversation_binding("one", kind).await.unwrap();
        assert!(scoped.contains(&binding));
        let target = binding.target().unwrap();
        assert_eq!(target.id, item.manifest.id);
        assert!(reopened.provider_guard(kind, &target).await.is_ok());
        assert!(reopened
            .provider_guard(FileTransfer, &target)
            .await
            .is_err());
        assert!(reopened
            .provider_binding(kind)
            .await
            .unwrap()
            .plugin_id
            .is_none());
    }
    // 模拟旧客户端只提交原四项，已选服务不能因字段缺失静默回退。
    let mut edit = ProfileSave {
        id: Some(profile.id.clone()),
        revision: Some(profile.revision.clone()),
        ..draft("旧客户端编辑", Some(&item))
    };
    edit.providers.retain(|p| !p.kind.needs_27());
    for p in &mut edit.providers {
        p.plugin_id = None;
    }
    assert!(host
        .change_profile("one".into(), ProfileChange::Save { profile: edit })
        .await
        .is_err());
    activate(&host, package()).await;
    assert!(host
        .conversation_binding("one", ConversationTitle)
        .await
        .is_err());
    let inactive = host.provider_binding(FileTransfer).await.unwrap();
    assert!(inactive.plugin_id.is_some() && inactive.target().is_err());
    let stale = host
        .profiles("one".into())
        .await
        .unwrap()
        .profiles
        .remove(0);
    assert!(stale.problem.is_some());
    assert!(stale
        .providers
        .iter()
        .any(|p| p.kind == ConversationTitle && p.plugin_id.is_some()));
    host.change_profile(
        "one".into(),
        ProfileChange::Remove {
            id: stale.id,
            revision: stale.revision,
            detach: true,
        },
    )
    .await
    .unwrap();
    host.registry
        .with_db(|db| {
            let count: i64 =
                db.query_row("SELECT COUNT(*) FROM plugin_profile_overrides", [], |r| {
                    r.get(0)
                })?;
            assert_eq!(count, 0);
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn a_future_service_only_blocks_its_own_profile() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let old = create(&host, "可用", None).await;
    let future = create(&host, "新版", None).await;
    host.registry
        .with_db(|db| {
            db.execute(
                "INSERT INTO plugin_profile_overrides VALUES (?1,'future.service','future.plugin')",
                [&future.id],
            )?;
            Ok(())
        })
        .unwrap();
    let state = choose(&host, "one", Some(&old)).await.unwrap();
    assert_eq!(state.active_id.as_ref(), Some(&old.id));
    assert!(state
        .profiles
        .iter()
        .find(|p| p.id == future.id)
        .unwrap()
        .problem
        .is_some());
    assert!(choose(&host, "two", Some(&future)).await.is_err());
}

#[tokio::test]
async fn profile_rejects_two_active_task_engines_on_save_and_on_restore() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let bundle = |id| {
        bundle_with(id, "1.0.0", crate::plugins::tests::ECHO, |m| {
            m["api"] = json!("^2.9");
            m["services"] = json!({"hooks":[
                {"event":"agentEngine","op":2},
                {"event":"agentMode","op":3}
            ]});
            m["permissions"] =
                json!({"required":["hook:agentMode"],"optional":["hook:agentEngine"]});
        })
    };
    let first = activate(&host, bundle("engine.first")).await;
    let second = activate(&host, bundle("engine.second")).await;
    let inactive = crate::plugins::tests::install_with_grants(
        &host,
        &bundle("engine.inactive"),
        vec!["hook:agentMode".to_owned()],
    )
    .await
    .unwrap();
    let pair = |item: &Installed| {
        let mut profile = draft("任务引擎", None);
        profile.plugins = [&first, item]
            .into_iter()
            .map(|i| ProfileTarget {
                id: i.manifest.id.clone(),
                revision: i.revision.clone(),
            })
            .collect();
        profile
    };
    assert!(
        matches!(host.change_profile("one".into(), ProfileChange::Save {
        profile:pair(&second)
    }).await, Err(PluginError::Invalid(reason)) if reason.contains("一个任务引擎"))
    );
    // 模拟已存在的矛盾记录，不能在读取、选择或启动会话时按排序自动选出一个。
    let invalid = host
        .registry
        .with_db(|db| {
            let (id, _) = storage::save(db, &pair(&second), &[first.clone(), second.clone()])?;
            let profile = storage::read(db, &id)?;
            storage::choose(db, "one", Some(&id))?;
            Ok(profile)
        })
        .unwrap();
    assert!(host.profiles("one".into()).await.unwrap().profiles[0]
        .problem
        .as_deref()
        .unwrap()
        .contains("一个任务引擎"));
    assert!(choose(&host, "two", Some(&invalid)).await.is_err());
    assert!(host.scoped_extensions("one").await.is_err());
    // 仅声明而未授权的可选引擎可以作为普通模式插件加入另一个组合。
    let mut profile = pair(&inactive);
    profile.name = "单引擎".to_owned();
    let valid = host
        .change_profile("two".into(), ProfileChange::Save { profile })
        .await
        .unwrap()
        .profiles
        .into_iter()
        .find(|p| p.name == "单引擎")
        .unwrap();
    choose(&host, "two", Some(&valid)).await.unwrap();
    assert!(host.scoped_extensions("two").await.is_ok());
}

#[tokio::test]
async fn active_agent_controls_require_this_conversations_explicit_profile_and_revision() {
    use crate::plugins::HookEvent;
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let code = r#"(func (export "run") (param i32 i32) (result i32) i32.const 0)"#;
    let data = bundle_with("demo.control", "1.0.0", code, |m| {
        m["api"] = json!("^2.6");
        m["services"] = json!({"hooks":[{"event":"agentMode","op":2}]});
        m["permissions"]["required"] = json!(["hook:agentMode"]);
    });
    let item = activate(&manager, data).await;
    let target = ExtensionTarget::from(&item);
    let call = ExtensionCall::Hook(HookEvent::AgentMode);
    let mut profile = draft("只在这个对话", Some(&item));
    for service in &mut profile.providers {
        service.plugin_id = None;
    }
    let created = manager
        .change_profile("one".into(), ProfileChange::Save { profile })
        .await
        .unwrap()
        .profiles
        .remove(0);
    choose(&manager, "one", Some(&created)).await.unwrap();
    let scoped = manager.scoped_extensions("one").await.unwrap().0;
    let other = manager.scoped_extensions("two").await.unwrap().0;
    for host in [&manager, &other] {
        assert!(matches!(
            host.verify_extension_target(&target, call).await,
            Err(PluginError::Denied(_))
        ));
        assert!(host.permits_hook(&target, HookEvent::UserMessage));
    }
    scoped.verify_extension_target(&target, call).await.unwrap();
    let mut wrong = target.clone();
    wrong.revision = new_id();
    assert!(!scoped.permits_hook(&wrong, HookEvent::AgentMode));
    choose(&manager, "one", None).await.unwrap();
    let next = manager.scoped_extensions("one").await.unwrap().0;
    assert!(!next.permits_hook(&target, HookEvent::AgentMode));
    // 组合调整从下一轮起生效，当前轮的授权变动仍能及时中止旧调用。
    scoped.verify_extension_target(&target, call).await.unwrap();
    manager
        .change(
            item.manifest.id,
            item.revision,
            Change::Disable,
            vec![],
            new_id(),
        )
        .await
        .unwrap();
    assert!(scoped.verify_extension_target(&target, call).await.is_err());
}

#[tokio::test]
async fn conversation_activation_is_local_reversible_and_fenced() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let one = install(&host, "demo.one").await;
    let other = install(&host, "demo.other").await;
    let profile = create(&host, "项目", Some(&one)).await;
    let no_plugins = create(&host, "空白", None).await;
    let old = memory(&host, "one").await;
    let archived = memory(&host, "second:dialog").await;
    assert!(host.while_builtin(&old, async {}).await.is_ok());
    choose(&host, "one", Some(&profile)).await.unwrap();
    assert!(host.while_builtin(&old, async {}).await.is_err());
    assert!(host.while_builtin(&archived, async {}).await.is_ok());
    let selected = memory(&host, "one").await;
    let target = selected.target().unwrap();
    assert_eq!(target.id, one.manifest.id);
    assert_eq!(invoke(&host, &target).await.unwrap(), "saved");
    host.select_provider(ProviderKind::Memory, String::new(), Some((&other).into()))
        .await
        .unwrap();
    assert_eq!(invoke(&host, &target).await.unwrap(), "saved");
    assert!(host.while_builtin(&archived, async {}).await.is_err());
    let inherited = memory(&host, "second:dialog").await.target().unwrap();
    assert_eq!(inherited.id, other.manifest.id);
    let guard = host
        .provider_guard(ProviderKind::Memory, &inherited)
        .await
        .unwrap();
    let keep = host
        .provider_guard(ProviderKind::Memory, &target)
        .await
        .unwrap();
    choose(&host, "second:dialog", Some(&no_plugins))
        .await
        .unwrap();
    assert!(guard.cancelled());
    assert!(!keep.cancelled());
    assert!(host
        .scoped_extensions("second:dialog")
        .await
        .unwrap()
        .1
        .is_empty());
    assert!(invoke(&host, &inherited).await.is_err());
    choose(&host, "second:dialog", None).await.unwrap();
    assert!(invoke(&host, &inherited).await.is_err());
    let latest = memory(&host, "second:dialog").await.target().unwrap();
    let other_window = PluginManager::new(dir.path());
    assert_eq!(memory(&other_window, "one").await, selected);
    assert_eq!(invoke(&other_window, &latest).await.unwrap(), "saved");
    let follow = host
        .provider_guard(ProviderKind::Memory, &latest)
        .await
        .unwrap();
    let global = host.provider_binding(ProviderKind::Memory).await.unwrap();
    host.select_provider(ProviderKind::Memory, global.selection, None)
        .await
        .unwrap();
    assert!(follow.cancelled());
    assert!(!keep.cancelled());
    assert!(invoke(&other_window, &latest).await.is_err());
    choose(&host, "one", None).await.unwrap();
    choose(&host, "one", Some(&profile)).await.unwrap();
    assert!(keep.cancelled());
    assert!(invoke(&other_window, &target).await.is_err());
}

#[tokio::test]
async fn missing_members_do_not_reactivate_and_invalid_edits_roll_back() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let item = install(&manager, "demo.memory").await;
    let profile = create(&manager, "记忆", Some(&item)).await;
    choose(&manager, "one", Some(&profile)).await.unwrap();
    let a = memory(&manager, "one").await.target().unwrap();
    let broken = ProfileSave {
        plugins: vec![],
        ..draft("无权选择", Some(&item))
    };
    assert!(manager
        .change_profile("one".into(), ProfileChange::Save { profile: broken })
        .await
        .is_err());
    assert_eq!(invoke(&manager, &a).await.unwrap(), "saved");
    let new = install(&manager, &item.manifest.id).await;
    assert!(manager.scoped_extensions("one").await.is_err());
    let stale = manager.profiles("one".into()).await.unwrap();
    assert!(stale.profiles[0].problem.is_some());
    assert!(stale.profiles[0].plugins[0].revision.is_none());
    assert!(choose(&manager, "another", Some(&profile)).await.is_err());
    let edit = || ProfileChange::Save {
        profile: ProfileSave {
            id: Some(profile.id.clone()),
            revision: Some(profile.revision.clone()),
            ..draft("记忆", Some(&new))
        },
    };
    let updated = manager.change_profile("one".into(), edit()).await.unwrap();
    assert!(manager.change_profile("one".into(), edit()).await.is_err());
    assert!(manager
        .change_profile(
            "one".into(),
            ProfileChange::Select {
                id: None,
                revision: None,
                selection: stale.selection,
            }
        )
        .await
        .is_err());
    assert!(invoke(&manager, &a).await.is_err());
    let b = memory(&manager, "one").await.target().unwrap();
    assert_eq!(invoke(&manager, &b).await.unwrap(), "saved");
    let remove = |detach| ProfileChange::Remove {
        id: profile.id.clone(),
        revision: updated.profiles[0].revision.clone(),
        detach,
    };
    assert!(manager
        .change_profile("one".into(), remove(false))
        .await
        .is_err());
    assert_eq!(invoke(&manager, &b).await.unwrap(), "saved");
    let deleted = manager
        .change_profile("one".into(), remove(true))
        .await
        .unwrap();
    assert!(deleted.active_id.is_none() && deleted.profiles.is_empty());
    assert!(invoke(&manager, &b).await.is_err());
    let restored = memory(&manager, "one").await;
    assert!(restored.plugin_id.is_none() && restored.changed_at > 0);
    manager
        .change(
            new.manifest.id,
            new.revision,
            Change::Remove,
            vec![],
            new_id(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn profile_and_global_cannot_share_approvals_for_builtin_writes() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let other = PluginManager::new(dir.path());
    let empty = create(&manager, "内置", None).await;
    let global = memory(&manager, "work").await;
    choose(&other, "work", Some(&empty)).await.unwrap();
    assert!(manager
        .commit_builtin(&global, || panic!("过时的全局选择不能提交"))
        .is_err());
    let selected = memory(&manager, "work").await;
    assert_eq!(manager.commit_builtin(&selected, || 42).unwrap(), 42);
    choose(&other, "work", None).await.unwrap();
    assert!(manager
        .commit_builtin(&selected, || panic!("退出后不能提交"))
        .is_err());
    assert!(manager
        .commit_builtin(&global, || panic!("回到全局不能复用旧票据"))
        .is_err());
}

#[tokio::test]
async fn fork_inherits_profile_but_never_shares_its_fence_or_lifetime() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let item = install(&host, "demo.branch").await;
    let profile = create(&host, "项目", Some(&item)).await;
    choose(&host, "one", Some(&profile)).await.unwrap();
    let source = memory(&host, "one").await;
    host.fork_profile("one", "fork").unwrap();
    assert!(host.fork_profile("one", "fork").is_err());
    let fork = memory(&host, "fork").await;
    assert_eq!(fork.plugin_id, source.plugin_id);
    assert_ne!(fork.selection, source.selection);
    assert!(fork.changed_at >= source.changed_at);
    let target = fork.target().unwrap();
    let guard = host
        .provider_guard(ProviderKind::Memory, &target)
        .await
        .unwrap();
    let current = choose(&host, "one", None).await.unwrap();
    assert_eq!(current.profiles[0].in_use, 1);
    assert!(invoke(&host, &source.target().unwrap()).await.is_err());
    assert_eq!(invoke(&host, &target).await.unwrap(), "saved");
    assert!(!guard.cancelled());
    host.forget_profiles(&["fork".into()]).unwrap();
    assert!(guard.cancelled());
    assert!(invoke(&host, &target).await.is_err());
    let remaining = host.profiles("one".into()).await.unwrap();
    assert_eq!(remaining.profiles[0].in_use, 0);
    assert_eq!(current.selection, remaining.selection);

    // 跟随全局的会话不一定有选择行。批量删除仍须取消对应的在途调用。
    host.select_provider(ProviderKind::Memory, String::new(), Some((&item).into()))
        .await
        .unwrap();
    let guard_for = |id: &'static str| {
        let host = &host;
        async move {
            let target = memory(host, id).await.target().unwrap();
            host.provider_guard(ProviderKind::Memory, &target)
                .await
                .unwrap()
        }
    };
    let original = guard_for("one").await;
    let other = guard_for("never:selected").await;
    let keep = guard_for("untouched").await;
    host.forget_profiles(&["one".into(), "never:selected".into(), "missing".into()])
        .unwrap();
    assert!(original.cancelled() && other.cancelled());
    assert!(!keep.cancelled());
}

#[tokio::test]
async fn reapplying_or_renaming_preserves_pending_reflection_but_changing_memory_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let item = install(&host, "demo.rename").await;
    let profile = create(&host, "原名", Some(&item)).await;
    let first = choose(&host, "one", Some(&profile)).await.unwrap();
    host.registry
        .with_db(|db| {
            db.execute(
                "UPDATE plugin_profile_sessions SET changed_at=42 WHERE conversation_id='one'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        choose(&host, "one", Some(&profile))
            .await
            .unwrap()
            .selection,
        first.selection
    );
    let edit = |p: &Profile, item: Option<&Installed>| ProfileChange::Save {
        profile: ProfileSave {
            id: Some(p.id.clone()),
            revision: Some(p.revision.clone()),
            ..draft("新名", item)
        },
    };
    let updated = host
        .change_profile("one".into(), edit(&profile, Some(&item)))
        .await
        .unwrap();
    assert_ne!(first.selection, updated.selection);
    assert_eq!(memory(&host, "one").await.changed_at, 42);
    host.change_profile("one".into(), edit(&updated.profiles[0], None))
        .await
        .unwrap();
    let builtin = memory(&host, "one").await;
    assert!(builtin.plugin_id.is_none());
    assert!(builtin.changed_at > 42);
}

#[tokio::test]
async fn changing_a_downstream_account_only_revokes_memory_that_can_reach_it() {
    use crate::plugins::{tests::ECHO, ExchangeChange, ServiceChange};
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let root = activate(
        &host,
        bundle_with("demo.root", "1.0.0", ECHO, |m| {
            m["api"] = json!("^2.5");
            m["services"] = json!({
                "providers":[{"kind":"memory","op":2}],
                "requires":[{"id":"backup","name":"备份","version":"^1"}],
            });
            m["permissions"] =
                json!({"required":["provider:memory"],"optional":["require:backup"]});
        }),
    )
    .await;
    let remote = activate(
        &host,
        bundle_with("demo.store", "1.0.0", ECHO, |m| {
            m["api"] = json!("^2.5");
            m["permissions"] =
                json!({"required":["provide:backup","account.use","network:local"],"optional":[]});
            m["services"] = json!({
                "provides":[{"id":"backup","version":"1.0.0","name":"备份","op":2}],
                "accounts":{},
                "routes":[{"id":"local","name":"回环","endpoint":"http://127.0.0.1/",
                    "method":"GET","useAccount":true}]
            });
        }),
    )
    .await;
    host.select_provider(ProviderKind::Memory, String::new(), Some((&root).into()))
        .await
        .unwrap();
    let local = create(&host, "只存本机", Some(&root)).await;
    choose(&host, "one", Some(&local)).await.unwrap();
    let mut shared = draft("允许备份", Some(&root));
    shared.plugins.push(ProfileTarget {
        id: remote.manifest.id.clone(),
        revision: remote.revision.clone(),
    });
    let list = host
        .change_profile("two".into(), ProfileChange::Save { profile: shared })
        .await
        .unwrap();
    let profile = list.profiles.iter().find(|p| p.name == "允许备份").unwrap();
    choose(&host, "two", Some(profile)).await.unwrap();
    let untouched = memory(&host, "one").await;
    let initial = memory(&host, "two").await;
    let row = host.exchange_bindings().await.unwrap().pop().unwrap();
    host.select_exchange(ExchangeChange {
        consumer_id: row.consumer_id,
        consumer_revision: row.consumer_revision,
        kind: row.kind,
        id: row.id,
        selection: row.selection,
        plugin_id: Some(remote.manifest.id.clone()),
        revision: Some(remote.revision.clone()),
    })
    .await
    .unwrap();
    assert_ne!(memory(&host, "two").await.selection, initial.selection);
    assert_eq!(memory(&host, "one").await, untouched);
    let account = new_id();
    host.registry
        .with_db(|db| {
            db.execute(
                "UPDATE plugin_provider_bindings SET changed_at=42 WHERE kind='memory'",
                [],
            )?;
            db.execute(
                "UPDATE plugin_profile_sessions SET changed_at=42 WHERE conversation_id='two'",
                [],
            )?;
            db.execute(
            "INSERT INTO plugin_accounts(plugin_id,revision,account_id,label,active,access_slot)
             VALUES (?1,?2,?3,'新账号',0,?4)",
            rusqlite::params![remote.manifest.id, remote.revision, account, new_id()],
        )?;
            Ok(())
        })
        .unwrap();
    let previous = memory(&host, "two").await;
    let user = memory(&host, "global").await;
    let old = host
        .provider_guard(ProviderKind::Memory, &previous.target().unwrap())
        .await
        .unwrap();
    let follow = host
        .provider_guard(ProviderKind::Memory, &user.target().unwrap())
        .await
        .unwrap();
    let keep = host
        .provider_guard(ProviderKind::Memory, &untouched.target().unwrap())
        .await
        .unwrap();
    host.configure(
        remote.manifest.id.clone(),
        remote.revision.clone(),
        ServiceChange::SelectAccount {
            account_id: account,
        },
        new_id(),
    )
    .await
    .unwrap();
    assert!(old.cancelled() && follow.cancelled());
    assert!(!keep.cancelled());
    assert_eq!(memory(&host, "one").await, untouched);
    for (id, prior) in [("two", previous), ("global", user)] {
        let updated = memory(&host, id).await;
        assert_eq!(updated.plugin_id, prior.plugin_id);
        assert_eq!(updated.revision, prior.revision);
        assert_ne!(updated.selection, prior.selection);
        assert!(updated.changed_at > 42);
        assert!(host
            .provider_guard(ProviderKind::Memory, &prior.target().unwrap())
            .await
            .is_err());
    }
}
