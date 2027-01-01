//! 临时插件库 + 只返回固定协议帧的离线夹具。
use super::*;
use crate::plugins::{
    tests::{bundle_with, ECHO},
    Device, Release,
};
use serde_json::json;

#[test]
fn job_results_are_exclusive_and_progress_is_integer_only() {
    assert!(matches!(Step::parse(json!({"done":true})), Ok(Step::Done)));
    assert!(matches!(
        Step::parse(json!({"checkpoint":{"step":1},"progress":50})),
        Ok(Step::Continue {
            progress: Some(50),
            ..
        })
    ));
    for body in [
        json!({}),
        json!({"done":false}),
        json!({"done":true,"checkpoint":{}}),
        json!({"checkpoint":null}),
        json!({"checkpoint":[]}),
        json!({"checkpoint":{},"progress":101}),
        json!({"checkpoint":{},"progress":0.3}),
        json!({"checkpoint":{},"progress":null}),
        json!({"checkpoint":{},"message":"raw reply"}),
    ] {
        assert!(Step::parse(body).is_err());
    }
}

fn parse(customize: impl FnOnce(&mut Value)) -> Result<package::Manifest> {
    let bytes = bundle_with("demo.jobs", "1.0.0", ECHO, |m| {
        m["actions"] = json!([]);
        m["permissions"]["optional"] = json!(["job:index", STORAGE_LOCAL]);
        m["services"] = json!({"jobs":[{"id":"index","name":"更新索引","op":1}]});
        customize(m);
    });
    Ok(package::parse(&bytes)?.manifest)
}

#[test]
fn jobs_require_platform_api_and_explicit_storage_grant() {
    let mut manifest = parse(|_| {}).unwrap();
    manifest.platforms = vec!["windows".into(), "android".into()];
    let releases = [Release {
        manifest: &manifest,
        withdrawn: false,
    }];
    for platform in ["windows", "android"] {
        let current = Device {
            platform,
            ..Device::CURRENT
        };
        let old = Device {
            api: "2.6.999",
            ..current
        };
        assert_eq!(
            current.select_compatible(&manifest.id, &releases, None),
            Some(0)
        );
        assert_eq!(old.select_compatible(&manifest.id, &releases, None), None);
    }
    manifest.platforms.push(std::env::consts::OS.into());
    manifest.platforms.sort();
    manifest.platforms.dedup();
    assert!(manifest.check_grants(&[]).is_ok());
    assert!(manifest.check_grants(&[STORAGE_LOCAL.into()]).is_ok());
    assert!(manifest.check_grants(&["job:index".into()]).is_err());
    assert!(manifest
        .check_grants(&[STORAGE_LOCAL.into(), "job:*".into()])
        .is_err());
    assert!(manifest
        .check_grants(&[STORAGE_LOCAL.into(), "job:index".into()])
        .is_ok());
    let old = parse(|m| {
        m["actions"] = json!([{"id":"test","name":"测试","op":1}]);
        m["services"] = json!({});
    })
    .unwrap();
    assert!(old
        .check_grants(&[STORAGE_LOCAL.into(), "job:index".into()])
        .is_err());
    assert!(serde_json::to_value(old).unwrap()["services"]
        .get("jobs")
        .is_none());
}

#[test]
fn malformed_or_ambiguous_declarations_and_mismatched_required_grants_are_rejected() {
    for jobs in [
        json!(null),
        json!([["index", "name", 1]]),
        json!([{"id":"index","name":"任务","op":0}]),
        json!([{"id":"other","name":"任务","op":1}]),
        json!([{"id":"index","name":"任务","op":1,"automatic":true}]),
        json!([{"id":"index","name":"任务","op":1},{"id":"index","name":"任务","op":2}]),
    ] {
        assert!(parse(|m| m["services"]["jobs"] = jobs).is_err());
    }
    assert!(parse(|m| m["actions"] = json!([{"id":"test","name":"测试","op":1}])).is_err());
    assert!(parse(|m| m["permissions"]["optional"] = json!(["job:index"])).is_err());
    assert!(parse(
        |m| m["permissions"] = json!({"required":["job:index"],"optional":[STORAGE_LOCAL]})
    )
    .is_err());
    assert!(parse(
        |m| m["permissions"] = json!({"required":["job:index",STORAGE_LOCAL],"optional":[]})
    )
    .is_ok());
    assert!(parse(|m| {
        m["actions"] = json!([{"id":"test","name":"测试","op":1}]);
        m["services"] = json!({"jobs":[]});
    })
    .is_err());
}

#[test]
fn checkpoint_space_cannot_be_reused_by_key_value_storage_until_erased() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE plugins(id TEXT,revision TEXT,digest TEXT,previous_digest TEXT);
         CREATE TABLE plugin_accounts(plugin_id TEXT,account_id TEXT);
         INSERT INTO plugins VALUES('demo','r1','digest',NULL);",
    )
    .unwrap();
    storage::init(&db).unwrap();
    init(&db).unwrap();
    init(&db).unwrap();
    db.execute_batch(
        "INSERT INTO plugin_state(plugin_id,digest) VALUES('demo','digest');
         UPDATE plugin_usage SET used=4194304;
         INSERT INTO plugin_jobs(revision,job_id,attempt,status,owner,updated_at,bindings,cost)
         VALUES('r1','index','run','paused',0,0,'',1);",
    )
    .unwrap();
    assert!(matches!(
        storage::check_quota(&db, "demo", "digest", "r1"),
        Err(PluginError::Limit(_))
    ));
    db.execute("UPDATE plugins SET revision='r2'", []).unwrap();
    assert!(storage::check_quota(&db, "demo", "digest", "r1").is_ok());
    let remaining: usize = db
        .query_row("SELECT COUNT(*) FROM plugin_jobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(remaining, 0);
}
