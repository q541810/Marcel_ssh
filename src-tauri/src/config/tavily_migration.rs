//! 旧版共用搜索槽已归 Brave。只有本机 V1 明确选了 Tavily 才启动迁移。
//! 普通设置和机密是独立写入的，不能用 webSearchV2 是否落盘判断密钥是否搬完。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use super::keychain::{self, SecretSlot};
use super::settings::AppSettings;
use crate::data::{atomic_write, DataSourceId};
use crate::error::AppError;

const PENDING: &str = "pending";
// 已经停止复制，但原槽仍可能是旧版 Tavily 的值，不能给 Brave 使用。
const RETAINED: &str = "retained";
const DONE: &str = "done";

// 若连首次标记也写不成，本次启动仍应隔离旧槽。只记路径，正常启动无需反复读取设置。
static UNRECORDED: parking_lot::Mutex<BTreeSet<PathBuf>> = parking_lot::Mutex::new(BTreeSet::new());

fn record(path: &Path, phase: &str) -> Result<(), AppError> {
    atomic_write(path, phase)?;
    UNRECORDED.lock().remove(path);
    Ok(())
}

/// 正常保存无需额外读盘。只有首次迁移标记未写成时，在 V2 覆盖 V1 前补记。
/// 与用户换 Key 和同步落地串行，不能重新开启已经结束的重试。
pub(super) fn before_settings_save(settings: &Path) -> Result<(), AppError> {
    let path = UNRECORDED
        .lock()
        .iter()
        .find(|p| p.parent() == settings.parent())
        .cloned();
    let Some(path) = path else {
        return Ok(());
    };
    let _write = keychain::write_guard();
    if status(&path)? == Some(PENDING) {
        record(&path, PENDING)?;
    }
    Ok(())
}

fn status(path: &Path) -> Result<Option<&'static str>, AppError> {
    match std::fs::read_to_string(path) {
        Ok(status) if status == PENDING => Ok(Some(PENDING)),
        Ok(status) if status == RETAINED => Ok(Some(RETAINED)),
        Ok(status) if status == DONE => Ok(Some(DONE)),
        Ok(_) => Err(AppError::Config("无法识别本机搜索密钥迁移状态".into())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(UNRECORDED.lock().contains(path).then_some(PENDING))
        }
        Err(e) => Err(e.into()),
    }
}

/// 首次启动可能连 pending 都未能写入。只认仍在本机磁盘上的旧配置。
fn still_v1(config_dir: &Path) -> Result<bool, AppError> {
    let (_, legacy) =
        AppSettings::load_with_search_migration(&DataSourceId::Settings.path(config_dir))?;
    Ok(legacy)
}

/// 不删除旧条目。搜索、设置页和机密导出都不能把它当作 Brave 的 Key。
pub(crate) fn retained_source(config_dir: &Path) -> Result<bool, AppError> {
    Ok(matches!(
        status(&DataSourceId::TavilySearchMigration.path(config_dir))?,
        Some(PENDING | RETAINED)
    ))
}

pub(crate) fn brave_key(
    config_dir: &Path,
    get: impl FnOnce(&SecretSlot) -> Result<Option<String>, AppError>,
) -> Result<Option<String>, AppError> {
    let _write = keychain::write_guard();
    if retained_source(config_dir)? {
        return Ok(None);
    }
    get(&SecretSlot::WebSearchApiKey)
}

/// 只收到远端 Tavily 删除时，本机空槽没有密钥链写操作，也要撤销尚未完成的迁移。
pub(crate) fn observe_clear(config_dir: &Path) -> Result<(), AppError> {
    let _write = keychain::write_guard();
    let path = DataSourceId::TavilySearchMigration.path(config_dir);
    if status(&path)? == Some(PENDING) {
        record(&path, RETAINED)?;
    }
    Ok(())
}

