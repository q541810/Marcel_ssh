use super::*;
use crate::plugins::{test_plugin_bundle, Change, Installed};
use std::time::Duration;

fn db() -> Arc<ConversationDb> {
    Arc::new(ConversationDb::in_memory().unwrap())
}

fn query() -> Query {
    Query {
        keyword: "nginx 证书".into(),
        host: Some("private-host".into()),
        archived: false,
        filter: HistorySearch::default(),
    }
}

fn seed(db: &ConversationDb) {
    db.conn
        .lock()
        .unwrap()
        .execute_batch(
            "INSERT INTO conversations (id,connection_id,title,created_at,updated_at) VALUES
         ('private-A','private-host','网站 HTTPS','2026-01-01','2026-01-03'),
         ('private-B','private-host','排查问题','2026-01-01','2026-01-02'),
         ('private-C','private-host','私有子任务','2026-01-01','2026-01-02'),
         ('private-D','private-host','已归档','2026-01-01','2026-01-02'),
         ('private-E','unrelated','另一台机器','2026-01-01','2026-01-02');
         UPDATE conversations SET parent_conversation_id='private-A' WHERE id='private-C';
         UPDATE conversations SET archived_at='2026-01-04' WHERE id='private-D';
         INSERT INTO messages(id,conversation_id,role,content,timestamp,created_at) VALUES
         ('private-m1','private-B','assistant','证书配置在 nginx，正文保密','','2026-01-02'),
         ('private-m2','private-B','tool','nginx 证书 工具输出','','2026-01-02'),
         ('private-m3','private-A','system','nginx 证书 内部指令','','2026-01-03'),
         ('private-m4','private-D','user','nginx 证书 归档','','2026-01-02');",
        )
        .unwrap();
}

#[test]
fn scoped_projection_excludes_body_private_ids_tools_and_out_of_scope_chats() {
    let db = db();
    seed(&db);
    let mut query = query();
    let conn = db.conn.lock().unwrap();
    let candidates = query.candidates(&conn, "", false).unwrap();
    let (input, keys) = batch_input(&query.keyword, &candidates, 0, 0, true, 4096).unwrap();
    assert_eq!(
        input,
        json!({
            "query":"nginx 证书","batch":0,"last":true,
            "candidates":[
                {"index":0,"title":"网站 HTTPS","titleMatched":false,"matchCount":0},
                {"index":1,"title":"排查问题","titleMatched":false,"matchCount":1}
            ]
        })
    );
    let hydrated = query.hydrate(&conn, &keys).unwrap();
    assert!(hydrated[0].title_matched && hydrated[0].matched_message_ids.is_empty());
    assert_eq!(hydrated[1].matched_message_ids, ["private-m1"]);
    assert_eq!(hydrated[1].matched_snippet, "证书配置在 nginx，正文保密");

    query.archived = true;
    assert_eq!(query.candidates(&conn, "", false).unwrap().len(), 3);
    query.filter.from = Some("2026-01-03".into());
    let day = query.candidates(&conn, "", false).unwrap();
    assert_eq!(day.len(), 1);
    assert_eq!(day[0].key.id, "private-A");
    query.filter.conversation_id = Some("private-A".into());
    assert!(query.candidates(&conn, "", false).unwrap().is_empty());
    query.filter.from = None;
    query.filter.conversation_id = Some("private-B".into());
    query.filter.until = Some("2026-01-02".into());
    assert!(query.candidates(&conn, "", false).unwrap().is_empty());
    query.filter.until = Some("2026-01-03".into());
    query.keyword.clear();
    assert_eq!(
        query.candidates(&conn, "", false).unwrap()[0].match_count,
        1
    );
}

#[test]
fn stale_selection_and_a_change_while_queued_fail_closed() {
    for sql in [
        "DELETE FROM conversations WHERE id='private-A'",
        "UPDATE conversations SET connection_id='other' WHERE id='private-A'",
        "UPDATE conversations SET parent_conversation_id='private-B' WHERE id='private-A'",
        "UPDATE conversations SET archived_at='2026-01-10' WHERE id='private-A'",
        "UPDATE conversations SET title='改名' WHERE id='private-A'",
        "DELETE FROM messages WHERE id='private-m1'",
    ] {
        let db = db();
        seed(&db);
        let conn = db.conn.lock().unwrap();
        let seen = version(&conn).unwrap();
        let q = query();
        let old = q.candidates(&conn, "", false).unwrap();
        let keys = old.into_iter().map(|c| c.key).collect::<Vec<_>>();
        conn.execute(
            "UPDATE conversations SET title='无关操作' WHERE id='private-E'",
            [],
        )
        .unwrap();
        q.check(&conn, seen, &keys).unwrap();
        if sql.starts_with("DELETE FROM conversations") {
            conn.execute("DELETE FROM messages WHERE conversation_id='private-A'", [])
                .unwrap();
        }
        conn.execute(sql, []).unwrap();
        assert!(q.check(&conn, seen, &keys).is_err(), "{sql}");
        assert!(q.hydrate(&conn, &keys).is_err(), "{sql}");
    }
}

