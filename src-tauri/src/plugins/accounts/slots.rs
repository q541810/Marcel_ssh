//! SQLite 只登记槽与归属。先登记，再写系统密钥链，最后事务切换账号指针。
//! 若进程在任一步中断，后续打开插件列表会回收没有账号引用的槽。
use rusqlite::params;
use uuid::Uuid;
use zeroize::Zeroizing;

#[cfg(not(test))]
use crate::config::keychain as vault;
use crate::config::keychain::SecretSlot;
#[cfg(test)]
use crate::plugins::credentials::vault;
use crate::plugins::oauth::valid_secret as valid;

use super::{PluginError, Registry, Result, Tokens};

// Windows 的密码按 UTF-16 写入，单条记录不能超过 2560 字节。OAuth 长令牌
// 按可见 ASCII 分片，其余平台直接保存，避免手机上重复访问 Keystore。
const PART_BYTES: usize = if cfg!(any(windows, test)) {
    1024
} else {
    usize::MAX
};

fn slot_id(value: &str) -> Result<Uuid> {
    Uuid::parse_str(value)
        .ok()
        .filter(|id| id.to_string() == value)
        .ok_or(PluginError::Storage)
}

impl Registry {
    pub(super) fn stage_tokens(
        &self,
        id: &str,
        account_id: &str,
        tokens: &Tokens,
    ) -> Result<(String, Option<String>)> {
        let access = self.stage_secret(id, account_id, &tokens.access, false)?;
        let refresh = tokens
            .refresh
            .as_ref()
            .map(|v| self.stage_secret(id, account_id, v, true))
            .transpose()?;
        Ok((access, refresh))
    }

    fn stage_secret(
        &self,
        id: &str,
        account_id: &str,
        value: &str,
        refresh: bool,
    ) -> Result<String> {
        if !valid(value, refresh) {
            return Err(PluginError::Invalid(
                "账号凭据无效，请仅填写不含空格和换行的密钥".into(),
            ));
        }
        let uuid = Uuid::new_v4();
        let slot = uuid.to_string();
        let chunks = value.as_bytes().chunks(PART_BYTES);
        let count = chunks.len();
        self.with_db(|db| {
            let tx = db.transaction()?;
            for part in 0..count {
                tx.execute(
                    "INSERT INTO plugin_account_slots(slot,part,parts,plugin_id,account_id,refresh)
                     VALUES(?1,?2,?3,?4,?5,?6)",
                    params![slot, part, count, id, account_id, refresh],
                )?;
            }
            tx.commit()?;
            Ok(())
        })?;
        for (part, data) in chunks.enumerate() {
            let key = SecretSlot::PluginAccountKey(uuid, part);
            let text = std::str::from_utf8(data).map_err(|_| PluginError::Storage)?;
            vault::set(&key, text).map_err(|_| {
                PluginError::Runtime("无法保存插件账号凭据，请检查系统密钥链后重试".into())
            })?;
        }
        Ok(slot)
    }

    // 对照归属、用途与全部分片。不能把其他账号的槽、刷新令牌或截断的令牌发给资源服务。
    pub(super) fn read_slot(
        &self,
        id: &str,
        account_id: &str,
        slot: &str,
        refresh: bool,
    ) -> Result<Option<Zeroizing<String>>> {
        let uuid = slot_id(slot)?;
        let parts: usize = self.with_db(|db| {
            let count = db.query_row(
                "SELECT count(*) FROM plugin_account_slots
                 WHERE slot=?1 AND plugin_id=?2 AND account_id=?3 AND refresh=?4
                 HAVING min(part)=0 AND max(part)=count(*)-1
                        AND min(parts)=count(*) AND max(parts)=count(*)",
                params![slot, id, account_id, refresh],
                |row| row.get(0),
            )?;
            Ok(count)
        })?;
        let mut whole = if parts == 1 {
            Zeroizing::new(String::new())
        } else {
            let capacity = parts.checked_mul(PART_BYTES).ok_or(PluginError::Storage)?;
            Zeroizing::new(String::with_capacity(capacity))
        };
        for part in 0..parts {
            let key = SecretSlot::PluginAccountKey(uuid, part);
            let Some(data) = vault::get(&key)
                .map_err(|_| {
                    PluginError::Runtime("无法读取插件账号凭据，请检查系统密钥链后重试".into())
                })?
                .map(Zeroizing::new)
            else {
                return Ok(None);
            };
            if data.is_empty()
                || data.len() > PART_BYTES
                || (part + 1 < parts && data.len() != PART_BYTES)
            {
                return Ok(None);
            }
            if parts == 1 {
                whole = data;
            } else {
                whole.push_str(&data);
            }
        }
        Ok(valid(&whole, refresh).then_some(whole))
    }

    pub(in crate::plugins) fn cleanup_accounts_locked(&self) {
        let unused = self.with_db(|db| {
            let mut statement = db.prepare(
                "SELECT s.slot,s.part FROM plugin_account_slots s
                 WHERE NOT EXISTS (SELECT 1 FROM plugin_accounts a WHERE a.account_id=s.account_id
                   AND (a.access_slot=s.slot OR a.refresh_slot=s.slot))",
            )?;
            let rows =
                statement.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        });
        let Ok(unused) = unused else { return };
        for (slot, part) in unused {
            let Ok(uuid) = slot_id(&slot) else { continue };
            if vault::delete(&SecretSlot::PluginAccountKey(uuid, part)).is_ok() {
                let _ = self.with_db(|db| {
                    db.execute(
                        "DELETE FROM plugin_account_slots WHERE slot=?1 AND part=?2",
                        params![slot, part],
                    )?;
                    Ok(())
                });
            }
        }
    }
}
