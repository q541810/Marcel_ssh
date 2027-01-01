//! 插件只能引用清单里的固定路由。OAuth、模型流和多步 JSON 都使用同一套
//! 目标与鉴权头检查。响应头、错误原文和任何底层网络错误均不进入插件或界面。
use std::borrow::Cow;
use std::time::Duration;

use reqwest::header::{HeaderName, HeaderValue, ACCEPT, CONTENT_LENGTH, CONTENT_TYPE};
use reqwest::{Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{value::RawValue, Value};
use tokio::sync::watch;
use zeroize::Zeroizing;

use super::{
    active, bad_step, present, AccountCredential, Authority, PluginError, Result, Workflow,
};
use crate::plugins::manager::blocking;
use crate::plugins::package::{read_unique_value, valid_account_header, valid_model_endpoint};
use crate::plugins::PluginFile;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(300);

/// 文件传输可能要等待服务端生成结果，JSON 内嵌文件也按传输计时。
pub(in crate::plugins) enum RequestMode {
    Json {
        query: Option<serde_json::Map<String, Value>>,
    },
    Transfer {
        binary: bool,
    },
}

pub(crate) fn plugin_http_client(endpoint: &str) -> Result<Client> {
    build_client(endpoint, None)
}

fn build_client(endpoint: &str, connect_timeout: Option<Duration>) -> Result<Client> {
    if !valid_model_endpoint(endpoint) {
        return Err(PluginError::Invalid("插件服务地址无效".into()));
    }
    let mut builder = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never());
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
        // 媒体服务中单个 Base64 字段可达数 MiB；无转义时借用响应原文。
        #[derive(Deserialize)]
        struct Text<'a>(#[serde(borrow)] Cow<'a, str>);

        let matches = self.echo_matcher();
        let mut rest = body.get();
        if matches(rest) {
            return Err(Self::reflected());
        }
        if !self.short_placeholder() && !rest.contains('\\') {
            return Ok(());
        }
        while let Some(start) = rest.find('"') {
            let mut strings =
                serde_json::Deserializer::from_str(&rest[start..]).into_iter::<Text>();
            let Text(text) = strings
                .next()
                .and_then(|value| value.ok())
                .ok_or_else(bad_body)?;
            if match text {
                Cow::Borrowed(value) => matches(value),
                Cow::Owned(value) => matches(&Zeroizing::new(value)),
            } {
                return Err(Self::reflected());
            }
            rest = &rest[start + strings.byte_offset()..];
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Http<'a> {
    route: String,
    #[serde(default, deserialize_with = "read_query")]
    query: Option<serde_json::Map<String, Value>>,
    #[serde(default, borrow, deserialize_with = "present")]
    body: Option<&'a RawValue>,
}

fn read_query<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> std::result::Result<Option<serde_json::Map<String, Value>>, D::Error> {
    match read_unique_value(de)? {
        Value::Object(values) if values.values().all(Value::is_string) => Ok(Some(values)),
        _ => Err(serde::de::Error::custom("查询参数须为字符串键值对")),
    }
}

/// 仅供宿主内部消费。文件下载和普通 JSON 一起经过路由授权、鉴权和状态检查。
pub(in crate::plugins) struct HttpReply {
    route: String,
    capacity: usize,
    response: Response,
    pub(in crate::plugins) credential: Option<AccountCredential>,
}

