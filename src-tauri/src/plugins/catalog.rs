//! 用户主动刷新本机插件的工具、界面、协作能力和模型。预览令牌只引用宿主
//! 内存里的候选，界面不能回传清单。批准的结果随安装修订保存，永不改写原包。
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;

use super::execution::Target;
use super::manager::blocking;
use super::package::{self, Contributions};
use super::registry::{self, Update};
use super::{
    ExtensionCall, ExtensionContext, ExtensionTarget, Installed, Manifest, PluginError,
    PluginManager, Result, CATALOG_PUBLISH,
};

pub(super) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS plugin_catalogs (
             id TEXT PRIMARY KEY, revision TEXT NOT NULL, payload TEXT NOT NULL
         );
         CREATE TRIGGER IF NOT EXISTS plugin_catalog_changed AFTER UPDATE OF revision ON plugins
         WHEN OLD.revision <> NEW.revision BEGIN
             DELETE FROM plugin_catalogs WHERE id=OLD.id AND revision=OLD.revision;
         END;
         CREATE TRIGGER IF NOT EXISTS plugin_catalog_removed AFTER DELETE ON plugins BEGIN
             DELETE FROM plugin_catalogs WHERE id=OLD.id;
         END;",
    )?;
    Ok(())
}

fn read(bytes: &[u8]) -> Result<Contributions> {
    let mut decoder = serde_json::Deserializer::from_slice(bytes);
    let value = package::read_unique_value(&mut decoder).map_err(|_| PluginError::Storage)?;
    decoder.end().map_err(|_| PluginError::Storage)?;
    Contributions::parse(value)
}

pub(super) fn restore(
    base: Manifest,
    payload: Option<&[u8]>,
) -> Result<(Manifest, Vec<String>, bool)> {
    let Some(bytes) = payload else {
        return Ok((base, vec![], false));
    };
    let live = read(bytes)?;
    if live.is_empty() {
        return Err(PluginError::Storage);
    }
    Ok((live.merge(base)?, live.permissions(), true))
}

pub(super) fn advance(db: &Connection, id: &str, old: &str, next: &str) -> Result<()> {
    db.execute(
        "UPDATE plugin_catalogs SET revision=?3 WHERE id=?1 AND revision=?2",
        params![id, old, next],
    )?;
    Ok(())
}

/// 重新授权会重设账号。用户只能为安装包本身选权，重新登录后再获取目录。
pub(super) fn reset_for_repair(db: &Connection, item: &mut Installed) -> Result<()> {
    if item.has_catalog && item.needs_regrant {
        let raw: String = db.query_row(
            "SELECT manifest FROM plugins WHERE id=?1 AND revision=?2",
            params![item.manifest.id, item.revision],
            |r| r.get(0),
        )?;
        item.manifest = serde_json::from_str(&raw).map_err(|_| PluginError::Storage)?;
        item.has_catalog = false;
        item.dynamic_permissions.clear();
        item.problem = Some("本机插件记录无效，请重新授权。恢复后需重新获取动态能力。".into());
    }
    Ok(())
}