#[test]
fn strict_batch_scoped_results_and_byte_budgets() {
    let db = db();
    seed(&db);
    let rows = query()
        .candidates(&db.conn.lock().unwrap(), "", false)
        .unwrap();
    let (one, keys) = batch_input("q", &rows[..1], 1, 4, false, 4096).unwrap();
    let bytes = one.to_string().len();
    let (fit, _) = batch_input("q", &rows, 1, 4, true, bytes).unwrap();
    assert_eq!(fit, one);
    assert!(batch_input("q", &rows, 1, 4, true, bytes - 1).is_err());
    let (last, _) = batch_input("q", &rows[..1], 1, 4, true, bytes - 1).unwrap();
    assert_eq!(last.to_string().len(), bytes - 1);
    assert_eq!(last["last"], true);
    for bad in [
        json!({"matches":[{"index":4,"score":3},{"index":4,"score":8}]}),
        json!({"matches":[{"index":3,"score":3}]}),
        json!({"matches":[{"index":5,"score":3}]}),
        json!({"matches":[{"index":4,"score":1.9}]}),
        json!({"matches":[{"index":4,"score":3,"title":"伪造"}]}),
        json!({"matches":[],"messageId":"伪造"}),
        json!({"matches":null}),
    ] {
        assert!(selections(bad, 4, &keys).is_err());
    }
    assert!(selections(json!({"matches":[]}), 4, &keys)
        .unwrap()
        .is_empty());
    assert_eq!(
        selections(json!({"matches":[{"index":4,"score":3}]}), 4, &keys).unwrap()[0]
            .1
            .id,
        "private-A"
    );
}

#[test]
fn search_terms_allow_ratios_and_protocols_but_keep_paths_and_secrets_private() {
    for public in [
        "CI/CD",
        "tcp/ip",
        "HTTP/2",
        "1/2",
        "HTTP/1.1",
        "修复CI/CD流水线",
        "部署（CI/CD）与 tcp/ip、HTTP/2",
        "1/2 完成",
    ] {
        assert!(public_text(public), "{public}");
    }
    for private in [
        r"C:\Users\demo\private",
        r"\\server\share",
        "C:/Users/demo",
        "/root",
        "/etc/config",
        "读取 /etc/passwd",
        "检查路径：/srv",
        "编辑“/private”",
        "~/notes",
        "$HOME/private",
        "../config",
        "./work",
        ".ssh/config",
        "config/secret",
        "src/main.rs",
        "项目 backup/id_rsa",
        "folder/sub/file",
        "报告：notes/private.md",
        "password=demo",
        "Bearer secret",
        "sk-123456789012345",
    ] {
        assert!(!public_text(private), "{private}");
    }
}

// 只使用内存会话、临时插件库和固定回包。测试模块不具备账号、文件、存储或联网权限。
async fn install(manager: &PluginManager, output: Value) -> Installed {
    let result = output.to_string();
    let code = format!(
        r#"(data (i32.const 8192) {})
        (func (export "run") (param i32 i32) (result i32)
            i32.const 0 i32.const 8192 i32.const {} memory.copy i32.const {})"#,
        serde_json::to_string(&result).unwrap(),
        result.len(),
        result.len()
    );
    install_code(manager, &code, 4096).await
}

async fn install_code(manager: &PluginManager, code: &str, capacity: u32) -> Installed {
    let permission = "provider:historySearch";
    let bytes = test_plugin_bundle("test.chat.search", "1.0.0", code, |manifest| {
        manifest["api"] = json!("^2.7");
        manifest["bufferBytes"] = json!(capacity);
        manifest["permissions"]["optional"] = json!([permission]);
        manifest["services"] = json!({"providers":[{"kind":"historySearch","op":2}]});
    });
    let preview = manager
        .inspect(async { Ok(bytes.clone()) }, Uuid::new_v4().to_string())
        .await
        .unwrap();
    let item = manager
        .install(
            async { Ok(bytes) },
            preview.digest,
            None,
            vec![permission.to_owned()],
            Uuid::new_v4().to_string(),
        )
        .await
        .unwrap();
    manager
        .select_provider(SERVICE, String::new(), Some((&item).into()))
        .await
        .unwrap();
    item
}

async fn search(
    db: &Arc<ConversationDb>,
    manager: &PluginManager,
    offset: usize,
) -> Result<Vec<ConversationSearchResult>, AppError> {
    let q = query();
    db.search_chat_history(
        manager,
        q.keyword,
        q.host,
        q.archived,
        HistorySearch {
            request_id: Some("test-search".into()),
            limit: Some(1),
            offset,
            ..Default::default()
        },
    )
    .await
}

