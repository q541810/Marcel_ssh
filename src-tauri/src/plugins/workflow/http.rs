//! 固定路由只接受清单中的目标。OAuth、模型流和多步 JSON 都使用同一套
//! 目标与鉴权头检查。响应头、错误原文和任何底层网络错误均不进入插件或界面。
#[path = "cookies.rs"]
mod cookies;
#[path = "request.rs"]
mod request;
#[cfg(test)]
#[path = "request_tests.rs"]
mod request_tests;

pub(super) use cookies::Cookies;

use std::borrow::Cow;
use std::time::Duration;

use reqwest::header::{HeaderName, HeaderValue, ACCEPT, CONTENT_LENGTH, CONTENT_TYPE};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{value::RawValue, Value};
use tokio::sync::watch;
use zeroize::Zeroizing;

use super::{
    active, bad_step, present, AccountCredential, Authority, PluginError, Result, Workflow,
};
use crate::plugins::manager::blocking;
use crate::plugins::package::{read_unique_value, valid_account_header, valid_model_endpoint};
use crate::plugins::{PluginFile, ServiceRoute};

pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(300);

/// 文件传输可能要等待服务端生成结果，JSON 内嵌文件也按传输计时。
pub(in crate::plugins) enum RequestMode {
    #[cfg(test)]
    Json {
        query: Option<serde_json::Map<String, Value>>,
    },
    Transfer {
        binary: bool,
    },
}

pub(crate) fn plugin_http_client(endpoint: &str) -> Result<Client> {
    build_client(endpoint, None, false)
}

pub(super) fn build_client(
    endpoint: &str,
    connect_timeout: Option<Duration>,
    websocket: bool,
) -> Result<Client> {
    if !valid_model_endpoint(endpoint) {
        return Err(PluginError::Invalid("插件服务地址无效".into()));
    }
    let mut builder = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never());
    if websocket {
        builder = builder.http1_only().no_gzip().no_brotli().no_deflate();
    }
    if let Some(limit) = connect_timeout {
        builder = builder.connect_timeout(limit);
    }
    // 禁止将本机请求交给系统代理，尤其是允许明文 HTTP 的回环地址。
    let url =
        url::Url::parse(endpoint).map_err(|_| PluginError::Invalid("插件服务地址无效".into()))?;
    if match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    } {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|_| PluginError::Runtime("无法初始化插件网络服务".into()))
}

impl AccountCredential {
    pub(in crate::plugins) fn short_placeholder(&self) -> bool {
        self.secret.len() < 8
    }

    pub(in crate::plugins) fn prefixed_placeholder(&self) -> Option<Zeroizing<String>> {
        (self.short_placeholder() && !self.prefix.is_empty())
            .then(|| Zeroizing::new(format!("{}{}", self.prefix, self.secret.as_str())))
    }

    pub(in crate::plugins) fn reflected() -> PluginError {
        PluginError::Denied("插件服务回显了鉴权信息，已停止接收".into())
    }

