//! 安装包原件独立存放。冷启动、复用和界面发布都按同一修订叠加已批准的动态入口。
use super::package::{self, Package};
use super::registry::Registry;
use super::{Installed, Manifest, PluginError, Result, MAX_PACKAGE_BYTES};
use rusqlite::{params, Connection, OptionalExtension};

type StoredPackage = (String, String, Vec<u8>, Option<Vec<u8>>);

impl Registry {
    /// 数据库锁只用于取出指定修订，校验和运行 WASM 期间其他插件不会被阻塞。
    fn stored_package(&self, id: &str, revision: &str, previous: bool) -> Result<StoredPackage> {
        let select = if previous {
            "SELECT previous_digest, previous_manifest, previous_archive, NULL FROM plugins
             WHERE id=?1 AND revision=?2 AND length(previous_archive)<=?3"
        } else {
            "SELECT digest, manifest, archive,
              (SELECT CAST(payload AS BLOB) FROM plugin_catalogs WHERE id=plugins.id AND revision=plugins.revision)
             FROM plugins
             WHERE id=?1 AND revision=?2 AND length(archive)<=?3"
        };
        self.with_db(|db| {
            db.query_row(select, params![id, revision, MAX_PACKAGE_BYTES], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .optional()?
            .ok_or(PluginError::Conflict)
        })
    }

    /// 已编译的程序只对原始包有效。热调用也重新取本机记录，验证整个压缩包、
    /// 清单和修订；设置、权限和账号始终来自本次调用。
    pub fn recheck_package(&self, current: &Installed) -> Result<()> {
        let (digest, metadata, archive, payload) =
            self.stored_package(&current.manifest.id, &current.revision, false)?;
        if digest != current.digest
            || digest != package::digest(&archive)
            || !serde_json::from_str::<Manifest>(&metadata)
                .ok()
                .and_then(|base| super::catalog::restore(base, payload.as_deref()).ok())
                .is_some_and(|(manifest, _, _)| manifest == current.manifest)
        {
            return Err(PluginError::Invalid(
                "本机插件包与安装记录不符，请重新导入".into(),
            ));
        }
        Ok(())
    }

    pub fn package(&self, id: &str, revision: &str, previous: bool) -> Result<Package> {
        self.load_package(id, revision, previous, true)
    }

    pub(super) fn load_package(
        &self,
        id: &str,
        revision: &str,
        previous: bool,
        include_catalog: bool,
    ) -> Result<Package> {
        let (digest, metadata, archive, payload) = self.stored_package(id, revision, previous)?;
        let mut pkg = package::parse(&archive)?;
        if digest != pkg.digest
            || pkg.manifest.id != id
            || serde_json::from_str::<Manifest>(&metadata).as_ref().ok() != Some(&pkg.manifest)
        {
            return Err(PluginError::Invalid(
                "本机插件包与安装记录不符，请重新导入".into(),
            ));
        }
        if include_catalog {
            pkg.manifest = super::catalog::restore(pkg.manifest, payload.as_deref())?.0;
        }
        Ok(pkg)
    }
}

/// 界面声明可能包含脚本。仅检查库内清单的结构不足以确认它来自已安装的包。
/// 同一读事务逐包借用 SQLite 的字节，核对整包摘要，仅解压根目录清单。
pub(super) fn ui_archive_matches(db: &Connection, item: &Installed) -> Result<bool> {
    let matches = db
        .query_row(
            "SELECT archive, (SELECT CAST(payload AS BLOB) FROM plugin_catalogs WHERE id=plugins.id AND revision=plugins.revision)
             FROM plugins WHERE id=?1 AND revision=?2 AND length(archive)<=?3",
            params![item.manifest.id, item.revision, MAX_PACKAGE_BYTES],
            |row| {
                let rusqlite::types::ValueRef::Blob(bytes) = row.get_ref(0)? else {
                    return Ok(false);
                };
                let payload = row.get::<_, Option<Vec<u8>>>(1)?;
                Ok(package::digest(bytes) == item.digest
                    && package::read_ui_manifest(bytes)
                        .and_then(|base| super::catalog::restore(base, payload.as_deref()))
                        .is_ok_and(|(manifest,_,_)| manifest == item.manifest))
            },
        )
        .optional()?;
    Ok(matches.unwrap_or(false))
}
