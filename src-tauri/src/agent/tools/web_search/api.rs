//! Independent search-engine HTTP APIs (not OpenAI chat format).

use reqwest::Client;
use serde::Deserialize;
use std::time::Duration;

use crate::agent::tools::deepseek_api::{self, RequestPolicy};
use crate::agent::tools::web_result::truncate_error_body as truncate_err;
use crate::config::settings::{CustomSearchApi, SearchApiProtocol, WebSearchApiProvider};
use crate::error::AppError;

use super::types::{SearchOutcome, SearchResult};

const TIMEOUT_SECS: u64 = 20;

const BRAVE_URL: &str = "https://api.search.brave.com/res/v1/web/search";
const TAVILY_URL: &str = "https://api.tavily.com/search";
const KEENABLE_URL: &str = "https://api.keenable.ai/v1/search";
/// Keenable 的免 Key 入口：另一条路径，靠 `X-Keenable-Title` 认应用（不需要 Key）。
const KEENABLE_PUBLIC_URL: &str = "https://api.keenable.ai/v1/search/public";

/// Which search API to call: a built-in vendor, or the user's own endpoint.
#[derive(Debug, Clone, Default)]
pub struct ApiSearchTarget {
    pub provider: WebSearchApiProvider,
    /// Only consulted when `provider` is [`WebSearchApiProvider::Custom`].
    pub custom: CustomSearchApi,
}

/// Whether this target must carry a key.
///
/// Three ways to run without one: a self-hosted endpoint that never authenticates,
/// Tavily's keyless access mode (same URL, extra header), and Keenable's public
/// route (a different path). Brave and DeepSeek always need their key.
fn requires_api_key(provider: WebSearchApiProvider) -> bool {
    matches!(
        provider,
        WebSearchApiProvider::Brave | WebSearchApiProvider::Deepseek
    )
}

pub async fn search(
    target: &ApiSearchTarget,
    api_key: &str,
    query: &str,
    max_results: usize,
) -> Result<SearchOutcome, AppError> {
    search_with(RequestPolicy::Agent, target, api_key, query, max_results).await
}

pub(super) async fn search_with(
    policy: RequestPolicy,
    target: &ApiSearchTarget,
    api_key: &str,
    query: &str,
    max_results: usize,
) -> Result<SearchOutcome, AppError> {
    if requires_api_key(target.provider) && api_key.trim().is_empty() {
        return Err(AppError::Agent(
            "search API key is not configured; set it in Settings → Agent tools".into(),
        ));
    }

    match target.provider {
        WebSearchApiProvider::Brave => {
            search_brave(
                policy,
                BRAVE_URL,
                "api:brave",
                "Brave search",
                api_key,
                query,
                max_results,
            )
            .await
        }
        WebSearchApiProvider::Tavily => {
            search_tavily(
                policy,
                TAVILY_URL,
                "api:tavily",
                "Tavily search",
                api_key,
                query,
                max_results,
            )
            .await
        }
        WebSearchApiProvider::Deepseek => {
            search_deepseek(policy, None, "api:deepseek", api_key, query, max_results).await
        }
        WebSearchApiProvider::Keenable => {
            search_keenable(
                policy,
                KEENABLE_URL,
                KEENABLE_PUBLIC_URL,
                api_key,
                query,
                max_results,
            )
            .await
        }
        WebSearchApiProvider::Custom => {
            let url = validate_custom_url(&target.custom.url)?;
            let (label, who) = ("api:custom", "custom search API");
            match target.custom.protocol {
                SearchApiProtocol::Brave => {
                    search_brave(policy, &url, label, who, api_key, query, max_results).await
                }
                SearchApiProtocol::Tavily => {
                    search_tavily(policy, &url, label, who, api_key, query, max_results).await
                }
                SearchApiProtocol::Deepseek => {
                    search_deepseek(policy, Some(&url), label, api_key, query, max_results).await
                }
            }
        }
    }
}

/// See [`deepseek_api::validate_endpoint_url`]; the search flavour of the error text.
pub(crate) fn validate_custom_url(raw: &str) -> Result<String, AppError> {
    deepseek_api::validate_endpoint_url(raw, "custom search API")
}

fn http_client(policy: RequestPolicy) -> Result<Client, AppError> {
    policy
        .client(Duration::from_secs(TIMEOUT_SECS))
        .build()
        .map_err(|e| AppError::Agent(format!("failed to create HTTP client: {}", e)))
}

