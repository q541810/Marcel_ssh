//! 插件自行管理的本机秘密。授权随调用修订，持有权随包摘要和可选账号；
//! 不提供枚举、指定账号或读取宿主模型密钥、登录令牌的途径。
mod slots;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Deserializer, Serialize};
use tokio::sync::watch;
use zeroize::Zeroizing;

use super::execution::Target;
use super::extensions::Authority;
use super::manager::blocking;
use super::registry::{active_services, Registry};
use super::workflow::{active, bad_step, object};
use super::{json_size, package, PluginError, Result, ACCOUNT_USE, MAX_BUFFER_BYTES};
pub(super) use slots::init;
use slots::{Key, Slot};

const PERMISSION: &str = "credentials.local";

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Op {
    Get,
    Set,
    Remove,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Scope {
    #[default]
    Plugin,
    Account,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[serde(deserialize_with = "read_tag")]
    op: Op,
    key: String,
    #[serde(default, deserialize_with = "read_tag")]
    scope: Scope,
    #[serde(default, deserialize_with = "read_value")]
    value: Option<Zeroizing<String>>,
}

// serde_json 也会把 {"remove":null} 解析成单元枚举；协议只允许字符串标签。
fn read_tag<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    de: D,
) -> std::result::Result<T, D::Error> {
    let tag = String::deserialize(de)?;
    T::deserialize(serde::de::value::StringDeserializer::new(tag))
}

// 显式 null 不是省略。即使后续字段非法，已解析的值也应随请求清零。
fn read_value<'de, D: Deserializer<'de>>(
    de: D,
) -> std::result::Result<Option<Zeroizing<String>>, D::Error> {
    String::deserialize(de).map(|s| Some(Zeroizing::new(s)))
}

#[derive(Serialize)]
struct Reply<'a> {
    credential: Status<'a>,
}

#[derive(Serialize)]
struct Status<'a> {
    found: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<&'a str>,
}

fn too_large() -> PluginError {
    PluginError::Limit("凭据步骤超过插件声明的缓冲区容量".into())
}

impl<'a> Reply<'a> {
    fn checked(found: bool, value: Option<&'a str>, capacity: usize) -> Result<Self> {
        let reply = Self {
            credential: Status { found, value },
        };
        if json_size(&reply).map_err(|_| PluginError::Storage)? > capacity {
            return Err(too_large());
        }
        Ok(reply)
    }

    fn encode(self) -> Result<Zeroizing<String>> {
        serde_json::to_string(&self)
            .map(Zeroizing::new)
            .map_err(|_| PluginError::Storage)
    }
}

struct Access {
    registry: Arc<Registry>,
    target: Target,
    authority: Authority,
    cancel: watch::Receiver<bool>,
    scope: Scope,
    key_hash: String,
    capacity: usize,
}

/// 密钥链线程与客体线程之间可能排队；只携带可复核的归属，不跨线程持锁。
pub(super) struct Delivery {
    access: Access,
    read_slot: Option<Slot>,
}

impl Delivery {
    pub(super) fn verify(&self) -> Result<()> {
        self.access
            .checked(TransactionBehavior::Deferred, |db, key| {
                if self.read_slot.is_some() && key.current(db)? != self.read_slot {
                    return Err(PluginError::Conflict);
                }
                Ok(())
            })
    }
}

