//! LLM 请求的 HTTP 传输层：所有协议（chat/completions、responses、本机插件）共用的
//! HTTP 客户端、鉴权与自定义请求头、首字超时、按行切 SSE、`/models` 列表。
//!
//! 协议适配器只管「请求体长什么样、流式事件怎么翻译」，发请求这件事只在这里。
use std::borrow::Cow;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::llm::error::{format_reqwest_error, is_context_overflow_error, LlmError};
use crate::llm::manager::RetryPolicy;
use crate::llm::provider::{check_send, LlmConfig};
use crate::plugins::{plugin_http_client, AccountCredential};

tokio::task_local! { pub(super) static GUARDED_REQUEST: (); }

/// 一个模型可用的服务接入点：持有配置与连接池。两种协议各建一个，互不共享状态。
pub(crate) struct LlmHttp {
    config: LlmConfig,
    client: reqwest::Client,
    guarded_client: tokio::sync::OnceCell<reqwest::Client>,
}

impl LlmHttp {
    pub(crate) fn new(config: LlmConfig) -> Result<Self, LlmError> {
        Ok(Self {
            config,
            client: Self::build_client(false)?,
            guarded_client: tokio::sync::OnceCell::new(),
        })
    }

    fn build_client(guarded: bool) -> Result<reqwest::Client, LlmError> {
        let builder = reqwest::Client::builder()
            // 客户端与请求上都不设 reqwest 总超时——它从建连覆盖到 body 读完，
            // 会把超过时限的流式生成中途掐死（表现为「读取流式响应失败: …
            // operation timed out」）。等待响应头由 post_for_stream 用首字超时兜底，
            // 流式数据由各协议适配器的逐块看门狗兜底。
            .pool_idle_timeout(Duration::from_secs(60));
        // reqwest 的重试和 307/308 重定向都会在宿主无法再次复核时重发正文。
        let builder = if guarded {
            builder
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
        } else {
            builder
        };
        builder
            .build()
            .map_err(|e| LlmError::Config(format!("HTTP 客户端初始化失败: {}", e)))
    }

    pub(crate) fn config(&self) -> &LlmConfig {
        &self.config
    }

    /// API 根地址：配置了 `base_url` 就用它，否则回落 OpenAI 官方端点。
    pub(crate) fn base_url(&self) -> &str {
        self.config
            .base_url
            .as_deref()
            .unwrap_or("https://api.openai.com/v1")
    }