pub(crate) fn migrate(
    config_dir: &Path,
    legacy_tavily: bool,
    get: impl Fn(&SecretSlot) -> Result<Option<String>, AppError>,
    set: impl FnOnce(&SecretSlot, &str) -> Result<(), AppError>,
) -> Result<(), AppError> {
    let _write = keychain::write_guard();
    let path = DataSourceId::TavilySearchMigration.path(config_dir);
    match status(&path) {
        Ok(Some(PENDING)) => {}
        // 在尝试密钥链之前记下来源。此后即使只保存了字号，重启也可继续。
        Ok(None) if legacy_tavily => {
            if let Err(e) = record(&path, PENDING) {
                UNRECORDED.lock().insert(path);
                return Err(e);
            }
        }
        Err(e) => {
            if legacy_tavily {
                UNRECORDED.lock().insert(path);
            }
            return Err(e);
        }
        _ => return Ok(()),
    }
    let target = SecretSlot::TavilySearchApiKey;
    if get(&target)?.map(Zeroizing::new).is_none() {
        if let Some(key) = get(&SecretSlot::WebSearchApiKey)?.map(Zeroizing::new) {
            if !key.trim().is_empty() {
                set(&target, &key)?;
            }
        }
    }
    // 配置回写也可能失败。即使磁盘上仍是 V1，也不能在用户清空后复活旧值。
    record(&path, RETAINED)?;
    Ok(())
}

