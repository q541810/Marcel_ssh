//! 每次授权只绑定一个本机随机端口。监听器和收件人只归调用方持有，
//! 取消、超时、授权结束都会关闭，已建立的连接也不能替另一次登录交回结果。
use std::{future::IntoFuture, net::Ipv4Addr, sync::Arc, time::Duration};

use axum::{
    extract::State,
    http::{header, HeaderMap, Method, StatusCode, Uri},
    response::{Html, IntoResponse, Response},
    Router,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tokio::{net::TcpListener, sync::oneshot, time::timeout};
use zeroize::Zeroizing;

use super::{failure, Issuer, PluginError, Result};

const PATH: &str = "/oauth/callback";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

pub(super) struct Callback {
    listener: TcpListener,
    host: String,
}

type Code = Result<Zeroizing<String>>;

struct Pending {
    host: String,
    state: Zeroizing<String>,
    issuer: Issuer,
    sender: Mutex<Option<oneshot::Sender<Code>>>,
}

fn unavailable() -> PluginError {
    failure("无法接收登录结果，请返回本机插件重试")
}

impl Callback {
    pub(super) async fn bind() -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| unavailable())?;
        let host = listener
            .local_addr()
            .map_err(|_| unavailable())?
            .to_string();
        Ok(Self { listener, host })
    }

    pub(super) fn url(&self) -> String {
        format!("http://{}{PATH}", self.host)
    }

    pub(super) async fn wait(self, state: Zeroizing<String>, issuer: Issuer) -> Code {
        let (sender, receiver) = oneshot::channel();
        let router = Router::new().fallback(accept).with_state(Arc::new(Pending {
            host: self.host,
            state,
            issuer,
            sender: Mutex::new(Some(sender)),
        }));
        let (stop, stopping) = oneshot::channel::<()>();
        let server = axum::serve(self.listener, router)
            .with_graceful_shutdown(async move {
                let _ = stopping.await;
            })
            .into_future();
        tokio::pin!(server);
        let result = tokio::select! {
            _ = &mut server => return Err(unavailable()),
            code = timeout(LOGIN_TIMEOUT, receiver) => code
                .map_err(|_| failure("等待浏览器授权超时，请重新登录"))?
                .map_err(|_| unavailable())?,
        };
        // 让浏览器读完提示再收尾。空闲的预连接不应拖住令牌请求。
        drop(stop);
        let _ = timeout(Duration::from_secs(1), server).await;
        result
    }
}

async fn accept(
    State(pending): State<Arc<Pending>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if method == Method::GET
        && uri.authority().is_none()
        && uri.path() == PATH
        && headers.get_all(header::HOST).iter().count() == 1
        && headers
            .get(header::HOST)
            .is_some_and(|h| h.as_bytes() == pending.host.as_bytes())
    {
        if let Some(result) = pending.parse(uri.query().unwrap_or_default()) {
            let accepted = result.is_ok();
            if pending
                .sender
                .lock()
                .take()
                .is_some_and(|tx| tx.send(result).is_ok())
            {
                return if accepted {
                    page(
                        StatusCode::OK,
                        "已收到授权码",
                        "请返回 Marcel SSH 查看登录结果。",
                    )
                } else {
                    page(
                        StatusCode::OK,
                        "登录未完成",
                        "请返回 Marcel SSH 查看原因或重新登录。",
                    )
                };
            }
        }
    }
    page(
        StatusCode::BAD_REQUEST,
        "无法确认这次授权",
        "请返回 Marcel SSH，检查正在登录的账号。",
    )
}

impl Pending {
    fn parse(&self, query: &str) -> Option<Code> {
        let mut state = None;
        let mut code = None;
        let mut error = None;
        let mut issuer = None;
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            let field = match key.as_ref() {
                "state" => &mut state,
                "code" => &mut code,
                "error" => &mut error,
                "iss" => &mut issuer,
                _ => continue,
            };
            if field.replace(Zeroizing::new(value.into_owned())).is_some() {
                return None;
            }
        }
        if state?.as_str() != self.state.as_str() {
            return None;
        }
        if issuer
            .as_ref()
            .map_or(self.issuer.required, |s| !self.issuer.matches(s))
        {
            return Some(Err(failure("登录服务与授权结果不匹配，请检查插件配置")));
        }
        match (code, error) {
            (Some(code), None) if super::valid_secret(&code, true) => Some(Ok(code)),
            (None, Some(error)) if error.as_str() == "access_denied" => {
                Some(Err(PluginError::Denied("浏览器未授权本次登录".into())))
            }
            (None, Some(_)) => Some(Err(failure("登录服务未完成授权，请重试"))),
            _ => None,
        }
    }
}

/// 页面只展示宿主固定文案。清除地址栏中的一次性参数，禁缓存、来源传递及外部资源。
fn page(status: StatusCode, title: &'static str, message: &'static str) -> Response {
    const CLEAN_URL: &str = "history.replaceState(null,'',location.pathname)";
    let hash = STANDARD.encode(Sha256::digest(CLEAN_URL.as_bytes()));
    let policy = format!(
        "default-src 'none'; script-src 'sha256-{hash}'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
    );
    let body = format!(
        r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light dark"><title>Marcel SSH · {title}</title>
<script>{CLEAN_URL}</script>
<style>body{{font:1rem/1.6 system-ui,sans-serif;margin:16vh auto;padding:0 1.5rem;max-width:27rem}}
h1{{font-size:1.5rem;line-height:1.25}}small{{opacity:.75}}</style>
<main><small>Marcel SSH</small><h1>{title}</h1><p>{message}</p></main></html>"#
    );
    (
        status,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::CONTENT_SECURITY_POLICY, policy.as_str()),
            (header::CONNECTION, "close"),
        ],
        Html(body),
    )
        .into_response()
}
