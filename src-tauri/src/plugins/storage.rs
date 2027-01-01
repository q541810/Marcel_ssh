//! 服务的普通设置和非敏感文本。包内声明的账号凭据仅由 accounts 处理。
//! 同一份包的账号共用设置，但各自持有独立的键值空间。
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::execution::{Target, Ticket};
use super::package::{Services, STORAGE_LOCAL};
use super::registry::{active_services, Registry};
use super::{accounts, Installed, PluginError, Result, ServiceState};

#[cfg(test)]
mod tests;

pub(super) const QUOTA: usize = 4 * 1024 * 1024;
// 短键、空值也会消耗空间。按每条记录及实际键值的 UTF-8 字节总数结算。
pub(super) const ROW_COST: usize = 64;

/// 同一修订在一个进程里按次串行，但 GUI 和独立 MCP 使用不同的运行时。
/// 只记上一步已经提交的本包版本，不能跨 WASM / HTTP 等待持有数据库写锁。
#[derive(Default)]
pub(super) struct MemoryRevision(parking_lot::Mutex<Option<i64>>);

pub(super) fn kv_revision(db: &Connection, item: &Installed) -> Result<i64> {
    Ok(db
        .query_row(
            "SELECT kv_revision FROM plugin_state WHERE plugin_id=?1 AND digest=?2",
            params![item.manifest.id, item.digest],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

/// 前一次读到“尚无数据”也算快照。写步骤在同一 IMMEDIATE 事务里先核对再写；
/// 不自动重跑插件，以免重放它先前发出的外部请求。文本键和结构化状态共用。
pub(super) fn memory_guard<'a>(
    db: &Connection,
    item: &Installed,
    authority: Option<&'a super::extensions::Authority>,
) -> Result<Option<parking_lot::MutexGuard<'a, Option<i64>>>> {
    let expected = authority
        .and_then(|a| a.memory.as_deref())
        .map(|memory| memory.0.lock());
    if let Some(prior) = expected.as_deref().copied().flatten() {
        if kv_revision(db, item)? != prior {
            return Err(PluginError::Runtime(
                "插件记忆刚被其他操作更新，请重新查询后再试".into(),
            ));
        }
    }
    Ok(expected)
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Storage {
    Get { key: String },
    Set { key: String, value: String },
    Delete { key: String },
}

pub(super) fn init(db: &Connection) -> Result<()> {
    // 键值表只存短的整数标识，不把清单里可能很长的插件名重复到每条记录。
    // 用量单独按行增减，手机写一个键时不必扫描 4 MiB 或重写整份设置。
    // 触发器也覆盖降级到旧版 Marcel 后的换包与卸载。
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS plugin_state(
            namespace INTEGER PRIMARY KEY,
            plugin_id TEXT NOT NULL,
            digest TEXT NOT NULL,
            settings TEXT NOT NULL DEFAULT '{}',
            UNIQUE(plugin_id, digest)
         );
         CREATE TABLE IF NOT EXISTS plugin_kv(
            namespace INTEGER NOT NULL,
            account_id TEXT NOT NULL,
            name TEXT NOT NULL,
            value TEXT NOT NULL,
            cost INTEGER NOT NULL,
            PRIMARY KEY(namespace, account_id, name)
         ) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS plugin_usage(
            namespace INTEGER PRIMARY KEY,
            used INTEGER NOT NULL CHECK(used>=0)
         );
         CREATE TRIGGER IF NOT EXISTS plugin_usage_create
         AFTER INSERT ON plugin_state BEGIN
            INSERT INTO plugin_usage VALUES(NEW.namespace, 0);
         END;
         CREATE TRIGGER IF NOT EXISTS plugin_usage_add
         AFTER INSERT ON plugin_kv BEGIN
            UPDATE plugin_usage SET used=used+NEW.cost WHERE namespace=NEW.namespace;
         END;
         CREATE TRIGGER IF NOT EXISTS plugin_usage_update
         AFTER UPDATE OF cost ON plugin_kv WHEN OLD.cost<>NEW.cost BEGIN
            UPDATE plugin_usage SET used=used+NEW.cost-OLD.cost WHERE namespace=NEW.namespace;
         END;
         CREATE TRIGGER IF NOT EXISTS plugin_usage_delete
         AFTER DELETE ON plugin_kv BEGIN
            UPDATE plugin_usage SET used=used-OLD.cost WHERE namespace=OLD.namespace;
         END;
         CREATE TRIGGER IF NOT EXISTS plugin_state_remove
         AFTER DELETE ON plugins BEGIN
            DELETE FROM plugin_state WHERE plugin_id=OLD.id;
         END;
         CREATE TRIGGER IF NOT EXISTS plugin_state_prune
         AFTER UPDATE OF digest, previous_digest ON plugins BEGIN
            DELETE FROM plugin_state WHERE plugin_id=NEW.id
              AND digest<>NEW.digest AND digest IS NOT NEW.previous_digest;
         END;
         CREATE TRIGGER IF NOT EXISTS plugin_kv_remove
         AFTER DELETE ON plugin_state BEGIN
            DELETE FROM plugin_usage WHERE namespace=OLD.namespace;
            DELETE FROM plugin_kv WHERE namespace=OLD.namespace;
         END;
         CREATE TRIGGER IF NOT EXISTS plugin_kv_forget_account
         AFTER DELETE ON plugin_accounts BEGIN
            DELETE FROM plugin_kv WHERE account_id=OLD.account_id AND namespace IN
              (SELECT namespace FROM plugin_state WHERE plugin_id=OLD.plugin_id);
         END;",
    )?;
    // 确认旧包时也可能已有数据。保留原表和键值，旧客户端使用列名写入，
    // 由触发器递增相同的版本。换包、清空、换账号仍由安装修订控制。
    let has_revision = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('plugin_state') WHERE name='kv_revision')",
        [],
        |r| r.get::<_, bool>(0),
    )?;
    if !has_revision {
        db.execute_batch(
            "ALTER TABLE plugin_state ADD COLUMN kv_revision INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    db.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS plugin_kv_revision_insert AFTER INSERT ON plugin_kv BEGIN
            UPDATE plugin_state SET kv_revision=kv_revision+1 WHERE namespace=NEW.namespace;
         END;
         CREATE TRIGGER IF NOT EXISTS plugin_kv_revision_update
         AFTER UPDATE OF value ON plugin_kv WHEN OLD.value<>NEW.value BEGIN
            UPDATE plugin_state SET kv_revision=kv_revision+1 WHERE namespace=NEW.namespace;
         END;
         CREATE TRIGGER IF NOT EXISTS plugin_kv_revision_delete AFTER DELETE ON plugin_kv BEGIN
            UPDATE plugin_state SET kv_revision=kv_revision+1 WHERE namespace=OLD.namespace;
         END;",
    )?;
    Ok(())
}

