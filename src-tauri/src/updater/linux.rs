//! Separately versioned, optional APK. Only enrolled devices participate in
//! automatic checks. Linux and the SSH application never share pending files.
use crate::commands::update::{pick_assets, LatestRelease};
use crate::error::AppError;
use serde_json::{json, Value};
use std::path::Path;

#[derive(Debug)]
struct Candidate {
    code: u64,
    release: LatestRelease,
}

fn select(sources: &[Value], device: &Value) -> Option<Candidate> {
    let abi = device["abi"].as_str()?;
    let min = device["hostMin"].as_u64()?;
    let max = device["hostMax"].as_u64()?;
    let installed = device["code"].as_u64().unwrap_or(0);
    sources
        .iter()
        .filter(|s| s["schema"] == 1)
        .filter_map(|s| s["packages"].as_array())
        .flatten()
        .filter_map(|item| {
            let code = item["code"].as_u64()?;
            let lo = item["minProtocol"].as_u64()?;
            let hi = item["maxProtocol"].as_u64()?;
            if item["abi"] != abi || code <= installed || lo > max || hi < min || hi < lo {
                return None;
            }
            let version = semver::Version::parse(item["version"].as_str()?)
                .ok()?
                .to_string();
            let mut assets = pick_assets(item);
            let sha = assets.sha256.as_deref()?;
            if assets.size? == 0 || sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let trusted_url = |url: &str| {
                reqwest::Url::parse(url)
                    .is_ok_and(|url| url.scheme() == "https" && url.host_str().is_some())
            };
            if !trusted_url(assets.installer_url.as_deref()?) {
                return None;
            }
            assets.installer_mirrors.retain(|url| trusted_url(url));
            Some(Candidate {
                code,
                release: LatestRelease {
                    version,
                    assets,
                    notes: None,
                    release_url: String::new(),
                },
            })
        })
        .max_by_key(|c| c.code)
}

fn is_enrolled(device: &Value) -> bool {
    matches!(device["state"].as_str(), Some("ready" | "runtimeUpdate"))
}

// .ranges 只记录已完成的分段，旧版本断网、进程退出甚至刚开始下载时都可能留下它。
// 主动暂停单独保存在同一个组件缓存目录，首段还没开始也能记住。
fn interrupted_download(
    dir: &Path,
    candidate: &Candidate,
    user_pause: bool,
    error: Option<String>,
) -> Result<Value, AppError> {
    if !user_pause {
        return match error {
            Some(e) => Err(AppError::Update(e)),
            None => Ok(json!({"phase":"idle"})), // 自动下载策略改变
        };
    }
    // 网络错误和用户点按可能同时到达，保留明确的暂停意图。
    std::fs::write(dir.join("paused"), candidate.code.to_string())?;
    Ok(json!({"phase":"paused","code":candidate.code,"version":candidate.release.version}))
}

