//! 后台复盘和记忆按钮均不能把旧对话交给新接收方。记忆插件可能把内容转给
//! 其他插件，切下游账号、改连接或调整组合时，只撤回真实交付路径有变化的选择。
use std::collections::{BTreeMap, HashSet};

use rusqlite::{params, Connection};

use super::{exchange, new_id, now, ProviderKind, Result};
use crate::plugins::{bindings, execution::Ticket};

/// None 是全局选择，其余按组合统计，避免对每个会话重复遍历协作图。
#[derive(Default)]
pub(in crate::plugins) struct MemoryRoutes(BTreeMap<Option<String>, (String, exchange::Reach)>);

#[derive(Default)]
pub(in crate::plugins) struct Revoked {
    global: Option<String>,
    sessions: Vec<String>,
}

impl Revoked {
    pub(in crate::plugins) fn cancel(self, ticket: &Ticket) {
        if let Some(selection) = self.global {
            ticket.invalidate(&bindings::scope(ProviderKind::Memory), &selection);
        }
        super::routing::cancel(ticket, self.sessions, &[]);
    }
}

impl MemoryRoutes {
    /// 普通插件安装和改设置不加载无关的协作清单。
    pub(in crate::plugins) fn involving(db: &Connection, id: &str) -> Result<Option<Self>> {
        let related: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM plugin_exchange_bindings
                WHERE (consumer_id=?1 OR plugin_id=?1) AND revision IS NOT NULL)",
            [id],
            |row| row.get(0),
        )?;
        related.then(|| Self::read(db)).transpose()
    }

    pub(in crate::plugins) fn read(db: &Connection) -> Result<Self> {
        let connected: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM plugin_exchange_bindings WHERE revision IS NOT NULL)",
            [],
            |row| row.get(0),
        )?;
        if !connected {
            return Ok(Self::default());
        }
        Self::capture(db, &exchange::impact(db)?)
    }

    pub(in crate::plugins) fn capture(db: &Connection, routes: &exchange::Impact) -> Result<Self> {
        let mut roots = db.prepare(
            "SELECT NULL, plugin_id FROM plugin_provider_bindings
               WHERE kind='memory' AND plugin_id IS NOT NULL AND revision IS NOT NULL
             UNION ALL
             SELECT b.profile_id, b.plugin_id FROM plugin_profile_services b
               WHERE kind='memory' AND plugin_id IS NOT NULL
               AND EXISTS(SELECT 1 FROM plugin_profile_sessions s WHERE s.profile_id=b.profile_id)",
        )?;
        let mut members = db.prepare(
            "SELECT plugin_id FROM plugin_profile_members WHERE profile_id=?1 AND revision IS NOT NULL"
        )?;
        let mut paths = BTreeMap::new();
        let mut rows = roots.query([])?;
        while let Some(row) = rows.next()? {
            let profile: Option<String> = row.get(0)?;
            let root: String = row.get(1)?;
            let allowed = if let Some(id) = &profile {
                Some(
                    members
                        .query_map([id], |m| m.get(0))?
                        .collect::<rusqlite::Result<HashSet<String>>>()?,
                )
            } else {
                None
            };
            let reach = routes.reach(&root, allowed.as_ref());
            if !reach.is_empty() {
                paths.insert(profile, (root, reach));
            }
        }
        Ok(Self(paths))
    }

    pub(in crate::plugins) fn finish(self, db: &Connection) -> Result<Revoked> {
        self.compare(db, Self::read(db)?)
    }

    pub(in crate::plugins) fn changed(
        self,
        db: &Connection,
        routes: &exchange::Impact,
    ) -> Result<Revoked> {
        self.compare(db, Self::capture(db, routes)?)
    }

    fn compare(mut self, db: &Connection, after: Self) -> Result<Revoked> {
        // 对称差同时覆盖第一次启用、最后一条边被移除，以及 A→B 换成 A→C。
        for (profile, path) in after.0 {
            if self.0.get(&profile) == Some(&path) {
                self.0.remove(&profile);
            } else {
                self.0.insert(profile, path);
            }
        }
        let mut revoked = Revoked::default();
        let at = now();
        for profile in self.0.into_keys() {
            if let Some(id) = profile {
                let mut selections = db
                    .prepare("SELECT selection FROM plugin_profile_sessions WHERE profile_id=?1")?;
                for row in selections.query_map([&id], |r| r.get::<_, String>(0))? {
                    revoked.sessions.push(row?);
                }
                db.execute(
                    "UPDATE plugin_profile_sessions SET selection='profile:' || lower(hex(randomblob(16))),
                     changed_at=MAX(changed_at,?2) WHERE profile_id=?1",
                    params![id,at],
                )?;
            } else {
                revoked.global = Some(bindings::choice(db, ProviderKind::Memory)?.0);
                db.execute(
                    "UPDATE plugin_provider_bindings SET selection=?1,changed_at=MAX(changed_at,?2)
                       WHERE kind='memory' AND plugin_id IS NOT NULL",
                    params![new_id(), at],
                )?;
            }
        }
        Ok(revoked)
    }
}