/// 设置页与机密同步共用。修改任一槽位后，原来的来源判断失效，尤其不能
/// 把新存的 Brave Key 误作旧版 Tavily Key。失败的修改仍允许重试迁移。
pub(crate) fn with_key_change(
    config_dir: &Path,
    slot: &SecretSlot,
    change: impl FnOnce() -> Result<(), AppError>,
) -> Result<(), AppError> {
    if !matches!(
        slot,
        SecretSlot::WebSearchApiKey | SecretSlot::TavilySearchApiKey
    ) {
        return change();
    }
    let _write = keychain::write_guard();
    let path = DataSourceId::TavilySearchMigration.path(config_dir);
    let pending = match status(&path) {
        Ok(Some(DONE)) => return change(),
        Ok(None) if !still_v1(config_dir)? => return change(),
        Ok(Some(RETAINED)) => false,
        Ok(_) => true,
        // 状态损坏时禁止猜测来源；允许明确重新设置或清空来结束迁移。
        Err(_) => {
            record(&path, RETAINED)?;
            false
        }
    };
    if pending {
        // 先停止重试，避免改完密钥后进程中断、下次启动跨服务复制。
        record(&path, RETAINED)?;
    }
    if let Err(e) = change() {
        if pending {
            record(&path, PENDING)?;
        }
        return Err(e);
    }
    if *slot == SecretSlot::WebSearchApiKey {
        // 只有原槽实际变更后才可供 Brave 使用。中途退出最多要求用户重新保存。
        record(&path, DONE)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::settings::WebSearchApiProvider;
    use crate::data::JsonStore;
    use SecretSlot::{TavilySearchApiKey as Target, WebSearchApiKey as Source};

    const LEGACY: &str = r#"{"experimentalSettings":{"webSearchApiProvider":"tavily"}}"#;
    const MOCK_KEY: &str = "simulated-legacy-key";

    fn unavailable() -> AppError {
        AppError::Config("模拟密钥链不可用".into())
    }

    fn old_key(slot: &SecretSlot) -> Result<Option<String>, AppError> {
        match slot {
            Source => Ok(Some(MOCK_KEY.into())),
            Target => Ok(None),
            _ => panic!("不应读取 {slot:?}"),
        }
    }

    fn expect_no_copy(dir: &Path, legacy: bool) {
        migrate(
            dir,
            legacy,
            |slot| panic!("不应再读取 {slot:?}"),
            |slot, _| panic!("不应写入 {slot:?}"),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn interrupted_marker_is_durable_before_any_settings_write_replaces_v1() {
        for save in ["startup", "preferences", "sync"] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let settings = DataSourceId::Settings.path(root);
            let marker = DataSourceId::TavilySearchMigration.path(root);
            std::fs::write(&settings, LEGACY).unwrap();
            let (initial, legacy) = AppSettings::load_with_search_migration(&settings).unwrap();
            // 标记路径被占用，真实文件系统无法写入。此时不能让任一写者覆盖 V1。
            std::fs::create_dir(&marker).unwrap();
            assert!(migrate(root, legacy, old_key, |_, _| panic!()).is_err());
            let store = JsonStore::new(root, initial, None);
            assert!(store.save_current().await.is_err());
            assert_eq!(std::fs::read_to_string(&settings).unwrap(), LEGACY);
            std::fs::remove_dir(&marker).unwrap();
            assert!(brave_key(root, old_key).unwrap().is_none());
            match save {
                "startup" => store.save_current().await.unwrap(),
                "preferences" => {
                    let mut candidate = store.snapshot().await;
                    candidate.font_size = 27;
                    assert!(store.replace(candidate).await.unwrap());
                }
                _ => {
                    let mut guard = store.begin_update().await;
                    guard.candidate_mut().font_size = 28;
                    assert!(guard.commit().await.unwrap());
                }
            }
            drop(store);
            // 不依赖进程里的兜底。重启后只凭文件就能还原待迁移状态。
            assert!(!UNRECORDED.lock().contains(&marker));
            assert_eq!(std::fs::read_to_string(&marker).unwrap(), PENDING);
            let (_, legacy) = AppSettings::load_with_search_migration(&settings).unwrap();
            assert!(!legacy);
            let mut copied = false;
            migrate(root, legacy, old_key, |slot, key| {
                assert_eq!(slot, &Target);
                assert_eq!(key, MOCK_KEY);
                copied = true;
                Ok(())
            })
            .unwrap();
            assert!(copied);
            assert!(brave_key(root, old_key).unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn retry_after_ordinary_settings_save_preserves_new_preferences() {
        // 目标读取、来源读取、目标写入分别失败。真实读旧文件，经 JsonStore 保存再重启。
        for failed_read in [Some(Target), Some(Source), None] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let path = DataSourceId::Settings.path(root);
            let marker = DataSourceId::TavilySearchMigration.path(root);
            std::fs::write(&path, LEGACY).unwrap();
            let (settings, legacy) = AppSettings::load_with_search_migration(&path).unwrap();
            assert!(legacy);
            let result = migrate(
                root,
                legacy,
                |slot| {
                    if failed_read.as_ref() == Some(slot) {
                        Err(unavailable())
                    } else {
                        old_key(slot)
                    }
                },
                |_, _| Err(unavailable()),
            );
            assert!(result.is_err());
            assert_eq!(std::fs::read_to_string(&marker).unwrap(), PENDING);

            let store = JsonStore::new(root, settings, None);
            let mut saved = store.snapshot().await;
            saved.font_size = 27;
            saved.experimental_settings.web_search_v2.provider = WebSearchApiProvider::Keenable;
            assert!(store.replace(saved).await.unwrap());
            let raw = std::fs::read_to_string(&path).unwrap();
            assert!(raw.contains("webSearchV2"));
            assert!(!raw.contains(MOCK_KEY));
            let (loaded, legacy) = AppSettings::load_with_search_migration(&path).unwrap();
            assert!(!legacy);
            assert_eq!(loaded.font_size, 27);
            assert_eq!(
                loaded.experimental_settings.web_search_v2.provider,
                WebSearchApiProvider::Keenable
            );
            let mut copied = false;
            migrate(root, legacy, old_key, |slot, key| {
                assert_eq!(slot, &Target);
                assert_eq!(key, MOCK_KEY);
                copied = true;
                Ok(())
            })
            .unwrap();
            assert!(copied);
            assert_eq!(std::fs::read_to_string(&marker).unwrap(), RETAINED);
            expect_no_copy(root, false);
        }
    }

    #[test]
    fn clearing_or_replacing_either_key_stops_retries_even_with_a_stale_v1_file() {
        for slot in [Target, Source] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            assert!(migrate(root, true, old_key, |_, _| Err(unavailable())).is_err());
            // 用户清空 Tavily 或写入 Brave，磁盘上可能还没有 webSearchV2。
            let mut edited = false;
            with_key_change(root, &slot, || {
                edited = true;
                Ok(())
            })
            .unwrap();
            assert!(edited);
            expect_no_copy(root, true);
            expect_no_copy(root, false);
        }
    }

    #[test]
    fn failed_edit_and_unrelated_edit_do_not_cancel_retry() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(migrate(root, true, old_key, |_, _| Err(unavailable())).is_err());
        assert!(with_key_change(root, &Source, || Err(unavailable())).is_err());
        with_key_change(root, &SecretSlot::KeenableSearchApiKey, || Ok(())).unwrap();
        let mut copied = false;
        migrate(root, false, old_key, |_, _| {
            copied = true;
            Ok(())
        })
        .unwrap();
        assert!(copied);
    }

    #[test]
    fn retained_tavily_is_never_a_brave_key_until_the_source_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(migrate(root, true, old_key, |_, _| Err(unavailable())).is_err());
        let hidden = || {
            assert!(brave_key(root, |_| panic!("不得借用旧值"))
                .unwrap()
                .is_none());
        };
        hidden();
        migrate(root, false, old_key, |_, _| Ok(())).unwrap();
        hidden();
        with_key_change(root, &Target, || Ok(())).unwrap();
        hidden();
        assert!(with_key_change(root, &Source, || Err(unavailable())).is_err());
        hidden();
        with_key_change(root, &Source, || Ok(())).unwrap();
        let saved = brave_key(root, |slot| {
            assert_eq!(slot, &Source);
            Ok(Some("new-brave".into()))
        })
        .unwrap();
        assert_eq!(saved.as_deref(), Some("new-brave"));
        expect_no_copy(root, true);
    }

    #[test]
    fn edit_with_missing_marker_checks_local_v1_but_does_not_guess_for_v2() {
        for slot in [Source, Target] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let settings = DataSourceId::Settings.path(root);
            std::fs::write(&settings, LEGACY).unwrap();
            // 首次迁移连标记也没有成功写入，用户直接填写 Brave 或清空 Tavily。
            with_key_change(root, &slot, || Ok(())).unwrap();
            expect_no_copy(root, true);
            assert_eq!(retained_source(root).unwrap(), slot == Target);
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            DataSourceId::Settings.path(root),
            r#"{"experimentalSettings":{"webSearchApiProvider":"tavily","webSearchV2":{"provider":"tavily"}}}"#,
        )
        .unwrap();
        with_key_change(root, &Target, || Ok(())).unwrap();
        assert!(!DataSourceId::TavilySearchMigration.path(root).exists());
        assert_eq!(brave_key(root, old_key).unwrap().as_deref(), Some(MOCK_KEY));
    }

    #[test]
    fn unreadable_status_cannot_authorize_copy_or_prevent_explicit_clear() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let marker = DataSourceId::TavilySearchMigration.path(root);
        std::fs::write(&marker, "unknown").unwrap();
        assert!(migrate(root, true, |_| panic!("未知来源"), |_, _| panic!()).is_err());
        with_key_change(root, &Target, || Ok(())).unwrap();
        expect_no_copy(root, true);
    }

    #[test]
    fn only_an_empty_destination_with_a_local_legacy_source_can_be_migrated() {
        for has_target in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            expect_no_copy(root, false);
            assert!(!DataSourceId::TavilySearchMigration.path(root).exists());
            migrate(
                root,
                true,
                |slot| match slot {
                    Target => Ok(has_target.then(|| "new-choice".into())),
                    Source if !has_target => Ok(None),
                    _ => panic!("不应读取 {slot:?}"),
                },
                |_, _| panic!("不应替换已有 Key 或写入空值"),
            )
            .unwrap();
            expect_no_copy(root, true);
        }
    }
}
