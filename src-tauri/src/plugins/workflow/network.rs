//! 按需网络只承载插件自己的请求。审批绑定规范源和方法，不从固定路由、
//! 账号或宿主浏览器取得凭据，也不让远端决定下一次访问的目标。
use std::{
    collections::{BTreeMap, HashSet},
    future::Future,
    sync::Arc,
    time::Duration,
};

use reqwest::{
    header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE},
    Method, RequestBuilder, Response,
};
use serde::{Deserialize, Serialize};
use serde_json::{value::RawValue, Map, Value};
use tokio::sync::watch;
use zeroize::Zeroizing;

use super::{active, bad_step, http, object, present, Authority, PluginError, Result, Workflow};
use crate::plugins::{
    json_size,
    package::{valid_account_header, NETWORK_REQUEST, NETWORK_RESPONSE_HEADERS},
    resources::{self, Permit},
    MAX_BUFFER_BYTES,
};

#[cfg(test)]
mod tests;

const ROUTE: &str = "$network";

/// 模型适配器与普通步骤共用。即便嵌套在模型结果里也要求命名字段，不能按
/// serde 的结构体字段顺序传数组。保留 JSON 原文，避免改写大整数和显式 null。
#[derive(Deserialize)]
#[serde(try_from = "Box<RawValue>")]
pub(in crate::plugins) struct Network {
    request: Request,
    size: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    endpoint: String,
    method: String,
    #[serde(default, deserialize_with = "http::read_query")]
    headers: Option<Map<String, Value>>,
    #[serde(default, deserialize_with = "read_response_headers")]
    response_headers: Option<HashSet<HeaderName>>,
    #[serde(default, deserialize_with = "http::read_query")]
    query: Option<Map<String, Value>>,
    #[serde(default, deserialize_with = "present")]
    body: Option<Box<RawValue>>,
    #[serde(default, deserialize_with = "present")]
    text: Option<String>,
    #[serde(default, deserialize_with = "present")]
    resume: Option<Box<RawValue>>,
}

impl TryFrom<Box<RawValue>> for Network {
    type Error = PluginError;

    fn try_from(raw: Box<RawValue>) -> Result<Self> {
        let size = raw.get().len();
        if size > MAX_BUFFER_BYTES {
            return Err(too_large());
        }
        Ok(Self {
            request: object(raw.get())?,
            size,
        })
    }
}

fn too_large() -> PluginError {
    PluginError::Limit("网络请求或响应超过插件声明的缓冲区容量".into())
}

fn read_response_headers<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> std::result::Result<Option<HashSet<HeaderName>>, D::Error> {
    let invalid = || serde::de::Error::custom("请逐项指定有效且不重复的响应头名称");
    let mut names = HashSet::new();
    for raw in Vec::<String>::deserialize(de)? {
        let name = HeaderName::from_bytes(raw.as_bytes()).map_err(|_| invalid())?;
        // HTTP 字段名本身允许星号，但这里不接受通配选择。HeaderName 按小写去重。
        if raw.contains('*') || !names.insert(name) {
            return Err(invalid());
        }
    }
    if names.is_empty() {
        return Err(invalid());
    }
    Ok(Some(names))
}

fn invalid_headers() -> PluginError {
    PluginError::Denied("插件网络请求头重复或含有不安全的内容".into())
}

fn headers(fields: Option<Map<String, Value>>) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    let Some(fields) = fields else {
        return Ok(headers);
    };
    // HeaderMap 有容量上限。连同客户端自动生成的主机、长度等字段一起预留，
    // 极多短字段也必须作为无效输入拒绝，不能触发 insert 的容量 panic。
    headers
        .try_reserve(fields.len() + 8)
        .map_err(|_| invalid_headers())?;
    for (name, raw) in fields {
        let Value::String(raw) = raw else {
            return Err(invalid_headers());
        };
        let raw = Zeroizing::new(raw);
        let key = HeaderName::from_bytes(name.as_bytes()).map_err(|_| invalid_headers())?;
        // 复用宿主对分帧、代理、改写目标和方法等控制头的拦截（含下划线别名）。
        // 内容协商、条件请求与插件显式给出的 Cookie 不需要宿主保存任何状态。
        if !matches!(
            key.as_str(),
            "accept"
                | "accept-language"
                | "content-type"
                | "cookie"
                | "user-agent"
                | "date"
                | "cache-control"
                | "pragma"
                | "range"
                | "if-range"
                | "if-match"
                | "if-none-match"
                | "if-modified-since"
                | "if-unmodified-since"
        ) && !valid_account_header(key.as_str(), "")
        {
            return Err(invalid_headers());
        }
        if raw.trim() != raw.as_str() || !raw.bytes().all(|b| b == b' ' || b.is_ascii_graphic()) {
            return Err(invalid_headers());
        }
        let mut value = HeaderValue::from_str(&raw).map_err(|_| invalid_headers())?;
        // 自定义字段名也可能承载插件自己的凭据。
        value.set_sensitive(true);
        if headers
            .try_insert(key, value)
            .map_err(|_| invalid_headers())?
            .is_some()
        {
            return Err(invalid_headers());
        }
    }
    Ok(headers)
}

