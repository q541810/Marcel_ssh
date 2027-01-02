//! 换包迁移只交付用户确认的普通字段。读事务结束后才运行新包的一次性离线实例，
//! 发布时重新核验来源；任何冲突都要重新确认，不能重跑客体或覆盖可回退的数据。
use std::collections::BTreeMap;

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::Serialize;
use serde_json::{Map, Value};
use zeroize::{Zeroize, Zeroizing};

use super::execution::{Target, Ticket};
use super::package::{self, MigrationSpec, Package};
use super::registry::{self, Registry};
use super::runtime::Guest;
use super::{json_size, storage, Installed, PluginError, Result, STORAGE_LOCAL};

#[cfg(test)]
mod tests;

#[derive(Serialize)]
struct Input<'a> {
    from: &'a str,
    to: &'a str,
    values: BTreeMap<&'a str, String>,
    settings: BTreeMap<&'a str, &'a Value>,
}

impl Drop for Input<'_> {
    fn drop(&mut self) {
        for value in self.values.values_mut() {
            value.zeroize();
        }
    }
}

// 客体也可能把原值写入字段名，或在不合规的嵌套结构里回显输入。
struct Sensitive(Value);

impl Drop for Sensitive {
    fn drop(&mut self) {
        fn clear(value: &mut Value) {
            match value {
                Value::String(text) => text.zeroize(),
                Value::Array(items) => items.iter_mut().for_each(clear),
                Value::Object(fields) => {
                    for (mut key, mut value) in std::mem::take(fields) {
                        key.zeroize();
                        clear(&mut value);
                    }
                }
                _ => {}
            }
        }
        clear(&mut self.0);
    }
}

pub(super) struct Prepared<'a> {
    previous: &'a Installed,
    digest: &'a str,
    kv_revision: i64,
    values: Sensitive,
    settings: Zeroizing<String>,
}

/// 迁移声明和改名后的目标共用短键边界；长度按 UTF-8 字节计算。
pub(super) fn valid_key(key: &str) -> bool {
    key.len() <= 128 && package::label(key)
}

fn bad_output() -> PluginError {
    PluginError::Invalid("插件返回的迁移数据不符合新包要求，原有数据未更改".into())
}

fn offline_error(error: PluginError) -> PluginError {
    match error {
        PluginError::Cancelled => PluginError::Cancelled,
        _ => PluginError::Runtime("插件离线迁移失败，原有数据未更改".into()),
    }
}

fn check_snapshot(db: &Connection, previous: &Installed, digest: &str) -> Result<i64> {
    let id = &previous.manifest.id;
    registry::check_permission_owner(db, id, previous)?;
    // 清空数据会保留空命名空间。已保存的设置或任意桶、任意键类型的数据都不能覆盖。
    let occupied: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM plugin_state s WHERE plugin_id=?1 AND digest=?2
           AND (settings<>'{}' OR EXISTS(SELECT 1 FROM plugin_kv WHERE namespace=s.namespace)))",
        params![id, digest],
        |row| row.get(0),
    )?;
    if occupied {
        return Err(PluginError::Denied(
            "目标版本已有本机数据，请取消迁移后再安装".into(),
        ));
    }
    storage::kv_revision(db, previous)
}

fn input(
    db: &Connection,
    previous: &Installed,
    package: &Package,
    spec: &MigrationSpec,
    ticket: &Ticket,
) -> Result<Zeroizing<String>> {
    let state = previous.services.as_ref().ok_or(PluginError::Conflict)?;
    // 不序列化 Installed 或 ServiceState；只借已经过旧清单校验的指定设置。
    let mut input = Input {
        from: &previous.manifest.version,
        to: &package.manifest.version,
        values: BTreeMap::new(),
        settings: spec
            .settings
            .iter()
            .filter_map(|key| state.settings.get(key).map(|v| (key.as_str(), v)))
            .collect(),
    };
    // 结构化 store 在同一张表中以 BLOB 作键。不能 CAST，也不能扫描账号桶再过滤。
    let mut read = db.prepare(
        "SELECT value FROM plugin_kv WHERE namespace=(
             SELECT namespace FROM plugin_state WHERE plugin_id=?1 AND digest=?2)
         AND account_id='' AND name=?3 AND typeof(name)='text' AND typeof(value)='text'",
    )?;
    for key in &spec.keys {
        ticket.check()?;
        if !valid_key(key) {
            return Err(PluginError::Invalid("插件声明的迁移键名无效".into()));
        }
        if let Some(value) = read
            .query_row(params![previous.manifest.id, previous.digest, key], |row| {
                row.get::<_, String>(0)
            })
            .optional()?
        {
            input.values.insert(key, value);
        }
    }
    if json_size(&input).map_err(|_| PluginError::Storage)? > package.manifest.buffer_bytes as usize
    {
        return Err(PluginError::Limit("迁移数据超过新包的缓冲区容量".into()));
    }
    serde_json::to_string(&input)
        .map(Zeroizing::new)
        .map_err(|_| PluginError::Storage)
}

