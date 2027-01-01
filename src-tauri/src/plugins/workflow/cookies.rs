//! 每次 Workflow::run 新建。仅借用 Cookie 的解析器，不读写系统、WebView 或外部浏览器的 Cookie。
use chrono::Utc;
use reqwest::header::{HeaderMap, SET_COOKIE};
use serde_json::value::RawValue;
use tauri::webview::cookie::Cookie;
use url::Url;
use zeroize::Zeroizing;

use super::{check_strings, HeaderName, HeaderValue, PluginError, Result, ServiceRoute};

// 服务响应不受 guest 的输入预算控制。限制存活的头部和历史回显检查数据，避免多步累积。
const COOKIE_BYTES: usize = 64 * 1024;
const COOKIE_COUNT: usize = 128;

#[derive(Default)]
pub(in crate::plugins::workflow) struct Cookies {
    bytes: usize,
    entries: Vec<Entry>,
}

struct Entry {
    route: String,
    account: Option<String>,
    endpoint: String,
    name: String,
    path: String,
    value: Zeroizing<String>,
    expires: Option<i64>,
    replaced: bool,
}

impl Entry {
    fn same_owner(&self, route: &ServiceRoute, account: Option<&str>) -> bool {
        self.route == route.id
            && self.account.as_deref() == account
            && self.endpoint == route.endpoint
    }

    fn matches(&self, path: &str, now: i64) -> bool {
        !self.replaced
            && self.expires.is_none_or(|end| end > now)
            && path.strip_prefix(&self.path).is_some_and(|tail| {
                tail.is_empty() || self.path.ends_with('/') || tail.starts_with('/')
            })
    }

    fn secret(&self) -> &str {
        self.value
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(&self.value)
    }

    fn reflected(&self, text: &str) -> bool {
        let secret = self.secret();
        if secret.is_empty() {
            return false;
        }
        if secret.len() >= 8 {
            return text.contains(secret);
        }
        // 短 Cookie 常为单个数字，不能把状态码或 JSON 序号误作令牌。
        text.trim() == secret
            || text.match_indices(&self.name).any(|(offset, _)| {
                text[offset + self.name.len()..]
                    .strip_prefix('=')
                    .is_some_and(|s| s.starts_with(secret) || s.starts_with(self.value.as_str()))
            })
    }
}

fn limit() -> PluginError {
    PluginError::Limit("本次插件调用的 Cookie 过多，已停止请求".into())
}

fn bad_cookie() -> PluginError {
    PluginError::Runtime("插件服务返回了无法识别的 Cookie，已停止请求".into())
}

fn default_path(path: &str) -> &str {
    path.rsplit_once('/')
        .map(|(parent, _)| parent)
        .filter(|s| !s.is_empty())
        .unwrap_or("/")
}

fn check_scope(route: &ServiceRoute, url: &Url) -> Result<()> {
    let origin = Url::parse(&route.endpoint)
        .map_err(|_| bad_cookie())?
        .origin();
    if route.cookies != Some(true) || origin != url.origin() || route.stream.is_some() {
        return Err(PluginError::Denied("Cookie 请求与授权服务不符".into()));
    }
    Ok(())
}

impl Cookies {
    pub(super) fn receive(
        &mut self,
        route: &ServiceRoute,
        account: Option<&str>,
        url: &Url,
        headers: &HeaderMap,
    ) -> Result<()> {
        check_scope(route, url)?;
        for value in headers.get_all(SET_COOKIE) {
            if self.entries.len() >= COOKIE_COUNT || value.len() > COOKIE_BYTES - self.bytes {
                return Err(limit());
            }
            self.bytes += value.len();
            let raw = value.to_str().map_err(|_| bad_cookie())?;
            let cookie = Cookie::parse(raw).map_err(|_| bad_cookie())?;
            let name = cookie.name();
            // 同一域下的其他路由也不共用。允许显式写当前主机名，但不接受跨子域共享。
            let domain_valid = cookie.domain().is_none_or(|domain| {
                url.host_str()
                    .is_some_and(|host| domain.eq_ignore_ascii_case(host))
            });
            let secure = cookie.secure().unwrap_or(false);
            let path = cookie
                .path()
                .filter(|path| path.starts_with('/'))
                .unwrap_or_else(|| default_path(url.path()));
            // 路径可能来自很长的动态参数。把实际保留的范围字段也计入预算，
            // 避免服务只返回许多短 Cookie 就复制多份长路径。
            let scope_bytes =
                route.id.len() + route.endpoint.len() + account.map_or(0, str::len) + path.len();
            if scope_bytes > COOKIE_BYTES - self.bytes {
                return Err(limit());
            }
            self.bytes += scope_bytes;
            if HeaderName::from_bytes(name.as_bytes()).is_err()
                || !cookie
                    .value_trimmed()
                    .bytes()
                    .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b',' | b';' | b'\\'))
            {
                return Err(bad_cookie());
            }
            let allowed = domain_valid
                && (!secure || url.scheme() == "https")
                && (!name.starts_with("__Secure-") || secure)
                && (!name.starts_with("__Host-")
                    || (secure && cookie.domain().is_none() && cookie.path() == Some("/")));
            let expires = cookie
                .max_age()
                .map(|age| Utc::now().timestamp().saturating_add(age.whole_seconds()))
                .or_else(|| cookie.expires_datetime().map(|time| time.unix_timestamp()));
            if allowed {
                for old in &mut self.entries {
                    if old.same_owner(route, account) && old.name == name && old.path == path {
                        old.replaced = true;
                    }
                }
            }
            // 即使已经被替换、删除或因域不符而忽略，仍须拦截本次调用内的意外明文回显。
            self.entries.push(Entry {
                route: route.id.clone(),
                account: account.map(str::to_owned),
                endpoint: route.endpoint.clone(),
                name: name.to_owned(),
                value: Zeroizing::new(cookie.value().to_owned()),
                path: path.to_owned(),
                expires,
                replaced: !allowed,
            });
        }
        Ok(())
    }

    pub(super) fn header(
        &self,
        route: &ServiceRoute,
        account: Option<&str>,
        url: &Url,
    ) -> Result<Option<HeaderValue>> {
        check_scope(route, url)?;
        let now = Utc::now().timestamp();
        let mut entries: Vec<_> = self
            .entries
            .iter()
            .filter(|entry| entry.same_owner(route, account) && entry.matches(url.path(), now))
            .collect();
        if entries.is_empty() {
            return Ok(None);
        }
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.path.len()));
        let mut text = Zeroizing::new(String::with_capacity(self.bytes));
        for entry in entries {
            if !text.is_empty() {
                text.push_str("; ");
            }
            text.push_str(&entry.name);
            text.push('=');
            text.push_str(&entry.value);
        }
        let mut header = HeaderValue::from_str(&text).map_err(|_| bad_cookie())?;
        header.set_sensitive(true);
        Ok(Some(header))
    }

    pub(super) fn check_body(&self, body: &RawValue) -> Result<()> {
        if self.entries.is_empty() {
            return Ok(());
        }
        let short = self.entries.iter().any(|entry| entry.secret().len() < 8);
        check_strings(body.get(), short, |text| {
            self.entries.iter().any(|entry| entry.reflected(text))
        })
    }
}
