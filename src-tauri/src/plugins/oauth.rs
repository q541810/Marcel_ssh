//! 原生应用的 OAuth 公共客户端。只接收已核验、已授权清单中的端点。
//! 校验码、授权码和令牌均由宿主持有，不能从浏览器或插件指定换票地址。
mod callback;

#[cfg(test)]
mod tests;

use std::time::Duration;

use axum::body::Bytes;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use reqwest::{header, StatusCode};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use url::Url;
use zeroize::Zeroizing;

use super::{package::OAuthSpec, plugin_http_client, valid_model_endpoint, PluginError, Result};

const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESPONSE: usize = 256 * 1024;

pub(super) struct Tokens {
    pub access: Zeroizing<String>,
    pub refresh: Option<Zeroizing<String>>,
    pub expires_at: Option<i64>,
}

fn failure(message: &str) -> PluginError {
    PluginError::Runtime(message.into())
}

fn nonce() -> Result<Zeroizing<String>> {
    let mut random = Zeroizing::new([0u8; 32]);
    getrandom::getrandom(&mut *random).map_err(|_| failure("无法生成登录校验码，请重试"))?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(&random[..])))
}

pub(super) async fn login(
    spec: &OAuthSpec,
    open: impl FnOnce(String) -> Result<()> + Send,
) -> Result<Tokens> {
    let (mut url, issuer) = verify_endpoints(spec).await?;
    let verifier = nonce()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = nonce()?;
    let callback = callback::Callback::bind().await?;
    let redirect = callback.url();
    {
        let mut params = url.query_pairs_mut();
        params
            .append_pair("response_type", "code")
            .append_pair("client_id", &spec.client_id)
            .append_pair("redirect_uri", &redirect)
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        if !spec.scopes.is_empty() {
            params.append_pair("scope", &spec.scopes.join(" "));
        }
        params.extend_pairs(&spec.authorization_params);
    }
    open(url.into()).map_err(|_| failure("无法打开登录页，请检查系统默认浏览器后重试"))?;
    let code = callback.wait(state, issuer).await?;
    exchange(
        spec,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &redirect),
            ("code_verifier", &verifier),
        ],
    )
    .await
}

pub(super) async fn refresh(
    spec: &OAuthSpec,
    refresh_token: &str,
    before_exchange: impl std::future::Future<Output = Result<()>> + Send,
) -> Result<Tokens> {
    verify_endpoints(spec).await?;
    // 跨源发现可能耗时，发出刷新凭据前再次验证修订仍然有效。
    before_exchange.await?;
    exchange(
        spec,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ],
    )
    .await
}

struct Issuer {
    id: String,
    required: bool,
    allow_root_slash: bool,
}

impl Issuer {
    fn matches(&self, value: &str) -> bool {
        value == self.id
            || (self.allow_root_slash && value.strip_suffix('/') == Some(self.id.as_str()))
    }
}

#[derive(Deserialize)]
struct Metadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
}

fn unverified() -> PluginError {
    failure("无法核实登录服务与令牌地址的关联，请检查插件的登录配置")
}

/// 跨域换票前，必须由授权服务自己的公开配置确认令牌接收方。
/// 地址从授权页的源构造，不能使用插件、回调或元数据给出的发现地址。
async fn verify_endpoints(spec: &OAuthSpec) -> Result<(Url, Issuer)> {
    if !spec.valid_params() {
        return Err(unverified());
    }
    let endpoint = |raw: &str| {
        if !valid_model_endpoint(raw) {
            return Err(unverified());
        }
        Url::parse(raw).map_err(|_| unverified())
    };
    let auth = endpoint(&spec.authorization_endpoint)?;
    let token = endpoint(&spec.token_endpoint)?;
    let origin = auth.origin().ascii_serialization();
    let issuer = Issuer {
        id: spec.issuer.as_ref().unwrap_or(&origin).clone(),
        required: spec.issuer.is_some(),
        allow_root_slash: spec.issuer.is_none(),
    };
    let issuer_url = endpoint(&issuer.id)?;
    if issuer_url.origin() != auth.origin() {
        return Err(unverified());
    }
    if auth.origin() == token.origin() {
        return Ok((auth, issuer));
    }
    // RFC 8414 在路径之前插入发现路径，OpenID Connect 则将它附在末尾。
    let path = issuer_url.path().trim_end_matches('/');
    for url in [
        format!("{origin}/.well-known/oauth-authorization-server{path}"),
        format!("{origin}{path}/.well-known/openid-configuration"),
    ] {
        let response = plugin_http_client(&url)?
            .get(url)
            .header(header::ACCEPT, "application/json")
            .timeout(HTTP_TIMEOUT)
            .send()
            .await
            .map_err(network_error)?;
        match response.status() {
            StatusCode::NOT_FOUND | StatusCode::GONE | StatusCode::METHOD_NOT_ALLOWED => continue,
            StatusCode::OK => {}
            _ => return Err(unverified()),
        }
        let metadata: Metadata =
            serde_json::from_slice(&read_body(response).await?).map_err(|_| unverified())?;
        if !issuer.matches(&metadata.issuer)
            || metadata.authorization_endpoint != spec.authorization_endpoint
            || metadata.token_endpoint != spec.token_endpoint
        {
            return Err(unverified());
        }
        return Ok((
            auth,
            Issuer {
                id: metadata.issuer,
                required: issuer.required
                    || metadata.authorization_response_iss_parameter_supported,
                allow_root_slash: false,
            },
        ));
    }
    Err(unverified())
}

