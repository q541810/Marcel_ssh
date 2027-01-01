//! 组合和选择仅属于当前设备。与安装表共用事务，旧客户端撤销授权也切断成员关系。
use rusqlite::{params, Connection, OptionalExtension, Row};

use super::{
    invalid, new_id, now, Installed, Member, PluginError, Profile, ProfileSave, ProviderChoice,
    ProviderKind, Result, Session,
};

pub(in crate::plugins) fn init(db: &Connection) -> Result<()> {
    // 2.6 及更早的应用会遍历原服务表，遇到一个未知 kind 就无法列出所有组合。
    // 新服务只另存手选的提供方。旧版编辑时保留这份选择，移除成员时让它明确失效。
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS plugin_profiles (
            id TEXT PRIMARY KEY NOT NULL,
            name TEXT NOT NULL,
            revision TEXT NOT NULL,
            model_id TEXT
         );
         CREATE TABLE IF NOT EXISTS plugin_profile_members (
            profile_id TEXT NOT NULL,
            plugin_id TEXT NOT NULL,
            name TEXT NOT NULL,
            revision TEXT,
            digest TEXT NOT NULL,
            position INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(profile_id,plugin_id)
         );
         CREATE TABLE IF NOT EXISTS plugin_profile_services (
            profile_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            plugin_id TEXT,
            PRIMARY KEY(profile_id,kind)
         );
         CREATE TABLE IF NOT EXISTS plugin_profile_overrides (
            profile_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            plugin_id TEXT NOT NULL,
            PRIMARY KEY(profile_id,kind)
         );
         CREATE TRIGGER IF NOT EXISTS plugin_profile_overrides_on_delete
           AFTER DELETE ON plugin_profiles
           BEGIN DELETE FROM plugin_profile_overrides WHERE profile_id=OLD.id; END;
         CREATE TABLE IF NOT EXISTS plugin_profile_sessions (
            conversation_id TEXT PRIMARY KEY NOT NULL,
            profile_id TEXT,
            selection TEXT NOT NULL UNIQUE,
            changed_at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS plugin_profile_by_id ON plugin_profile_sessions(profile_id);
         CREATE TRIGGER IF NOT EXISTS plugin_profile_on_revision
           AFTER UPDATE OF revision ON plugins WHEN OLD.revision<>NEW.revision
           BEGIN UPDATE plugin_profile_members SET revision=NULL
             WHERE plugin_id=OLD.id AND revision<>NEW.revision; END;
         CREATE TRIGGER IF NOT EXISTS plugin_profile_on_package
           AFTER UPDATE OF id,enabled,grants,digest,manifest,archive ON plugins
           BEGIN UPDATE plugin_profile_members SET revision=NULL WHERE plugin_id=OLD.id; END;
         CREATE TRIGGER IF NOT EXISTS plugin_profile_on_delete
           AFTER DELETE ON plugins
           BEGIN UPDATE plugin_profile_members SET revision=NULL WHERE plugin_id=OLD.id; END;
         CREATE TRIGGER IF NOT EXISTS plugin_profile_on_insert
           AFTER INSERT ON plugins
           BEGIN UPDATE plugin_profile_members SET revision=NULL WHERE plugin_id=NEW.id; END;",
    )?;
    // 2.7 及以前的组合和旧客户端重新写入的成员均为 0，保持历史上的插件 ID 顺序。
    let ordered: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('plugin_profile_members') WHERE name='position')",
        [],
        |row| row.get(0),
    )?;
    if !ordered {
        db.execute_batch(
            "ALTER TABLE plugin_profile_members ADD COLUMN position INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    Ok(())
}

/// 仅主程序在一次事务内更改设置、账号或存储时调用。已失效的席位绝不复活。
pub(in crate::plugins) fn advance(
    db: &Connection,
    item: &Installed,
    next: &str,
    account_changed_at: Option<i64>,
) -> Result<()> {
    let updated = db.execute(
        "UPDATE plugin_profile_members SET revision=?4
            WHERE plugin_id=?1 AND revision=?2 AND digest=?3",
        params![item.manifest.id, item.revision, item.digest, next],
    )?;
    if let Some(at) = account_changed_at.filter(|_| updated > 0) {
        db.execute(
            "UPDATE plugin_profile_sessions SET changed_at=MAX(changed_at,?2)
              WHERE profile_id IN (SELECT profile_id FROM plugin_profile_services
                  WHERE kind='memory' AND plugin_id=?1)",
            params![item.manifest.id, at],
        )?;
    }
    Ok(())
}

pub(super) fn session(db: &Connection, conversation: &str) -> Result<Session> {
    let row = db.query_row(
        "SELECT profile_id,selection,changed_at FROM plugin_profile_sessions WHERE conversation_id=?1",
        [conversation],
        |r| Ok(Session { id:r.get(0)?, selection:r.get(1)?, changed_at:r.get(2)? }),
    ).optional()?;
    Ok(row.unwrap_or_default())
}

pub(super) fn choose(db: &Connection, conversation: &str, id: Option<&str>) -> Result<()> {
    db.execute(
        "INSERT INTO plugin_profile_sessions(conversation_id,profile_id,selection,changed_at)
         VALUES (?1,?2,?3,?4)
         ON CONFLICT(conversation_id) DO UPDATE SET profile_id=excluded.profile_id,
           selection=excluded.selection,changed_at=excluded.changed_at",
        params![conversation, id, format!("profile:{}", new_id()), now()],
    )?;
    Ok(())
}

/// 编辑应用中的组合也更换每份会话凭据。恢复默认后仍保留下界，防止复盘跨库。
fn revoke(db: &Connection, id: &str, detach: bool, memory_changed: bool) -> Result<Vec<String>> {
    let mut stmt =
        db.prepare("SELECT selection FROM plugin_profile_sessions WHERE profile_id=?1")?;
    let old = stmt
        .query_map([id], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    db.execute(
        "UPDATE plugin_profile_sessions SET
           profile_id=CASE WHEN ?2 THEN NULL ELSE profile_id END,
           selection='profile:' || lower(hex(randomblob(16))),
           changed_at=CASE WHEN ?3 THEN ?4 ELSE changed_at END
         WHERE profile_id=?1",
        params![id, detach, memory_changed, now()],
    )?;
    db.execute(
        "DELETE FROM plugin_profile_services WHERE profile_id=?1",
        [id],
    )?;
    db.execute(
        "DELETE FROM plugin_profile_members WHERE profile_id=?1",
        [id],
    )?;
    Ok(old)
}

pub(super) fn remove(
    db: &Connection,
    id: &str,
    revision: &str,
    detach: bool,
) -> Result<Vec<String>> {
    if db.execute(
        "DELETE FROM plugin_profiles WHERE id=?1 AND revision=?2",
        params![id, revision],
    )? != 1
    {
        return Err(PluginError::Conflict);
    }
    let old = revoke(db, id, true, true)?;
    if !detach && !old.is_empty() {
        return Err(invalid("其他会话仍在使用此组合，请先确认恢复为跟随全局"));
    }
    Ok(old)
}

/// 只调整事件顺序不会更换成员、授权或服务。核对现有绑定后保留会话选择，
/// 让已经在处理请求的服务完成；旧的编辑器仍须凭组合修订重新读取。
fn reordered_only(current: &Profile, draft: &ProfileSave, members: &[Installed]) -> bool {
    if current.problem.is_some()
        || current.name != draft.name.trim()
        || current.model_id != draft.model_id
        || current.plugins.len() != members.len()
        || current.providers.len() != super::profile_kinds().count()
        || current.providers.iter().any(|choice| {
            draft
                .providers
                .iter()
                .find(|p| p.kind == choice.kind)
                .and_then(|p| p.plugin_id.as_ref())
                != choice.plugin_id.as_ref()
        })
    {
        return false;
    }
    let positions: std::collections::HashMap<_, _> = members
        .iter()
        .enumerate()
        .map(|(index, item)| (&item.manifest.id, index))
        .collect();
    let mut changed = false;
    for (index, old) in current.plugins.iter().enumerate() {
        let Some(&position) = positions.get(&old.id) else {
            return false;
        };
        let next = &members[position];
        if old.revision.as_ref() != Some(&next.revision) || old.digest != next.digest {
            return false;
        }
        changed |= index != position;
    }
    changed
}

pub(super) fn save(
    db: &Connection,
    draft: &ProfileSave,
    members: &[Installed],
) -> Result<(String, Vec<String>)> {
    let name = draft.name.trim();
    let revision = new_id();
    let (id, old) = match (&draft.id, &draft.revision) {
        (None, None) => {
            let id = new_id();
            db.execute(
                "INSERT INTO plugin_profiles(id,name,revision,model_id) VALUES (?1,?2,?3,?4)",
                params![id, name, revision, draft.model_id],
            )?;
            (id, Vec::new())
        }
        (Some(id), Some(previous)) => {
            let current = read(db, id)?;
            if current.revision != *previous {
                return Err(PluginError::Conflict);
            }
            // 编辑不能把未显示或不认识的服务静默改回内置。
            let mut overrides =
                db.prepare("SELECT kind FROM plugin_profile_overrides WHERE profile_id=?1")?;
            for key in overrides.query_map([id], |r| r.get::<_, String>(0))? {
                let key = key?;
                if !draft.providers.iter().any(|p| p.kind.as_str() == key) {
                    return Err(PluginError::Conflict);
                }
            }
            // 修改名称、模型或其他服务时不丢掉仍在等复盘的消息。换库、重新
            // 确认已失效的成员才另起下界，切换账号由 advance 处理。
            let memory = draft
                .providers
                .iter()
                .find(|p| p.kind == ProviderKind::Memory)
                .ok_or(PluginError::Conflict)?;
            let same_memory: bool = db.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM plugin_profile_services s
                    LEFT JOIN plugin_profile_members m
                      ON m.profile_id=s.profile_id AND m.plugin_id=s.plugin_id
                    WHERE s.profile_id=?1 AND s.kind='memory' AND s.plugin_id IS ?2
                      AND (s.plugin_id IS NULL OR m.revision IS NOT NULL))",
                params![id, memory.plugin_id],
                |row| row.get(0),
            )?;
            if db.execute(
                "UPDATE plugin_profiles SET name=?2,revision=?3,model_id=?4 WHERE id=?1 AND revision=?5",
                params![id,name,revision,draft.model_id,previous],
            )? != 1 {
                return Err(PluginError::Conflict);
            }
            if reordered_only(&current, draft, members) {
                let mut update = db.prepare(
                    "UPDATE plugin_profile_members SET position=?3 WHERE profile_id=?1 AND plugin_id=?2",
                )?;
                for (position, item) in members.iter().enumerate() {
                    if update.execute(params![id, item.manifest.id, position])? != 1 {
                        return Err(PluginError::Conflict);
                    }
                }
                return Ok((id.clone(), Vec::new()));
            }
            db.execute(
                "DELETE FROM plugin_profile_overrides WHERE profile_id=?1",
                [id],
            )?;
            (id.clone(), revoke(db, id, false, !same_memory)?)
        }
        _ => return Err(PluginError::Conflict),
    };
    for (position, item) in members.iter().enumerate() {
        db.execute(
            "INSERT INTO plugin_profile_members(profile_id,plugin_id,name,revision,digest,position)
                VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                id,
                item.manifest.id,
                item.manifest.name,
                item.revision,
                item.digest,
                position
            ],
        )?;
    }
    for provider in &draft.providers {
        if !provider.kind.in_profile() || (provider.kind.needs_27() && provider.plugin_id.is_none())
        {
            continue;
        }
        db.execute(
            if provider.kind.needs_27() {
                "INSERT INTO plugin_profile_overrides(profile_id,kind,plugin_id) VALUES (?1,?2,?3)"
            } else {
                "INSERT INTO plugin_profile_services(profile_id,kind,plugin_id) VALUES (?1,?2,?3)"
            },
            params![id, provider.kind.as_str(), provider.plugin_id],
        )?;
    }
    Ok((id, old))
}