    pub(crate) fn http_header(&self) -> Result<(HeaderName, HeaderValue)> {
        let invalid = || PluginError::Invalid("插件鉴权信息无效，请检查账号或密钥".into());
        if !valid_account_header(&self.header, &self.prefix)
            || self.secret.is_empty()
            || !self.secret.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(invalid());
        }
        let name = HeaderName::from_bytes(self.header.as_bytes()).map_err(|_| invalid())?;
        let value = Zeroizing::new(format!("{}{}", self.prefix, self.secret.as_str()));
        let mut value = HeaderValue::from_str(&value).map_err(|_| invalid())?;
        value.set_sensitive(true);
        Ok((name, value))
    }

    /// 只防止服务意外明文回显，无法替代对获准接收凭据的服务本身的信任。
    /// 本机服务常用单字母占位值。与旧模型渠道一致，短值只检查完整鉴权值。
    /// 没有方案前缀时检查独立字段与带头名的回显，避免把所有 data 当作 a。
    fn echo_matcher(&self) -> impl Fn(&str) -> bool + '_ {
        let key = self.secret.as_str();
        let prefixed = self.prefixed_placeholder();
        move |text| {
            if !self.short_placeholder() {
                return text.contains(key);
            }
            if let Some(value) = &prefixed {
                return text.contains(value.as_str());
            }
            if text.trim() == key {
                return true;
            }
            text.match_indices(key).any(|(index, _)| {
                let Some(name) = text[..index].trim_end().strip_suffix(':') else {
                    return false;
                };
                let name = name.trim_end();
                name.get(name.len().saturating_sub(self.header.len())..)
                    .is_some_and(|suffix| suffix.eq_ignore_ascii_case(&self.header))
            })
        }
    }

    pub(crate) fn echoed_json(&self, body: &Value) -> bool {
        fn visit(body: &Value, matches: &impl Fn(&str) -> bool) -> bool {
            match body {
                Value::String(value) => matches(value),
                Value::Array(items) => items.iter().any(|item| visit(item, matches)),
                Value::Object(fields) => fields
                    .iter()
                    .any(|(key, item)| matches(key) || visit(item, matches)),
                _ => false,
            }
        }
        visit(body, &self.echo_matcher())
    }

    // 交给插件的是原始 JSON。以 JSON 解析器逐个读取字符串，避免先转 Value 后
    // 覆盖重复键，漏掉较早的字段。普通长令牌且没有转义时只需一次全文匹配。
    pub(crate) fn check_body(&self, body: &RawValue) -> Result<()> {
        check_strings(body.get(), self.short_placeholder(), self.echo_matcher())
    }
}

// 只处理已验证的完整 JSON。混合文字与跨消息转义由流式 EchoGuard 线性扫描。
fn check_strings(text: &str, short: bool, matches: impl Fn(&str) -> bool) -> Result<()> {
    // 媒体服务中单个 Base64 字段可达数 MiB；无转义时借用响应原文。
    #[derive(Deserialize)]
    struct Text<'a>(#[serde(borrow)] Cow<'a, str>);

    let mut rest = text;
    if matches(rest) {
        return Err(AccountCredential::reflected());
    }
    if !short && !rest.contains('\\') {
        return Ok(());
    }
    while let Some(start) = rest.find('"') {
        let mut strings = serde_json::Deserializer::from_str(&rest[start..]).into_iter::<Text>();
        let Some(Ok(Text(text))) = strings.next() else {
            return Err(bad_body());
        };
        if match text {
            Cow::Borrowed(value) => matches(value),
            Cow::Owned(value) => matches(&Zeroizing::new(value)),
        } {
            return Err(AccountCredential::reflected());
        }
        rest = &rest[start + strings.byte_offset()..];
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Http<'a> {
    pub(super) route: String,
    #[serde(default, deserialize_with = "read_query")]
    query: Option<serde_json::Map<String, Value>>,
    #[serde(default, deserialize_with = "read_fields")]
    path: Option<serde_json::Map<String, Value>>,
    #[serde(default, deserialize_with = "read_fields")]
    headers: Option<serde_json::Map<String, Value>>,
    #[serde(default, deserialize_with = "read_query")]
    form: Option<serde_json::Map<String, Value>>,
    #[serde(default, deserialize_with = "present")]
    binary: Option<String>,
    #[serde(default, borrow, deserialize_with = "present")]
    body: Option<&'a RawValue>,
}

impl Http<'static> {
    pub(super) fn fixed(route: &str) -> Self {
        Self {
            route: route.to_owned(),
            query: None,
            path: None,
            headers: None,
            form: None,
            binary: None,
            body: None,
        }
    }
}

pub(super) fn read_query<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> std::result::Result<Option<serde_json::Map<String, Value>>, D::Error> {
    match read_unique_value(de)? {
        Value::Object(values) if values.values().all(Value::is_string) => Ok(Some(values)),
        _ => Err(serde::de::Error::custom("请求参数须为字符串键值对")),
    }
}

fn read_fields<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> std::result::Result<Option<serde_json::Map<String, Value>>, D::Error> {
    let fields = read_query(de)?;
    if fields.as_ref().is_none_or(|values| values.is_empty()) {
        return Err(serde::de::Error::custom("请省略空的路径参数或请求头"));
    }
    Ok(fields)
}

