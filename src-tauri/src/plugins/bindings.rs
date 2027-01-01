//! 服务选择只属于本机。安装或授权不会替用户选择插件，失效时保留原选择，
//! 直到用户明确重选或切回内置，防止意外读写另一套数据。
use std::future::Future;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use uuid::Uuid;

use super::execution::{Target, Ticket};
use super::manager::blocking;
use super::registry;
use super::{ExtensionTarget, Installed, PluginError, PluginManager, ProviderKind, Result};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderBinding {
    pub kind: ProviderKind,
    /// 每次明确选择都更换，切回内置也不能复用最初的空令牌。
    pub selection: String,
    /// 仅 None 允许走内置。已选插件失效时仍保留 id 和当时的名称。
    pub plugin_id: Option<String>,
    pub name: Option<String>,
    pub revision: Option<String>,
    pub changed_at: i64,
}

impl ProviderBinding {
    pub fn target(&self) -> Result<ExtensionTarget> {
        let id = self
            .plugin_id
            .as_ref()
            .ok_or_else(|| PluginError::Denied("尚未为此服务选择插件".into()))?;
        let revision = self.revision.as_ref().ok_or_else(|| {
            PluginError::Denied("已选的服务插件不可用，请在本机插件设置中重新选择".into())
        })?;
        Ok(ExtensionTarget {
            id: id.clone(),
            revision: revision.clone(),
            selection: Some(self.selection.clone()),
        })
    }
}

// 在旧客户端里撤销、覆盖安装、卸载也必须永久断开绑定。不能只在读取时比较
// id 或摘要，否则重新导入同一份包后，原本失效的服务又会接收到用户数据。
pub(super) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS plugin_provider_bindings(
            kind TEXT PRIMARY KEY NOT NULL,
            selection TEXT NOT NULL CHECK(selection <> ''),
            plugin_id TEXT,
            name TEXT,
            revision TEXT,
            digest TEXT,
            changed_at INTEGER NOT NULL,
            CHECK((plugin_id IS NULL AND name IS NULL AND revision IS NULL AND digest IS NULL)
               OR (plugin_id IS NOT NULL AND name IS NOT NULL AND digest IS NOT NULL))
         );
         CREATE TRIGGER IF NOT EXISTS plugin_provider_on_revision
            AFTER UPDATE OF revision ON plugins WHEN OLD.revision<>NEW.revision
            BEGIN UPDATE plugin_provider_bindings SET revision=NULL
                WHERE plugin_id=OLD.id AND revision<>NEW.revision; END;
         CREATE TRIGGER IF NOT EXISTS plugin_provider_on_package
            AFTER UPDATE OF id,enabled,grants,digest,manifest,archive ON plugins
            BEGIN UPDATE plugin_provider_bindings SET revision=NULL WHERE plugin_id=OLD.id; END;
         CREATE TRIGGER IF NOT EXISTS plugin_provider_on_delete
            AFTER DELETE ON plugins
            BEGIN UPDATE plugin_provider_bindings SET revision=NULL WHERE plugin_id=OLD.id; END;
         CREATE TRIGGER IF NOT EXISTS plugin_provider_on_insert
            AFTER INSERT ON plugins
            BEGIN UPDATE plugin_provider_bindings SET revision=NULL WHERE plugin_id=NEW.id; END;",
    )?;
    Ok(())
}

/// 仅设置和账号操作在更新插件修订前迁移，已断开的绑定不参与迁移。
pub(super) fn advance(
    db: &Connection,
    item: &Installed,
    next: &str,
    account_changed_at: Option<i64>,
) -> Result<()> {
    db.execute(
        "UPDATE plugin_provider_bindings SET revision=?4,
            changed_at=CASE WHEN kind='memory' AND ?5 IS NOT NULL THEN MAX(changed_at,?5) ELSE changed_at END
         WHERE plugin_id=?1 AND revision=?2 AND digest=?3",
        params![item.manifest.id, item.revision, item.digest, next, account_changed_at],
    )?;
    Ok(())
}

impl Installed {
    /// 工具发现和实际绑定从同一份本机状态判断可用性。
    pub(crate) fn services_available(&self) -> bool {
        self.enabled && self.problem.is_none() && !self.needs_regrant && self.services.is_some()
    }

    pub(crate) fn provider_authorized(&self, kind: ProviderKind) -> bool {
        self.services_available()
            && self.manifest.services.as_ref().is_some_and(|services| {
                services.providers.iter().any(|provider| {
                    provider.kind == kind && self.grants.contains(&provider.permission())
                })
            })
    }
}