/// 模型发包只限等待响应头，后续逐块计时。普通步骤的总时限还要覆盖响应体。
pub(in crate::plugins) enum Transfer<'a> {
    Step(&'a super::Target),
    Model(Duration),
}

fn model_error(error: reqwest::Error) -> PluginError {
    if error.is_timeout() {
        PluginError::ModelTimeout
    } else if error.is_builder() {
        bad_step()
    } else {
        PluginError::ModelNetwork
    }
}

impl Request {
    fn prepare(self, total: Option<Duration>) -> Result<(String, Method, RequestBuilder)> {
        // 普通步骤核权后会取走这两项。最终模型请求没有下一步可以交付它们。
        if self.resume.is_some() || self.response_headers.is_some() {
            return Err(bad_step());
        }
        let method = match self.method.as_str() {
            "GET" => Method::GET,
            "HEAD" => Method::HEAD,
            "POST" => Method::POST,
            "PUT" => Method::PUT,
            "PATCH" => Method::PATCH,
            "DELETE" => Method::DELETE,
            "OPTIONS" => Method::OPTIONS,
            _ => return Err(bad_step()),
        };
        let mut headers = headers(self.headers)?;
        let payload = match (self.body, self.text) {
            (None, None) => None,
            (Some(_), Some(_)) => return Err(bad_step()),
            _ if method == Method::GET || method == Method::HEAD => return Err(bad_step()),
            (Some(raw), None) => Some(("application/json", raw.get().to_owned())),
            (None, Some(text)) => Some(("text/plain; charset=utf-8", text)),
        };
        // 与固定路由共用 valid_model_endpoint、禁重定向和禁重试策略。先验证
        // 原始地址，再逐对编码查询，审批与发送始终取自同一个 URL。
        let client = http::build_client(&self.endpoint, total, false)?;
        let mut url = url::Url::parse(&self.endpoint).map_err(|_| bad_step())?;
        if let Some(values) = self.query.filter(|pairs| !pairs.is_empty()) {
            let mut query = url.query_pairs_mut();
            for (name, value) in values {
                query.append_pair(&name, value.as_str().ok_or_else(bad_step)?);
            }
        }
        let origin = url.origin().ascii_serialization();
        let mut request = client.request(method.clone(), url);
        if let Some(timeout) = total {
            request = request.timeout(timeout);
        }
        if let Some((content_type, body)) = payload {
            headers
                .entry(CONTENT_TYPE)
                .or_insert(HeaderValue::from_static(content_type));
            request = request.body(body);
        }
        Ok((origin, method, request.headers(headers)))
    }
}

/// 授权可在服务迟迟不回包时撤销。复核不另起后台任务；取消或失效时连同
/// 本段传输一起丢弃。即时完成的响应也必须通过交付前的最后一次核验。
async fn guarded<T>(
    permit: &Permit,
    cancel: &watch::Receiver<bool>,
    transfer: impl Future<Output = Result<T>>,
) -> Result<T> {
    let mut stop = cancel.clone();
    let revoked = async {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if let Err(error) = permit.verify().await {
                break error;
            }
        }
    };
    let result = tokio::select! {
        biased;
        _ = stop.wait_for(|value| *value) => return Err(PluginError::Cancelled),
        error = revoked => return Err(error),
        result = transfer => result?,
    };
    active(cancel)?;
    permit.verify().await?;
    active(cancel)?;
    Ok(result)
}

/// 审批和传输分开，让调用方在用户决定后复核资料来源。请求与许可只能成对消费。
pub(in crate::plugins) async fn prepare<'a>(
    step: Network,
    authority: &'a Authority,
    cancel: &'a watch::Receiver<bool>,
    transfer: Transfer<'a>,
) -> Result<impl Future<Output = Result<(Response, Permit)>> + 'a> {
    active(cancel)?;
    let total = matches!(transfer, Transfer::Step(_)).then_some(http::REQUEST_TIMEOUT);
    let (origin, method, request) = step.request.prepare(total)?;
    let method = method.as_str();
    let permit = match transfer {
        Transfer::Step(target) => {
            resources::authorize_for(authority, target, &origin, method, cancel).await?
        }
        Transfer::Model(_) => resources::authorize(authority, &origin, method, cancel).await?,
    };
    Ok(async move {
        active(cancel)?;
        permit.check_local()?;
        // 审批与撤权复核不消耗发包预算，且不能把失效当作可重试的连接失败。
        let (timeout, classify): (_, fn(reqwest::Error) -> PluginError) = match transfer {
            Transfer::Step(_) => (http::REQUEST_TIMEOUT, http::network_error),
            Transfer::Model(timeout) => (timeout, model_error),
        };
        let send = http::send_request(&authority.registry, ROUTE, request, cancel, classify);
        let response = guarded(&permit, cancel, async {
            tokio::time::timeout(timeout, send)
                .await
                .map_err(|_| match transfer {
                    Transfer::Step(_) => http::timeout_error(),
                    Transfer::Model(_) => PluginError::ModelTimeout,
                })?
        })
        .await?;
        Ok((response, permit))
    })
}