fn load_settings(
    db: &Connection,
    item: &Installed,
    spec: &Services,
    reauthorizing: bool,
) -> Result<Map<String, Value>> {
    let raw: Option<Vec<u8>> = db
        .query_row(
            "SELECT CAST(settings AS BLOB) FROM plugin_state WHERE plugin_id=?1 AND digest=?2",
            params![item.manifest.id, item.digest],
            |row| row.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return spec.resolve_settings(&Map::new());
    };
    let decoded = serde_json::from_slice(&raw)
        .map_err(|_| PluginError::Invalid("本机插件设置损坏".into()))
        .and_then(|values| spec.resolve_settings(&values));
    // 不能在请求中途悄悄改用默认项。用户重新确认授权后才重置损坏的设置。
    if decoded.is_err() && reauthorizing {
        db.execute(
            "UPDATE plugin_state SET settings='{}' WHERE plugin_id=?1 AND digest=?2",
            params![item.manifest.id, item.digest],
        )?;
        return spec.resolve_settings(&Map::new());
    }
    decoded
}

fn state(
    db: &Connection,
    item: &Installed,
    spec: &Services,
    reauthorizing: bool,
) -> Result<ServiceState> {
    let id = &item.manifest.id;
    let settings = load_settings(db, item, spec, reauthorizing)?;
    if reauthorizing {
        item.manifest.check_settings_size(&settings, &item.grants)?;
    }
    let (accounts, active_account) = if spec.accounts.is_some() {
        accounts::summary(db, id)?
    } else {
        (Vec::new(), None)
    };
    // 清理全部账号和可回退包的键值，同时撤销当前修订的任务和检查点。
    let has_data = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM plugin_kv WHERE namespace IN
         (SELECT namespace FROM plugin_state WHERE plugin_id=?1))
         OR EXISTS(SELECT 1 FROM plugin_jobs WHERE revision=?2)
         OR EXISTS(SELECT 1 FROM temp.plugin_live_stores WHERE plugin_id=?1 AND revision=?2)",
        params![id, item.revision],
        |row| row.get(0),
    )?;
    Ok(ServiceState {
        settings,
        accounts,
        active_account,
        has_data,
    })
}

