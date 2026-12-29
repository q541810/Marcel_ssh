//! 插件只能引用清单里的固定路由。OAuth、模型流和多步 JSON 都使用同一套
//! 目标与鉴权头检查。响应头、错误原文和任何底层网络错误均不进入插件或界面。
use std::time::Duration;

use reqwest::header::{HeaderName, HeaderValue, ACCEPT, CONTENT_TYPE};
use reqwest::{Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{value::RawValue, Value};
use tokio::sync::watch;
use zeroize::Zeroizing;

use super::{active, bad_step, present, AccountCredential, PluginError, Result, Workflow};
use crate::plugins::package::{valid_account_header, valid_model_endpoint};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn plugin_http_client(endpoint: &str) -> Result<Client> {
    if !valid_model_endpoint(endpoint) {
        return Err(PluginError::Invalid("插件服务地址无效".into()));
    }
    let mut builder = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never());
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
        let prefixed = (key.len() < 8 && !self.prefix.is_empty())
            .then(|| Zeroizing::new(format!("{}{key}", self.prefix)));
        move |text| {
            if key.len() >= 8 {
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
        let reflected = || PluginError::Denied("插件服务回显了鉴权信息，已停止接收".into());
        let matches = self.echo_matcher();
        let mut rest = body.get();
        if matches(rest) {
            return Err(reflected());
        }
        if self.secret.len() >= 8 && !rest.contains('\\') {
            return Ok(());
        }
        while let Some(start) = rest.find('"') {
            let mut strings =
                serde_json::Deserializer::from_str(&rest[start..]).into_iter::<String>();
            let text = strings
                .next()
                .and_then(|value| value.ok())
                .ok_or_else(bad_body)?;
            if matches(&Zeroizing::new(text)) {
                return Err(reflected());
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
    #[serde(default, borrow, deserialize_with = "present")]
    body: Option<&'a RawValue>,
}

impl Workflow {
    pub(super) async fn http(
        &self,
        step: Http<'_>,
        cancel: &watch::Receiver<bool>,
    ) -> Result<String> {
        let route = self
            .services
            .routes
            .iter()
            .find(|route| route.id == step.route)
            .ok_or_else(|| PluginError::Denied("插件未声明这条网络路由".into()))?;
        self.require(&route.permission(), &route.name)?;
        let client = plugin_http_client(&route.endpoint)?;
        let mut request = match (route.method.as_str(), step.body) {
            ("GET", None) => client.get(&route.endpoint),
            ("POST", Some(body)) => client
                .post(&route.endpoint)
                .header(CONTENT_TYPE, "application/json")
                .body(body.get().to_owned()),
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
        active(cancel)?;
        let response = request
            .header(ACCEPT, "application/json")
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(network_error)?;
        active(cancel)?;
        let status = response.status();
        if !status.is_success() {
            if let (StatusCode::UNAUTHORIZED, Some(token)) = (status, &credential) {
                // 不代替用户重发可能已经执行的操作。下次只刷新被拒绝的那个令牌。
                self.rejected(&token.secret).await?;
            }
            return Err(status_error(status));
        }
        let bytes = read_body(response, self.capacity).await?;
        active(cancel)?;
        response_input(&route.id, status.as_u16(), &bytes, credential.as_ref())
    }
}

fn bad_body() -> PluginError {
    PluginError::Runtime("插件服务未返回有效的 JSON 数据".into())
}

fn network_error(error: reqwest::Error) -> PluginError {
    if error.is_timeout() {
        PluginError::Runtime("插件网络请求超时，请稍后重试".into())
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

async fn read_body(mut response: Response, capacity: usize) -> Result<Zeroizing<Vec<u8>>> {
    let limit = || PluginError::Limit("插件服务响应超过插件声明的缓冲区容量".into());
    if response
        .content_length()
        .is_some_and(|len| len > capacity as u64)
    {
        return Err(limit());
    }
    let mut bytes = Zeroizing::new(Vec::new());
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        // 解压后的实际字节数也受限。只对完整的响应做一次 UTF-8 与 JSON 校验。
        if chunk.len() > capacity - bytes.len() {
            return Err(limit());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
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
