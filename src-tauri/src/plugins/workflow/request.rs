//! 静态地址仍是授权边界。动态部分按声明逐段追加，不把整个 URL 或任意头交给插件。
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::{header::HeaderMap, RequestBuilder};
use serde_json::{Map, Value};
use url::Url;

use super::{
    bad_step, build_client, HeaderValue, Http, PluginError, Result, ServiceRoute, CONTENT_TYPE,
    REQUEST_TIMEOUT,
};
use crate::plugins::AccountSpec;

fn invalid_path() -> PluginError {
    PluginError::Denied("路径须按清单提供，每个参数只能是一个安全的路径段".into())
}

fn invalid_headers() -> PluginError {
    PluginError::Denied("请求头未获授权、重复或含有不安全的内容".into())
}

fn segment(value: &str) -> bool {
    // 只接受文字、数字和 RFC 3986 的非保留标点。尤其不能含 %、斜杠、分号、
    // 单独的点或点点，以免服务器、网关或第二次解码改变所处目录。
    !matches!(value, "" | "." | "..")
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '.' | '_' | '~'))
}

impl Http<'_> {
    fn endpoint(&self, route: &ServiceRoute) -> Result<Url> {
        let mut url = Url::parse(&route.endpoint).map_err(|_| bad_step())?;
        let keys = route.path_keys.as_deref().unwrap_or_default();
        if keys.len() != self.path.as_ref().map_or(0, Map::len) {
            return Err(invalid_path());
        }
        if let Some(path) = &self.path {
            let mut parts = url.path_segments_mut().map_err(|_| invalid_path())?;
            parts.pop_if_empty();
            for key in keys {
                let value = path
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|s| segment(s))
                    .ok_or_else(invalid_path)?;
                parts.push(value);
            }
        }
        if let Some(query) = self.query.as_ref().filter(|q| !q.is_empty()) {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query {
                if !route.query_keys.contains(key) {
                    return Err(PluginError::Denied("插件请求了路由未声明的查询参数".into()));
                }
                pairs.append_pair(key, value.as_str().ok_or_else(bad_step)?);
            }
        }
        Ok(url)
    }

    fn request_headers(
        &self,
        route: &ServiceRoute,
        account: Option<&AccountSpec>,
    ) -> Result<HeaderMap> {
        let mut result = HeaderMap::new();
        let Some(headers) = &self.headers else {
            return Ok(result);
        };
        let declared = route.header_keys.as_ref().ok_or_else(invalid_headers)?;
        for (name, raw) in headers {
            if !declared.iter().any(|key| key.eq_ignore_ascii_case(name)) {
                return Err(invalid_headers());
            }
            let key = ServiceRoute::metadata_header(name, account).ok_or_else(invalid_headers)?;
            let value = raw
                .as_str()
                .filter(|s| s.trim() == *s && s.bytes().all(|b| b == b' ' || b.is_ascii_graphic()))
                .ok_or_else(invalid_headers)?;
            let value = HeaderValue::from_str(value).map_err(|_| invalid_headers())?;
            if result.insert(key, value).is_some() {
                return Err(invalid_headers());
            }
        }
        Ok(result)
    }

    pub(super) fn prepare(
        self,
        route: &ServiceRoute,
        account: Option<&AccountSpec>,
        stream: Option<&str>,
    ) -> Result<(RequestBuilder, Url)> {
        if self.route != route.id
            || route.stream.as_deref() != stream
            || (stream.is_some() && route.cookies == Some(true))
            || (stream == Some("websocket") && route.method != "GET")
        {
            return Err(PluginError::Denied(
                "请求方式与该路由声明的传输类型不符".into(),
            ));
        }
        let url = self.endpoint(route)?;
        let headers = self.request_headers(route, account)?;
        let client = build_client(
            &route.endpoint,
            Some(REQUEST_TIMEOUT),
            stream == Some("websocket"),
        )?;
        // 必须与清单声明一一对应。拒绝同时携带多种请求体，避免默默忽略其中的数据。
        let request = match (
            route.method.as_str(),
            route.body_format.as_deref(),
            self.body,
            self.form,
            self.binary,
        ) {
            ("GET", None, None, None, None) => client.get(url.clone()),
            ("POST", None, Some(body), None, None) => client
                .post(url.clone())
                .header(CONTENT_TYPE, "application/json")
                .body(body.get().to_owned()),
            ("POST", Some("form"), None, Some(values), None) => {
                let mut form = url::form_urlencoded::Serializer::new(String::new());
                for (name, value) in values {
                    form.append_pair(&name, value.as_str().ok_or_else(bad_step)?);
                }
                client
                    .post(url.clone())
                    .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(form.finish())
            }
            ("POST", Some("binary"), None, None, Some(value)) => {
                let bytes = STANDARD.decode(value.as_bytes()).map_err(|_| bad_step())?;
                client
                    .post(url.clone())
                    .header(CONTENT_TYPE, "application/octet-stream")
                    .body(bytes)
            }
            _ => return Err(bad_step()),
        };
        Ok((request.headers(headers), url))
    }
}