pub(super) fn populate(db: &Connection, item: &mut Installed, reauthorizing: bool) -> Result<()> {
    let Some(spec) = item.manifest.services.as_ref() else {
        return Ok(());
    };
    if !item.enabled || item.problem.is_some() {
        return Ok(());
    }
    match state(db, item, spec, reauthorizing) {
        Ok(services) => item.services = Some(services),
        Err(PluginError::Invalid(_)) if !reauthorizing => {
            // 单个服务状态损坏不能让其他插件消失，也不能再按原授权运行。
            item.problem = Some("无法读取本机服务记录，请重新授权以重置损坏的设置和账号".into());
            item.needs_regrant = true;
            item.grants.clear();
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

impl Registry {
    pub(super) fn configure_data(
        &self,
        id: &str,
        revision: &str,
        ticket: Ticket,
        values: Option<Map<String, Value>>,
    ) -> Result<Installed> {
        self.mutate_services(id, revision, ticket, |db, item| {
            if let Some(values) = values {
                let spec = item
                    .manifest
                    .services
                    .as_ref()
                    .ok_or(PluginError::Conflict)?;
                let settings = spec.resolve_settings(&values)?;
                item.manifest.check_settings_size(&settings, &item.grants)?;
                let json = serde_json::to_string(&settings).map_err(|_| PluginError::Storage)?;
                db.execute(
                    "INSERT INTO plugin_state(plugin_id, digest, settings) VALUES (?1, ?2, ?3)
                     ON CONFLICT(plugin_id, digest) DO UPDATE SET settings=excluded.settings",
                    params![id, item.digest, json],
                )?;
            } else {
                // 即便本次未把存储权限授予插件，用户自己也总能清除留存的内容。
                db.execute(
                    "DELETE FROM plugin_kv WHERE namespace IN
                     (SELECT namespace FROM plugin_state WHERE plugin_id=?1)",
                    [id],
                )?;
            }
            Ok(())
        })
    }

    /// 插件步骤独立提交，不换修订。即便排队时被取消或刚刚切换了账号，
    /// 也不能使用旧权限读写。空账号空间只属于当前没有活动账号的调用。
    pub(super) fn storage(
        &self,
        target: &Target,
        account_id: Option<&str>,
        step: Storage,
        authority: Option<&super::extensions::Authority>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<String> {
        let key = match &step {
            Storage::Get { key } | Storage::Set { key, .. } | Storage::Delete { key } => key,
        };
        if key.is_empty() {
            return Err(PluginError::Invalid("插件存储键名不能为空".into()));
        }
        let behavior = if matches!(step, Storage::Get { .. }) {
            TransactionBehavior::Deferred
        } else {
            TransactionBehavior::Immediate
        };
        self.with_db(|db| {
            let tx = db.transaction_with_behavior(behavior)?;
            if cancelled() {
                return Err(PluginError::Cancelled);
            }
            if let Some(authority) = authority {
                authority.check(&tx)?;
            }
            let item = active_services(&tx, &target.id, &target.revision)?;
            if !item.grants.iter().any(|grant| grant == STORAGE_LOCAL) {
                return Err(PluginError::Denied("请先在插件管理中允许本机存储".into()));
            }
            let state = item.services.as_ref().ok_or(PluginError::Conflict)?;
            if account_id == Some("") || state.active_account.as_deref() != account_id {
                return Err(PluginError::Conflict);
            }
            let mut expected = memory_guard(&tx, &item, authority)?;
            let bucket = account_id.unwrap_or("");
            let result = match &step {
                Storage::Get { key } => {
                    let stored: Option<String> = tx
                        .query_row(
                            "SELECT value FROM plugin_kv WHERE namespace=
                               (SELECT namespace FROM plugin_state WHERE plugin_id=?1 AND digest=?2)
                             AND account_id=?3 AND name=?4",
                            params![target.id, item.digest, bucket, key],
                            |row| row.get(0),
                        )
                        .optional()?;
                    reply(&item, key, stored.as_deref())?
                }
                Storage::Delete { key } => {
                    tx.execute(
                        "DELETE FROM plugin_kv WHERE namespace=
                           (SELECT namespace FROM plugin_state WHERE plugin_id=?1 AND digest=?2)
                         AND account_id=?3 AND name=?4",
                        params![target.id, item.digest, bucket, key],
                    )?;
                    reply(&item, key, None)?
                }
                Storage::Set { key, value } => {
                    let result = reply(&item, key, Some(value))?;
                    put(&tx, &item, bucket, key, value)?;
                    result
                }
            };
            let revision = expected
                .as_ref()
                .map(|_| kv_revision(&tx, &item))
                .transpose()?;
            if cancelled() {
                return Err(PluginError::Cancelled);
            }
            tx.commit()?;
            if let Some(snapshot) = expected.as_deref_mut() {
                *snapshot = revision;
            }
            Ok(result)
        })
    }
}

// 插件的写入不仅要能装下原值，还要能读回带 JSON 转义的完整回复。
fn reply(item: &Installed, key: &str, value: Option<&str>) -> Result<String> {
    #[derive(Serialize)]
    struct Pair<'a> {
        key: &'a str,
        value: Option<&'a str>,
    }
    #[derive(Serialize)]
    struct Response<'a> {
        storage: Pair<'a>,
    }
    let json = serde_json::to_string(&Response {
        storage: Pair { key, value },
    })
    .map_err(|_| PluginError::Storage)?;
    if json.len() > item.manifest.buffer_bytes as usize {
        return Err(PluginError::Limit("存储结果超过此插件的缓冲区".into()));
    }
    Ok(json)
}

// 文字键只绑定为 SQLite TEXT，声明式状态使用 BLOB，避免同名 storage 步骤读写状态。
pub(super) fn put(
    db: &Connection,
    item: &Installed,
    bucket: &str,
    key: impl rusqlite::ToSql + AsRef<[u8]>,
    value: &str,
) -> Result<()> {
    db.execute(
        "INSERT INTO plugin_state(plugin_id, digest) VALUES (?1, ?2)
         ON CONFLICT(plugin_id, digest) DO NOTHING",
        params![item.manifest.id, item.digest],
    )?;
    let namespace: i64 = db.query_row(
        "SELECT namespace FROM plugin_state WHERE plugin_id=?1 AND digest=?2",
        params![item.manifest.id, item.digest],
        |row| row.get(0),
    )?;
    // 以 UTF-8 字节计费，避免 SQL 文本长度在 NUL 处截断。按同一包的所有
    // 账号合计，覆盖只计新值。超额时外层事务回滚，保留原值和用量。
    let cost = ROW_COST + key.as_ref().len() + value.len();
    db.execute(
        "INSERT INTO plugin_kv(namespace, account_id, name, value, cost) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(namespace, account_id, name) DO UPDATE SET value=excluded.value, cost=excluded.cost",
        params![namespace, bucket, key, value, cost],
    )?;
    check_quota(db, &item.manifest.id, &item.digest, &item.revision)
}

/// 任务检查点与普通键值共用每包配额。两边都在同一写事务内计费，
/// 失败时连同进度一起回滚，不允许借多个任务绕过存储限制。
pub(super) fn check_quota(db: &Connection, id: &str, digest: &str, revision: &str) -> Result<()> {
    let used: usize = db.query_row(
        "SELECT COALESCE((SELECT used FROM plugin_usage JOIN plugin_state USING(namespace)
                          WHERE plugin_id=?1 AND digest=?2),0)
              + COALESCE((SELECT SUM(cost) FROM plugin_jobs WHERE revision=?3),0)",
        params![id, digest, revision],
        |row| row.get(0),
    )?;
    if used > QUOTA {
        return Err(PluginError::Limit("此插件包的本机存储已满（4 MiB）".into()));
    }
    Ok(())
}