/// 仅供宿主内部消费。文件下载和普通 JSON 一起经过路由授权、鉴权和状态检查。
pub(in crate::plugins) struct HttpReply {
    route: String,
    capacity: usize,
    response: Response,
    pub(in crate::plugins) credential: Option<AccountCredential>,
}

impl Workflow {
    fn http_route(&self, id: &str) -> Result<&ServiceRoute> {
        let route = self
            .services
            .routes
            .iter()
            .find(|route| route.id == id)
            .ok_or_else(|| PluginError::Denied("插件未声明这条网络路由".into()))?;
        self.require(&route.permission(), &route.name)?;
        Ok(route)
    }

    #[cfg(test)]
    pub(super) async fn http(
        &self,
        step: Http<'_>,
        cancel: &watch::Receiver<bool>,
        authority: Option<&Authority>,
    ) -> Result<String> {
        self.http_with_cookies(step, cancel, authority, &mut Cookies::default())
            .await
    }

    pub(super) async fn http_with_cookies(
        &self,
        step: Http<'_>,
        cancel: &watch::Receiver<bool>,
        authority: Option<&Authority>,
        cookies: &mut Cookies,
    ) -> Result<String> {
        active(cancel)?;
        let route = self.http_route(&step.route)?;
        let (mut request, url) = step.prepare(route, self.services.accounts.as_ref(), None)?;
        let account = self.active_account.as_deref();
        let has_cookies = route.cookies == Some(true);
        if has_cookies {
            if let Some(value) = cookies.header(route, account, &url)? {
                request = request.header(reqwest::header::COOKIE, value);
            }
        }
        let request = request
            .header(ACCEPT, "application/json")
            .timeout(REQUEST_TIMEOUT);
        let reply = self.send_http(route, request, cancel, authority).await?;
        if has_cookies {
            cookies.receive(route, account, &url, reply.response.headers())?;
        }
        reply
            .read_json(cancel, has_cookies.then_some(&*cookies))
            .await
    }

    /// 只负责校验和准备握手。等待账号刷新之后、真正建连之前，流式调用方复核修订。
    pub(super) async fn prepare_stream(
        &self,
        step: Http<'_>,
        websocket: bool,
        cancel: &watch::Receiver<bool>,
    ) -> Result<(RequestBuilder, Option<AccountCredential>)> {
        active(cancel)?;
        #[cfg(test)]
        if self.registry.simulation.is_some() {
            return Err(PluginError::Denied("离线宿主不能连接流式服务".into()));
        }
        let route = self.http_route(&step.route)?;
        let stream = if websocket { "websocket" } else { "http" };
        let (request, _) = step.prepare(route, self.services.accounts.as_ref(), Some(stream))?;
        self.authenticate_request(route, request, cancel).await
    }

    // 文件沿用原有固定路由和宿主文件句柄，不把新路径、Cookie 或表单隐式附加到上传。
    pub(in crate::plugins) async fn request_http(
        &self,
        route_id: &str,
        body: Option<&RawValue>,
        input: Option<&PluginFile>,
        mode: RequestMode,
        cancel: &watch::Receiver<bool>,
        authority: Option<&Authority>,
    ) -> Result<HttpReply> {
        active(cancel)?;
        let route = self.http_route(route_id)?;
        if route.needs_28() {
            return Err(PluginError::Denied(
                "文件传输请使用单独的固定网络路由".into(),
            ));
        }
        let (accept, timeout, query) = match mode {
            #[cfg(test)]
            RequestMode::Json { query } => ("application/json", REQUEST_TIMEOUT, query),
            RequestMode::Transfer { binary: false } => ("application/json", TRANSFER_TIMEOUT, None),
            RequestMode::Transfer { binary: true } => ("*/*", TRANSFER_TIMEOUT, None),
        };
        let request = if let Some(input) = input {
            if route.method != "POST" || body.is_some() {
                return Err(bad_step());
            }
            let client = build_client(&route.endpoint, Some(REQUEST_TIMEOUT), false)?;
            // 来自本次调用的私有、只读副本，文件名和原始选择器路径均不外传。
            let work = input.clone();
            let file = blocking(move || work.reopen()).await?;
            client
                .post(&route.endpoint)
                .header(CONTENT_TYPE, input.mime.as_str())
                .header(CONTENT_LENGTH, input.size)
                .body(tokio::fs::File::from_std(file))
        } else {
            let step = Http {
                route: route.id.clone(),
                body,
                query,
                path: None,
                headers: None,
                form: None,
                binary: None,
            };
            step.prepare(route, self.services.accounts.as_ref(), None)?
                .0
        };
        self.send_http(
            route,
            request.header(ACCEPT, accept).timeout(timeout),
            cancel,
            authority,
        )
        .await
    }