    /// 拼出 `{base}/{path}`（`path` 以 `/` 开头），不吃掉 base 里可能带的版本段。
    pub(crate) fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url().trim_end_matches('/'))
    }

    /// 首字超时（秒，20–250 夹取）。
    pub(crate) fn first_byte_timeout(&self) -> Duration {
        self.config.first_byte_timeout()
    }

    pub(super) fn build_headers(&self) -> Result<HeaderMap, LlmError> {
        let mut headers = json_headers(Some(&self.config.api_key))?;
        apply_extra_headers(&mut headers, &self.config.extra_headers);
        Ok(headers)
    }

    /// 目的地址来自已授权的清单，鉴权由宿主按修订填入。
    /// 不继承普通渠道的任何请求头，也不允许通过跳转将会话转交给另一个地址。
    pub(crate) async fn post_plugin_stream(
        url: &str,
        credential: Option<&AccountCredential>,
        body_bytes: Vec<u8>,
        timeout: Duration,
    ) -> Result<reqwest::Response, LlmError> {
        // 与插件其他网络操作共用相同的地址、重定向和请求头检查。
        let client = plugin_http_client(url).map_err(|e| LlmError::Config(e.to_string()))?;
        let mut headers = json_headers(None)?;
        if let Some(credential) = credential {
            let (name, value) = credential
                .http_header()
                .map_err(|e| LlmError::Config(e.to_string()))?;
            headers.insert(name, value);
        }
        let response = post_until_headers(&client, url, headers, body_bytes, timeout)
            .await
            .map_err(|_| LlmError::Timeout {
                detail: format!("首字超时（{}s 内未收到模型响应）", timeout.as_secs()),
            })?
            .map_err(|_| LlmError::Network("无法连接模型插件指定的服务".into()))?;
        Self::check_plugin_response(response, timeout).await
    }

    /// 两种插件传输只保留可用于重试和上下文压缩的信号，不暴露上游正文。
    pub(super) async fn check_plugin_response(
        mut response: reqwest::Response,
        timeout: Duration,
    ) -> Result<reqwest::Response, LlmError> {
        let status = response.status();
        if !status.is_success() {
            // 服务可能回显密钥和输入。只能交回状态码和宿主固定文案。
            let reason = match status.as_u16() {
                300..=399 => "模型插件不允许重定向，请使用服务的最终地址",
                400 | 413 | 422 if plugin_context_overflow(&mut response, timeout).await => {
                    "模型输入超出上下文窗口（context_length_exceeded）"
                }
                401 | 403 => "模型服务拒绝访问，请检查本机插件的密钥与账号权限",
                429 => "模型服务请求过于频繁或额度不足",
                _ => "模型服务未接受本次请求",
            };
            return Err(LlmError::HttpStatus {
                status: status.as_u16(),
                body: reason.into(),
            });
        }
        Ok(response)
    }

    /// POST 请求体并等到响应头返回。**不覆盖 body**：流式响应体不受这里的时间限制。
    ///
    /// 失败分类与旧 `OpenAiProvider::send_llm_request` 逐条一致：
    /// - 等响应头超过首字超时 → `Timeout`（文案「首字超时」）；
    /// - 连接/发送失败 → `Network`（带 reqwest 原因链与中文类别）；
    /// - 非 2xx → `HttpStatus { status, body }`（错误体最多 128KB）。
    pub(crate) async fn post_for_stream(
        &self,
        url: &str,
        body_bytes: Vec<u8>,
        messages_len: usize,
    ) -> Result<reqwest::Response, LlmError> {
        self.post_for_stream_with_guard(url, body_bytes, messages_len, None)
            .await
    }

    pub(super) async fn post_for_stream_with_guard(
        &self,
        url: &str,
        body_bytes: Vec<u8>,
        messages_len: usize,
        send_guard: Option<&dyn RetryPolicy>,
    ) -> Result<reqwest::Response, LlmError> {
        let client = if send_guard.is_some() || GUARDED_REQUEST.try_with(|_| ()).is_ok() {
            self.guarded_client
                .get_or_try_init(|| async { Self::build_client(true) })
                .await?
        } else {
            &self.client
        };
        check_send(send_guard).await?;
        // Content-Type 只由 build_headers() 放一次。**不要**在这里再 .header() 一次：
        // reqwest 的 .header() 是 append 语义，叠加后会真的发出两条
        // `content-type: application/json`。宽松的服务端（OpenAI 官方）忍了，
        // 严格解析的（DeepSeek 官方）直接回 415
        // `Expected request with Content-Type: application/json`。
        log::info!(
            "LLM 请求: {} model={} messages={}",
            url,
            self.config.model,
            messages_len
        );

        let sent = post_until_headers(
            client,
            url,
            self.build_headers()?,
            body_bytes,
            self.first_byte_timeout(),
        )
        .await;

        let response = match sent {
            Ok(r) => r.map_err(|e| {
                let detail = format_reqwest_error(&e);
                log::error!("LLM 请求发送失败: {}", detail);
                LlmError::Network(detail)
            })?,
            Err(_) => {
                return Err(LlmError::Timeout {
                    detail: format!(
                        "首字超时（{}s 内未收到模型响应）",
                        self.config.first_byte_timeout_secs
                    ),
                });
            }
        };

        let status = response.status();
        if !status.is_success() {
            let body = read_error_body(response).await;
            return Err(LlmError::HttpStatus {
                status: status.as_u16(),
                body,
            });
        }

        Ok(response)
    }

    /// Fetch the list of available models from the provider's `/models` endpoint.
    /// 与协议无关（两种接口的模型列表在同一个地址）。
    pub(crate) async fn list_models(&self) -> Result<Vec<ModelInfo>, LlmError> {
        let url = self.url("/models");
        log::info!("LLM 列出模型请求: {}", url);

        let response = self
            .client
            .get(&url)
            // 非流式短请求：逐请求设总超时（覆盖 body 读取），口径同 JEV。
            .timeout(self.first_byte_timeout())
            .headers(self.build_headers()?)
            .send()
            .await
            .map_err(|e| {
                let detail = format_reqwest_error(&e);
                log::error!("LLM 列出模型请求失败: {}", detail);
                LlmError::Network(detail)
            })?;

        let status = response.status();
        if !status.is_success() {
            let body = read_error_body(response).await;
            return Err(LlmError::HttpStatus {
                status: status.as_u16(),
                body,
            });
        }

        let resp: ModelsResponse = response
            .json()
            .await
            .map_err(|e| LlmError::ParseError(format!("解析模型列表响应失败: {}", e)))?;

        let models = resp.into_models();

        log::info!("LLM 列出模型: 获取到 {} 个模型", models.len());
        Ok(models)
    }
}

const PLUGIN_ERROR_LIMIT: usize = 16 * 1024;