/// Brave Search protocol: `GET <url>?q=&count=`, key in `X-Subscription-Token`,
/// hits under `web.results[]`.
async fn search_brave(
    policy: RequestPolicy,
    url: &str,
    provider: &'static str,
    who: &str,
    api_key: &str,
    query: &str,
    max_results: usize,
) -> Result<SearchOutcome, AppError> {
    #[derive(Debug, Deserialize)]
    struct BraveResponse {
        #[serde(default)]
        web: Option<BraveWeb>,
    }
    #[derive(Debug, Deserialize)]
    struct BraveWeb {
        #[serde(default)]
        results: Vec<BraveItem>,
    }
    #[derive(Debug, Deserialize)]
    struct BraveItem {
        title: Option<String>,
        url: Option<String>,
        description: Option<String>,
    }

    let client = http_client(policy)?;

    let count = max_results.clamp(1, 20);
    let mut request = client
        .get(url)
        .header("Accept", "application/json")
        .query(&[("q", query), ("count", &count.to_string())]);
    if !api_key.trim().is_empty() {
        request = request.header("X-Subscription-Token", api_key.trim());
    }
    let resp = request
        .send()
        .await
        .map_err(|e| AppError::Agent(format!("{} request failed: {}", who, e)))?;

    let status = resp.status();
    let body = policy.response_text(resp, who).await?;

    if !status.is_success() {
        return Err(AppError::Agent(format!(
            "{} HTTP {}: {}",
            who,
            status,
            truncate_err(&body)
        )));
    }

    let parsed: BraveResponse = serde_json::from_str(&body)
        .map_err(|e| AppError::Agent(format!("invalid {} response: {}", who, e)))?;

    let results = map_brave_items(
        parsed
            .web
            .map(|w| w.results)
            .unwrap_or_default()
            .into_iter()
            .map(|item| (item.title, item.url, item.description)),
        max_results,
    );

    Ok(SearchOutcome {
        provider,
        results,
        // A search API either answers with results or fails outright; it never
        // hands back a verification interstitial.
        interception: None,
    })
}

/// Tavily protocol: `POST <url>` with the key in the body's `api_key`, hits under
/// `results[]` with `content` as the snippet. Without a key the official endpoint
/// accepts `X-Tavily-Access-Mode: keyless` (free, rate-limited). Self-hosted
/// endpoints never get that header.
async fn search_tavily(
    policy: RequestPolicy,
    url: &str,
    provider: &'static str,
    who: &str,
    api_key: &str,
    query: &str,
    max_results: usize,
) -> Result<SearchOutcome, AppError> {
    #[derive(Debug, Deserialize)]
    struct TavilyResponse {
        #[serde(default)]
        results: Vec<TavilyItem>,
    }
    #[derive(Debug, Deserialize)]
    struct TavilyItem {
        title: Option<String>,
        url: Option<String>,
        content: Option<String>,
    }

    let client = http_client(policy)?;
    let keyless = api_key.trim().is_empty();

    let mut payload = serde_json::json!({
        "query": query,
        "max_results": max_results.clamp(1, 20),
        "include_answer": false,
        "search_depth": "basic",
    });
    // Only include the key field when there actually is one; a self-hosted
    // endpoint must not receive an empty credential field either.
    if !keyless {
        payload["api_key"] = serde_json::Value::String(api_key.trim().to_string());
    }

    let mut request = client.post(url).header("Content-Type", "application/json");
    // Keyless mode: only the official endpoint supports it.
    if keyless && provider == "api:tavily" {
        request = request.header("X-Tavily-Access-Mode", "keyless");
    }
    let resp = request
        .json(&payload)
        .send()
        .await
        .map_err(|e| AppError::Agent(format!("{} request failed: {}", who, e)))?;

    let status = resp.status();
    let body = policy.response_text(resp, who).await?;

    if !status.is_success() {
        return Err(AppError::Agent(format!(
            "{} HTTP {}: {}",
            who,
            status,
            truncate_err(&body)
        )));
    }

    let parsed: TavilyResponse = serde_json::from_str(&body)
        .map_err(|e| AppError::Agent(format!("invalid {} response: {}", who, e)))?;

    let results = map_tavily_items(
        parsed
            .results
            .into_iter()
            .map(|item| (item.title, item.url, item.content)),
        max_results,
    );

    Ok(SearchOutcome {
        provider,
        results,
        interception: None,
    })
}