pub(super) fn binding(
    db: &Connection,
    kind: ProviderKind,
    snapshot: Option<&[Installed]>,
) -> Result<ProviderBinding> {
    let row = db
        .query_row(
            "SELECT selection,plugin_id,name,revision,changed_at,digest
             FROM plugin_provider_bindings WHERE kind=?1",
            [kind.as_str()],
            |row| {
                Ok((
                    ProviderBinding {
                        kind,
                        selection: row.get(0)?,
                        plugin_id: row.get(1)?,
                        name: row.get(2)?,
                        revision: row.get(3)?,
                        changed_at: row.get(4)?,
                    },
                    row.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((mut binding, digest)) = row else {
        return Ok(ProviderBinding {
            kind,
            selection: String::new(),
            plugin_id: None,
            name: None,
            revision: None,
            changed_at: 0,
        });
    };
    if let (Some(id), Some(revision)) = (&binding.plugin_id, &binding.revision) {
        let matches = |item: &Installed| {
            item.manifest.id == *id
                && item.revision == *revision
                && digest.as_ref() == Some(&item.digest)
                && item.provider_authorized(kind)
        };
        // 快照复用同一读事务中的插件状态，单项查询只加载目标插件。
        let valid = match snapshot {
            Some(items) => items.iter().any(matches),
            None => registry::current(db, id)?.as_ref().is_some_and(matches),
        };
        if !valid {
            binding.revision = None;
        }
    }
    Ok(binding)
}

pub(super) fn all(db: &Connection, snapshot: Option<&[Installed]>) -> Result<Vec<ProviderBinding>> {
    // 设置页可能为多项服务选择同一插件，只解析一次清单、设置和账号。
    let mut loaded = Vec::new();
    let items = if let Some(items) = snapshot {
        items
    } else {
        let mut stmt = db.prepare(
            "SELECT DISTINCT plugin_id FROM plugin_provider_bindings
             WHERE plugin_id IS NOT NULL AND revision IS NOT NULL",
        )?;
        for id in stmt.query_map([], |row| row.get::<_, String>(0))? {
            if let Some(item) = registry::current(db, &id?)? {
                loaded.push(item);
            }
        }
        &loaded
    };
    ProviderKind::ALL
        .into_iter()
        .map(|kind| binding(db, kind, Some(items)))
        .collect()
}

// 内置请求和切回内置只关心用户的选择，不依赖已选插件的包和设置是否仍可读。
pub(super) fn choice(db: &Connection, kind: ProviderKind) -> Result<(String, bool)> {
    let row = db
        .query_row(
            "SELECT selection,plugin_id IS NULL FROM plugin_provider_bindings WHERE kind=?1",
            [kind.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(row.unwrap_or_else(|| (String::new(), true)))
}

fn check_builtin(db: &Connection, binding: &ProviderBinding) -> Result<()> {
    if super::profiles::scoped(&binding.selection) {
        if binding.plugin_id.is_some() {
            return Err(PluginError::Conflict);
        }
        return super::profiles::check(db, &binding.selection, binding.kind, None);
    }
    let (selection, builtin) = choice(db, binding.kind)?;
    if !builtin || binding.plugin_id.is_some() || selection != binding.selection {
        return Err(PluginError::Conflict);
    }
    Ok(())
}

fn write_choice(db: &Connection, kind: ProviderKind, item: Option<&Installed>) -> Result<()> {
    db.execute(
        "INSERT INTO plugin_provider_bindings
            (kind,selection,plugin_id,name,revision,digest,changed_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7)
         ON CONFLICT(kind) DO UPDATE SET
            selection=excluded.selection, plugin_id=excluded.plugin_id,
            name=excluded.name, revision=excluded.revision,
            digest=excluded.digest, changed_at=excluded.changed_at",
        params![
            kind.as_str(),
            Uuid::new_v4().to_string(),
            item.map(|i| &i.manifest.id),
            item.map(|i| &i.manifest.name),
            item.map(|i| &i.revision),
            item.map(|i| &i.digest),
            chrono::Utc::now().timestamp_millis(),
        ],
    )?;
    Ok(())
}

// 冒号不属于合法插件标识。不同服务可以选用同一插件，切换时只取消该服务。
pub(super) fn scope(kind: ProviderKind) -> String {
    format!("provider:{}", kind.as_str())
}

impl PluginManager {
    /// 业务请求只读取自身的服务，避免反复加载其他插件设置。
    pub async fn provider_binding(&self, kind: ProviderKind) -> Result<ProviderBinding> {
        let registry = self.registry.clone();
        blocking(move || {
            registry.with_db(|db| {
                let tx = db.transaction()?;
                let row = binding(&tx, kind, None)?;
                tx.commit()?;
                Ok(row)
            })
        })
        .await
    }

    pub async fn provider_bindings(&self) -> Result<Vec<ProviderBinding>> {
        let registry = self.registry.clone();
        blocking(move || {
            registry.with_db(|db| {
                let tx = db.transaction()?;
                let rows = all(&tx, None)?;
                tx.commit()?;
                Ok(rows)
            })
        })
        .await
    }

    pub async fn select_provider(
        &self,
        kind: ProviderKind,
        selection: String,
        target: Option<ExtensionTarget>,
    ) -> Result<Vec<ProviderBinding>> {
        let mut ticket = self.execution.start(Uuid::new_v4().to_string(), None)?;
        let registry = self.registry.clone();
        blocking(move || {
            registry.with_db(|db| {
                ticket.check()?;
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                if choice(&tx, kind)?.0 != selection {
                    return Err(PluginError::Conflict);
                }
                let item = match target {
                    Some(target) => {
                        let item = registry::active_services(&tx, &target.id, &target.revision)?;
                        if !item.provider_authorized(kind) {
                            return Err(PluginError::Denied(
                                "此插件未提供该服务或尚未获得授权".into(),
                            ));
                        }
                        if item
                            .manifest
                            .services
                            .as_ref()
                            .is_some_and(|s| s.has_contracts())
                        {
                            super::exchange::snapshot(&tx, None)?
                                .check_required(&item.manifest.id, &item.revision)?;
                        }
                        Some(item)
                    }
                    None => None,
                };
                write_choice(&tx, kind, item.as_ref())?;
                let rows = all(&tx, None)?;
                ticket.before_commit()?;
                tx.commit()?;
                ticket.invalidate(&scope(kind), &selection);
                Ok(rows)
            })
        })
        .await
    }

    /// 只恢复确认时仍相同的本机默认设置。不要中止未变的内置请求或会话组合。
    pub async fn reset_providers(
        &self,
        expected: Vec<(ProviderKind, String)>,
    ) -> Result<Vec<ProviderBinding>> {
        let mut ticket = self.execution.start(Uuid::new_v4().to_string(), None)?;
        let registry = self.registry.clone();
        blocking(move || {
            registry.with_db(|db| {
                ticket.check()?;
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                if expected.len() != ProviderKind::ALL.len() {
                    return Err(PluginError::Conflict);
                }
                let mut changed = Vec::new();
                for kind in ProviderKind::ALL {
                    let (token, builtin) = choice(&tx, kind)?;
                    if !expected.iter().any(|(k, s)| *k == kind && *s == token) {
                        return Err(PluginError::Conflict);
                    }
                    if !builtin {
                        write_choice(&tx, kind, None)?;
                        changed.push((kind, token));
                    }
                }
                let rows = all(&tx, None)?;
                ticket.before_commit()?;
                tx.commit()?;
                for (kind, token) in changed {
                    ticket.invalidate(&scope(kind), &token);
                }
                Ok(rows)
            })
        })
        .await
    }

    fn selection_ticket(&self, kind: ProviderKind, selection: &str) -> Result<Ticket> {
        let ticket = self.execution.start(
            Uuid::new_v4().to_string(),
            Some(Target {
                id: scope(kind),
                revision: selection.to_owned(),
            }),
        )?;
        super::profiles::observe(&ticket, kind, selection)?;
        Ok(ticket)
    }

    /// 切换服务立即中断本机正在进行的内置请求。跨进程变化在交付结果前复核，
    /// 不在网络请求或模型生成期间持有数据库锁。
    pub async fn while_builtin<T>(
        &self,
        binding: &ProviderBinding,
        task: impl Future<Output = T>,
    ) -> Result<T> {
        let mut ticket = self.selection_ticket(binding.kind, &binding.selection)?;
        let verify = || {
            let registry = self.registry.clone();
            let binding = binding.clone();
            blocking(move || registry.with_db(|db| check_builtin(db, &binding)))
        };
        ticket.wait(verify()).await?;
        let result = ticket.wait(async move { Ok(task.await) }).await?;
        ticket.wait(verify()).await?;
        ticket.before_commit()?;
        Ok(result)
    }

    /// 固定这次服务选择和安装修订，供复盘等需要在多次调用之间等待模型的宿主流程使用。
    /// 不占用 WASM 实例，不持有插件串行锁。选择和修订有各自的取消票据。
    pub(crate) async fn while_provider<T>(
        &self,
        binding: &ProviderBinding,
        permission: Option<&'static str>,
        task: impl Future<Output = T>,
    ) -> Result<T> {
        let target = binding.target()?;
        let mut selection = self.provider_guard(binding.kind, &target).await?;
        let (mut revision, item) = selection.wait(self.extension_item(&target)).await?;
        if !item.provider_authorized(binding.kind) {
            return Err(PluginError::Conflict);
        }
        if let Some(permission) = permission {
            if !item.grants.iter().any(|grant| grant == permission) {
                return Err(PluginError::Denied(format!(
                    "当前服务未获 {permission} 权限，请在本机插件中检查授权"
                )));
            }
        }
        drop(item);
        let value = revision
            .wait(selection.wait(async move { Ok(task.await) }))
            .await?;
        // 另一进程也可能通过共享的本机库改动服务选择、授权或账号。
        self.verify_extension_target(&target, super::ExtensionCall::Provider(binding.kind))
            .await?;
        revision.before_commit()?;
        selection.before_commit()?;
        Ok(value)
    }

    /// 仅供内置服务短时间同步落盘。与切换在同一写锁下串行，不能在闭包中
    /// 再调用插件管理器、等待网络或触发需要重入的通知。
    pub fn commit_builtin<T>(
        &self,
        binding: &ProviderBinding,
        commit: impl FnOnce() -> T,
    ) -> Result<T> {
        let mut ticket = self.selection_ticket(binding.kind, &binding.selection)?;
        self.registry.with_db(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            check_builtin(&tx, binding)?;
            ticket.before_commit()?;
            let result = commit();
            tx.commit()?;
            Ok(result)
        })
    }

    /// 插件结果落入其他本机库前，在同一写锁下复核服务、会话组合、修订和授权。
    /// 与 commit_builtin 一样，闭包只做短同步写入，不得调用插件或等待网络。
    pub(crate) fn commit_provider<T>(
        &self,
        binding: &ProviderBinding,
        commit: impl FnOnce() -> T,
    ) -> Result<T> {
        let target = binding.target()?;
        let mut ticket = self.selection_ticket(binding.kind, &binding.selection)?;
        self.registry.with_db(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let item = registry::active_services(&tx, &target.id, &target.revision)?;
            if !item.provider_authorized(binding.kind) {
                return Err(PluginError::Conflict);
            }
            super::extensions::Authority {
                registry: self.registry.clone(),
                target,
                kind: Some(binding.kind),
                chain: None,
                memory: None,
                job_attempt: None,
            }
            .check(&tx)?;
            ticket.before_commit()?;
            let result = commit();
            tx.commit()?;
            Ok(result)
        })
    }

    /// 先登记再检查，避免读完选择到登记之间漏掉切换。调用方同时持有插件修订的
    /// 凭据，账号变更、撤销等仍由原有插件生命周期中止。
    pub(super) async fn provider_guard(
        &self,
        kind: ProviderKind,
        target: &ExtensionTarget,
    ) -> Result<Ticket> {
        let selection = target.selection.as_ref().ok_or(PluginError::Conflict)?;
        let ticket = self.selection_ticket(kind, selection)?;
        if super::profiles::scoped(selection) {
            let registry = self.registry.clone();
            let target = target.clone();
            let selection = selection.clone();
            ticket
                .wait(blocking(move || {
                    registry.with_db(|db| {
                        super::profiles::check(
                            db,
                            &selection,
                            kind,
                            Some((&target.id, &target.revision)),
                        )
                    })
                }))
                .await?;
            ticket.check()?;
            return Ok(ticket);
        }
        let active = ticket.wait(self.provider_binding(kind)).await?;
        if active.selection != *selection
            || active.plugin_id.as_ref() != Some(&target.id)
            || active.revision.as_ref() != Some(&target.revision)
        {
            return Err(PluginError::Conflict);
        }
        ticket.check()?;
        Ok(ticket)
    }
}

#[cfg(test)]
mod tests;