impl Access {
    // 嵌套调用的根可能是另一个插件。根负责整条链的有效性，不能代替实际
    // 执行者的授权，也不能提供它的包摘要或当前账号。密钥链 IO 在事务外。
    fn checked<T>(
        &self,
        behavior: TransactionBehavior,
        work: impl FnOnce(&Connection, Key<'_>) -> Result<T>,
    ) -> Result<T> {
        self.registry.with_db(|db| {
            let tx = db.transaction_with_behavior(behavior)?;
            active(&self.cancel)?;
            self.authority.check(&tx)?;
            let item = active_services(&tx, &self.target.id, &self.target.revision)?;
            if !item.grants.iter().any(|grant| grant == PERMISSION)
                || !item
                    .manifest
                    .services
                    .as_ref()
                    .is_some_and(|s| s.resources.iter().any(|r| r == "credentials"))
            {
                return Err(PluginError::Denied("此插件未声明或未获本机凭据授权".into()));
            }
            let account = match self.scope {
                Scope::Plugin => "",
                Scope::Account => item
                    .services
                    .as_ref()
                    .and_then(|state| state.active_account.as_deref())
                    .filter(|id| !id.is_empty() && item.grants.iter().any(|g| g == ACCOUNT_USE))
                    .ok_or_else(|| PluginError::Denied("请先为此插件选择本机账号".into()))?,
            };
            let key = Key {
                plugin_id: &self.target.id,
                digest: &item.digest,
                account_id: account,
                key_hash: &self.key_hash,
            };
            let result = work(&tx, key)?;
            // 先复核根票据，再短暂借用当前取消信号，避免两者相同时递归加锁。
            self.authority.check(&tx)?;
            let cancelled = self.cancel.borrow();
            if *cancelled || self.cancel.has_changed().is_err() {
                return Err(PluginError::Cancelled);
            }
            tx.commit()?;
            Ok(result)
        })
    }

    fn verify(&self) -> Result<()> {
        self.checked(TransactionBehavior::Deferred, |_, _| Ok(()))
    }

    fn get(&self) -> Result<(Zeroizing<String>, Option<Slot>)> {
        let _guard = self.registry.lock_credentials()?;
        let slot = self.checked(TransactionBehavior::Deferred, |db, key| key.current(db))?;
        let Some(slot) = slot else {
            return Ok((Reply::checked(false, None, self.capacity)?.encode()?, None));
        };
        let value = slot.read(self.capacity, || self.verify())?;
        let reply = Reply::checked(true, Some(&value), self.capacity)?.encode()?;
        Ok((reply, Some(slot)))
    }

    fn save(&self, value: &str) -> Result<Zeroizing<String>> {
        // 原值能写入不代表带引号和转义的 get 回复也能读回。
        Reply::checked(true, Some(value), self.capacity)?;
        let encoded =
            Zeroizing::new(serde_json::to_string(value).map_err(|_| PluginError::Storage)?);
        let slot = self.checked(TransactionBehavior::Immediate, |db, key| {
            key.stage(db, &encoded)
        })?;
        slot.write(&encoded, self)?;
        self.checked(TransactionBehavior::Immediate, |db, key| {
            key.publish(db, slot)?;
            Reply::checked(true, None, self.capacity)?.encode()
        })
    }

    fn remove(&self) -> Result<Zeroizing<String>> {
        self.checked(TransactionBehavior::Immediate, |db, key| {
            let found = key.retire(db)?;
            Reply::checked(found, None, self.capacity)?.encode()
        })
    }
}

/// `raw` 是工作流已拆出 `credential` 标签的对象，不接受调用方指定插件或账号。
pub(super) async fn execute(
    registry: Arc<Registry>,
    target: Target,
    authority: Authority,
    raw: &str,
    capacity: usize,
    cancel: watch::Receiver<bool>,
) -> Result<(String, Box<Delivery>)> {
    active(&cancel)?;
    let capacity = capacity.min(MAX_BUFFER_BYTES);
    if raw.len() > capacity {
        return Err(too_large());
    }
    let Request {
        op,
        key,
        scope,
        value,
    } = object(raw)?;
    let key = Zeroizing::new(key);
    if key.is_empty() || matches!(op, Op::Set) != value.is_some() {
        return Err(bad_step());
    }
    let access = Access {
        registry,
        target,
        authority,
        cancel: cancel.clone(),
        scope,
        key_hash: package::digest(key.as_bytes()),
        capacity,
    };
    let (mut reply, delivery) = blocking(move || {
        let (reply, read_slot) = if matches!(op, Op::Get) {
            access.get()?
        } else {
            let reply = access.registry.with_credential_write(|| match value {
                Some(secret) => access.save(&secret),
                None => access.remove(),
            })?;
            (reply, None)
        };
        // 解锁和物理回收都可能等待密钥链；先拒绝已经失效的结果，不让它进入排队。
        let delivery = Box::new(Delivery { access, read_slot });
        delivery.verify()?;
        Ok((reply, delivery))
    })
    .await?;
    active(&cancel)?;
    Ok((std::mem::take(&mut *reply), delivery))
}
