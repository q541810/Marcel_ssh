//! 每次写入先登记随机槽，写完全部分片后才在同一事务撤回旧槽、发布新槽。
//! 未发布和已撤回的槽一律不可读；持凭据锁的回收者可安全重试整个槽。
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use uuid::Uuid;
use zeroize::Zeroizing;

#[cfg(not(test))]
use crate::config::keychain as vault;
use crate::config::keychain::SecretSlot;
#[cfg(test)]
use crate::plugins::credentials::vault;

use super::{active, too_large, Access, PluginError, Registry, Result, MAX_BUFFER_BYTES};

pub(in crate::plugins) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS plugin_local_credential_slots(
            slot TEXT PRIMARY KEY NOT NULL,
            parts INTEGER NOT NULL CHECK(parts>0),
            plugin_id TEXT NOT NULL,
            digest TEXT NOT NULL,
            account_id TEXT NOT NULL,
            key_hash TEXT NOT NULL,
            live INTEGER NOT NULL DEFAULT 0 CHECK(live IN (0,1))
         );
         CREATE UNIQUE INDEX IF NOT EXISTS plugin_local_credential_live
            ON plugin_local_credential_slots(plugin_id,digest,account_id,key_hash) WHERE live=1;
         CREATE TRIGGER IF NOT EXISTS plugin_local_credentials_on_replace
            AFTER UPDATE OF digest ON plugins WHEN NEW.digest<>OLD.digest BEGIN
            UPDATE plugin_local_credential_slots SET live=0 WHERE plugin_id=OLD.id AND live=1;
         END;
         CREATE TRIGGER IF NOT EXISTS plugin_local_credentials_on_delete
            AFTER DELETE ON plugins BEGIN
            UPDATE plugin_local_credential_slots SET live=0 WHERE plugin_id=OLD.id AND live=1;
         END;
         CREATE TRIGGER IF NOT EXISTS plugin_local_credentials_on_forget_account
            AFTER DELETE ON plugin_accounts BEGIN
            UPDATE plugin_local_credential_slots SET live=0
            WHERE plugin_id=OLD.plugin_id AND account_id=OLD.account_id AND live=1;
         END;",
    )?;
    Ok(())
}

pub(super) struct Key<'a> {
    pub(super) plugin_id: &'a str,
    pub(super) digest: &'a str,
    pub(super) account_id: &'a str,
    pub(super) key_hash: &'a str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Slot {
    id: Uuid,
    parts: usize,
}

impl Key<'_> {
    pub(super) fn current(&self, db: &Connection) -> Result<Option<Slot>> {
        let row = db
            .query_row(
                "SELECT slot,parts FROM plugin_local_credential_slots WHERE live=1
                 AND plugin_id=?1 AND digest=?2 AND account_id=?3 AND key_hash=?4",
                params![self.plugin_id, self.digest, self.account_id, self.key_hash],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?)),
            )
            .optional()?;
        row.map(|(id, parts)| Slot::parse(&id, parts)).transpose()
    }

    pub(super) fn stage(&self, db: &Connection, encoded: &str) -> Result<Slot> {
        let id = Uuid::new_v4();
        let parts = chunks(encoded).count();
        // 未发布时 parts 是已经预留、可能需要回收的前缀长度。先只登记第一片。
        db.execute(
            "INSERT INTO plugin_local_credential_slots(slot,parts,plugin_id,digest,account_id,key_hash)
             VALUES(?1,1,?2,?3,?4,?5)",
            params![id.to_string(), self.plugin_id, self.digest, self.account_id, self.key_hash],
        )?;
        Ok(Slot { id, parts })
    }

    pub(super) fn retire(&self, db: &Connection) -> Result<bool> {
        Ok(db.execute(
            "UPDATE plugin_local_credential_slots SET live=0 WHERE live=1
             AND plugin_id=?1 AND digest=?2 AND account_id=?3 AND key_hash=?4",
            params![self.plugin_id, self.digest, self.account_id, self.key_hash],
        )? == 1)
    }

    pub(super) fn publish(&self, db: &Connection, slot: Slot) -> Result<()> {
        self.retire(db)?;
        let changed = db.execute(
            "UPDATE plugin_local_credential_slots SET live=1 WHERE live=0 AND slot=?1
             AND plugin_id=?2 AND digest=?3 AND account_id=?4 AND key_hash=?5 AND parts=?6",
            params![
                slot.id.to_string(),
                self.plugin_id,
                self.digest,
                self.account_id,
                self.key_hash,
                slot.parts
            ],
        )?;
        if changed != 1 {
            return Err(PluginError::Conflict);
        }
        Ok(())
    }
}

