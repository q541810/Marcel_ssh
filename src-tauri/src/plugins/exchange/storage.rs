//! 复用本机插件库。任何版本的客户端更换包或授权时都要撤销连接。
//! 仅同一安装修改设置或账号时，在更新插件修订前显式迁移连接。
use std::collections::HashMap;

use rusqlite::{params, Connection};
use uuid::Uuid;

use super::{native, ExchangeChange, ExchangeKind, Installed, Peer, PluginError, Result};

// 旧库对 kind 有 CHECK 约束，旧客户端遇到未知 kind 也会停止读取所有连接。
// 合法服务标识不含冒号，保留前缀可共用修订、撤权触发器而不与任何服务重名。
const COMPONENT_PREFIX: &str = "component:";

pub(in crate::plugins) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS plugin_exchange_bindings(
           consumer_id TEXT NOT NULL,
           consumer_revision TEXT NOT NULL,
           consumer_digest TEXT NOT NULL,
           kind TEXT NOT NULL CHECK(kind IN ('capability','event')),
           id TEXT NOT NULL,
           selection TEXT NOT NULL CHECK(selection <> ''),
           plugin_id TEXT,
           revision TEXT,
           digest TEXT,
           provider_name TEXT,
           PRIMARY KEY(consumer_id,kind,id),
           CHECK((plugin_id IS NULL AND revision IS NULL AND digest IS NULL AND provider_name IS NULL)
              OR (plugin_id IS NOT NULL AND plugin_id<>consumer_id
                  AND digest IS NOT NULL AND provider_name IS NOT NULL))
         );
         CREATE INDEX IF NOT EXISTS plugin_exchange_by_provider ON plugin_exchange_bindings(plugin_id);
         CREATE TRIGGER IF NOT EXISTS plugin_exchange_on_revision
           AFTER UPDATE OF revision ON plugins WHEN OLD.revision<>NEW.revision
           BEGIN
             DELETE FROM plugin_exchange_bindings
               WHERE consumer_id=OLD.id AND consumer_revision<>NEW.revision;
             UPDATE plugin_exchange_bindings SET revision=NULL
               WHERE plugin_id=OLD.id AND revision<>NEW.revision;
           END;
         CREATE TRIGGER IF NOT EXISTS plugin_exchange_on_change
           AFTER UPDATE OF id,enabled,grants,digest,manifest,archive ON plugins
           BEGIN
             DELETE FROM plugin_exchange_bindings WHERE consumer_id=OLD.id;
             UPDATE plugin_exchange_bindings SET revision=NULL WHERE plugin_id=OLD.id;
           END;
         CREATE TRIGGER IF NOT EXISTS plugin_exchange_on_delete
           AFTER DELETE ON plugins
           BEGIN
             DELETE FROM plugin_exchange_bindings WHERE consumer_id=OLD.id;
             UPDATE plugin_exchange_bindings SET revision=NULL WHERE plugin_id=OLD.id;
           END;
         CREATE TRIGGER IF NOT EXISTS plugin_exchange_on_insert
           AFTER INSERT ON plugins
           BEGIN
             DELETE FROM plugin_exchange_bindings WHERE consumer_id=NEW.id;
             UPDATE plugin_exchange_bindings SET revision=NULL WHERE plugin_id=NEW.id;
           END;",
    )?;
    Ok(())
}

pub(in crate::plugins) fn advance(db: &Connection, item: &Installed, next: &str) -> Result<()> {
    db.execute(
        "UPDATE plugin_exchange_bindings SET consumer_revision=?4
         WHERE consumer_id=?1 AND consumer_revision=?2 AND consumer_digest=?3",
        params![item.manifest.id, item.revision, item.digest, next],
    )?;
    db.execute(
        "UPDATE plugin_exchange_bindings SET revision=?4
         WHERE plugin_id=?1 AND revision=?2 AND digest=?3",
        params![item.manifest.id, item.revision, item.digest, next],
    )?;
    Ok(())
}

