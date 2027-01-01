//! 由插件提议的网页地址需要单独确认。不能继承浏览器会话，不能访问内网、
//! 跟随重定向，远端提取失败也不能自动改成本机读取。
use std::net::{IpAddr, SocketAddr};

use super::deepseek_api::RequestPolicy;
use super::{
    custom_fetcher, deepseek_fetcher, fetch_remote_with, is_private_url, is_private_v4,
    is_private_v6, make_chunk, parse_http_page, tavily_fetcher, Duration, FetchedPage,
    HttpFetchMode, OutputFormat, CONTENT_TYPE, MAX_OUTPUT_BYTES, TIMEOUT_SECS,
};
use crate::config::settings::ExperimentalSettings;
use crate::plugins::{PluginError, Result};

fn failed() -> PluginError {
    PluginError::Runtime("未能读取网页，请检查服务设置和公开网址。不会自动重试或切换服务。".into())
}

fn addresses_ok(addresses: &[SocketAddr]) -> bool {
    !addresses.is_empty()
        && addresses.iter().all(|item| match item.ip() {
            IpAddr::V4(ip) => !is_private_v4(ip),
            IpAddr::V6(ip) => !is_private_v6(ip),
        })
}

async fn public_page(raw: &str) -> Result<FetchedPage> {
    let url = url::Url::parse(raw).map_err(|_| failed())?;
    if is_private_url(&url) {
        return Err(PluginError::Denied("只能读取公开网页".into()));
    }
    // DNS 校验和连接使用同一批地址。HTTP Host 和 TLS 名称仍为用户确认的域名。
    let mut builder = RequestPolicy::Confirmed
        .client(Duration::from_secs(TIMEOUT_SECS))
        .no_proxy();
    if let Some(url::Host::Domain(host)) = url.host() {
        let addresses: Vec<_> =
            tokio::net::lookup_host((host, url.port_or_known_default().ok_or_else(failed)?))
                .await
                .map_err(|_| failed())?
                .collect();
        if !addresses_ok(&addresses) {
            return Err(PluginError::Denied(
                "网页地址没有可核对的公开网络目标".into(),
            ));
        }
        builder = builder.resolve_to_addrs(host, &addresses);
    }
    let response = builder
        .build()
        .map_err(|_| failed())?
        .get(url)
        .send()
        .await
        .map_err(|_| failed())?;
    let status = response.status();
    if !status.is_success() {
        return Err(failed());
    }
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mime = content_type.split(';').next().unwrap_or_default().trim();
    if !(mime.is_empty()
        || mime.starts_with("text/")
        || matches!(
            mime,
            "application/xhtml+xml" | "application/xml" | "application/json"
        ))
    {
        return Err(PluginError::Denied("网页读取只支持文本内容".into()));
    }
    let body = RequestPolicy::Confirmed
        .response_text(response, "web.fetch")
        .await
        .map_err(|_| failed())?;
    let page = parse_http_page(
        raw,
        OutputFormat::Markdown,
        status,
        raw.into(),
        content_type,
        body,
    );
    if page.challenge.is_some() || page.blank_content {
        return Err(failed());
    }
    Ok(page)
}

pub(in crate::agent::tools) fn plugin_query_meta(
    page: crate::agent::tools::plugin_web::PluginPage,
) -> serde_json::Value {
    let page = super::remote_page(
        &page.url,
        Some(page.title),
        page.text,
        super::WebBackend::Plugin,
        "text/plain",
    );
    super::page_metadata(&page, &make_chunk(&page.content, 0, MAX_OUTPUT_BYTES))
}

pub(in crate::agent::tools) async fn fetch_once(
    exp: &ExperimentalSettings,
    raw: &str,
    credentials: &crate::config::keychain::WebCredentials,
) -> Result<(String, serde_json::Value)> {
    let format = OutputFormat::Markdown;
    let page = match exp.http_fetch_mode {
        HttpFetchMode::Browser | HttpFetchMode::Html => {
            tokio::time::timeout(Duration::from_secs(TIMEOUT_SECS), public_page(raw))
                .await
                .map_err(|_| failed())??
        }
        mode => {
            let search = exp.web_search_v2.provider;
            let custom = exp.http_fetch_custom.clone();
            let approved = credentials.clone();
            let fetcher = tokio::task::spawn_blocking(move || {
                approved.read(|| match mode {
                    HttpFetchMode::Deepseek => deepseek_fetcher(format),
                    HttpFetchMode::Tavily => tavily_fetcher(format, search),
                    HttpFetchMode::Custom => custom_fetcher(&custom, format),
                    _ => unreachable!(),
                })
            })
            .await
            .map_err(|_| failed())?
            .map_err(|_| failed())?;
            credentials.verify().map_err(|_| failed())?;
            let page = fetch_remote_with(&fetcher, raw, RequestPolicy::Confirmed)
                .await
                .map_err(|_| failed())?;
            let secret = fetcher.api_key.trim();
            if !secret.is_empty()
                && (page.content.contains(secret)
                    || page.title.as_ref().is_some_and(|s| s.contains(secret)))
            {
                return Err(failed());
            }
            page
        }
    };
    let chunk = make_chunk(&page.content, 0, MAX_OUTPUT_BYTES);
    let metadata = super::page_metadata(&page, &chunk);
    Ok((chunk.content, metadata))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_service_web_rejects_mixed_and_mapped_private_dns_answers() {
        let public = "203.0.113.8:80".parse().unwrap();
        assert!(addresses_ok(&[public]));
        assert!(!addresses_ok(&[]));
        for address in [
            "127.0.0.1:80",
            "169.254.169.254:80",
            "[::ffff:10.0.0.1]:80",
            "[fd00::1]:80",
        ] {
            assert!(!addresses_ok(&[public, address.parse().unwrap()]));
        }
    }
}