pub(super) fn save(
    db: &Connection,
    item: &Installed,
    next: &str,
    approved: Option<&Contributions>,
    grants: &[String],
) -> Result<()> {
    let id = &item.manifest.id;
    if !grants.iter().any(|p| p == CATALOG_PUBLISH) {
        if approved.is_some() || grants.iter().any(|p| item.dynamic_permissions.contains(p)) {
            return Err(PluginError::Denied(
                "取消动态注册时须同时撤销动态入口权限".into(),
            ));
        }
        return Ok(());
    }
    match approved {
        None => advance(db, id, &item.revision, next),
        Some(live) => {
            if !live.is_empty() {
                let payload = serde_json::to_string(live).map_err(|_| PluginError::Storage)?;
                db.execute(
                    "INSERT OR REPLACE INTO plugin_catalogs(id,revision,payload) VALUES(?1,?2,?3)",
                    params![id, next, payload],
                )?;
            }
            Ok(())
        }
    }
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct Changes {
    added: Vec<String>,
    changed: Vec<String>,
    removed: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogPreview {
    pub token: String,
    pub manifest: Manifest,
    pub grants: Vec<String>,
    pub dynamic_permissions: Vec<String>,
    changes: Changes,
}

struct Pending {
    target: Target,
    created: Instant,
    live: Contributions,
}

#[derive(Default)]
pub(super) struct Previews(Mutex<HashMap<String, Pending>>);

impl Previews {
    pub(super) fn clear(&self) {
        self.0.lock().clear();
    }

    fn put(&self, token: String, pending: Pending) {
        let mut previews = self.0.lock();
        previews.retain(|_, p| p.target.id != pending.target.id && p.valid());
        previews.insert(token, pending);
    }
}

impl Pending {
    fn valid(&self) -> bool {
        self.created.elapsed() < Duration::from_secs(15 * 60)
    }
}

/// 当前安装包与上次批准的内容分开读取，刷新是整组替换，清空不运行任何插件。
fn current(db: &Connection, target: &Target) -> Result<(Installed, Manifest, Contributions)> {
    let item = registry::active_services(db, &target.id, &target.revision)?;
    if !item.grants.iter().any(|g| g == CATALOG_PUBLISH) {
        return Err(PluginError::Denied("尚未允许此插件动态注册能力".into()));
    }
    registry::check_permission_owner(db, &target.id, &item)?;
    let base: Vec<u8> = db.query_row(
        "SELECT CAST(manifest AS BLOB) FROM plugins WHERE id=?1 AND revision=?2",
        params![target.id, target.revision],
        |r| r.get(0),
    )?;
    let previous: Option<Vec<u8>> = db
        .query_row(
            "SELECT CAST(payload AS BLOB) FROM plugin_catalogs WHERE id=?1 AND revision=?2",
            params![target.id, target.revision],
            |r| r.get(0),
        )
        .optional()?;
    Ok((
        item,
        serde_json::from_slice(&base).map_err(|_| PluginError::Storage)?,
        previous
            .as_deref()
            .map(read)
            .transpose()?
            .unwrap_or_default(),
    ))
}

fn preview(
    item: &Installed,
    base: Manifest,
    old: &Contributions,
    live: &Contributions,
) -> Result<CatalogPreview> {
    let manifest = live.merge(base)?;
    live.check_routes(&item.grants)?;
    let before = old.entries();
    let after = live.entries();
    let mut changes = Changes::default();
    for (id, entry) in &after {
        match before.get(id) {
            None => changes.added.push(entry.0.clone()),
            Some(old) if old != entry => changes.changed.push(entry.0.clone()),
            _ => {}
        }
    }
    for (id, (label, _)) in &before {
        if !after.contains_key(id) {
            changes.removed.push(label.clone());
        }
    }
    let grants = item
        .grants
        .iter()
        .filter(|g| before.get(*g) == after.get(*g))
        .cloned()
        .collect::<Vec<_>>();
    manifest.check_grants(&grants)?;
    Ok(CatalogPreview {
        token: Uuid::new_v4().to_string(),
        manifest,
        grants,
        dynamic_permissions: live.permissions(),
        changes,
    })
}

impl PluginManager {
    pub async fn catalog_preview(
        &self,
        id: String,
        revision: String,
        reset: bool,
        request_id: String,
    ) -> Result<CatalogPreview> {
        let target = Target { id, revision };
        let mut ticket = self.execution.start(request_id, Some(target.clone()))?;
        let live = if reset {
            Contributions::default()
        } else {
            let request = ExtensionTarget {
                id: target.id.clone(),
                revision: target.revision.clone(),
                selection: None,
            };
            let output = ticket
                .wait(self.invoke_extension(
                    &request,
                    ExtensionCall::Catalog,
                    json!({}),
                    ExtensionContext::default(),
                ))
                .await?;
            Contributions::parse(output.result)?
        };
        let registry = self.registry.clone();
        let previews = self.catalog_previews.clone();
        blocking(move || {
            ticket.check()?;
            let review = registry.with_db(|db| {
                let tx = db.transaction()?;
                let (item, base, previous) = current(&tx, &target)?;
                let review = preview(&item, base, &previous, &live)?;
                tx.commit()?;
                Ok(review)
            })?;
            ticket.before_commit()?;
            previews.put(
                review.token.clone(),
                Pending {
                    target,
                    live,
                    created: Instant::now(),
                },
            );
            Ok(review)
        })
        .await
    }

    pub fn catalog_discard(&self, token: &str) {
        self.catalog_previews.0.lock().remove(token);
    }

    pub async fn catalog_apply(
        &self,
        id: String,
        revision: String,
        token: String,
        grants: Vec<String>,
        request_id: String,
    ) -> Result<Installed> {
        let ticket = self.execution.start(request_id, None)?;
        let pending = self
            .catalog_previews
            .0
            .lock()
            .remove(&token)
            .filter(|p| p.valid() && p.target.id == id && p.target.revision == revision)
            .ok_or(PluginError::Conflict)?;
        let registry = self.registry.clone();
        blocking(move || {
            ticket.check()?;
            let (item, base, _) = registry.with_db(|db| {
                let tx = db.transaction()?;
                let current = current(&tx, &pending.target)?;
                tx.commit()?;
                Ok(current)
            })?;
            let manifest = pending.live.merge(base)?;
            pending.live.check_routes(&grants)?;
            manifest.check_grants(&grants)?;
            let dynamic = pending.live.permissions();
            let expected: HashSet<_> = item
                .grants
                .iter()
                .filter(|g| !item.dynamic_permissions.contains(g))
                .collect();
            if expected != grants.iter().filter(|g| !dynamic.contains(g)).collect() {
                return Err(PluginError::Denied("刷新动态入口不能更改原包授权".into()));
            }
            registry
                .publish(
                    &id,
                    Some(&revision),
                    Update::Permissions {
                        previous: &item,
                        next: Uuid::new_v4(),
                        catalog: Some(&pending.live),
                        reload: false,
                    },
                    &grants,
                    ticket,
                )?
                .ok_or(PluginError::Storage)
        })
        .await
    }
}