#[derive(Default)]
pub(super) struct Saved {
    pub selection: String,
    pub plugin_id: Option<String>,
    pub provider_name: Option<String>,
    revision: Option<String>,
    digest: Option<String>,
    consumer_revision: String,
    consumer_digest: String,
}

impl Saved {
    pub fn matches(&self, consumer: Peer<'_>, provider: Peer<'_>) -> bool {
        self.consumer_revision == consumer.revision
            && self.consumer_digest == consumer.digest
            && self.revision.as_deref() == Some(provider.revision)
            && self.digest.as_deref() == Some(provider.digest)
            && consumer.id != provider.id
    }
}

/// 未覆盖或已明确恢复内置时只查主键。失效的提供方仍有 plugin_id，必须继续复核。
pub(super) fn module_selected(db: &Connection, id: &str) -> Result<bool> {
    Ok(db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM plugin_exchange_bindings
         WHERE consumer_id=?1 AND kind='capability' AND id=?2 AND plugin_id IS NOT NULL)",
        )?
        .query_row(params![native::ID, id], |row| row.get(0))?)
}

pub(super) fn choices(db: &Connection) -> Result<HashMap<(String, ExchangeKind, String), Saved>> {
    let mut query = db.prepare(
        "SELECT consumer_id,kind,id,consumer_revision,consumer_digest,selection,
                plugin_id,revision,digest,provider_name FROM plugin_exchange_bindings",
    )?;
    let mut rows = query.query([])?;
    let mut result = HashMap::new();
    while let Some(row) = rows.next()? {
        let id = row.get_ref(2)?.as_str().map_err(|_| PluginError::Storage)?;
        let (kind, id) = match row.get_ref(1)?.as_str().map_err(|_| PluginError::Storage)? {
            "capability" => match id.strip_prefix(COMPONENT_PREFIX) {
                Some(name) => (ExchangeKind::Component, name),
                None => (ExchangeKind::Capability, id),
            },
            "event" => (ExchangeKind::Event, id),
            _ => return Err(PluginError::Storage),
        };
        result.insert(
            (row.get(0)?, kind, id.to_owned()),
            Saved {
                consumer_revision: row.get(3)?,
                consumer_digest: row.get(4)?,
                selection: row.get(5)?,
                plugin_id: row.get(6)?,
                revision: row.get(7)?,
                digest: row.get(8)?,
                provider_name: row.get(9)?,
            },
        );
    }
    Ok(result)
}

/// 解除选择也写入新的 selection，避免刚打开的另一个窗口用空令牌覆盖新决定。
pub(super) fn save(
    db: &Connection,
    change: &ExchangeChange,
    consumer: Peer<'_>,
    provider: Option<Peer<'_>>,
) -> Result<()> {
    let (kind, id) = if change.kind == ExchangeKind::Component {
        (
            ExchangeKind::Capability,
            format!("{COMPONENT_PREFIX}{}", change.id),
        )
    } else {
        (change.kind, change.id.clone())
    };
    db.execute(
        "INSERT INTO plugin_exchange_bindings(
            consumer_id,consumer_revision,consumer_digest,kind,id,selection,
            plugin_id,revision,digest,provider_name)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
         ON CONFLICT(consumer_id,kind,id) DO UPDATE SET
            consumer_revision=excluded.consumer_revision,
            consumer_digest=excluded.consumer_digest,
            selection=excluded.selection,
            plugin_id=excluded.plugin_id,
            revision=excluded.revision,
            digest=excluded.digest,
            provider_name=excluded.provider_name",
        params![
            consumer.id,
            consumer.revision,
            consumer.digest,
            kind.as_str(),
            id,
            Uuid::new_v4().to_string(),
            provider.map(|p| p.id),
            provider.map(|p| p.revision),
            provider.map(|p| p.digest),
            provider.map(|p| p.name),
        ],
    )?;
    Ok(())
}
