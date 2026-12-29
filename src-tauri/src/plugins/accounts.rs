//! 本机插件账号。仅保存用户填写的别名、选择状态和系统密钥链的随机槽号。
//! 登录、切换、删除随插件修订提交；刷新令牌不会切换账号，也不取消同行请求。
mod refresh;
mod slots;

use std::collections::HashMap;
use std::sync::Weak;

use parking_lot::Mutex;
use rusqlite::{params, Connection};
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::execution::Ticket;
use super::oauth::Tokens;
use super::package::{self, AccountSpec, ACCOUNT_USE};
use super::registry::Registry;
use super::{AccountInfo, Installed, PluginError, Result};

#[derive(Default)]
pub(super) struct Refreshes(Mutex<HashMap<String, Weak<AsyncMutex<()>>>>);

pub(super) enum AccountEdit {
    AddKey {
        label: String,
        key: Zeroizing<String>,
    },
    Login {
        label: String,
        tokens: Tokens,
    },
    Select {
        account_id: String,
    },
    Remove {
        account_id: String,
    },
}

// 账号行只随受信任的本机设置修改前移。即使旧版客户端停用、换包或卸载插件，
// 触发器也会撤销旧修订，避免升级回新版后把以前的凭据给同名包使用。
pub(super) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS plugin_accounts(
            plugin_id TEXT NOT NULL,
            revision TEXT NOT NULL,
            account_id TEXT PRIMARY KEY NOT NULL,
            label TEXT NOT NULL,
            active INTEGER NOT NULL CHECK(active IN (0,1)),
            access_slot TEXT,
            refresh_slot TEXT,
            expires_at INTEGER,
            UNIQUE(plugin_id,label)
         );
         CREATE UNIQUE INDEX IF NOT EXISTS plugin_active_account
            ON plugin_accounts(plugin_id) WHERE active=1;
         CREATE TABLE IF NOT EXISTS plugin_account_slots(
            slot TEXT NOT NULL,
            part INTEGER NOT NULL,
            parts INTEGER NOT NULL,
            plugin_id TEXT NOT NULL,
            account_id TEXT NOT NULL,
            refresh INTEGER NOT NULL,
            PRIMARY KEY(slot,part)
         );
         CREATE TABLE IF NOT EXISTS plugin_account_refresh(
            account_id TEXT PRIMARY KEY NOT NULL,
            owner TEXT NOT NULL,
            expires_at INTEGER NOT NULL
         );
         CREATE TRIGGER IF NOT EXISTS plugin_refresh_on_delete
            AFTER DELETE ON plugin_accounts
            BEGIN DELETE FROM plugin_account_refresh WHERE account_id=OLD.account_id; END;
         CREATE TRIGGER IF NOT EXISTS plugin_accounts_on_revision
            AFTER UPDATE OF revision ON plugins WHEN OLD.revision<>NEW.revision
            BEGIN DELETE FROM plugin_accounts WHERE plugin_id=OLD.id AND revision<>NEW.revision; END;
         CREATE TRIGGER IF NOT EXISTS plugin_accounts_on_delete
            AFTER DELETE ON plugins
            BEGIN DELETE FROM plugin_accounts WHERE plugin_id=OLD.id; END;",
    )?;
    Ok(())
}

pub(super) fn advance(db: &Connection, id: &str, old: &str, next: &str) -> Result<()> {
    db.execute(
        "UPDATE plugin_accounts SET revision=?3 WHERE plugin_id=?1 AND revision=?2",
        params![id, old, next],
    )?;
    Ok(())
}

pub(super) fn revoke(db: &Connection, id: &str) -> Result<()> {
    db.execute("DELETE FROM plugin_accounts WHERE plugin_id=?1", [id])?;
    Ok(())
}

pub(super) fn summary(db: &Connection, id: &str) -> Result<(Vec<AccountInfo>, Option<String>)> {
    let mut statement = db.prepare(
        "SELECT a.account_id,a.label,a.active,
                a.access_slot IS NULL OR (a.refresh_slot IS NULL AND a.expires_at IS NOT NULL
                                             AND a.expires_at<=unixepoch())
         FROM plugin_accounts a JOIN plugins p ON p.id=a.plugin_id AND p.revision=a.revision
         WHERE a.plugin_id=?1 ORDER BY a.rowid",
    )?;
    let mut rows = statement.query([id])?;
    let mut accounts = Vec::new();
    let mut selected = None;
    let invalid = || PluginError::Invalid("本机账号记录损坏，请重新授权".into());
    while let Some(row) = rows.next()? {
        let account = AccountInfo {
            id: row.get(0).map_err(|_| invalid())?,
            label: row.get(1).map_err(|_| invalid())?,
            needs_login: row.get(3).map_err(|_| invalid())?,
        };
        if !package::label(&account.label) || Uuid::parse_str(&account.id).is_err() {
            return Err(invalid());
        }
        if row.get::<_, bool>(2).map_err(|_| invalid())? {
            selected = Some(account.id.clone());
        }
        accounts.push(account);
    }
    Ok((accounts, selected))
}

