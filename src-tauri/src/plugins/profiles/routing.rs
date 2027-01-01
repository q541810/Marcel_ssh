//! 跟随全局的会话也要跟踪两处变化。仅用全局令牌无法中止已切到组合的会话，
//! 仅用会话令牌则会忽略全局服务切换。两段版本都不允许切回后复用。
use std::collections::HashSet;

use rusqlite::Connection;

use super::{profile_kinds, storage, Session};
use crate::plugins::{
    bindings,
    execution::{Target, Ticket},
    Installed, PluginError, ProviderBinding, ProviderKind, Result,
};

fn follow(conversation: &str, session: &Session, global: &str) -> String {
    let local = session
        .selection
        .strip_prefix("profile:")
        .unwrap_or_default();
    format!("follow:{global}:{local}:{conversation}")
}

fn parts(value: &str) -> Option<(&str, &str, &str)> {
    let (global, rest) = value.strip_prefix("follow:")?.split_once(':')?;
    let (local, conversation) = rest.split_once(':')?;
    Some((global, local, conversation))
}

/// 同时编辑一组对话或删除整台服务器时，只扫一遍在途操作。跟随全局的对话
/// 可能从未写过选择行，直接按票据中的对话标识核对，无须逐个查询全局服务。
pub(super) fn cancel(ticket: &Ticket, old: Vec<String>, deleted: &[String]) {
    if old.is_empty() && deleted.is_empty() {
        return;
    }
    let selections: HashSet<_> = old.into_iter().collect();
    let deleted: HashSet<_> = deleted.iter().map(String::as_str).collect();
    let providers: Vec<_> = profile_kinds().map(bindings::scope).collect();
    ticket.invalidate_matching(|target| {
        providers.contains(&target.id)
            && (selections.contains(&target.revision)
                || parts(&target.revision).is_some_and(|(_, _, id)| deleted.contains(id)))
    });
}

pub(in crate::plugins) fn observe(
    ticket: &Ticket,
    kind: ProviderKind,
    selection: &str,
) -> Result<()> {
    if let Some((global, _, _)) = parts(selection) {
        ticket.watch_list()?.lock().insert(Target {
            id: bindings::scope(kind),
            revision: global.to_owned(),
        });
    }
    Ok(())
}

pub(super) fn revoked(
    db: &Connection,
    conversation: &str,
    previous: &Session,
) -> Result<Vec<String>> {
    if previous.id.is_some() {
        return Ok(vec![previous.selection.clone()]);
    }
    profile_kinds()
        .map(|kind| {
            Ok(follow(
                conversation,
                previous,
                &bindings::choice(db, kind)?.0,
            ))
        })
        .collect()
}

pub(super) fn track(conversation: &str, session: &Session, binding: &mut ProviderBinding) {
    binding.selection = follow(conversation, session, &binding.selection);
    binding.changed_at = binding.changed_at.max(session.changed_at);
}

pub(in crate::plugins) fn global_bindings(
    db: &Connection,
    conversation: Option<&str>,
    items: &[Installed],
) -> Result<Vec<ProviderBinding>> {
    let Some(id) = conversation else {
        return bindings::all(db, Some(items));
    };
    let session = storage::session(db, id)?;
    if session.id.is_some() {
        return Err(PluginError::Conflict);
    }
    profile_kinds()
        .map(|kind| {
            let mut binding = bindings::binding(db, kind, Some(items))?;
            track(id, &session, &mut binding);
            Ok(binding)
        })
        .collect()
}

pub(in crate::plugins) fn scoped(selection: &str) -> bool {
    selection.starts_with("profile:") || selection.starts_with("follow:")
}

pub(in crate::plugins) fn check(
    db: &Connection,
    selection: &str,
    kind: ProviderKind,
    target: Option<(&str, &str)>,
) -> Result<()> {
    if !kind.in_profile() {
        return Err(PluginError::Conflict);
    }
    if selection.starts_with("profile:") {
        return storage::check(db, selection, kind, target);
    }
    let (global, local, conversation) = parts(selection).ok_or(PluginError::Conflict)?;
    // 同一条 SQL 里排除并发进程在核对会话之后、核对服务之前切换选择的窗口。
    let valid: bool = db.query_row(
        "SELECT EXISTS(SELECT 1
          FROM (SELECT ?1 AS id) c
          LEFT JOIN plugin_profile_sessions s ON s.conversation_id=c.id
          LEFT JOIN plugin_provider_bindings b ON b.kind=?3
          LEFT JOIN plugins p ON b.plugin_id=p.id AND b.revision=p.revision AND b.digest=p.digest
          WHERE s.profile_id IS NULL AND COALESCE(s.selection,'')=?2
            AND COALESCE(b.selection,'')=?4
            AND ((?5 IS NULL AND b.plugin_id IS NULL)
                OR (b.plugin_id=?5 AND p.revision=?6 AND p.enabled=1)))",
        rusqlite::params![
            conversation,
            if local.is_empty() {
                String::new()
            } else {
                format!("profile:{local}")
            },
            kind.as_str(),
            global,
            target.map(|t| t.0),
            target.map(|t| t.1),
        ],
        |r| r.get(0),
    )?;
    valid.then_some(()).ok_or(PluginError::Conflict)
}