/// 脱敏前保留 Agent 自动压缩所需的信号。整个探测共用一段短时限，读取失败、
/// 超时或超出预算均按原 HTTP 错误处理，不把服务端的原文或底层错误传出去。
async fn plugin_context_overflow(response: &mut reqwest::Response, timeout: Duration) -> bool {
    tokio::time::timeout(timeout.min(Duration::from_secs(1)), async {
        let mut body = Zeroizing::new(Vec::with_capacity(PLUGIN_ERROR_LIMIT));
        loop {
            match response.chunk().await {
                Ok(Some(part)) if part.len() <= PLUGIN_ERROR_LIMIT - body.len() => {
                    body.extend_from_slice(&part);
                }
                Ok(None) => break,
                _ => return false,
            }
        }
        // 结构化错误只检查服务端的错误字段，避免回显的用户输入误触发压缩。
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body) {
            [&value, &value["error"]].into_iter().any(|err| {
                err.as_str().is_some_and(is_context_overflow_error)
                    || ["code", "type", "message", "detail"]
                        .into_iter()
                        .any(|key| err[key].as_str().is_some_and(is_context_overflow_error))
            })
        } else {
            std::str::from_utf8(&body).is_ok_and(is_context_overflow_error)
        }
    })
    .await
    .unwrap_or(false)
}

fn json_headers(key: Option<&str>) -> Result<HeaderMap, LlmError> {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Some(key) = key {
        let auth = Zeroizing::new(format!("Bearer {key}"));
        let mut header = HeaderValue::from_str(&auth)
            .map_err(|e| LlmError::Config(format!("API key 含非法字符: {}", e)))?;
        header.set_sensitive(true);
        headers.insert(AUTHORIZATION, header);
    }
    Ok(headers)
}