fn clear_pause(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(dir.join("paused")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn recovered_download(dir: &Path, device: &Value) -> Value {
    if let Some(code) = std::fs::read_to_string(dir.join("paused"))
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
    {
        // 用户在系统安装器里自行装了这个或更新的版本。不要让旧暂停卡住之后的更新。
        let installed = is_enrolled(device) || device["state"] == "hostUpdate";
        if !installed || device["code"].as_u64().unwrap_or(0) < code {
            return json!({"phase":"paused","code":code});
        }
        let _ = clear_pause(dir);
    }
    json!({"phase":"idle"})
}

fn keep_cached(cached: &Value, action: &str) -> bool {
    cached["phase"] == "ready" || (cached["phase"] == "paused" && action != "download")
}

#[cfg(target_os = "android")]
pub(crate) use android::{package_action, schedule, stop_automatic};

#[cfg(target_os = "android")]
mod android {
    use super::super::{
        fetch_package, install, DataSourceId, DownloadEnv, DownloadOutcome, PendingInstall,
        UpdateMode,
    };
    use super::{
        clear_pause, interrupted_download, is_enrolled, keep_cached, recovered_download, select,
        Candidate,
    };
    use crate::{
        commands::{
            sftp::{open_content_uri_file, ContentOpenMode},
            update::fetch_documents,
        },
        error::AppError,
        linux_runtime::request,
    };
    use serde_json::{json, Value};
    use std::{
        path::{Path, PathBuf},
        sync::atomic::{AtomicBool, Ordering},
    };
    use tauri::{AppHandle, Emitter, Manager};

    static ACTIVE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    static USER_PAUSE: AtomicBool = AtomicBool::new(false);
    static STOP_AUTOMATIC: AtomicBool = AtomicBool::new(false);
    static VIEW: parking_lot::Mutex<Value> = parking_lot::Mutex::new(Value::Null);

    fn publish(app: &AppHandle, value: Value) -> Value {
        *VIEW.lock() = value.clone();
        let _ = app.emit("linux-package", &value);
        value
    }

    pub fn stop_automatic() {
        STOP_AUTOMATIC.store(true, Ordering::Release);
    }

    pub fn schedule(app: &AppHandle, mode: UpdateMode) {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let _ = operate(&app, "check", None, Some(mode)).await;
        });
    }

    fn directory(app: &AppHandle) -> Result<PathBuf, AppError> {
        let cache = app
            .path()
            .app_cache_dir()
            .map_err(|e| AppError::Update(e.to_string()))?;
        Ok(DataSourceId::LinuxPackageCache.path(&cache))
    }

    async fn verify(path: &Path) -> Result<Value, AppError> {
        if !path.is_file() || path.is_symlink() {
            return Err(AppError::Update("组件安装包已被清理，请重新获取".into()));
        }
        request(json!({"action":"verify","path":path})).await
    }
    fn ready(info: &Value) -> Value {
        json!({"phase":"ready","version":info["version"],"code":info["code"]})
    }
    fn offer(candidate: &Candidate) -> Value {
        json!({"phase":"available","version":candidate.release.version,"code":candidate.code,"total":candidate.release.assets.size})
    }
    fn idle() -> Value {
        json!({"phase":"idle"})
    }
    fn current() -> Value {
        let view = VIEW.lock();
        if view.is_null() {
            idle()
        } else {
            view.clone()
        }
    }

    async fn recover(dir: &Path, device: &Value) -> Value {
        let apk = dir.join("runtime.apk");
        if apk.is_file() {
            if let Ok(info) = verify(&apk).await {
                if info["code"].as_u64() > device["code"].as_u64() {
                    return ready(&info);
                }
            }
            let _ = std::fs::remove_file(apk);
        }
        recovered_download(dir, device)
    }

    async fn find(device: &Value) -> Result<Option<Candidate>, AppError> {
        let sources: Vec<_> = fetch_documents("linux-runtime.json")
            .await?
            .into_iter()
            .flatten()
            .collect();
        if sources.is_empty() {
            return Err(AppError::Update(
                "暂时无法取得组件清单。请稍后重试，也可以从手机选择官方 APK。".into(),
            ));
        }
        Ok(select(&sources, device))
    }

    async fn save(
        app: &AppHandle,
        dir: &Path,
        source: &Path,
        expected: Option<&Candidate>,
    ) -> Result<Value, AppError> {
        publish(app, json!({"phase":"verifying"}));
        let info = match verify(source).await {
            Ok(info) => info,
            Err(e) => {
                let _ = std::fs::remove_file(source);
                return Err(e);
            }
        };
        if let Some(expected) = expected {
            if info["code"] != expected.code || info["version"] != expected.release.version {
                let _ = std::fs::remove_file(source);
                return Err(AppError::Update(
                    "安装包版本和组件清单不匹配，请重新检查更新".into(),
                ));
            }
        }
        std::fs::rename(source, dir.join("runtime.apk"))?;
        // 手动导入成功后不再留下旧分段，避免装完又显示“继续下载”。
        clear_parts(dir, None);
        let _ = clear_pause(dir);
        Ok(ready(&info))
    }

    fn clear_parts(dir: &Path, keep: Option<&str>) {
        let Ok(files) = dir.read_dir() else {
            return;
        };
        for file in files.flatten() {
            let path = file.path();
            if path
                .extension()
                .is_some_and(|x| x == "part" || x == "ranges")
                && path.file_stem().and_then(|name| name.to_str()) != keep
            {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    async fn download(
        app: &AppHandle,
        dir: &Path,
        candidate: &Candidate,
        automatic: bool,
    ) -> Result<Value, AppError> {
        let release = &candidate.release;
        let key = release.assets.sha256.as_deref().expect("validated hash");
        clear_parts(dir, Some(key));
        let progress = |done: u64, total: u64| {
            publish(
                app,
                json!({"phase":"downloading","downloaded":done,"total":total,"version":release.version,"code":candidate.code}),
            );
        };
        progress(0, release.assets.size.unwrap_or_default());
        let env = DownloadEnv {
            dir: dir.to_owned(),
            progress: &progress,
            on_cancelled: &|| {},
            verify_pubkey: None,
            cancel: &|| {
                USER_PAUSE.load(Ordering::Acquire)
                    || (automatic
                        && (STOP_AUTOMATIC.load(Ordering::Acquire)
                            || !super::super::auto_download_allowed_now(app)))
            },
        };
        match fetch_package(&env, release, key, true).await {
            Ok(DownloadOutcome::Done(path)) => save(app, dir, &path, Some(candidate)).await,
            interrupted => interrupted_download(
                dir,
                candidate,
                USER_PAUSE.load(Ordering::Acquire),
                interrupted.err(),
            ),
        }
    }

    async fn run(
        app: &AppHandle,
        action: &str,
        uri: Option<String>,
        mode: Option<UpdateMode>,
    ) -> Result<Value, AppError> {
        let device = request(json!({"action":"status"})).await?;
        let dir = directory(app)?;
        let enrolled = is_enrolled(&device);
        if mode.is_some() && !enrolled {
            return Ok(current());
        }
        if action == "status" {
            let previous = current();
            if matches!(previous["phase"].as_str(), Some("available" | "failed"))
                && previous["code"]
                    .as_u64()
                    .is_none_or(|n| n > device["code"].as_u64().unwrap_or(0))
            {
                return Ok(previous);
            }
            return Ok(recover(&dir, &device).await);
        }
        if !enrolled && device["state"] != "missing" {
            return Err(AppError::Update("请先检查设备架构和主应用版本".into()));
        }
        std::fs::create_dir_all(&dir)?;
        if action == "install" {
            if device["busy"] == true {
                return Err(AppError::Update(
                    "仍有环境在运行，请先停止环境再安装更新".into(),
                ));
            }
            let path = dir.join("runtime.apk");
            let info = verify(&path).await?;
            let pending = PendingInstall {
                version: info["version"].as_str().unwrap_or_default().into(),
                installer_path: path,
                notes: None,
            };
            install::launch_now(app, &pending, false)?;
            return Ok(ready(&info));
        }
        if action == "import" {
            let uri = uri
                .filter(|s| crate::util::is_content_uri(s))
                .ok_or_else(|| AppError::Update("请用系统文件选择器选择 APK".into()))?;
            publish(app, json!({"phase":"verifying"}));
            let mut input = open_content_uri_file(app, uri, ContentOpenMode::Read).await?;
            let path = dir.join("import.part");
            let _ = tokio::fs::remove_file(&path).await;
            let mut file = tokio::fs::File::create_new(&path).await?;
            if let Err(e) = tokio::io::copy(&mut input, &mut file).await {
                let _ = tokio::fs::remove_file(&path).await;
                return Err(e.into());
            }
            file.sync_all().await?;
            drop(file);
            return save(app, &dir, &path, None).await;
        }
        let cached = recover(&dir, &device).await;
        if keep_cached(&cached, action) {
            return Ok(cached);
        }
        if action == "download" {
            // 已点「继续下载」。即便这次获取清单就断网，下次也可以再次自动尝试。
            clear_pause(&dir)?;
        }
        if mode.is_none() {
            publish(app, json!({"phase":"checking"}));
        }
        let Some(candidate) = find(&device).await? else {
            return Ok(json!({"phase":if enrolled {"current"} else {"unpublished"}}));
        };
        let automatic = mode.is_some();
        let should_download = action == "download"
            || mode.is_some_and(|m| {
                m.auto_downloads()
                    && super::super::auto_download_allowed_now(app)
                    && install::is_unmetered_network()
            });
        if should_download {
            download(app, &dir, &candidate, automatic).await
        } else {
            Ok(offer(&candidate))
        }
    }

    async fn operate(
        app: &AppHandle,
        action: &str,
        uri: Option<String>,
        mode: Option<UpdateMode>,
    ) -> Result<Value, AppError> {
        let Ok(_lock) = ACTIVE.try_lock() else {
            if action == "status" || mode.is_some() {
                return Ok(current());
            }
            return Err(AppError::Update("组件操作进行中，请稍候".into()));
        };
        USER_PAUSE.store(false, Ordering::Release);
        STOP_AUTOMATIC.store(false, Ordering::Release);
        let result = run(app, action, uri, mode).await;
        match result {
            Ok(view) => Ok(publish(app, view)),
            Err(e) => {
                if action != "install"
                    && (mode.is_none()
                        || matches!(
                            VIEW.lock()["phase"].as_str(),
                            Some("downloading" | "verifying")
                        ))
                {
                    publish(app, json!({"phase":"failed","message":e.to_string()}));
                }
                Err(e)
            }
        }
    }

    pub async fn package_action(
        app: AppHandle,
        action: String,
        uri: Option<String>,
    ) -> Result<Value, AppError> {
        match action.as_str() {
            "pause" => {
                if VIEW.lock()["phase"] == "downloading" {
                    USER_PAUSE.store(true, Ordering::Release);
                }
                Ok(current())
            }
            "status" | "check" | "download" | "import" | "install" => {
                operate(&app, &action, uri, None).await
            }
            _ => Err(AppError::Update("未知组件操作".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn never_request_packages_automatically_for_non_users() {
        for state in [
            "missing",
            "untrusted",
            "unsupported",
            "hostUpdate",
            "unreachable",
        ] {
            assert!(!is_enrolled(&json!({"state":state})));
        }
        assert!(is_enrolled(&json!({"state":"ready"})));
        assert!(is_enrolled(&json!({"state":"runtimeUpdate"})));
    }

    fn candidate() -> Candidate {
        let device = json!({"abi":"arm64-v8a","hostMin":1,"hostMax":1,"code":4});
        select(&[json!({"schema":1,"packages":[item(5)]})], &device).unwrap()
    }

    #[test]
    fn failed_download_or_legacy_ranges_do_not_block_the_next_check() {
        let cache = tempfile::tempdir().unwrap();
        let dir = cache.path();
        let device = json!({"state":"ready","code":4});
        let candidate = candidate();
        let part = dir.join(format!("{}.part", "a".repeat(64)));
        std::fs::write(&part, [0u8; 250]).unwrap();
        for ranges in ["", "0-99\n"] {
            std::fs::write(part.with_extension("ranges"), ranges).unwrap();
            assert!(interrupted_download(dir, &candidate, false, Some("断网".into())).is_err());
            assert_eq!(
                interrupted_download(dir, &candidate, false, None).unwrap()["phase"],
                "idle"
            );
            let cached = recovered_download(dir, &device);
            assert!(!keep_cached(&cached, "check"));
            assert!(!keep_cached(&cached, "download"));
            assert_eq!(
                std::fs::read_to_string(part.with_extension("ranges")).unwrap(),
                ranges
            );
            assert!(part.exists());
        }
    }

    #[test]
    fn explicit_pause_survives_restart_and_resume_keeps_the_completed_ranges() {
        let cache = tempfile::tempdir().unwrap();
        let dir = cache.path();
        let device = json!({"state":"ready","code":4});
        let candidate = candidate();
        // Even a pause during source discovery, before creating the map, persists.
        assert_eq!(
            interrupted_download(dir, &candidate, true, None).unwrap()["phase"],
            "paused"
        );
        let cached = recovered_download(dir, &device);
        assert!(keep_cached(&cached, "check"));
        assert!(!keep_cached(&cached, "download"));
        let ranges = dir.join(format!("{}.ranges", "a".repeat(64)));
        std::fs::write(&ranges, "0-99\n").unwrap();
        clear_pause(dir).unwrap();
        assert!(!keep_cached(&recovered_download(dir, &device), "check"));
        assert_eq!(std::fs::read_to_string(ranges).unwrap(), "0-99\n");
        assert!(keep_cached(&json!({"phase":"ready"}), "download"));
    }

    #[test]
    fn only_an_installed_signed_upgrade_retires_the_old_pause() {
        let cache = tempfile::tempdir().unwrap();
        let dir = cache.path();
        let device = json!({"state":"ready","code":4});
        interrupted_download(dir, &candidate(), true, Some("断网".into())).unwrap();
        for state in ["missing", "untrusted"] {
            let snapshot = json!({"state":state,"code":6});
            assert!(keep_cached(&recovered_download(dir, &snapshot), "check"));
        }
        let upgraded = json!({"state":"ready","code":5});
        assert!(!keep_cached(&recovered_download(dir, &upgraded), "check"));
        assert!(!keep_cached(&recovered_download(dir, &device), "check"));
    }
    fn item(code: u64) -> Value {
        json!({"abi":"arm64-v8a","version":"1.2.3","code":code,"minProtocol":1,"maxProtocol":2,
        "size":250,"sha256":"a".repeat(64),"installer_url":"https://example.org/test.apk"})
    }
    #[test]
    fn newest_compatible_only_no_downgrade_or_wrong_cpu() {
        let mut device = json!({"abi":"arm64-v8a","hostMin":1,"hostMax":1,"code":4});
        let mut x86 = item(9);
        x86["abi"] = json!("x86_64");
        let mut future = item(10);
        future["minProtocol"] = json!(2);
        let mut broken = item(12);
        broken["sha256"] = json!("ab/../cd");
        let list = [
            json!({"schema":1,"packages":[item(3),item(6),x86,future,broken]}),
            json!({"schema":1,"packages":[item(5)]}),
        ];
        assert_eq!(select(&list, &device).unwrap().code, 6);
        device["code"] = json!(6);
        assert!(select(&list, &device).is_none());
    }
}