/// Keenable protocol: `POST <url>` with the key in `X-API-Key`, hits under
/// `results[]` with the page text in `snippet`.
///
/// Without a key it switches to the public route (a different path) and identifies
/// the app with `X-Keenable-Title` instead — free, but rate-limited per IP.
async fn search_keenable(
    policy: RequestPolicy,
    url: &str,
    public_url: &str,
    api_key: &str,
    query: &str,
    max_results: usize,
) -> Result<SearchOutcome, AppError> {
    #[derive(Debug, Deserialize)]
    struct KeenableResponse {
        #[serde(default)]
        results: Vec<KeenableItem>,
    }
    #[derive(Debug, Deserialize)]
    struct KeenableItem {
        title: Option<String>,
        url: Option<String>,
        snippet: Option<String>,
    }

    let who = "Keenable search";
    let client = http_client(policy)?;
    let keyless = api_key.trim().is_empty();
    let payload = serde_json::json!({
        "query": query,
        "max_results": max_results.clamp(1, 20),
        // Default snippets can run to thousands of chars; the tool caps its own
        // output at 16 KB, so bound each snippet instead of truncating mid-list.
        "snippet_max_length": 400,
    });
    let mut request = client
        .post(if keyless { public_url } else { url })
        .header("Content-Type", "application/json")
        // The app name is what identifies a keyless caller; harmless on the keyed
        // route too, where it only tells Keenable which client sent the request.
        .header("X-Keenable-Title", "Marcel_ssh");
    if !keyless {
        request = request.header("X-API-Key", api_key.trim());
    }
    let resp = request
        .json(&payload)
        .send()
        .await
        .map_err(|e| AppError::Agent(format!("{} request failed: {}", who, e)))?;

    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        // 不透传鉴权响应正文，避免服务端回显凭据。免 Key 接口失败不能误报为 Key 损坏。
        let hint = if keyless {
            "本次使用免 Key 接口，未发送 API Key。请稍后重试，或在搜索设置中填写 Keenable API Key。"
        } else {
            "Keenable 未接受已保存的 API Key。请在搜索设置中重新填写，或清除后使用免 Key 接口。"
        };
        return Err(AppError::Agent(format!("{who} HTTP {status}：{hint}")));
    }
    let body = policy.response_text(resp, who).await?;

    if !status.is_success() {
        return Err(AppError::Agent(format!(
            "{} HTTP {}: {}",
            who,
            status,
            truncate_err(&body)
        )));
    }

    let parsed: KeenableResponse = serde_json::from_str(&body)
        .map_err(|e| AppError::Agent(format!("invalid {} response: {}", who, e)))?;

    // Same (title, url, text) shape as Tavily's results.
    let results = map_tavily_items(
        parsed
            .results
            .into_iter()
            .map(|item| (item.title, item.url, item.snippet)),
        max_results,
    );

    Ok(SearchOutcome {
        provider: "api:keenable",
        results,
        interception: None,
    })
}

// ── DeepSeek ────────────────────────────────────────────────────────────────
// https://api-docs.deepseek.com/zh-cn/guides/search
//
// Auth, retry and error mapping are shared with `http_get`'s DeepSeek fetch in
// `deepseek_api`. The key is the DeepSeek tools slot, not the Brave/Tavily one
// (the caller picks it: `search_api_key` in the parent module).

/// The API rejects queries longer than 128 Unicode characters with a 400.
const DEEPSEEK_MAX_QUERY_CHARS: usize = 128;
/// The API accepts 1..=50; the tool never asks for more than 10 anyway.
const DEEPSEEK_MAX_COUNT: usize = 50;

#[derive(Debug, Deserialize)]
struct DeepseekResponse {
    #[serde(default)]
    results: Vec<DeepseekItem>,
}

#[derive(Debug, Deserialize)]
struct DeepseekItem {
    title: Option<String>,
    url: Option<String>,
    /// ~100–200 chars, written for UI display.
    snippet: Option<String>,
    /// ~600–800 chars, written for a model to read.
    summary: Option<String>,
    /// RFC 3339 in UTC, or null when unknown.
    date: Option<String>,
}

/// DeepSeek protocol: `POST <url>` with a Bearer key, hits under `results[]`.
/// `custom_url == None` is the official endpoint; `Some` is a user-supplied one that
/// speaks the same protocol (no vendor-specific hints, optional key, and no 128-char
/// query cap — that limit is the official service's, not the protocol's).
async fn search_deepseek(
    policy: RequestPolicy,
    custom_url: Option<&str>,
    provider: &'static str,
    api_key: &str,
    query: &str,
    max_results: usize,
) -> Result<SearchOutcome, AppError> {
    // `need_content` stays at its default (false): `web_search` returns pointers,
    // and full pages are `http_get`'s job.
    let payload = serde_json::json!({
        "query": if custom_url.is_none() { clamp_deepseek_query(query) } else { query.to_string() },
        "count": max_results.clamp(1, DEEPSEEK_MAX_COUNT),
    });
    let timeout = Duration::from_secs(TIMEOUT_SECS);
    let body = policy
        .post(
            custom_url,
            "search",
            "custom search API",
            api_key,
            &payload,
            timeout,
        )
        .await?;

    Ok(SearchOutcome {
        provider,
        results: parse_deepseek_response(&body, max_results)?,
        interception: None,
    })
}