// JSON 字符串能无损表示空值和内嵌 NUL。Windows 每条密码最多 2560 字节
// UTF-16，按 UTF-8 字符边界切片后，每片至多 1024 个 UTF-16 码元。
const PART_BYTES: usize = if cfg!(any(windows, test)) {
    1024
} else {
    MAX_BUFFER_BYTES
};

fn chunks(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let mut end = text.len().min(PART_BYTES);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let (chunk, rest) = text.split_at(end);
        text = rest;
        Some(chunk)
    })
}

fn unreadable() -> PluginError {
    PluginError::Runtime("无法读取插件自管凭据，请检查系统密钥链或重新保存".into())
}

impl Slot {
    fn parse(id: &str, parts: usize) -> Result<Self> {
        let uuid = Uuid::parse_str(id).map_err(|_| PluginError::Storage)?;
        if uuid.to_string() != id
            || !(1..=MAX_BUFFER_BYTES.div_ceil(PART_BYTES - 3)).contains(&parts)
        {
            return Err(PluginError::Storage);
        }
        Ok(Self { id: uuid, parts })
    }

    // 只在凭据锁内调整未发布或已撤回槽，不在事务中访问密钥链。
    fn pending_parts(&self, db: &Connection, parts: usize) -> Result<()> {
        let changed = if parts == 0 {
            db.execute(
                "DELETE FROM plugin_local_credential_slots WHERE slot=?1 AND live=0",
                [self.id.to_string()],
            )?
        } else {
            db.execute(
                "UPDATE plugin_local_credential_slots SET parts=?2 WHERE slot=?1 AND live=0",
                params![self.id.to_string(), parts],
            )?
        };
        if changed != 1 {
            return Err(PluginError::Conflict);
        }
        Ok(())
    }

    pub(super) fn write(&self, encoded: &str, access: &Access) -> Result<()> {
        // 每批先在复核授权的事务里预留，再逐片检查取消。若进程中断，最多额外
        // 回收一小批；普通失败则缩回到已尝试的片数，含写入结果不明的最后一片。
        const BATCH: usize = 16;
        let mut reserved = 1;
        let mut attempted = 0;
        let result = chunks(encoded).enumerate().try_for_each(|(part, data)| {
            active(&access.cancel)?;
            if part == reserved {
                let next = (part + BATCH).min(self.parts);
                access.checked(TransactionBehavior::Immediate, |db, _| {
                    self.pending_parts(db, next)
                })?;
                reserved = next;
            }
            attempted = part + 1;
            vault::set(&SecretSlot::PluginLocalCredential(self.id, part), data).map_err(|_| {
                PluginError::Runtime("无法保存插件自管凭据，请检查系统密钥链后重试".into())
            })
        });
        if result.is_err() && attempted < reserved {
            let _ = access
                .registry
                .with_db(|db| self.pending_parts(db, attempted));
        }
        result
    }

    pub(super) fn read(
        &self,
        capacity: usize,
        verify: impl Fn() -> Result<()>,
    ) -> Result<Zeroizing<String>> {
        let mut encoded = Zeroizing::new(String::new());
        if self.parts > 1 {
            encoded.reserve_exact((self.parts * PART_BYTES).min(capacity));
        }
        for part in 0..self.parts {
            if part > 0 {
                verify()?;
            }
            let data = vault::get(&SecretSlot::PluginLocalCredential(self.id, part))
                .map_err(|_| unreadable())?
                .map(Zeroizing::new)
                .ok_or_else(unreadable)?;
            if data.is_empty()
                || data.len() > PART_BYTES
                || (part + 1 < self.parts && data.len() < PART_BYTES - 3)
            {
                return Err(unreadable());
            }
            if encoded.len() + data.len() > capacity {
                return Err(too_large());
            }
            if self.parts == 1 {
                encoded = data;
            } else {
                encoded.push_str(&data);
            }
        }
        serde_json::from_str::<String>(&encoded)
            .map(Zeroizing::new)
            .map_err(|_| unreadable())
    }
}

impl Registry {
    pub(in crate::plugins) fn cleanup_local_credentials_locked(&self) {
        let unused = self.with_db(|db| {
            let mut stmt =
                db.prepare("SELECT slot,parts FROM plugin_local_credential_slots WHERE live=0")?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        });
        let Ok(unused) = unused else { return };
        for (id, parts) in unused {
            let Ok(slot) = Slot::parse(&id, parts) else {
                continue;
            };
            // 从末尾回收，失败时只保留尚未成功删除的前缀。记账失败也可安全重试。
            let mut pending = parts;
            while pending > 0 {
                let part = SecretSlot::PluginLocalCredential(slot.id, pending - 1);
                if vault::delete(&part).is_err() {
                    break;
                }
                pending -= 1;
            }
            if pending != parts {
                let _ = self.with_db(|db| slot.pending_parts(db, pending));
            }
        }
    }
}