    async fn authenticate_request(
        &self,
        route: &ServiceRoute,
        mut request: RequestBuilder,
        cancel: &watch::Receiver<bool>,
    ) -> Result<(RequestBuilder, Option<AccountCredential>)> {
        active(cancel)?;
        let credential = if route.use_account {
            let credential = self.credential().await?;
            let (name, value) = credential.http_header()?;
            request = request.header(name, value);
            Some(credential)
        } else {
            None
        };
        active(cancel)?;
        Ok((request, credential))
    }

    async fn send_http(
        &self,
        route: &ServiceRoute,
        request: RequestBuilder,
        cancel: &watch::Receiver<bool>,
        authority: Option<&Authority>,
    ) -> Result<HttpReply> {
        let (request, credential) = self.authenticate_request(route, request, cancel).await?;
        // 打开上传文件、等待账号刷新期间，另一份 Marcel 可能已切换服务。
        // 发送前再核对一次选择和插件修订，不能只在收到回包后丢弃旧结果。
        if let Some(authority) = authority {
            authority.verify().await?;
        }
        active(cancel)?;
        let response =
            send_request(&self.registry, &route.id, request, cancel, network_error).await?;
        active(cancel)?;
        let status = response.status();
        if !status.is_success() {
            if let (StatusCode::UNAUTHORIZED, Some(token)) = (status, &credential) {
                // 不代替用户重发可能已经执行的操作。下次只刷新被拒绝的那个令牌。
                self.rejected(&token.secret).await?;
            }
            return Err(status_error(status));
        }
        Ok(HttpReply {
            route: route.id.clone(),
            capacity: self.capacity,
            response,
            credential,
        })
    }
}

/// 两种网络步骤共用唯一发送出口。离线宿主匹配失败也不能改走真实网络。
pub(super) async fn send_request(
    _registry: &crate::plugins::registry::Registry,
    _route: &str,
    request: RequestBuilder,
    cancel: &watch::Receiver<bool>,
    classify: fn(reqwest::Error) -> PluginError,
) -> Result<Response> {
    #[cfg(test)]
    if let Some(transport) = &_registry.simulation {
        return crate::plugins::simulation::respond(transport, _route, request, cancel).await;
    }
    network(request.send(), cancel, classify).await
}

async fn next_chunk(
    response: &mut Response,
    cancel: &watch::Receiver<bool>,
) -> Result<Option<impl AsRef<[u8]> + 'static>> {
    active(cancel)?;
    let chunk = network(response.chunk(), cancel, network_error).await?;
    active(cancel)?;
    Ok(chunk)
}

pub(super) async fn read_bounded(
    response: &mut Response,
    capacity: usize,
    limit: fn() -> PluginError,
    cancel: &watch::Receiver<bool>,
) -> Result<Zeroizing<Vec<u8>>> {
    if response
        .content_length()
        .is_some_and(|len| len > capacity as u64)
    {
        return Err(limit());
    }
    let mut bytes = Zeroizing::new(Vec::new());
    while let Some(chunk) = next_chunk(response, cancel).await? {
        // 解压后的实际字节数也受限。不能按未验证的 Content-Length 预分配。
        let chunk = chunk.as_ref();
        if chunk.len() > capacity - bytes.len() {
            return Err(limit());
        }
        let needed = bytes.len() + chunk.len();
        if bytes.capacity() < needed {
            let extra = needed.next_power_of_two().min(capacity) - bytes.len();
            bytes.try_reserve_exact(extra).map_err(|_| limit())?;
        }
        bytes.extend_from_slice(chunk);
    }
    Ok(bytes)
}