/// The API rejects over-long queries outright; a shortened query still finds
/// something, an error finds nothing.
fn clamp_deepseek_query(query: &str) -> String {
    match query.char_indices().nth(DEEPSEEK_MAX_QUERY_CHARS) {
        Some((byte_idx, _)) => query[..byte_idx].trim_end().to_string(),
        None => query.to_string(),
    }
}

fn parse_deepseek_response(body: &str, max_results: usize) -> Result<Vec<SearchResult>, AppError> {
    let parsed: DeepseekResponse = serde_json::from_str(body)
        .map_err(|e| AppError::Agent(format!("invalid DeepSeek response: {}", e)))?;
    Ok(map_deepseek_items(parsed.results, max_results))
}

fn map_deepseek_items(items: Vec<DeepseekItem>, max_results: usize) -> Vec<SearchResult> {
    items
        .into_iter()
        .filter_map(|item| {
            let title = item.title.unwrap_or_default().trim().to_string();
            let url = item.url.unwrap_or_default().trim().to_string();
            if title.is_empty() || url.is_empty() {
                return None;
            }
            // The long summary is what makes a result usable without a follow-up
            // `http_get`; the short snippet is the fallback when it is missing.
            let snippet = [item.summary, item.snippet]
                .into_iter()
                .flatten()
                .map(|s| s.trim().to_string())
                .find(|s| !s.is_empty())
                .unwrap_or_default();
            Some(SearchResult {
                title,
                url,
                snippet,
                date: item.date.as_deref().and_then(short_date),
            })
        })
        .take(max_results)
        .collect()
}

/// `2026-06-01T00:00:00+00:00` → `2026-06-01`. Anything that does not start with
/// a calendar-shaped date is dropped rather than shown half-parsed.
fn short_date(raw: &str) -> Option<String> {
    let head = raw.trim().get(..10)?;
    let b = head.as_bytes();
    let shaped = b.iter().enumerate().all(|(i, c)| match i {
        4 | 7 => *c == b'-',
        _ => c.is_ascii_digit(),
    });
    shaped.then(|| head.to_string())
}

fn map_brave_items<I>(items: I, max_results: usize) -> Vec<SearchResult>
where
    I: IntoIterator<Item = (Option<String>, Option<String>, Option<String>)>,
{
    items
        .into_iter()
        .filter_map(|(title, url, description)| {
            let title = title.unwrap_or_default().trim().to_string();
            let url = url.unwrap_or_default().trim().to_string();
            if title.is_empty() || url.is_empty() {
                return None;
            }
            Some(SearchResult {
                title,
                url,
                snippet: description.unwrap_or_default(),
                date: None,
            })
        })
        .take(max_results)
        .collect()
}