fn network_error(err: reqwest::Error) -> PluginError {
    if err.is_timeout() {
        failure("登录服务响应超时，请稍后重试")
    } else {
        failure("无法连接登录服务，请检查网络后重试")
    }
}

async fn read_body(mut response: reqwest::Response) -> Result<Zeroizing<Vec<u8>>> {
    let mut body = Zeroizing::new(Vec::with_capacity(MAX_RESPONSE));
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        if chunk.len() > MAX_RESPONSE - body.len() {
            return Err(failure("登录服务返回的内容过大"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// 先包裹每一个字段，后面的字段即使解析失败也会清空已读凭据。
#[derive(Deserialize)]
#[serde(from = "String")]
struct Secret(Zeroizing<String>);

impl From<String> for Secret {
    fn from(value: String) -> Self {
        Self(Zeroizing::new(value))
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: Secret,
    expires_in: Option<u64>,
    refresh_token: Option<Secret>,
    token_type: Option<String>,
    error: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct TokenError {
    error: Secret,
}

fn invalid_response() -> PluginError {
    failure("登录服务返回的令牌格式无效，请检查插件的登录配置")
}

/// 与密钥链存取共用。发往 HTTP 请求头的访问令牌必须无空格，
/// 刷新凭据只进入编码后的表单，可以包含 RFC 6749 允许的空格。
pub(super) fn valid_secret(value: &str, refresh: bool) -> bool {
    !value.trim().is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_graphic() || (refresh && b == b' '))
}

fn parse_tokens(status: StatusCode, body: &[u8]) -> Result<Tokens> {
    if status != StatusCode::OK {
        // 只有明确的 invalid_grant 能让账号失效。网关中断、临时错误或
        // 其他状态下的响应内容都不能用来删除仍有效的凭据。
        if matches!(status, StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED)
            && serde_json::from_slice::<TokenError>(body)
                .is_ok_and(|payload| payload.error.0.as_str() == "invalid_grant")
        {
            return Err(PluginError::Denied("登录授权已失效，请重新登录".into()));
        }
        return Err(failure(&format!(
            "登录服务请求失败（HTTP {}），请稍后重试",
            status.as_u16()
        )));
    }
    let payload: TokenResponse = serde_json::from_slice(body).map_err(|_| invalid_response())?;
    let Secret(access) = payload.access_token;
    let refresh = payload.refresh_token.map(|token| token.0);
    if payload.error.is_some()
        || !valid_secret(&access, false)
        || refresh.as_ref().is_some_and(|s| !valid_secret(s, true))
        || payload
            .token_type
            .as_ref()
            .is_some_and(|s| !s.eq_ignore_ascii_case("bearer"))
    {
        return Err(invalid_response());
    }
    let expires_at = match payload.expires_in {
        None => None,
        Some(0) => return Err(invalid_response()),
        Some(seconds) => Some(
            chrono::Utc::now()
                .timestamp()
                .checked_add(i64::try_from(seconds).map_err(|_| invalid_response())?)
                .ok_or_else(invalid_response)?,
        ),
    };
    Ok(Tokens {
        access,
        refresh,
        expires_at,
    })
}

fn encode_form(spec: &OAuthSpec, fields: &[(&str, &str)]) -> Bytes {
    // 先按百分号编码的最坏情况预留空间，避免扩容时留下凭据副本。
    // 请求体最后一个持有者释放时，包含校验码或刷新凭据的字节也一并清零。
    let capacity = 12
        + spec.client_id.len() * 3
        + spec
            .token_params
            .iter()
            .map(|(k, v)| k.len() + v.len() * 3 + 2)
            .sum::<usize>()
        + fields
            .iter()
            .map(|(k, v)| k.len() + v.len() * 3 + 2)
            .sum::<usize>();
    let mut form = url::form_urlencoded::Serializer::new(String::with_capacity(capacity));
    form.append_pair("client_id", &spec.client_id)
        .extend_pairs(&spec.token_params)
        .extend_pairs(fields);
    Bytes::from_owner(Zeroizing::new(form.finish().into_bytes()))
}

async fn exchange(spec: &OAuthSpec, fields: &[(&str, &str)]) -> Result<Tokens> {
    let client = plugin_http_client(&spec.token_endpoint)?;
    let response = client
        .post(&spec.token_endpoint)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::ACCEPT, "application/json")
        .body(encode_form(spec, fields))
        .timeout(HTTP_TIMEOUT)
        .send()
        .await
        .map_err(network_error)?;
    if response.status().is_redirection() {
        return Err(failure("登录服务禁止转发令牌请求，请使用最终的令牌地址"));
    }
    parse_tokens(response.status(), &read_body(response).await?)
}