impl Workflow {
    pub(in crate::plugins) async fn network(
        &self,
        guest: &mut super::GuestSession,
        mut step: Network,
        cancel: &watch::Receiver<bool>,
        authority: &Authority,
    ) -> Result<String> {
        active(cancel)?;
        if !Arc::ptr_eq(&self.registry, &authority.registry) {
            return Err(PluginError::Conflict);
        }
        if !self.services.requests_network() {
            return Err(PluginError::Denied("插件未声明按需网络资源".into()));
        }
        self.require(NETWORK_REQUEST, "申请网络访问")?;
        if step.size > self.capacity {
            return Err(too_large());
        }
        let requested = step.request.response_headers.take();
        if requested.is_some() {
            // 跨插件时 self 是实际接收方，不能借用根调用者的资源或授权。
            if !self
                .services
                .resources
                .iter()
                .any(|r| r == "responseHeaders")
            {
                return Err(PluginError::Denied("插件未声明读取网络响应头资源".into()));
            }
            self.require(NETWORK_RESPONSE_HEADERS, "读取网络响应头")?;
        }
        let resume = step.request.resume.take();
        let paused = if let Some(raw) = &resume {
            let mut de = serde_json::Deserializer::from_str(raw.get());
            if !crate::plugins::package::read_unique_value(&mut de)
                .map_err(|_| bad_step())?
                .is_object()
            {
                return Err(bad_step());
            }
            Some(guest.pause_network()?)
        } else {
            None
        };
        let send = prepare(step, authority, cancel, Transfer::Step(&self.target)).await?;
        let (response, permit) = send.await?;
        // 回包可能含插件自己的会话凭据。复核授权和恢复实例期间失败也要清空它。
        let mut reply = guarded(
            &permit,
            cancel,
            read_response(
                response,
                self.capacity,
                cancel,
                resume.as_deref(),
                requested.as_ref(),
            ),
        )
        .await?;
        if let Some((paused, reservation)) = paused {
            // 审批后可能还需等待本机运行名额。撤权时立即丢弃这次响应，不重新申请。
            guarded(
                &permit,
                cancel,
                guest.resume(&self.registry, reservation, &self.target, paused),
            )
            .await?;
        }
        Ok(std::mem::take(&mut *reply))
    }
}

fn selected_headers<'a>(
    headers: &'a HeaderMap,
    requested: &'a HashSet<HeaderName>,
) -> Result<BTreeMap<&'a str, Vec<&'a str>>> {
    let mut selected = BTreeMap::new();
    for name in requested {
        // Set-Cookie 等字段的值自身可以包含逗号，不拼接、不拆分、不写入 Cookie 仓库。
        for value in headers.get_all(name).iter() {
            let text = std::str::from_utf8(value.as_bytes()).map_err(|_| {
                PluginError::Runtime("插件网络服务返回了无效的 UTF-8 响应头".into())
            })?;
            selected
                .entry(name.as_str())
                .or_insert_with(Vec::new)
                .push(text);
        }
    }
    Ok(selected)
}

async fn read_response(
    mut response: Response,
    capacity: usize,
    cancel: &watch::Receiver<bool>,
    resume: Option<&RawValue>,
    requested: Option<&HashSet<HeaderName>>,
) -> Result<Zeroizing<String>> {
    #[derive(Serialize)]
    struct Envelope<'a> {
        network: Reply<'a>,
        #[serde(skip_serializing_if = "Option::is_none")]
        resume: Option<&'a RawValue>,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Reply<'a> {
        status: u16,
        text: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        content_type: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        headers: Option<BTreeMap<&'a str, Vec<&'a str>>>,
    }

    // 非 2xx 也是插件协议的一部分；不据此刷新宿主账号，也不交付其余响应头。
    let bytes = http::read_bounded(&mut response, capacity, too_large, cancel).await?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| PluginError::Runtime("插件网络服务未返回有效的 UTF-8 文本".into()))?;
    let envelope = Envelope {
        resume,
        network: Reply {
            status: response.status().as_u16(),
            text,
            content_type: response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            headers: requested
                .map(|names| selected_headers(response.headers(), names))
                .transpose()?,
        },
    };
    // 控制字符经过 JSON 转义可膨胀六倍，按实际编码算完再分配交付字符串。
    if json_size(&envelope).map_err(|_| bad_step())? > capacity {
        return Err(too_large());
    }
    serde_json::to_string(&envelope)
        .map(Zeroizing::new)
        .map_err(|_| bad_step())
}