pub(super) fn ids(db: &Connection) -> Result<Vec<String>> {
    let mut stmt = db.prepare("SELECT id FROM plugin_profiles ORDER BY name,id")?;
    let ids = stmt
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

pub(super) fn read(db: &Connection, id: &str) -> Result<Profile> {
    fn header(r: &Row<'_>) -> rusqlite::Result<Profile> {
        Ok(Profile {
            id: r.get(0)?,
            name: r.get(1)?,
            revision: r.get(2)?,
            model_id: r.get(3)?,
            in_use: r.get(4)?,
            plugins: vec![],
            providers: vec![],
            problem: None,
        })
    }
    let mut item = db
        .query_row(
            "SELECT id,name,revision,model_id,
           (SELECT COUNT(*) FROM plugin_profile_sessions WHERE profile_id=?1)
         FROM plugin_profiles WHERE id=?1",
            [id],
            header,
        )
        .optional()?
        .ok_or(PluginError::Conflict)?;
    let mut members = db.prepare(
        "SELECT plugin_id,name,revision,digest FROM plugin_profile_members
            WHERE profile_id=?1 ORDER BY position,plugin_id",
    )?;
    item.plugins = members
        .query_map([id], |row| {
            Ok(Member {
                id: row.get(0)?,
                name: row.get(1)?,
                revision: row.get(2)?,
                digest: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut services = db.prepare(
        "SELECT kind,plugin_id FROM plugin_profile_services WHERE profile_id=?1
         UNION ALL SELECT kind,plugin_id FROM plugin_profile_overrides WHERE profile_id=?1",
    )?;
    let mut rows = services.query([id])?;
    while let Some(row) = rows.next()? {
        let key: String = row.get(0)?;
        let Some(kind) = super::profile_kinds().find(|kind| kind.as_str() == key) else {
            item.problem = Some("此组合使用了新版服务，请升级应用".into());
            continue;
        };
        item.providers.push(ProviderChoice {
            kind,
            plugin_id: row.get(1)?,
        });
    }
    for kind in super::profile_kinds().filter(|kind| kind.needs_27()) {
        if !item.providers.iter().any(|p| p.kind == kind) {
            item.providers.push(ProviderChoice {
                kind,
                plugin_id: None,
            });
        }
    }
    item.providers.sort_by_key(|p| p.kind);
    Ok(item)
}

/// 先校验会话选择，再同时核对组合、成员、修订、摘要和启用状态，不信任前一次读。
pub(in crate::plugins) fn check(
    db: &Connection,
    selection: &str,
    kind: ProviderKind,
    target: Option<(&str, &str)>,
) -> Result<()> {
    let table = if kind.needs_27() {
        "plugin_profile_overrides"
    } else {
        "plugin_profile_services"
    };
    let valid:bool = db.query_row(
        &format!("SELECT EXISTS(
            SELECT 1 FROM plugin_profile_sessions s
            JOIN plugin_profiles f ON f.id=s.profile_id
            LEFT JOIN {table} b ON s.profile_id=b.profile_id AND b.kind=?2
            LEFT JOIN plugin_profile_members m ON b.profile_id=m.profile_id AND b.plugin_id=m.plugin_id
            LEFT JOIN plugins p ON p.id=m.plugin_id AND p.digest=m.digest AND p.revision=m.revision
            WHERE s.selection=?1 AND (?5 OR b.profile_id IS NOT NULL)
              AND ((?3 IS NULL AND b.plugin_id IS NULL) OR
                   (b.plugin_id=?3 AND p.enabled=1 AND p.revision=?4)))"),
        params![selection,kind.as_str(),target.map(|t|t.0),target.map(|t|t.1),kind.needs_27()],|r| r.get(0),
    )?;
    valid.then_some(()).ok_or(PluginError::Conflict)
}