fn decode(
    output: &str,
    package: &Package,
    grants: &[String],
) -> Result<(Sensitive, Zeroizing<String>)> {
    let mut decoder = serde_json::Deserializer::from_str(output);
    let mut response =
        Sensitive(package::read_unique_value(&mut decoder).map_err(|_| bad_output())?);
    decoder.end().map_err(|_| bad_output())?;
    let fields = response.0.as_object_mut().ok_or_else(bad_output)?;
    if fields
        .keys()
        .any(|k| !matches!(k.as_str(), "values" | "settings"))
    {
        return Err(bad_output());
    }
    let values = Sensitive(
        fields
            .remove("values")
            .unwrap_or_else(|| Value::Object(Map::new())),
    );
    #[derive(Serialize)]
    struct Pair<'a> {
        key: &'a str,
        value: &'a str,
    }
    #[derive(Serialize)]
    struct Reply<'a> {
        storage: Pair<'a>,
    }
    let mut used = 0;
    for (key, value) in values.0.as_object().ok_or_else(bad_output)? {
        let value = value.as_str().ok_or_else(bad_output)?;
        if !valid_key(key) {
            return Err(bad_output());
        }
        // 普通 storage.get 必须能把带 JSON 转义的完整回复读回来。
        let reply = Reply {
            storage: Pair { key, value },
        };
        if json_size(&reply).map_err(|_| bad_output())? > package.manifest.buffer_bytes as usize {
            return Err(bad_output());
        }
        used += storage::ROW_COST + key.len() + value.len();
        if used > storage::QUOTA {
            return Err(PluginError::Limit("迁移数据超过插件的本机存储配额".into()));
        }
    }
    let services = package.manifest.services.as_ref().ok_or_else(bad_output)?;
    let empty = Map::new();
    let supplied = match fields.get("settings") {
        Some(value) => value.as_object().ok_or_else(bad_output)?,
        None => &empty,
    };
    let settings = Sensitive(Value::Object(
        services
            .resolve_settings(supplied)
            .map_err(|_| bad_output())?,
    ));
    package
        .manifest
        .check_settings_size(settings.0.as_object().ok_or_else(bad_output)?, grants)
        .map_err(|_| bad_output())?;
    let encoded = Zeroizing::new(serde_json::to_string(supplied).map_err(|_| bad_output())?);
    Ok((values, encoded))
}

pub(super) fn prepare<'a>(
    registry: &Registry,
    previous: &'a Installed,
    package: &'a Package,
    grants: &[String],
    ticket: &Ticket,
) -> Result<Prepared<'a>> {
    let denied =
        || PluginError::Denied("请确认原生包版本兼容，且新旧插件均已获准使用本机存储".into());
    let spec = package
        .manifest
        .services
        .as_ref()
        .and_then(|s| s.migration.as_ref())
        .ok_or_else(denied)?;
    if previous.manifest.id != package.manifest.id
        || previous.digest == package.digest
        || previous.manifest.imported.is_some()
        || package.manifest.imported.is_some()
        || !previous.grants.iter().any(|p| p == STORAGE_LOCAL)
        || !grants.iter().any(|p| p == STORAGE_LOCAL)
        || !spec.accepts(&previous.manifest.version)
    {
        return Err(denied());
    }
    ticket.watch_list()?.lock().insert(Target {
        id: previous.manifest.id.clone(),
        revision: previous.revision.clone(),
    });
    let (kv_revision, input) = registry.with_db(|db| {
        let tx = db.transaction()?;
        let revision = check_snapshot(&tx, previous, &package.digest)?;
        let raw = input(&tx, previous, package, spec, ticket)?;
        tx.commit()?;
        Ok((revision, raw))
    })?;
    ticket.check()?;
    let output = {
        let mut guest =
            Guest::load_offline(&package.wasm, &package.manifest, ticket.cancel_probe())
                .map_err(offline_error)?;
        Zeroizing::new(
            guest
                .call(spec.op, &input, ticket.cancel_probe())
                .map_err(offline_error)?,
        )
    };
    drop(input);
    ticket.check()?;
    let (values, settings) = decode(&output, package, grants)?;
    Ok(Prepared {
        previous,
        digest: &package.digest,
        kv_revision,
        values,
        settings,
    })
}

impl Prepared<'_> {
    /// 在切换活动包的同一写事务内先复核，仅复用确认仍为空的目标命名空间。
    /// 原包的命名空间由 previous_digest 规则保留。
    pub(super) fn apply(
        &self,
        tx: &Transaction<'_>,
        package: &Package,
        revision: &str,
        ticket: &Ticket,
    ) -> Result<()> {
        let id = &package.manifest.id;
        if self.digest != package.digest
            || id != &self.previous.manifest.id
            || check_snapshot(tx, self.previous, self.digest)? != self.kv_revision
        {
            return Err(PluginError::Conflict);
        }
        let values = self.values.0.as_object().ok_or_else(bad_output)?;
        if values.is_empty() && self.settings.as_str() == "{}" {
            return Ok(());
        }
        let namespace: i64 = tx.query_row(
            "INSERT INTO plugin_state(plugin_id,digest,settings) VALUES (?1,?2,?3)
             ON CONFLICT(plugin_id,digest) DO UPDATE SET settings=excluded.settings
             RETURNING namespace",
            params![id, self.digest, self.settings.as_str()],
            |row| row.get(0),
        )?;
        let mut insert = tx.prepare(
            "INSERT INTO plugin_kv(namespace,account_id,name,value,cost) VALUES (?1,'',?2,?3,?4)",
        )?;
        for (key, value) in values {
            ticket.check()?;
            let value = value.as_str().ok_or_else(bad_output)?;
            let cost = storage::ROW_COST + key.len() + value.len();
            insert.execute(params![namespace, key, value, cost])?;
        }
        storage::check_quota(tx, id, self.digest, revision)
    }
}