impl HttpReply {
    pub(in crate::plugins) fn content_length(&self) -> Option<u64> {
        self.response.content_length()
    }

    pub(in crate::plugins) async fn next_chunk(
        &mut self,
        cancel: &watch::Receiver<bool>,
    ) -> Result<Option<impl AsRef<[u8]> + 'static>> {
        next_chunk(&mut self.response, cancel).await
    }

    pub(in crate::plugins) async fn read_bounded(
        &mut self,
        capacity: usize,
        limit: fn() -> PluginError,
        cancel: &watch::Receiver<bool>,
    ) -> Result<Zeroizing<Vec<u8>>> {
        read_bounded(&mut self.response, capacity, limit, cancel).await
    }

    pub(in crate::plugins) async fn json(self, cancel: &watch::Receiver<bool>) -> Result<String> {
        self.read_json(cancel, None).await
    }

    async fn read_json(
        mut self,
        cancel: &watch::Receiver<bool>,
        cookies: Option<&Cookies>,
    ) -> Result<String> {
        let bytes = self
            .read_bounded(
                self.capacity,
                || PluginError::Limit("插件服务响应超过插件声明的缓冲区容量".into()),
                cancel,
            )
            .await?;
        response_input(
            &self.route,
            self.response.status().as_u16(),
            &bytes,
            self.credential.as_ref(),
            cookies,
        )
    }
}

fn bad_body() -> PluginError {
    PluginError::Runtime("插件服务未返回有效的 JSON 数据".into())
}

async fn network<T>(
    request: impl std::future::Future<Output = reqwest::Result<T>>,
    cancel: &watch::Receiver<bool>,
    classify: fn(reqwest::Error) -> PluginError,
) -> Result<T> {
    let mut stop = cancel.clone();
    tokio::select! {
        biased;
        _ = stop.wait_for(|cancelled| *cancelled) => Err(PluginError::Cancelled),
        result = request => result.map_err(classify),
    }
}

pub(super) fn timeout_error() -> PluginError {
    PluginError::Runtime("插件网络请求超时，服务可能已经处理，请先核对结果再重试".into())
}

pub(super) fn network_error(error: reqwest::Error) -> PluginError {
    if error.is_timeout() {
        timeout_error()
    } else {
        PluginError::Runtime("插件网络请求失败，请检查网络和服务地址".into())
    }
}

pub(super) fn status_error(status: StatusCode) -> PluginError {
    PluginError::Runtime(status_message(status))
}

pub(super) fn status_message(status: StatusCode) -> String {
    let reason = match status.as_u16() {
        300..=399 => "插件不允许重定向，请使用服务的最终地址",
        401 | 403 => "插件服务拒绝访问，请检查账号和授权",
        429 => "插件服务请求过于频繁或额度不足",
        _ => "插件服务未接受本次请求",
    };
    format!("{reason}（HTTP {}）", status.as_u16())
}

fn response_input(
    route: &str,
    status: u16,
    bytes: &[u8],
    credential: Option<&AccountCredential>,
    cookies: Option<&Cookies>,
) -> Result<String> {
    #[derive(Serialize)]
    struct Envelope<'a> {
        response: Reply<'a>,
    }
    #[derive(Serialize)]
    struct Reply<'a> {
        route: &'a str,
        status: u16,
        body: &'a RawValue,
    }
    let bytes = if bytes.is_empty() { b"null" } else { bytes };
    let body: &RawValue = serde_json::from_slice(bytes).map_err(|_| bad_body())?;
    if let Some(credential) = credential {
        credential.check_body(body)?;
    }
    if let Some(cookies) = cookies {
        cookies.check_body(body)?;
    }
    serde_json::to_string(&Envelope {
        response: Reply {
            route,
            status,
            body,
        },
    })
    .map_err(|_| bad_body())
}