impl Workflow {
    pub(super) async fn http(
        &self,
        step: Http<'_>,
        cancel: &watch::Receiver<bool>,
        authority: Option<&Authority>,
    ) -> Result<String> {
        self.request_http(
            &step.route,
            step.body,
            None,
            RequestMode::Json { query: step.query },
            cancel,
            authority,
        )
        .await?
        .json(cancel)
        .await
    }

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
        let route = self
            .services
            .routes
            .iter()
            .find(|route| route.id == route_id)
            .ok_or_else(|| PluginError::Denied("插件未声明这条网络路由".into()))?;
        self.require(&route.permission(), &route.name)?;
        let mut endpoint = url::Url::parse(&route.endpoint).map_err(|_| bad_step())?;
        let (accept, timeout) = match mode {
            RequestMode::Json { query } => {
                // 不解析插件提供的 URL 片段。名称和值分别编码，不能插入路径、参数或片段。
                if let Some(params) = query.filter(|p| !p.is_empty()) {
                    let mut pairs = endpoint.query_pairs_mut();
                    for (key, value) in params {
                        if !route.query_keys.contains(&key) {
                            return Err(PluginError::Denied(
                                "插件请求了路由未声明的查询参数".into(),
                            ));
                        }
                        pairs.append_pair(&key, value.as_str().ok_or_else(bad_step)?);
                    }
                }
                ("application/json", REQUEST_TIMEOUT)
            }
            RequestMode::Transfer { binary: false } => ("application/json", TRANSFER_TIMEOUT),
            RequestMode::Transfer { binary: true } => ("*/*", TRANSFER_TIMEOUT),
        };
        let client = build_client(&route.endpoint, Some(REQUEST_TIMEOUT))?;
        let mut request = match (route.method.as_str(), body, input) {
            ("GET", None, None) => client.get(endpoint),
            ("POST", Some(body), None) => client
                .post(endpoint)
                .header(CONTENT_TYPE, "application/json")
                .body(body.get().to_owned()),
            ("POST", None, Some(input)) => {
                // 来自本次调用的私有、只读副本，文件名和原始选择器路径均不外传。
                let work = input.clone();
                let file = blocking(move || work.reopen()).await?;
                client
                    .post(endpoint)
                    .header(CONTENT_TYPE, input.mime.as_str())
                    .header(CONTENT_LENGTH, input.size)
                    .body(tokio::fs::File::from_std(file))
            }
            _ => return Err(bad_step()),
        };
        active(cancel)?;
        let credential = if route.use_account {
            let credential = self.credential().await?;
            let (name, value) = credential.http_header()?;
            request = request.header(name, value);
            Some(credential)
        } else {
            None
        };
        // 打开上传文件、等待账号刷新期间，另一份 Marcel 可能已切换服务。
        // 发送前再核对一次选择和插件修订，不能只在收到回包后丢弃旧结果。
        if let Some(authority) = authority {
            authority.verify().await?;
        }
        active(cancel)?;
        let request = request.header(ACCEPT, accept).timeout(timeout);
        #[cfg(not(test))]
        let response = network(request.send(), cancel).await?;
        #[cfg(test)]
        let response = match &self.registry.simulation {
            Some(transport) => {
                crate::plugins::simulation::respond(transport, route_id, request, cancel).await?
            }
            None => network(request.send(), cancel).await?,
        };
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

impl HttpReply {
    pub(in crate::plugins) fn content_length(&self) -> Option<u64> {
        self.response.content_length()
    }

    pub(in crate::plugins) async fn next_chunk(
        &mut self,
        cancel: &watch::Receiver<bool>,
    ) -> Result<Option<impl AsRef<[u8]> + 'static>> {
        active(cancel)?;
        let chunk = network(self.response.chunk(), cancel).await?;
        active(cancel)?;
        Ok(chunk)
    }

    pub(in crate::plugins) async fn read_bounded(
        &mut self,
        capacity: usize,
        limit: fn() -> PluginError,
        cancel: &watch::Receiver<bool>,
    ) -> Result<Zeroizing<Vec<u8>>> {
        if self
            .content_length()
            .is_some_and(|len| len > capacity as u64)
        {
            return Err(limit());
        }
        let mut bytes = Zeroizing::new(Vec::new());
        while let Some(chunk) = self.next_chunk(cancel).await? {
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

    pub(in crate::plugins) async fn json(
        mut self,
        cancel: &watch::Receiver<bool>,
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
        )
    }
}

fn bad_body() -> PluginError {
    PluginError::Runtime("插件服务未返回有效的 JSON 数据".into())
}

async fn network<T>(
    request: impl std::future::Future<Output = reqwest::Result<T>>,
    cancel: &watch::Receiver<bool>,
) -> Result<T> {
    let mut stop = cancel.clone();
    tokio::select! {
        biased;
        _ = stop.wait_for(|cancelled| *cancelled) => Err(PluginError::Cancelled),
        result = request => result.map_err(network_error),
    }
}

fn network_error(error: reqwest::Error) -> PluginError {
    if error.is_timeout() {
        PluginError::Runtime("插件网络请求超时，服务可能已经处理，请先核对结果再重试".into())
    } else {
        PluginError::Runtime("插件网络请求失败，请检查网络和服务地址".into())
    }
}

fn status_error(status: StatusCode) -> PluginError {
    let reason = match status.as_u16() {
        300..=399 => "插件不允许重定向，请使用服务的最终地址",
        401 | 403 => "插件服务拒绝访问，请检查账号和授权",
        429 => "插件服务请求过于频繁或额度不足",
        _ => "插件服务未接受本次请求",
    };
    PluginError::Runtime(format!("{reason}（HTTP {}）", status.as_u16()))
}

fn response_input(
    route: &str,
    status: u16,
    bytes: &[u8],
    credential: Option<&AccountCredential>,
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
    serde_json::to_string(&Envelope {
        response: Reply {
            route,
            status,
            body,
        },
    })
    .map_err(|_| bad_body())
}
