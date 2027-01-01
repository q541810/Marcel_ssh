//! 仅在 Registry 的同一事务内访问。临时值跟随本机进程与修订，持久值复用原有
//! 包、账号、清理触发器和配额。结构化键以 BLOB 绑定，普通 storage 键始终是 TEXT。
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{
    account, package, present, Installed, Op, PluginError, Request, Result, StoreSpec, StoreValue,
};
use crate::plugins::storage;

pub(in crate::plugins) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS plugin_live_stores(
            plugin_id TEXT NOT NULL,
            revision TEXT NOT NULL,
            account_id TEXT NOT NULL,
            name TEXT NOT NULL,
            value TEXT NOT NULL,
            cost INTEGER NOT NULL,
            PRIMARY KEY(plugin_id, revision, account_id, name)
         ) WITHOUT ROWID;
         CREATE TEMP TRIGGER IF NOT EXISTS plugin_live_stores_revoke
         AFTER UPDATE OF revision ON main.plugins WHEN NEW.revision<>OLD.revision BEGIN
            DELETE FROM plugin_live_stores WHERE plugin_id=OLD.id AND revision=OLD.revision;
         END;
         CREATE TEMP TRIGGER IF NOT EXISTS plugin_live_stores_uninstall
         AFTER DELETE ON main.plugins BEGIN
            DELETE FROM plugin_live_stores WHERE plugin_id=OLD.id;
         END;",
    )?;
    Ok(())
}

// 删除后只保留版本标记。旧的“尚无数据”不能在其他写入并删除后再次通过。
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    token: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    value: Option<Value>,
}

fn version(owner: &Installed, key: &str, token: &str) -> Result<String> {
    // 换账号、改授权或切换版本都会更新修订。回退到旧包时能取回持久内容，
    // 但之前拿到的条件写入版本不能继续使用。
    Ok(package::digest(
        format!(
            "{}\0{}\0{}\0{}\0{}\0{}",
            owner.manifest.id,
            owner.digest,
            owner.revision,
            account(owner)?.unwrap_or(""),
            key,
            token
        )
        .as_bytes(),
    ))
}

fn entry(owner: &Installed, key: String, token: &str, value: Option<Value>) -> Result<StoreValue> {
    Ok(StoreValue {
        version: version(owner, &key, token)?,
        key,
        exists: value.is_some(),
        value: value.unwrap_or(Value::Null),
    })
}

fn read(
    db: &Connection,
    owner: &Installed,
    spec: &StoreSpec,
    capacity: usize,
) -> Result<StoreValue> {
    let bucket = account(owner)?.unwrap_or("");
    let current: Option<String> = if spec.persist {
        db.query_row(
            "SELECT CASE WHEN length(CAST(value AS BLOB))<=?5 THEN value END FROM plugin_kv
             WHERE namespace=(SELECT namespace FROM plugin_state WHERE plugin_id=?1 AND digest=?2)
             AND account_id=?3 AND name=?4",
            params![
                owner.manifest.id,
                owner.digest,
                bucket,
                spec.id.as_bytes(),
                owner.manifest.buffer_bytes
            ],
            |row| row.get(0),
        )
        .optional()?
    } else {
        db.query_row(
            "SELECT value FROM temp.plugin_live_stores
             WHERE plugin_id=?1 AND revision=?2 AND account_id=?3 AND name=?4",
            params![owner.manifest.id, owner.revision, bucket, spec.id],
            |row| row.get(0),
        )
        .optional()?
    };
    let Some(stored) = current else {
        return entry(owner, spec.id.clone(), "", None);
    };
    // 提供方的缓冲区可能大很多。记录的封装小于完整回包，确定装不下时无需
    // 在手机上先把整个数组展开成 Value 树。
    if stored.len() > capacity {
        return Err(too_large());
    }
    let record: Record = serde_json::from_str(&stored).map_err(|_| PluginError::Storage)?;
    if Uuid::parse_str(&record.token).is_err() {
        return Err(PluginError::Storage);
    }
    entry(owner, spec.id.clone(), &record.token, record.value)
}

fn write(db: &Connection, owner: &Installed, spec: &StoreSpec, record: &Record) -> Result<()> {
    let bucket = account(owner)?.unwrap_or("");
    let raw = serde_json::to_string(record).map_err(|_| PluginError::Storage)?;
    if spec.persist {
        return storage::put(db, owner, bucket, spec.id.as_bytes(), &raw);
    }
    // 其他进程可能在本进程没有打开该插件时换包，旧值不可见，下次写入时回收。
    db.execute(
        "DELETE FROM temp.plugin_live_stores WHERE NOT EXISTS
          (SELECT 1 FROM main.plugins p WHERE p.id=plugin_live_stores.plugin_id
           AND p.revision=plugin_live_stores.revision AND p.enabled=1)",
        [],
    )?;
    let cost = storage::ROW_COST
        + owner.manifest.id.len()
        + owner.revision.len()
        + bucket.len()
        + spec.id.len()
        + raw.len();
    db.execute(
        "INSERT INTO temp.plugin_live_stores(plugin_id,revision,account_id,name,value,cost)
         VALUES(?1,?2,?3,?4,?5,?6)
         ON CONFLICT(plugin_id,revision,account_id,name) DO UPDATE SET value=excluded.value,cost=excluded.cost",
        params![owner.manifest.id, owner.revision, bucket, spec.id, raw, cost],
    )?;
    let used: usize = db.query_row(
        "SELECT SUM(cost) FROM temp.plugin_live_stores WHERE plugin_id=?1 AND revision=?2",
        params![owner.manifest.id, owner.revision],
        |row| row.get(0),
    )?;
    if used > storage::QUOTA {
        return Err(PluginError::Limit("此插件的临时状态已满（4 MiB）".into()));
    }
    Ok(())
}

#[derive(Serialize)]
struct Response<'a> {
    store: &'a StoreValue,
}

fn too_large() -> PluginError {
    PluginError::Limit("状态结果超过插件声明的缓冲区容量".into())
}

pub(super) fn read_ui(
    db: &Connection,
    owner: &Installed,
    spec: &StoreSpec,
    capacity: usize,
) -> Result<StoreValue> {
    let result = read(db, owner, spec, capacity)?;
    let bytes = crate::plugins::json_size(&Response { store: &result })
        .map_err(|_| PluginError::Storage)?;
    if bytes > capacity {
        return Err(too_large());
    }
    Ok(result)
}

fn response(store: &StoreValue, capacity: usize) -> Result<String> {
    let wire = serde_json::to_string(&Response { store }).map_err(|_| PluginError::Storage)?;
    if wire.len() > capacity {
        return Err(too_large());
    }
    Ok(wire)
}

pub(super) fn apply(
    tx: &Connection,
    owner: &Installed,
    spec: &StoreSpec,
    request: Request,
    capacity: usize,
) -> Result<String> {
    if request.op == Op::Get {
        return response(&read(tx, owner, spec, capacity)?, capacity);
    }
    if let Some(expected) = request.expected {
        if expected != read(tx, owner, spec, capacity)?.version {
            return Err(PluginError::Runtime(
                "插件状态已变化，请重新读取后再试".into(),
            ));
        }
    }
    let token = Uuid::new_v4().to_string();
    // 先确认完整回包可交付，不能写入后才发现插件收不到结果。
    let result = entry(owner, request.key, &token, request.value)?;
    let wire = response(&result, capacity)?;
    let record = Record {
        token,
        value: result.exists.then_some(result.value),
    };
    write(tx, owner, spec, &record)?;
    Ok(wire)
}