#[tokio::test]
async fn real_search_uses_selected_service_and_never_falls_back_on_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let db = db();
    seed(&db);
    // 内置检索仍覆盖系统和工具记录，按最近的整句命中把 A 排在前面。
    // 插件候选不应继承这些命中。即使插件把 A 排在首位，也只能按标题打开。
    let native = search(&db, &manager, 0).await.unwrap();
    assert_eq!(native[0].conversation_id, "private-A");
    assert_eq!(native[0].matched_message_ids, ["private-m3"]);
    let item = install(
        &manager,
        json!({"result":{"matches":[
            {"index":1,"score":1},{"index":0,"score":10}
        ]}}),
    )
    .await;
    assert!(matches!(
        search(&db, &manager, 1).await,
        Err(AppError::PluginConflict(_))
    ));
    let first = search(&db, &manager, 0).await.unwrap();
    assert_eq!(first[0].conversation_id, "private-A");
    assert!(first[0].matched_message_ids.is_empty());
    assert!(first[0].matched_snippet.is_empty());
    let second = search(&db, &manager, 1).await.unwrap();
    assert_eq!(second[0].matched_message_ids, ["private-m1"]);
    db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE conversations SET title='刷新标题' WHERE id='private-B'",
            [],
        )
        .unwrap();
    assert!(matches!(
        search(&db, &manager, 1).await,
        Err(AppError::PluginConflict(_))
    ));
    assert!(search(&db, &manager, 0).await.is_ok());
    assert_eq!(search(&db, &manager, 1).await.unwrap()[0].title, "刷新标题");
    db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE conversations SET title='修复CI/CD流水线' WHERE id='private-A'",
            [],
        )
        .unwrap();
    let result = db
        .search_chat_history(
            &manager,
            "HTTP/2".into(),
            query().host,
            false,
            HistorySearch::default(),
        )
        .await
        .unwrap();
    assert_eq!(result[0].title, "修复CI/CD流水线");
    assert!(db
        .search_chat_history(
            &manager,
            "/etc/config".into(),
            query().host,
            false,
            HistorySearch::default()
        )
        .await
        .is_err());
    manager
        .change(
            item.manifest.id,
            item.revision,
            Change::Disable,
            vec![],
            Uuid::new_v4().to_string(),
        )
        .await
        .unwrap();
    assert!(search(&db, &manager, 0).await.is_err());
    assert!(search(&db, &manager, 1).await.is_err());
}

#[tokio::test]
async fn scores_cross_batch_boundaries_and_ties_follow_provider_order() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let db = db();
    db.conn.lock().unwrap().execute_batch(
        "WITH RECURSIVE seq(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM seq WHERE i<128)
         INSERT INTO conversations (id,connection_id,title,created_at,updated_at)
         SELECT printf('c%03d',i),'private-host',printf('chat%d',i),'2026-01-01','2026-01-03' FROM seq;"
    ).unwrap();
    // 第一批为 128 项，第二批仅一项。第二批的高分应出现在首屏。
    let first = r#"{"result":{"matches":[{"index":2,"score":1},{"index":0,"score":1}]}}"#;
    let last = r#"{"result":{"matches":[{"index":128,"score":9}]}}"#;
    let code = format!(
        r#"(data (i32.const 32768) {})
        (data (i32.const 34816) {})
        (func (export "run") (param i32 i32) (result i32)
            local.get 1 i32.const 1024 i32.gt_u if (result i32)
                i32.const 0 i32.const 32768 i32.const {a} memory.copy i32.const {a}
            else
                i32.const 0 i32.const 34816 i32.const {b} memory.copy i32.const {b}
            end)"#,
        serde_json::to_string(first).unwrap(),
        serde_json::to_string(last).unwrap(),
        a = first.len(),
        b = last.len(),
    );
    install_code(&manager, &code, 16384).await;
    for (offset, expected) in ["c128", "c002", "c000"].into_iter().enumerate() {
        let page = search(&db, &manager, offset).await.unwrap();
        assert_eq!(page[0].conversation_id, expected);
    }
    assert!(search(&db, &manager, 3).await.unwrap().is_empty());
    assert!(db.searches.page.lock().is_none());
}

#[tokio::test]
async fn cancelling_the_panel_stops_a_waiting_service_and_releases_the_request() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let db = db();
    seed(&db);
    install(&manager, json!({"wait":{"milliseconds":30000}})).await;
    let pending = search(&db, &manager, 0);
    tokio::pin!(pending);
    tokio::select! {
        biased;
        _ = &mut pending => panic!("插件不应自动返回内置结果"),
        _ = tokio::time::sleep(Duration::from_millis(100)) => {}
    }
    assert!(db.cancel_chat_search("test-search"));
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), pending)
            .await
            .unwrap(),
        Err(AppError::Cancelled(_))
    ));
    assert!(!db.searches.active.is_registered("test-search"));
    assert!(!db.cancel_chat_search("test-search"));
}