fn account_spec(item: &Installed) -> Result<&AccountSpec> {
    item.manifest
        .services
        .as_ref()
        .and_then(|s| s.accounts.as_ref())
        .filter(|_| {
            item.enabled && item.problem.is_none() && item.grants.iter().any(|g| g == ACCOUNT_USE)
        })
        .ok_or_else(|| PluginError::Denied("插件未启用或未获账号授权".into()))
}

fn accounts(item: &Installed) -> Result<&[AccountInfo]> {
    account_spec(item)?;
    item.services
        .as_ref()
        .map(|state| state.accounts.as_slice())
        .ok_or(PluginError::Conflict)
}

pub(super) fn validate_label(item: &Installed, label: &str) -> Result<()> {
    if !package::label(label) {
        return Err(PluginError::Invalid("请填写可见的单行账号别名".into()));
    }
    if accounts(item)?
        .iter()
        .any(|a| a.label == label.trim() && !a.needs_login)
    {
        return Err(PluginError::Invalid("账号别名已存在，请换一个别名".into()));
    }
    Ok(())
}

fn login_required() -> PluginError {
    PluginError::Denied("账号凭据已失效，请在本机插件管理页重新登录或设置密钥".into())
}

fn select_account(db: &Connection, id: &str, account_id: &str) -> Result<()> {
    db.execute(
        "UPDATE plugin_accounts SET active=0 WHERE plugin_id=?1 AND active=1",
        [id],
    )?;
    let count = db.execute(
        "UPDATE plugin_accounts SET active=1 WHERE plugin_id=?1 AND account_id=?2",
        params![id, account_id],
    )?;
    if count != 1 {
        return Err(PluginError::Conflict);
    }
    Ok(())
}

impl Registry {
    pub(super) fn edit_account(
        &self,
        id: &str,
        revision: &str,
        ticket: Ticket,
        edit: AccountEdit,
    ) -> Result<Installed> {
        self.with_credential_write(|| {
            ticket.check()?;
            // 删除当前账号后留空，不能未经选择就向下一个账号发请求或扣费。
            let (label, tokens, oauth) = match edit {
                AccountEdit::Remove { account_id } => {
                    return self.mutate_services(id, revision, ticket, |db, item| {
                        account_spec(item)?;
                        let count = db.execute(
                            "DELETE FROM plugin_accounts WHERE plugin_id=?1 AND account_id=?2",
                            params![id, account_id],
                        )?;
                        if count != 1 {
                            return Err(PluginError::Conflict);
                        }
                        Ok(())
                    });
                }
                AccountEdit::Select { account_id } => {
                    return self.mutate_services(id, revision, ticket, |db, item| {
                        let account = accounts(item)?
                            .iter()
                            .find(|a| a.id == account_id)
                            .ok_or(PluginError::Conflict)?;
                        if account.needs_login {
                            return Err(login_required());
                        }
                        select_account(db, id, &account_id)
                    });
                }
                AccountEdit::AddKey { label, key } => (
                    label,
                    Tokens {
                        access: key,
                        refresh: None,
                        expires_at: None,
                    },
                    false,
                ),
                AccountEdit::Login { label, tokens } => (label, tokens, true),
            };
            let current = self
                .current(id)?
                .filter(|p| p.revision == revision)
                .ok_or(PluginError::Conflict)?;
            validate_label(&current, &label)?;
            if account_spec(&current)?.oauth.is_some() != oauth {
                return Err(PluginError::Denied("请使用插件声明的登录方式".into()));
            }
            let verified = self.package(id, revision, false)?.manifest;
            if verified != current.manifest {
                return Err(PluginError::Conflict);
            }
            ticket.check()?;
            let account_id = Uuid::new_v4().to_string();
            let (access, refresh) = self.stage_tokens(id, &account_id, &tokens)?;
            self.mutate_services(id, revision, ticket, |db, item| {
                if item.manifest != verified {
                    return Err(PluginError::Conflict);
                }
                validate_label(item, &label)?;
                // 仅同名失效账号会通过上面检查。移除旧行同时清除该账号的插件数据。
                db.execute(
                    "DELETE FROM plugin_accounts WHERE plugin_id=?1 AND label=?2",
                    params![id, label.trim()],
                )?;
                db.execute(
                    "INSERT INTO plugin_accounts(plugin_id,revision,account_id,label,active,
                                     access_slot,refresh_slot,expires_at)
                     VALUES (?1,?2,?3,?4,0,?5,?6,?7)",
                    params![
                        id,
                        revision,
                        account_id,
                        label.trim(),
                        access,
                        refresh,
                        tokens.expires_at
                    ],
                )?;
                select_account(db, id, &account_id)
            })
        })
    }
}

#[cfg(test)]
mod tests;
