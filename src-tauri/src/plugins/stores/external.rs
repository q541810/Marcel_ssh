//! 桌面 stdio MCP 和 GUI 可能在不同进程。与记忆库一致，文件变化仅用于唤醒，
//! 始终用同一个插件库连接的 data_version 确认提交。本进程自己的写入不会重复通知。
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use rusqlite::Connection;
use tokio::sync::{mpsc, oneshot};

use super::{blocking, registry::Registry, Result};

fn listen(db: &Connection, sender: mpsc::Sender<()>) -> Option<RecommendedWatcher> {
    let path = Path::new(db.path()?);
    let name = path.file_name()?.to_str()?;
    let files = [
        name.to_owned(),
        format!("{name}-wal"),
        format!("{name}-journal"),
    ];
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let Ok(event) = event else { return };
        if !matches!(event.kind, EventKind::Access(_))
            && event.paths.iter().any(|p| {
                p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| files.iter().any(|f| f == n))
            })
        {
            // 一笔事务可产生多条通知。只保留一个待检查标记。
            let _ = sender.try_send(());
        }
    })
    .ok()?;
    watcher
        .watch(path.parent()?, RecursiveMode::NonRecursive)
        .ok()?;
    Some(watcher)
}

fn version(db: &Connection) -> Result<i64> {
    Ok(db.query_row("PRAGMA main.data_version", [], |row| row.get(0))?)
}

fn refresh(registry: &Registry, known: Option<i64>) -> Result<i64> {
    registry.with_db(|db| {
        let current = version(db)?;
        if Some(current) != known {
            registry.automations.changed();
            registry.stores.changed();
        }
        Ok(current)
    })
}

/// 首次读取有界面订阅的状态时才启动，头部快照和首次读值位于同一读事务。
/// 仅由 Registry 持有停止通道，退出时不保活数据库和目录监听。
pub(super) fn observe(registry: &Arc<Registry>, db: &Connection) {
    if registry.stores.events.receiver_count() == 0 {
        return;
    }
    registry.stores.monitor.get_or_init(|| {
        let (tx, mut rx) = mpsc::channel(1);
        let watcher = listen(db, tx);
        let mut known = version(db).ok();
        let registry = Arc::downgrade(registry);
        let (stop, mut stopped) = oneshot::channel();
        tokio::spawn(async move {
            let _watcher = watcher;
            // 个别文件系统不支持目录监听，或会合并、丢失事件。
            let mut fallback = tokio::time::interval(Duration::from_secs(30));
            fallback.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            fallback.tick().await;
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    Some(()) = rx.recv() => {
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        let _ = rx.try_recv();
                    }
                    _ = fallback.tick() => {}
                }
                let Some(live) = registry.upgrade() else {
                    break;
                };
                if let Ok(current) = blocking(move || refresh(&live, known)).await {
                    known = Some(current);
                }
            }
        });
        stop
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::PluginManager;

    #[test]
    fn only_committed_external_writes_invalidate_a_desktop_view() {
        let dir = tempfile::tempdir().unwrap();
        let gui = PluginManager::new(dir.path());
        let mcp = PluginManager::new(dir.path());
        let mut notifications = gui.subscribe_stores();
        let update = |db: &Connection| -> Result<()> {
            db.execute(
                "INSERT INTO plugin_state(plugin_id,digest) VALUES('local','test')
                 ON CONFLICT(plugin_id,digest) DO UPDATE SET kv_revision=kv_revision+1",
                [],
            )?;
            Ok(())
        };
        mcp.registry.with_db(|_| Ok(())).unwrap();
        let initial = gui.registry.with_db(|db| version(db)).unwrap();
        gui.registry.with_db(|db| update(db)).unwrap();
        mcp.registry
            .with_db(|db| {
                let tx = db.transaction()?;
                update(&tx)?;
                tx.rollback()?;
                Ok(())
            })
            .unwrap();
        assert_eq!(refresh(&gui.registry, Some(initial)).unwrap(), initial);
        assert!(!notifications.has_changed().unwrap());
        mcp.registry.with_db(|db| update(db)).unwrap();
        let next = refresh(&gui.registry, Some(initial)).unwrap();
        assert_ne!(initial, next);
        assert!(notifications.has_changed().unwrap());
        notifications.borrow_and_update();
        assert_eq!(refresh(&gui.registry, Some(next)).unwrap(), next);
        assert!(!notifications.has_changed().unwrap());
    }
}