/// 只限制等待响应头，不设置会覆盖整个流式响应的 reqwest 总超时。
async fn post_until_headers(
    client: &reqwest::Client,
    url: &str,
    headers: HeaderMap,
    body_bytes: Vec<u8>,
    timeout: Duration,
) -> Result<reqwest::Result<reqwest::Response>, tokio::time::error::Elapsed> {
    tokio::time::timeout(
        timeout,
        client.post(url).headers(headers).body(body_bytes).send(),
    )
    .await
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owned_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct ModelsResponse {
    data: Vec<ModelEntry>,
}

#[derive(Debug, Deserialize)]
struct ModelEntry {
    id: String,
    #[serde(default)]
    owned_by: Option<String>,
    #[serde(default)]
    created: Option<i64>,
}

impl ModelsResponse {
    fn into_models(self) -> Vec<ModelInfo> {
        self.data
            .into_iter()
            .map(|entry| ModelInfo {
                id: entry.id,
                owned_by: entry.owned_by,
                created: entry.created,
            })
            .collect()
    }
}

/// 模型列表由本机 WASM 返回，不能把解析错误中夹带的原文送到前端。
pub(crate) fn parse_plugin_models(raw: &str) -> Result<Vec<ModelInfo>, LlmError> {
    let response: ModelsResponse = serde_json::from_str(raw)
        .map_err(|_| LlmError::ParseError("模型插件返回的列表格式无效".into()))?;
    let mut ids = std::collections::HashSet::new();
    for entry in &response.data {
        let id = entry.id.as_str();
        if id.trim() != id || !crate::plugins::valid_label(id) || !ids.insert(id) {
            return Err(LlmError::ParseError(
                "模型插件返回的模型标识无效或重复".into(),
            ));
        }
    }
    Ok(response.into_models())
}

/// 渠道自定义请求头并入请求。`insert` 语义：同名覆盖上一次的值，不会多出一条。
///
/// 不允许用户自定义覆盖协议头与鉴权头（小写比较，`HeaderName` 已规范化）。
fn apply_extra_headers(
    headers: &mut HeaderMap,
    extra: &std::collections::BTreeMap<String, String>,
) {
    /// 不允许用户自定义覆盖的头（小写，HeaderName 已规范化）。
    const RESERVED: &[&str] = &["content-type", "content-length", "authorization"];

    for (raw_name, raw_value) in extra {
        let name = raw_name.trim();
        if name.is_empty() {
            continue;
        }
        let name = match HeaderName::from_bytes(name.to_ascii_lowercase().as_bytes()) {
            Ok(n) => n,
            Err(e) => {
                log::warn!("自定义请求头名非法，已跳过: {:?} ({})", raw_name, e);
                continue;
            }
        };
        if RESERVED.contains(&name.as_str()) {
            log::warn!(
                "自定义请求头 {:?} 会破坏请求协议，已跳过（该头由程序管理）",
                raw_name
            );
            continue;
        }
        match HeaderValue::from_str(raw_value) {
            Ok(value) => {
                // insert：同名覆盖上一次的值，不会多出一条。
                headers.insert(name, value);
            }
            Err(e) => {
                log::warn!("自定义请求头 {:?} 的值非法，已跳过: {}", raw_name, e);
            }
        }
    }
}

/// 读取错误响应体，最多取前 128KB，并保留读取失败的原始错误信息。
async fn read_error_body(response: reqwest::Response) -> String {
    let max_bytes = 128 * 1024;
    match response.text().await {
        Ok(body) => {
            if body.len() > max_bytes {
                format!(
                    "{}...（已截断，原始大小 {} 字节）",
                    &body[..max_bytes],
                    body.len()
                )
            } else {
                body
            }
        }
        Err(e) => format!("<无法读取响应体: {}>", e),
    }
}

/// 取出所有**完整** SSE 行（不含行尾 `\r?\n`）。缓冲从空开始，只留上次的半行。
///
/// chunk 边界可能落在多字节 UTF-8 字符中间；这里按字节找 `\n`
/// （UTF-8 多字节序列的续字节均 ≥ 0x80，不可能含 `0x0A`），
/// 只对完整行做解码，尾部半截字符留到下一 chunk。
pub(crate) fn take_sse_lines(buffer: &mut Vec<u8>, chunk: &[u8]) -> Vec<String> {
    sse_lines(buffer, chunk)
        .map(|line| match line {
            Cow::Borrowed(bytes) => String::from_utf8_lossy(bytes).into_owned(),
            Cow::Owned(bytes) => String::from_utf8(bytes)
                .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
        })
        .collect()
}

/// 插件接收严格 UTF-8。拼接之前检查长行，即使服务一直不发换行也不会无限累积。
pub(crate) fn take_plugin_sse_lines(
    buffer: &mut Vec<u8>,
    chunk: &[u8],
) -> Result<Vec<String>, LlmError> {
    const LIMIT: usize = crate::plugins::MAX_BUFFER_BYTES + b"data: ".len();
    let mut pending = buffer.len();
    for part in chunk.split_inclusive(|&b| b == b'\n') {
        let line = part.strip_suffix(b"\n").unwrap_or(part);
        // 行末的 CR 可与 LF 被分到两个 chunk。下一段若不是 LF，CR 仍计入长度。
        let cr = if line.is_empty() && pending != 0 {
            buffer.ends_with(b"\r")
        } else {
            line.ends_with(b"\r")
        };
        if pending.saturating_add(line.len()) > LIMIT + usize::from(cr) {
            return Err(LlmError::ParseError("模型插件收到的单行数据过长".into()));
        }
        pending = 0;
    }
    sse_lines(buffer, chunk)
        .map(|line| {
            String::from_utf8(line.into_owned())
                .map_err(|_| LlmError::ParseError("模型插件收到无效的 UTF-8 数据".into()))
        })
        .collect()
}

fn sse_lines<'a>(
    buffer: &'a mut Vec<u8>,
    chunk: &'a [u8],
) -> impl Iterator<Item = Cow<'a, [u8]>> + 'a {
    // 完成帧可能含整段工具参数。只扫描新字节，避免每次都从长行开头重找换行。
    chunk
        .split_inclusive(|&b| b == b'\n')
        .filter_map(move |part| {
            let Some(line) = part.strip_suffix(b"\n") else {
                buffer.extend_from_slice(part);
                return None;
            };
            if buffer.is_empty() {
                Some(Cow::Borrowed(line.strip_suffix(b"\r").unwrap_or(line)))
            } else {
                // CR 和 LF 也可能分在两块。拼齐后将半行缓冲直接交给字符串。
                buffer.extend_from_slice(line);
                if buffer.last() == Some(&b'\r') {
                    buffer.pop();
                }
                Some(Cow::Owned(std::mem::take(buffer)))
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};

    fn credential(header: &str, prefix: &str, key: &str) -> AccountCredential {
        AccountCredential {
            header: header.into(),
            prefix: prefix.into(),
            secret: Zeroizing::new(key.into()),
        }
    }

    #[test]
    fn plugin_models_preserve_metadata_and_reject_invalid_ids_without_echoing_input() {
        let models = parse_plugin_models(
            r#"{"data":[{"id":"provider/模型-A","owned_by":"test","created":33},{"id":"B"}]}"#,
        )
        .unwrap();
        assert_eq!(models[0].id, "provider/模型-A");
        assert_eq!(models[0].owned_by.as_deref(), Some("test"));
        assert_eq!(models[0].created, Some(33));
        assert_eq!(models[1].id, "B");
        assert!(models[1].owned_by.is_none());
        assert!(parse_plugin_models(r#"{"data":[]}"#).unwrap().is_empty());
        for malformed in [
            r#"{"data":"private"}"#,
            r#"{"data":[{"id":" "} ]}"#,
            r#"{"data":[{"id":"private\nname"}]}"#,
            r#"{"data":[{"id":"private\u202ename"}]}"#,
            r#"{"data":[{"id":"private"},{"id":"private"}]}"#,
        ] {
            let error = parse_plugin_models(malformed).unwrap_err();
            assert!(!error.to_string().contains("private"));
        }
    }

    #[test]
    fn plugin_sse_decodes_complete_lines_only_and_fails_closed_on_bad_utf8() {
        let source = "data: 中文🎉\r\n\r\ndata: [DONE]\n";
        for i in 0..=source.len() {
            let (first, second) = source.as_bytes().split_at(i);
            let mut buf = Vec::new();
            let mut lines = take_plugin_sse_lines(&mut buf, first).unwrap();
            lines.extend(take_plugin_sse_lines(&mut buf, second).unwrap());
            assert_eq!(lines, ["data: 中文🎉", "", "data: [DONE]"]);
            assert!(buf.is_empty());
        }
        let mut buf = Vec::new();
        assert!(take_plugin_sse_lines(&mut buf, b"data: private\xe4")
            .unwrap()
            .is_empty());
        let err = take_plugin_sse_lines(&mut buf, b"\n").unwrap_err();
        assert!(!err.to_string().contains("private"));
        // 旧协议仍允许非法字节替换为 U+FFFD。
        assert_eq!(
            take_sse_lines(&mut Vec::new(), b"bad:\xff\n"),
            ["bad:\u{fffd}"]
        );
    }

    #[test]
    fn plugin_sse_limit_applies_per_line_before_buffering_and_allows_split_crlf() {
        let payload = vec![b'a'; crate::plugins::MAX_BUFFER_BYTES];
        let line = [b"data: ".as_slice(), &payload].concat();
        let mut buf = Vec::new();
        assert!(take_plugin_sse_lines(&mut buf, &line).unwrap().is_empty());
        assert!(take_plugin_sse_lines(&mut buf, b"\r").unwrap().is_empty());
        let second = [b"\n".as_slice(), &line, b"\r\n"].concat();
        let lines = take_plugin_sse_lines(&mut buf, &second).unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].as_bytes(), line);
        assert_eq!(lines[1].as_bytes(), line);
        assert!(buf.is_empty());
        let mut buf = line;
        let len = buf.len();
        assert!(take_plugin_sse_lines(&mut buf, b"x").is_err());
        assert_eq!(buf.len(), len);
        assert!(take_plugin_sse_lines(&mut buf, b"\r").is_ok());
        assert!(take_plugin_sse_lines(&mut buf, b"x\n").is_err());
    }

    #[tokio::test]
    async fn plugin_post_only_sends_its_own_credentials_and_never_follows_redirects() {
        use axum::{body::Bytes, http::StatusCode, routing::post, Router};
        const BODY: &str = r#"{"model":"测试","stream":true}"#;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new()
            .route(
                "/public",
                post(|headers: HeaderMap, body: Bytes| async move {
                    assert_eq!(body.as_ref(), BODY.as_bytes());
                    assert_eq!(headers[CONTENT_TYPE], "application/json");
                    assert!(!headers.contains_key(AUTHORIZATION));
                    StatusCode::OK
                }),
            )
            .route(
                "/private",
                post(|headers: HeaderMap, body: Bytes| async move {
                    assert_eq!(body.as_ref(), BODY.as_bytes());
                    assert_eq!(headers[AUTHORIZATION], "Bearer private-token");
                    assert_eq!(headers.get_all(CONTENT_TYPE).iter().count(), 1);
                    assert!(!headers.contains_key("x-api-key"));
                    (
                        StatusCode::TEMPORARY_REDIRECT,
                        [("location", "/other-private")],
                        "private-body",
                    )
                }),
            )
            .route(
                "/failed",
                post(|| async { (StatusCode::TOO_MANY_REQUESTS, "private-body") }),
            )
            .fallback(|| async { StatusCode::OK });
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let timeout = Duration::from_secs(5);
        let response = LlmHttp::post_plugin_stream(
            &format!("{url}/public"),
            None,
            BODY.as_bytes().to_vec(),
            timeout,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let headers = json_headers(Some("private-token")).unwrap();
        assert!(headers[AUTHORIZATION].is_sensitive());
        assert!(!format!("{headers:?}").contains("private-token"));
        let key = credential("Authorization", "Bearer ", "private-token");
        for (path, expected) in [("private", 307), ("failed", 429)] {
            let err = LlmHttp::post_plugin_stream(
                &format!("{url}/{path}"),
                Some(&key),
                BODY.as_bytes().to_vec(),
                timeout,
            )
            .await
            .unwrap_err();
            assert!(matches!(err, LlmError::HttpStatus { status, .. } if status == expected));
            assert!(!format!("{err:?}").contains("private"));
            assert!(!err.to_string().contains(&url));
        }
        server.abort();
    }

    #[tokio::test]
    async fn plugin_account_post_sends_exactly_one_sensitive_header_and_reports_only_status() {
        use axum::{body::Bytes, http::StatusCode, routing::post, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new()
            .route(
                "/custom",
                post(|headers: HeaderMap, body: Bytes| async move {
                    assert_eq!(headers.get_all("x-api-key").iter().count(), 1);
                    assert_eq!(headers["x-api-key"], "local-account-token");
                    assert_eq!(headers.get_all(CONTENT_TYPE).iter().count(), 1);
                    assert_eq!(headers[CONTENT_TYPE], "application/json");
                    assert!(!headers.contains_key(AUTHORIZATION));
                    assert_eq!(body.as_ref(), b"{}");
                    (StatusCode::UNAUTHORIZED, "local-account-token")
                }),
            )
            .route(
                "/prefix",
                post(|headers: HeaderMap| async move {
                    assert_eq!(headers.get_all(AUTHORIZATION).iter().count(), 1);
                    assert_eq!(headers[AUTHORIZATION], "Token local-account-token");
                    assert!(!headers.contains_key("x-api-key"));
                    (StatusCode::FORBIDDEN, "local-account-token")
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        for (path, name, prefix, expected) in [
            ("custom", "X-Api-Key", "", 401),
            ("prefix", "Authorization", "Token ", 403),
        ] {
            let account = credential(name, prefix, "local-account-token");
            assert!(account.http_header().unwrap().1.is_sensitive());
            let err = LlmHttp::post_plugin_stream(
                &format!("{url}/{path}"),
                Some(&account),
                b"{}".to_vec(),
                Duration::from_secs(5),
            )
            .await
            .unwrap_err();
            assert!(matches!(err, LlmError::HttpStatus { status, .. } if status == expected));
            assert!(!format!("{err:?}").contains("local-account-token"));
            assert!(!err.to_string().contains(&url));
        }
        server.abort();
    }

    #[tokio::test]
    async fn plugin_context_overflow_preserves_only_the_recovery_signal() {
        use axum::{http::StatusCode, routing::post, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new()
            .route("/code", post(|| async {
                (StatusCode::BAD_REQUEST, r#"{"error":{"code":"context_length_exceeded","message":"Bearer private-token"}}"#)
            }))
            .route("/text", post(|| async {
                (StatusCode::PAYLOAD_TOO_LARGE, "private-body: too many tokens")
            }))
            .route("/message", post(|| async {
                (StatusCode::UNPROCESSABLE_ENTITY, r#"{"error":"invalid","message":"Maximum context length: private-body"}"#)
            }))
            .route("/invalid", post(|| async {
                (StatusCode::BAD_REQUEST, r#"{"error":{"message":"private-body"},"input":"too many tokens"}"#)
            }))
            .route("/limited", post(|| async {
                (StatusCode::TOO_MANY_REQUESTS, "private-body: context_length_exceeded")
            }));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let key = credential("Authorization", "Bearer ", "private-token");
        for (path, expected, overflow) in [
            ("code", 400, true),
            ("text", 413, true),
            ("message", 422, true),
            ("invalid", 400, false),
            ("limited", 429, false),
        ] {
            let err = LlmHttp::post_plugin_stream(
                &format!("{url}/{path}"),
                Some(&key),
                b"{}".to_vec(),
                Duration::from_secs(5),
            )
            .await
            .unwrap_err();
            assert!(matches!(err, LlmError::HttpStatus { status, .. } if status == expected));
            assert!(!format!("{err:?}").contains("private"));
            let message = crate::error::AppError::from(err).to_string();
            assert!(!message.contains(&url) && !message.contains("private"));
            assert_eq!(is_context_overflow_error(&message), overflow, "{path}");
        }
        server.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn plugin_context_overflow_bounds_bytes_and_wait_time() {
        use axum::http::Response;
        use futures::stream;
        let timeout = Duration::from_secs(60);
        let split = stream::iter([Ok::<_, std::io::Error>("context_length_"), Ok("exceeded")]);
        let mut response = Response::new(reqwest::Body::wrap_stream(split)).into();
        assert!(plugin_context_overflow(&mut response, timeout).await);
        let oversized = format!("{}token limit", "x".repeat(PLUGIN_ERROR_LIMIT));
        let mut response = Response::new(oversized).into();
        assert!(!plugin_context_overflow(&mut response, timeout).await);
        let stalled = stream::pending::<Result<&'static str, std::io::Error>>();
        let mut response = Response::new(reqwest::Body::wrap_stream(stalled)).into();
        let started = tokio::time::Instant::now();
        assert!(!plugin_context_overflow(&mut response, timeout).await);
        assert!(started.elapsed() <= Duration::from_secs(2));
    }

    #[tokio::test]
    async fn plugin_rejects_bad_request_metadata_and_times_out_without_disclosing_url() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/private", listener.local_addr().unwrap());
        let timeout = Duration::from_millis(50);
        for (endpoint, key) in [
            (format!("{url}?private=1"), None),
            (
                url.clone(),
                Some(credential(
                    "Authorization",
                    "Bearer ",
                    "private\r\ninjected: 1",
                )),
            ),
            (
                url.clone(),
                Some(credential("Authorization", "Bearer ", " ")),
            ),
            (url.clone(), Some(credential("Host", "", "private"))),
            (url.clone(), Some(credential("Content-Type", "", "private"))),
            (
                url.clone(),
                Some(credential("X-Api-Key", "prefix\r\n", "private")),
            ),
        ] {
            let err = LlmHttp::post_plugin_stream(&endpoint, key.as_ref(), b"{}".to_vec(), timeout)
                .await
                .unwrap_err();
            assert!(matches!(err, LlmError::Config(_)));
            assert!(!err.to_string().contains("private"));
        }
        // 回环监听但不发响应头，等待超时由宿主管理。
        let err = LlmHttp::post_plugin_stream(&url, None, b"{}".to_vec(), timeout)
            .await
            .unwrap_err();
        assert!(matches!(err, LlmError::Timeout { .. }));
        assert!(!err.to_string().contains("private"));
    }

    fn map(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn base() -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        h.insert(AUTHORIZATION, HeaderValue::from_static("Bearer k"));
        h
    }

    #[test]
    fn adds_custom_headers() {
        let mut h = base();
        apply_extra_headers(
            &mut h,
            &map(&[("user-agent", "Marcel/1.0"), ("x-opencode-session", "abc")]),
        );
        assert_eq!(h.get("user-agent").unwrap(), "Marcel/1.0");
        assert_eq!(h.get("x-opencode-session").unwrap(), "abc");
        // 头名大小写不敏感
        assert_eq!(h.get("User-Agent").unwrap(), "Marcel/1.0");
    }

    /// **回归护栏**：千万不能用 append。同一个头出现两次会让严格解析的服务端
    /// （DeepSeek 官方）回 415 —— 这正是 v1.11.0 里 Content-Type 踩过的坑。
    #[test]
    fn never_duplicates_a_header_name() {
        let mut h = base();
        apply_extra_headers(&mut h, &map(&[("x-a", "1")]));
        apply_extra_headers(&mut h, &map(&[("x-a", "2")]));
        let all: Vec<_> = h.get_all("x-a").iter().collect();
        assert_eq!(all.len(), 1, "同名头必须只有一个值: {all:?}");
        assert_eq!(all[0], "2", "后写的覆盖先写的");
    }

    /// 受保护的协议头与鉴权头一律不许用户覆盖，程序自己管。
    #[test]
    fn skips_reserved_headers() {
        let mut h = base();
        apply_extra_headers(
            &mut h,
            &map(&[
                ("content-type", "text/plain"),
                ("content-length", "999"),
                ("authorization", "Bearer stolen"),
                ("x-keep", "yes"),
            ]),
        );
        assert_eq!(
            h.get(CONTENT_TYPE).unwrap(),
            "application/json",
            "content-type 不许被改"
        );
        assert!(h.get("content-length").is_none(), "content-length 不许被设");
        assert_eq!(
            h.get(AUTHORIZATION).unwrap(),
            "Bearer k",
            "authorization 不许被改"
        );
        assert_eq!(h.get("x-keep").unwrap(), "yes", "普通头照常生效");
    }

    /// 值里带换行等控制字符 → 跳过该头，但不能炸掉整个请求。
    #[test]
    fn skips_invalid_values_without_failing() {
        let mut h = base();
        apply_extra_headers(
            &mut h,
            &map(&[("x-bad", "a\r\nInjected: 1"), ("x-good", "ok")]),
        );
        assert!(h.get("x-bad").is_none(), "非法值必须被跳过");
        assert_eq!(h.get("x-good").unwrap(), "ok", "其余头不受影响");
    }

    /// 空名字跳过；名字两端空白被裁掉。
    #[test]
    fn handles_blank_and_padded_names() {
        let mut h = base();
        apply_extra_headers(&mut h, &map(&[("", "v"), ("  x-pad  ", "ok")]));
        assert_eq!(h.get("x-pad").unwrap(), "ok");
        assert_eq!(h.len(), 3, "只有 content-type/authorization/x-pad: {h:?}");
    }

    /// 没有自定义头时，发出的头与修复前逐字节相同（不许凭空多出东西）。
    #[test]
    fn empty_extra_headers_changes_nothing() {
        let mut h = base();
        let before = h.clone();
        apply_extra_headers(&mut h, &Default::default());
        assert_eq!(h, before);
    }

    #[test]
    fn holds_partial_utf8_until_next_chunk() {
        // 「帮」= E5 B8 AE；在 0xB8 后切开
        let full = "data: {\"content\":\"我来帮你处理\"}\n".as_bytes();
        let split_at = full.iter().position(|&b| b == 0xB8).unwrap() + 1;
        let (a, b) = full.split_at(split_at);

        let mut buf = Vec::new();
        let lines1 = take_sse_lines(&mut buf, a);
        assert!(lines1.is_empty(), "半截 UTF-8 不得产出半截行");
        assert!(!buf.is_empty(), "半截字节应留在缓冲");

        let lines2 = take_sse_lines(&mut buf, b);
        assert_eq!(lines2.len(), 1);
        assert_eq!(lines2[0], "data: {\"content\":\"我来帮你处理\"}");
        assert!(buf.is_empty());
    }

    #[test]
    fn strips_crlf_and_yields_multiple_lines() {
        let mut buf = Vec::new();
        let lines = take_sse_lines(&mut buf, b"data: a\r\ndata: b\n");
        assert_eq!(lines, vec!["data: a".to_string(), "data: b".to_string()]);
        assert!(buf.is_empty());
    }

    #[test]
    fn keeps_incomplete_line_without_newline() {
        let mut buf = Vec::new();
        let lines = take_sse_lines(&mut buf, b"data: partial");
        assert!(lines.is_empty());
        assert_eq!(buf, b"data: partial");
    }

    #[test]
    fn sse_chunk_boundaries_preserve_lines_and_raw_tail() {
        let mut bytes = "data: 中文🙂\r\n\r\n\n".as_bytes().to_vec();
        bytes.extend_from_slice(b"bad:\xff\xe4\xbd\nx\r\r\ntail:\xf0\x9f");
        for i in 0..=bytes.len() {
            for j in i..=bytes.len() {
                let mut buf = Vec::new();
                let mut lines = Vec::new();
                for chunk in [&bytes[..i], &bytes[i..j], &bytes[j..]] {
                    lines.extend(take_sse_lines(&mut buf, chunk));
                }
                assert_eq!(
                    lines,
                    ["data: 中文🙂", "", "", "bad:\u{fffd}\u{fffd}", "x\r"]
                );
                assert_eq!(buf, b"tail:\xf0\x9f");
            }
        }
    }

    #[test]
    fn long_sse_line_releases_buffer_before_next_event() {
        let mut buf = Vec::new();
        let chunk = [b'a'; 4096];
        for _ in 0..64 {
            assert!(take_sse_lines(&mut buf, &chunk).is_empty());
        }
        let lines = take_sse_lines(&mut buf, b"\r\n\ndata: next\n\nd");
        assert_eq!(lines[0], "a".repeat(64 * chunk.len()));
        assert_eq!(&lines[1..], ["", "data: next", ""]);
        assert_eq!(buf, b"d");
        assert!(buf.capacity() < chunk.len());
    }

    #[test]
    fn url_joins_base_and_path_without_doubling_slashes() {
        let cfg = LlmConfig {
            base_url: Some("https://api.openai.com/v1/".into()),
            ..LlmConfig::default()
        };
        let http = LlmHttp::new(cfg).unwrap();
        assert_eq!(
            http.url("/responses"),
            "https://api.openai.com/v1/responses"
        );
        assert_eq!(
            http.url("/chat/completions"),
            "https://api.openai.com/v1/chat/completions"
        );

        let cfg = LlmConfig {
            base_url: None,
            ..LlmConfig::default()
        };
        let http = LlmHttp::new(cfg).unwrap();
        assert_eq!(http.url("/models"), "https://api.openai.com/v1/models");
    }
}