fn map_tavily_items<I>(items: I, max_results: usize) -> Vec<SearchResult>
where
    I: IntoIterator<Item = (Option<String>, Option<String>, Option<String>)>,
{
    items
        .into_iter()
        .filter_map(|(title, url, content)| {
            let title = title.unwrap_or_default().trim().to_string();
            let url = url.unwrap_or_default().trim().to_string();
            if title.is_empty() || url.is_empty() {
                return None;
            }
            Some(SearchResult {
                title,
                url,
                snippet: content.unwrap_or_default(),
                date: None,
            })
        })
        .take(max_results)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::settings::WebSearchApiProvider;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn builtin(provider: WebSearchApiProvider) -> ApiSearchTarget {
        ApiSearchTarget {
            provider,
            custom: CustomSearchApi::default(),
        }
    }

    fn custom(url: &str, protocol: SearchApiProtocol) -> ApiSearchTarget {
        ApiSearchTarget {
            provider: WebSearchApiProvider::Custom,
            custom: CustomSearchApi {
                url: url.to_string(),
                protocol,
            },
        }
    }

    /// Answers one request with `status`/`body` and records the raw request.
    fn serve_once(status: u16, body: &'static str) -> (String, Arc<Mutex<String>>) {
        serve_once_at("/search", status, body)
    }

    /// Same, but the recorded request must arrive on `path` — lets a test tell the
    /// keyed route and the public route apart (they differ only by path).
    fn serve_once_at(path: &str, status: u16, body: &'static str) -> (String, Arc<Mutex<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let seen = Arc::new(Mutex::new(String::new()));
        let seen_in_thread = Arc::clone(&seen);
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = vec![0u8; 16384];
            let n = stream.read(&mut buf).unwrap_or(0);
            *seen_in_thread.lock().unwrap() = String::from_utf8_lossy(&buf[..n]).into_owned();
            let reply = format!(
                "HTTP/1.1 {} X
Content-Type: application/json
Content-Length: {}
Connection: close

{}",
                status,
                body.len(),
                body
            );
            let _ = stream.write_all(reply.as_bytes());
        });
        (format!("http://{}{}", addr, path), seen)
    }

    #[tokio::test]
    async fn api_brave_mode_requires_key() {
        let err = search(&builtin(WebSearchApiProvider::Brave), "  ", "q", 5)
            .await
            .expect_err("empty key");
        let msg = err.to_string();
        assert!(
            msg.to_ascii_lowercase().contains("key"),
            "expected key error, got {msg}"
        );
    }

    #[tokio::test]
    async fn api_tavily_mode_without_key_uses_keyless() {
        let body = r#"{"results":[]}"#;
        let (url, seen) = serve_once(200, body);
        let outcome = search_tavily(
            RequestPolicy::Agent,
            &url,
            "api:tavily",
            "Tavily search",
            "",
            "q",
            5,
        )
        .await
        .expect("keyless answer");
        assert_eq!(outcome.provider, "api:tavily");
        let request = seen.lock().unwrap().clone();
        assert!(
            request
                .to_ascii_lowercase()
                .contains("x-tavily-access-mode: keyless"),
            "{request}"
        );
    }

    #[test]
    fn key_requirement_by_provider() {
        use WebSearchApiProvider::{Brave, Deepseek, Keenable, Tavily};

        // Only Brave and DeepSeek have no keyless route.
        assert!(requires_api_key(Brave));
        assert!(requires_api_key(Deepseek));
        // Tavily: same URL + keyless header. Keenable: public path. Custom: may be open.
        assert!(!requires_api_key(Tavily));
        assert!(!requires_api_key(Keenable));
        assert!(!requires_api_key(WebSearchApiProvider::Custom));
    }

    #[tokio::test]
    async fn tavily_without_key_sends_keyless_header() {
        let body = r#"{"results":[{"title":"T","url":"https://t.example","content":"page text"}]}"#;
        let (url, seen) = serve_once(200, body);
        let outcome = search_tavily(
            RequestPolicy::Agent,
            &url,
            "api:tavily",
            "Tavily search",
            "",
            "q",
            5,
        )
        .await
        .expect("keyless answer");
        assert_eq!(outcome.provider, "api:tavily");
        assert_eq!(outcome.results.len(), 1);
        assert_eq!(outcome.results[0].snippet, "page text");
        let request = seen.lock().unwrap().clone();
        let lower = request.to_ascii_lowercase();
        assert!(
            lower.contains("x-tavily-access-mode: keyless\r\n"),
            "{request}"
        );
        assert!(!request.contains("api_key"), "{request}");
        assert!(!lower.contains("authorization:"), "{request}");
    }

    #[tokio::test]
    async fn tavily_with_a_key_does_not_use_keyless_mode() {
        let body = r#"{"results":[]}"#;
        let (url, seen) = serve_once(200, body);
        let _ = search_tavily(
            RequestPolicy::Agent,
            &url,
            "api:tavily",
            "Tavily search",
            " tv-key ",
            "q",
            5,
        )
        .await
        .expect("keyed answer");
        let request = seen.lock().unwrap().clone();
        let lower = request.to_ascii_lowercase();
        assert!(
            !lower.contains("x-tavily-access-mode"),
            "keyed call must not opt into keyless: {request}"
        );
        assert!(request.contains(r#""api_key":"tv-key""#), "{request}");
    }

    #[tokio::test]
    async fn api_keenable_without_key_uses_the_public_route() {
        let body = r#"{"results":[{"title":"K","url":"https://k.example","snippet":"page text"}]}"#;
        let (public_url, seen) = serve_once_at("/v1/search/public", 200, body);
        // The keyed URL is a dead port: if the code took that branch the call would
        // fail instead of answering, so the outcome proves which route was used.
        let outcome = search_keenable(
            RequestPolicy::Agent,
            "http://127.0.0.1:1/v1/search",
            &public_url,
            "",
            "q",
            5,
        )
        .await
        .expect("keyless answer");
        assert_eq!(outcome.provider, "api:keenable");
        assert_eq!(outcome.results.len(), 1);
        let request = seen.lock().unwrap().clone();
        assert!(request.starts_with("POST /v1/search/public "), "{request}");
        let lower = request.to_ascii_lowercase();
        assert!(
            lower.contains("x-keenable-title: marcel_ssh\r\n"),
            "{request}"
        );
        assert!(!lower.contains("x-api-key"), "{request}");
    }

    #[tokio::test]
    async fn keenable_sends_the_key_header_and_maps_snippets() {
        let body = r#"{"query":"q","results":[{"title":"K","url":"https://k.example","description":"","snippet":"page text"},{"title":"","url":"https://skip.example","snippet":"x"}]}"#;
        let (url, seen) = serve_once_at("/v1/search", 200, body);
        let outcome = search_keenable(
            RequestPolicy::Agent,
            &url,
            "http://127.0.0.1:1/v1/search/public",
            " kn-key ",
            "rust ssh",
            30,
        )
        .await
        .expect("keenable answer");
        assert_eq!(outcome.provider, "api:keenable");
        assert_eq!(outcome.results.len(), 1);
        assert_eq!(outcome.results[0].url, "https://k.example");
        assert_eq!(outcome.results[0].snippet, "page text");
        let request = seen.lock().unwrap().clone();
        assert!(request.starts_with("POST /v1/search "), "{request}");
        let lower = request.to_ascii_lowercase();
        assert!(lower.contains("x-api-key: kn-key\r\n"), "{request}");
        assert!(
            lower.contains("x-keenable-title: marcel_ssh\r\n"),
            "{request}"
        );
        assert!(request.contains(r#""query":"rust ssh""#), "{request}");
        assert!(request.contains(r#""max_results":20"#), "{request}");
        assert!(request.contains(r#""snippet_max_length":400"#), "{request}");
    }

    #[tokio::test]
    async fn keenable_http_errors_name_keenable() {
        let (url, _) = serve_once(401, r#"{"detail":"invalid key"}"#);
        let err = search_keenable(
            RequestPolicy::Agent,
            &url,
            "http://127.0.0.1:1/v1/search/public",
            "bad",
            "q",
            5,
        )
        .await
        .expect_err("401");
        let msg = err.to_string();
        assert!(msg.contains("Keenable search HTTP 401"), "{msg}");
        assert!(
            msg.contains("已保存的") && msg.contains("重新填写"),
            "{msg}"
        );
        assert!(!msg.contains("invalid key"));
        let (public, _) = serve_once(401, r#"{"detail":"invalid key"}"#);
        let err = search_keenable(
            RequestPolicy::Agent,
            "http://127.0.0.1:1",
            &public,
            "",
            "q",
            5,
        )
        .await
        .expect_err("401");
        assert!(err.to_string().contains("免 Key"));
    }

    #[tokio::test]
    async fn api_deepseek_mode_requires_key() {
        let err = search(&builtin(WebSearchApiProvider::Deepseek), " ", "q", 5)
            .await
            .expect_err("empty key");
        let msg = err.to_string();
        assert!(
            msg.to_ascii_lowercase().contains("key"),
            "expected key error, got {msg}"
        );
    }

    #[tokio::test]
    async fn custom_mode_without_a_url_says_so() {
        let err = search(&custom("  ", SearchApiProtocol::Brave), "k", "q", 5)
            .await
            .expect_err("no url");
        assert!(err.to_string().contains("URL is not configured"), "{err}");
    }

    #[test]
    fn custom_url_must_be_plain_http_without_credentials() {
        assert_eq!(
            validate_custom_url("  https://search.example.com/v1/search?x=1 ").unwrap(),
            "https://search.example.com/v1/search?x=1"
        );
        assert!(validate_custom_url("http://127.0.0.1:8080/search").is_ok());
        for bad in [
            "",
            "search.example.com/search",
            "ftp://example.com/x",
            "file:///etc/passwd",
            "https://user:pass@example.com/search",
            "https://user@example.com/search",
            "https://",
        ] {
            assert!(
                validate_custom_url(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
    }

    #[tokio::test]
    async fn custom_brave_protocol_sends_the_token_header_only_when_there_is_a_key() {
        let body =
            r#"{"web":{"results":[{"title":"A","url":"https://a.example","description":"da"}]}}"#;
        let (url, seen) = serve_once(200, body);
        let outcome = search(
            &custom(&url, SearchApiProtocol::Brave),
            " tok-1 ",
            "rust async",
            3,
        )
        .await
        .expect("brave-shaped answer");
        assert_eq!(outcome.provider, "api:custom");
        assert_eq!(outcome.results[0].title, "A");
        assert_eq!(outcome.results[0].snippet, "da");
        let request = seen.lock().unwrap().to_ascii_lowercase();
        assert!(
            request.starts_with("get /search?q=rust+async&count=3 ")
                || request.starts_with("get /search?q=rust%20async&count=3 "),
            "{request}"
        );
        assert!(
            request.contains("x-subscription-token: tok-1\r\n"),
            "{request}"
        );

        let (url, seen) = serve_once(200, body);
        search(&custom(&url, SearchApiProtocol::Brave), "", "q", 3)
            .await
            .expect("keyless");
        assert!(!seen
            .lock()
            .unwrap()
            .to_ascii_lowercase()
            .contains("x-subscription-token"));
    }

    #[tokio::test]
    async fn custom_tavily_protocol_puts_the_key_in_the_body_only_when_there_is_one() {
        let body = r#"{"results":[{"title":"T","url":"https://t.example","content":"ct"}]}"#;
        let (url, seen) = serve_once(200, body);
        let outcome = search(&custom(&url, SearchApiProtocol::Tavily), "tv-key", "q", 4)
            .await
            .expect("tavily-shaped answer");
        assert_eq!(outcome.provider, "api:custom");
        assert_eq!(outcome.results[0].snippet, "ct");
        let request = seen.lock().unwrap().clone();
        assert!(request.starts_with("POST /search "), "{request}");
        assert!(request.contains(r#""api_key":"tv-key""#), "{request}");
        assert!(request.contains(r#""max_results":4"#), "{request}");

        let (url, seen) = serve_once(200, body);
        search(&custom(&url, SearchApiProtocol::Tavily), "", "q", 4)
            .await
            .expect("keyless");
        assert!(!seen.lock().unwrap().contains("api_key"));
    }

    #[tokio::test]
    async fn custom_deepseek_protocol_uses_bearer_dates_and_does_not_clamp_the_query() {
        let body = r#"{"results":[{"title":"D","url":"https://d.example","summary":"long","snippet":"short","date":"2026-06-01T00:00:00+00:00"}]}"#;
        let long_query = "q".repeat(300);
        let (url, seen) = serve_once(200, body);
        let outcome = search(
            &custom(&url, SearchApiProtocol::Deepseek),
            "ds-key",
            &long_query,
            5,
        )
        .await
        .expect("deepseek-shaped answer");
        assert_eq!(outcome.provider, "api:custom");
        assert_eq!(outcome.results[0].snippet, "long");
        assert_eq!(outcome.results[0].date.as_deref(), Some("2026-06-01"));
        let request = seen.lock().unwrap().clone();
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer ds-key\r\n"),
            "{request}"
        );
        assert!(
            request.contains(&long_query),
            "a custom endpoint's own limits are not ours to apply"
        );

        let (url, seen) = serve_once(200, body);
        search(&custom(&url, SearchApiProtocol::Deepseek), "", "q", 5)
            .await
            .expect("keyless");
        assert!(!seen
            .lock()
            .unwrap()
            .to_ascii_lowercase()
            .contains("authorization"));
    }

    /// An error from someone else's service must not be dressed up as DeepSeek's
    /// ("use your DeepSeek API key", "top up your DeepSeek balance").
    #[tokio::test]
    async fn custom_errors_name_the_custom_api_not_a_vendor() {
        for protocol in [
            SearchApiProtocol::Brave,
            SearchApiProtocol::Tavily,
            SearchApiProtocol::Deepseek,
        ] {
            let (url, _) = serve_once(401, r#"{"error":{"message":"bad token"}}"#);
            let err = search(&custom(&url, protocol), "k", "q", 3)
                .await
                .expect_err("401")
                .to_string();
            assert!(err.contains("custom search API"), "{protocol:?}: {err}");
            assert!(err.contains("401"), "{protocol:?}: {err}");
            assert!(!err.contains("DeepSeek"), "{protocol:?}: {err}");
        }
    }

    /// The sample response from the official docs, verbatim.
    const DEEPSEEK_SAMPLE: &str = r#"{
      "results": [
        {
          "rerank_score": 2.4,
          "title": "DeepSeek V4 模型发布",
          "url": "https://example.com/deepseek-v4",
          "snippet": "DeepSeek V4 已上线，支持工具调用与长上下文。",
          "summary": "DeepSeek 发布了 V4 模型。此次发布改进了工具调用与长上下文能力，适合 Agent 工作流。",
          "content": "",
          "site_name": "Example News",
          "site_icon": "https://example.com/favicon.ico",
          "date": "2026-06-01T00:00:00+00:00",
          "authority": 3
        }
      ]
    }"#;

    #[test]
    fn deepseek_response_prefers_summary_and_keeps_the_date() {
        let results = parse_deepseek_response(DEEPSEEK_SAMPLE, 8).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].title, "DeepSeek V4 模型发布");
        assert_eq!(results[0].url, "https://example.com/deepseek-v4");
        assert!(results[0].snippet.starts_with("DeepSeek 发布了 V4"));
        assert_eq!(results[0].date.as_deref(), Some("2026-06-01"));
    }

    #[test]
    fn deepseek_snippet_is_the_fallback_when_summary_is_absent_or_blank() {
        let body = r#"{"results":[
            {"title":"A","url":"https://a.example","snippet":"short a","summary":"  ","date":null},
            {"title":"B","url":"https://b.example","snippet":"short b"}
        ]}"#;
        let results = parse_deepseek_response(body, 8).unwrap();
        assert_eq!(results[0].snippet, "short a");
        assert_eq!(results[0].date, None);
        assert_eq!(results[1].snippet, "short b");
    }

    #[test]
    fn deepseek_skips_incomplete_items_and_respects_max() {
        let body = r#"{"results":[
            {"title":"A","url":"https://a.example","summary":"sa"},
            {"title":"","url":"https://blank.example","summary":"x"},
            {"title":"C","summary":"no url"},
            {"title":"D","url":"https://d.example","summary":"sd"},
            {"title":"E","url":"https://e.example","summary":"se"}
        ]}"#;
        let results = parse_deepseek_response(body, 2).unwrap();
        let titles: Vec<_> = results.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, ["A", "D"]);
    }

    #[test]
    fn deepseek_empty_results_is_not_an_error() {
        assert!(parse_deepseek_response(r#"{"results":[]}"#, 5)
            .unwrap()
            .is_empty());
        assert!(parse_deepseek_response("{}", 5).unwrap().is_empty());
        assert!(parse_deepseek_response("not json", 5).is_err());
    }

    #[test]
    fn short_date_keeps_only_calendar_shaped_prefixes() {
        assert_eq!(
            short_date("2026-06-01T00:00:00+00:00").as_deref(),
            Some("2026-06-01")
        );
        assert_eq!(short_date("2026-06-01").as_deref(), Some("2026-06-01"));
        assert_eq!(short_date(""), None);
        assert_eq!(short_date("June 1st"), None);
        assert_eq!(short_date("2026/06/01"), None);
        // A multi-byte char straddling byte 10 must not panic.
        assert_eq!(short_date("二〇二六年六月一日"), None);
    }

    #[test]
    fn deepseek_query_is_cut_to_128_chars_on_a_char_boundary() {
        let short = "DeepSeek 搜索";
        assert_eq!(clamp_deepseek_query(short), short);

        let long: String = "搜".repeat(300);
        let cut = clamp_deepseek_query(&long);
        assert_eq!(cut.chars().count(), DEEPSEEK_MAX_QUERY_CHARS);

        // Exactly at the limit is untouched; a trailing space at the cut is dropped.
        let exact: String = "a".repeat(DEEPSEEK_MAX_QUERY_CHARS);
        assert_eq!(clamp_deepseek_query(&exact), exact);
        let spaced = format!("{} tail", "a".repeat(DEEPSEEK_MAX_QUERY_CHARS - 1));
        assert!(!clamp_deepseek_query(&spaced).ends_with(' '));
    }

    #[test]
    fn map_brave_items_skips_incomplete_and_respects_max() {
        let items = vec![
            (
                Some("A".into()),
                Some("https://a.example".into()),
                Some("sa".into()),
            ),
            (Some("B".into()), None, Some("sb".into())),
            (
                Some("C".into()),
                Some("https://c.example".into()),
                Some("sc".into()),
            ),
            (
                Some("D".into()),
                Some("https://d.example".into()),
                Some("sd".into()),
            ),
        ];
        let results = map_brave_items(items, 2);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].title, "A");
        assert_eq!(results[1].title, "C");
        assert_eq!(results[0].snippet, "sa");
    }

    #[test]
    fn map_tavily_items_maps_content_to_snippet() {
        let items = vec![(
            Some("Tok".into()),
            Some("https://tokio.rs".into()),
            Some("async runtime".into()),
        )];
        let results = map_tavily_items(items, 5);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://tokio.rs");
        assert_eq!(results[0].snippet, "async runtime");
    }

    #[test]
    fn api_brave_mode_outcome_provider_label() {
        let results = map_brave_items(
            vec![(
                Some("X".into()),
                Some("https://x.example".into()),
                Some("sx".into()),
            )],
            5,
        );
        let outcome = SearchOutcome {
            provider: "api:brave",
            results,
            interception: None,
        };
        assert_eq!(outcome.provider, "api:brave");
        assert_eq!(outcome.results[0].title, "X");
    }

    #[test]
    fn api_tavily_mode_outcome_provider_label() {
        let results = map_tavily_items(
            vec![(
                Some("Y".into()),
                Some("https://y.example".into()),
                Some("sy".into()),
            )],
            5,
        );
        let outcome = SearchOutcome {
            provider: "api:tavily",
            results,
            interception: None,
        };
        assert_eq!(outcome.provider, "api:tavily");
        assert_eq!(outcome.results[0].snippet, "sy");
    }

    #[test]
    fn map_brave_and_tavily_empty_input() {
        assert!(map_brave_items(
            Vec::<(Option<String>, Option<String>, Option<String>)>::new(),
            5
        )
        .is_empty());
        assert!(map_tavily_items(
            Vec::<(Option<String>, Option<String>, Option<String>)>::new(),
            5
        )
        .is_empty());
    }
}
