//! GitHub 仓库的 Skill 归档下载。按候选地址重试，支持进度、取消和大小限制。

use std::time::Duration;

use crate::error::AppError;

/// 内置默认 GitHub 加速镜像前缀列表（ghproxy 类，支持整仓 zip 下载）。
/// 域名可能失效——按序尝试，全部失败后回退 GitHub 直连。
const DEFAULT_MIRRORS: &[&str] = &[
    "https://ghfast.top",
    "https://gh-proxy.com",
    "https://ghproxy.net",
];

/// 单次下载大小上限（zip 归档）。
const MAX_DOWNLOAD_BYTES: u64 = 100 * 1024 * 1024;

fn client_with_proxy() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .build()
        .unwrap_or_default()
}

/// Direct client with system proxy disabled — fallback when the proxied path
/// fails (e.g. proxy settings point at a dead proxy).
fn client_direct() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .no_proxy()
        .build()
        .unwrap_or_default()
}

/// 优先使用链接里的分支，再尝试 main/master。镜像都不可用时直连 GitHub。
pub(crate) fn zip_urls_for_branch(owner: &str, repo: &str, branch: Option<&str>) -> Vec<String> {
    let mut branches: Vec<&str> = Vec::new();
    if let Some(b) = branch.filter(|b| !b.is_empty()) {
        branches.push(b);
    }
    for b in ["main", "master"] {
        if !branches.contains(&b) {
            branches.push(b);
        }
    }

    let mut urls = Vec::new();
    for mirror in DEFAULT_MIRRORS {
        for branch in &branches {
            urls.push(format!(
                "{mirror}/https://github.com/{owner}/{repo}/archive/refs/heads/{branch}.zip"
            ));
        }
    }
    // GitHub 直连兜底（走系统代理）
    for branch in &branches {
        urls.push(format!(
            "https://github.com/{}/{}/archive/refs/heads/{}.zip",
            owner, repo, branch
        ));
    }
    urls
}

/// GET a URL as raw bytes with a size cap, reporting progress and honouring
/// cancellation. `on_progress(received, expected_total)` is called as chunks
/// arrive (total 0 means the server sent no Content-Length). Cancellation is
/// checked between chunks AND during in-flight reads via `cancel_rx`, so a
/// stalled connection can be aborted immediately. A cancelled download returns
/// `AppError::Cancelled`.
async fn fetch_bytes_with_progress(
    url: &str,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    on_progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> Result<Vec<u8>, AppError> {
    use futures::StreamExt;

    let client = client_with_proxy();
    let mut resp = match client
        .get(url)
        .header("Cache-Control", "no-cache")
        .header("Pragma", "no-cache")
        .send()
        .await
        .map_err(|e| AppError::Network(format!("请求失败: {}", e)))
    {
        Ok(r) => r,
        Err(proxy_err) => match client_direct()
            .get(url)
            .header("Cache-Control", "no-cache")
            .header("Pragma", "no-cache")
            .send()
            .await
            .map_err(|e| AppError::Network(format!("请求失败: {}", e)))
        {
            Ok(r) => r,
            Err(direct_err) => {
                return Err(AppError::Network(format!(
                    "拉取失败: {}（走代理失败: {}）",
                    direct_err, proxy_err
                )))
            }
        },
    };
    resp = resp
        .error_for_status()
        .map_err(|e| AppError::Network(format!("请求失败: {}", e)))?;
    let total = resp.content_length().unwrap_or(0);
    if total > MAX_DOWNLOAD_BYTES {
        return Err(AppError::Other("文件超过大小上限，拒绝下载".into()));
    }
    let stream = resp.bytes_stream();
    futures::pin_mut!(stream);
    let mut buf: Vec<u8> = Vec::new();
    let mut received: u64 = 0;
    loop {
        let chunk = tokio::select! {
            chunk = stream.next() => chunk,
            _ = cancel_rx.changed() => {
                return Err(AppError::Cancelled("下载已取消".into()));
            }
        };
        let Some(chunk) = chunk else { break };
        let chunk = chunk.map_err(|e| AppError::Network(format!("下载中断: {}", e)))?;
        received += chunk.len() as u64;
        if received > MAX_DOWNLOAD_BYTES {
            return Err(AppError::Other("文件超过大小上限，拒绝下载".into()));
        }
        buf.extend_from_slice(&chunk);
        on_progress(received, total);
    }
    Ok(buf)
}

/// 取消后立即结束，不再尝试后续候选地址。
pub(crate) async fn download_first_with_progress(
    urls: &[String],
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    on_progress: impl Fn(u64, u64) + Send + Sync,
) -> Result<Vec<u8>, AppError> {
    let mut errors: Vec<String> = Vec::new();
    for url in urls {
        if *cancel_rx.borrow() {
            return Err(AppError::Cancelled("下载已取消".into()));
        }
        match fetch_bytes_with_progress(url, cancel_rx, &on_progress).await {
            Ok(bytes) => return Ok(bytes),
            Err(e @ AppError::Cancelled(_)) => return Err(e),
            Err(e) => errors.push(format!("{}: {}", url, e)),
        }
    }
    Err(AppError::Network(format!(
        "所有源都不可用（{}）",
        errors.join("；")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archives_prefer_requested_branch_and_fall_back_to_direct_downloads() {
        let urls = zip_urls_for_branch("o", "r", Some("feature"));
        assert_eq!(urls.len(), (DEFAULT_MIRRORS.len() + 1) * 3);
        assert!(urls[0].ends_with("/feature.zip"));
        assert_eq!(
            urls.last().unwrap(),
            "https://github.com/o/r/archive/refs/heads/master.zip"
        );
        assert_eq!(
            zip_urls_for_branch("o", "r", None),
            zip_urls_for_branch("o", "r", Some("main"))
        );
    }

    #[tokio::test]
    async fn download_with_progress_cancelled_before_request() {
        let (tx, mut rx) = tokio::sync::watch::channel(false);
        tx.send(true).unwrap();
        let urls = vec!["https://invalid.example/a.zip".to_string()];
        // 取消已置位：不发起任何请求，直接返回 Cancelled
        let err = download_first_with_progress(&urls, &mut rx, |_, _| {})
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Cancelled(_)));
    }
}
