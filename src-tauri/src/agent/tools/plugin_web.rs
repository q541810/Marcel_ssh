//! 按任务固定搜索和网页读取的服务版本。只替换已经暴露的内置工具，沿用其参数、
//! 输出和审批入口。已选服务不可用时保留失败入口，防止把数据改发到其它渠道。
use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

use super::plugin::{extension_context, PluginAccess};
use super::web_result::WebBackend;
use super::{
    http_get, task_cancelled, web_search, AgentTool, ToolContext, ToolOutput, ToolRegistry,
};
use crate::agent::risk::Disposition;
use crate::config::keychain::{SecretSlot, WebCredentials};
use crate::config::settings::{
    ExperimentalSettings, HttpFetchMode, WebSearchApiProvider, WebSearchEndpoint, WebSearchMode,
};
use crate::error::AppError;
use crate::plugins::{
    ExtensionCall, ExtensionTarget, Installed, PluginError, PluginManager, ProviderBinding,
    ProviderKind,
};

const UNAVAILABLE: &str = "已选的网页服务插件不可用，请在本机插件设置中重新选择或切回内置服务";
const UNSAFE_URL: &str =
    "网页插件只能接收公开的 HTTP(S) 地址，不能发送内网地址、登录凭据或敏感链接";
const BAD_RESULTS: &str = "搜索插件返回的结果格式不正确，或包含不安全的链接";
const BAD_PAGE: &str = "网页读取插件未返回有效的标题和正文";

pub(crate) fn register_web_providers(
    registry: &mut ToolRegistry,
    host: &PluginManager,
    installed: &[Installed],
    bindings: &[ProviderBinding],
) {
    for (name, kind, label) in [
        ("web_search", ProviderKind::WebSearch, "联网搜索"),
        ("http_get", ProviderKind::WebFetch, "网页读取"),
    ] {
        let Some(binding) = bindings.iter().find(|binding| binding.kind == kind) else {
            continue;
        };
        let Some(original) = registry.get(name) else {
            continue;
        };
        registry.register(Arc::new(PluginWebTool {
            host: host.clone(),
            original,
            binding: binding.clone(),
            label,
            access: PluginAccess::provider(installed, binding, kind),
        }));
    }
}

pub(super) struct PluginWebTool {
    host: PluginManager,
    original: Arc<dyn AgentTool>,
    binding: ProviderBinding,
    label: &'static str,
    access: Option<PluginAccess>,
}

#[async_trait]
impl AgentTool for PluginWebTool {
    fn name(&self) -> &str {
        self.original.name()
    }

    fn description(&self) -> &str {
        if self.binding.plugin_id.is_none() {
            return self.original.description();
        }
        match self.binding.kind {
            ProviderKind::WebSearch => "使用本机选中的搜索插件搜索互联网。每次只传一个 query，返回标题、片段和公开网址。用 http_get 阅读网页。不要发送密钥、私有网址或登录凭据。",
            _ => "使用本机选中的网页插件读取公开网页。传 url 或批量 urls。长文可按单个 URL 的 offset 和 chunk_size 继续读取。不要发送内网、登录凭据或敏感链接。",
        }
    }

    fn parameters_schema(&self) -> Value {
        self.original.parameters_schema()
    }

    fn disposition(&self) -> Disposition {
        if self.binding.plugin_id.is_some() {
            Disposition::ForceApproval
        } else {
            self.original.disposition()
        }
    }

    fn requires_approval_by_default(&self) -> bool {
        self.binding.plugin_id.is_some() || self.original.requires_approval_by_default()
    }

    fn plugin_extension(&self) -> Option<(&ExtensionTarget, ExtensionCall<'_>)> {
        Some((
            &self.access.as_ref()?.target,
            ExtensionCall::Provider(self.binding.kind),
        ))
    }

    fn query_binding(&self) -> Option<(&PluginManager, &ProviderBinding)> {
        Some((&self.host, &self.binding))
    }

    fn approval_metadata(&self) -> Option<Value> {
        self.access
            .as_ref()
            .map(|access| access.approval_metadata(self.binding.kind.as_str(), self.label))
    }

    fn validate_arguments(&self, params: &Value) -> Result<(), String> {
        self.original.validate_arguments(params)?;
        if self.binding.plugin_id.is_none() {
            return Ok(());
        }
        self.access.as_ref().ok_or(UNAVAILABLE)?;
        match self.binding.kind {
            ProviderKind::WebSearch => {
                search_request(params)?;
            }
            _ => {
                let urls = http_get::request_urls(params)?;
                if !urls.iter().any(|url| public_url(url).is_some()) {
                    return Err(UNSAFE_URL.to_owned());
                }
            }
        }
        Ok(())
    }

    async fn execute(&self, params: Value, ctx: &ToolContext) -> Result<ToolOutput, AppError> {
        if self.binding.plugin_id.is_none() {
            let original = self.original.execute(params, ctx);
            return match self.host.while_builtin(&self.binding, original).await {
                Ok(result) => result,
                Err(PluginError::Cancelled) => Err(AppError::Cancelled(self.label.into())),
                Err(error) => Ok(ToolOutput::fail(self.label, error.to_string())),
            };
        }
        if self.access.is_none() {
            return Ok(self.failure(UNAVAILABLE.to_owned()));
        }
        let run = async {
            match self.binding.kind {
                ProviderKind::WebSearch => self.search(&params, ctx).await,
                _ => http_get::HttpGetTool::execute_request(params, ctx, Some(self)).await,
            }
        };
        tokio::select! {
            biased;
            () = task_cancelled(ctx) => Err(AppError::Cancelled(self.label.into())),
            result = run => result,
        }
    }
}

impl PluginWebTool {
    fn failure(&self, message: String) -> ToolOutput {
        let source = WebBackend::Plugin.label();
        ToolOutput::fail(format!("{} · 本机插件", self.label), message).with_metadata(
            json!({"provider":source, "requested_mode":source, "success":0, "failed":1}),
        )
    }

    async fn invoke(&self, input: Value, ctx: &ToolContext) -> crate::plugins::Result<Value> {
        let access = self
            .access
            .as_ref()
            .ok_or_else(|| PluginError::Denied(UNAVAILABLE.into()))?;
        let output = self
            .host
            .invoke_extension(
                &access.target,
                ExtensionCall::Provider(self.binding.kind),
                input,
                extension_context(ctx),
            )
            .await?;
        if !output.files.is_empty() {
            return Err(PluginError::Denied("网页服务不能返回文件".into()));
        }
        Ok(output.result)
    }

    async fn search(&self, params: &Value, ctx: &ToolContext) -> Result<ToolOutput, AppError> {
        let (query, count) = match search_request(params) {
            Ok(request) => request,
            Err(error) => return Ok(self.failure(error.to_owned())),
        };
        let output = match self.invoke(json!({"query":query,"count":count}), ctx).await {
            Ok(reply) => search_output(&query, count, reply)
                .unwrap_or_else(|message| self.failure(message.to_owned())),
            Err(PluginError::Cancelled) => return Err(AppError::Cancelled(self.label.into())),
            Err(error) => self.failure(error.to_string()),
        };
        Ok(output)
    }

    /// 单页内容错误不影响其它页面。取消、切换、撤权等服务级错误终止整批。
    pub(super) async fn fetch_page(
        &self,
        raw: &str,
        ctx: &ToolContext,
    ) -> Result<Result<PluginPage, AppError>, AppError> {
        let Some(url) = public_url(raw) else {
            return Ok(Err(AppError::Agent(UNSAFE_URL.to_owned())));
        };
        match self.invoke(json!({"url":url}), ctx).await {
            Ok(reply) => Ok(parse_page(url, reply)),
            Err(PluginError::Cancelled) => Err(AppError::Cancelled(self.label.into())),
            Err(
                error @ (PluginError::Conflict | PluginError::Denied(_) | PluginError::Storage),
            ) => Err(AppError::Agent(error.to_string())),
            Err(error) => Ok(Err(AppError::Agent(error.to_string()))),
        }
    }
}

/// 搜索词或工具参数原样外发时，普通锚点可以保留，登录回调中的令牌必须拦截。
pub(in crate::agent) fn public_address(value: &str) -> bool {
    checked_address(value, false).is_some()
}

/// 使用与内置远程抓取相同的内网判定。只交出规范化的目标，不传片段中的登录
/// 回调内容。额外检查常见签名和令牌参数，包括百分号编码后的参数名。
fn public_url(raw: &str) -> Option<String> {
    checked_address(raw, true).map(|parsed| parsed.to_string())
}

fn checked_address(raw: &str, strip_fragment: bool) -> Option<url::Url> {
    let (scheme, rest) = raw.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        || authority.is_empty()
        || authority.contains('@')
        || raw.chars().any(|c| c.is_control() || c == '\\')
    {
        return None;
    }
    let mut parsed = url::Url::parse(raw).ok()?;
    if strip_fragment {
        parsed.set_fragment(None);
    }
    safe_page_url(&parsed, 0).then_some(parsed)
}

fn sensitive_parameter(key: &str) -> bool {
    let key = key.to_ascii_lowercase().replace(['-', '_'], "");
    matches!(
        key.as_str(),
        "auth"
            | "authorization"
            | "credential"
            | "key"
            | "apikey"
            | "password"
            | "passwd"
            | "secret"
            | "clientsecret"
            | "session"
            | "sessionid"
            | "signature"
            | "sig"
            | "xamzsignature"
            | "xgoogsignature"
            | "xamzcredential"
            | "xgoogcredential"
    ) || key.ends_with("token")
}

/// 登录跳转可能把整个回调地址放进另一个 URL 的参数。识别参数名和完整的
/// 地址值，不对公开搜索词做敏感词匹配。嵌套片段无法在不改变外层签名的情况下移除。
fn safe_page_url(parsed: &url::Url, depth: usize) -> bool {
    if depth > 3 || http_get::is_private_url(parsed) {
        return false;
    }
    if let Some(fragment) = parsed.fragment() {
        let params = fragment
            .split_once('?')
            .map_or(fragment, |(_, query)| query);
        if params.contains('=')
            && url::form_urlencoded::parse(params.as_bytes())
                .any(|(name, _)| name.eq_ignore_ascii_case("code") || sensitive_parameter(&name))
        {
            return false;
        }
    }
    // 普通公开查询也常用 code 表示编号。回调、授权流程或嵌套地址中的 code 按凭据处理。
    let path = parsed.path().to_ascii_lowercase();
    let callback = depth > 0
        || ["callback", "oauth", "login", "authorize"]
            .iter()
            .any(|part| path.contains(part))
        || parsed
            .query_pairs()
            .any(|(key, _)| key.eq_ignore_ascii_case("state"));
    parsed.query_pairs().all(|(name, value)| {
        !(sensitive_parameter(&name) || callback && name.eq_ignore_ascii_case("code"))
            && safe_query_value(parsed, &value, depth)
    })
}

fn safe_query_value(base: &url::Url, value: &str, depth: usize) -> bool {
    // query_pairs 已解码一层。部分登录页会再对回调做一次或两次 URL 编码。
    let mut value = std::borrow::Cow::Borrowed(value.trim());
    for round in 0..=2 {
        let address = value.starts_with('/')
            || value.starts_with('?')
            || value.split_once("://").is_some_and(|(scheme, _)| {
                scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
            });
        if address {
            return !value.contains('\\')
                && base
                    .join(&value)
                    .is_ok_and(|nested| safe_page_url(&nested, depth + 1));
        }
        if !value.contains('%') {
            return true;
        }
        if round == 2 {
            let prefix = value.to_ascii_lowercase();
            return !(prefix.starts_with("http%") || prefix.starts_with("https%"));
        }
        match percent_encoding::percent_decode_str(&value).decode_utf8() {
            Ok(std::borrow::Cow::Owned(decoded)) => value = std::borrow::Cow::Owned(decoded),
            _ => return true,
        }
    }
    true
}

/// 搜索词和工具参数里可能直接粘贴私网链接、登录回调，或连续出现多个 URL。
/// 各段只解析一次，避免长字符串被反复从每个地址起点一直解析到结尾。
pub(crate) fn contains_private_address(value: &str) -> bool {
    for word in
        value.split(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '\u{0060}' | '<' | '>'))
    {
        if !word.contains("://") {
            continue;
        }
        let lower = word.to_ascii_lowercase();
        let mut starts = lower
            .match_indices("http")
            .filter_map(|(i, _)| {
                let tail = &lower[i..];
                (tail.starts_with("http://") || tail.starts_with("https://")).then_some(i)
            })
            .peekable();
        while let Some(start) = starts.next() {
            let end = starts.peek().copied().unwrap_or(word.len());
            let url = word[start..end].trim_end_matches([',', ';', ')', '}', '，', '。', '）']);
            if !public_address(url) {
                return true;
            }
        }
    }
    false
}

fn search_request(params: &Value) -> Result<(String, usize), &'static str> {
    let (query, count) = web_search::search_params(params)?;
    if contains_private_address(&query) {
        return Err(UNSAFE_URL);
    }
    Ok((query, count))
}

#[derive(Deserialize)]
struct SearchReply {
    results: Vec<SearchHit>,
}

#[derive(Deserialize)]
struct SearchHit {
    title: String,
    url: String,
    snippet: String,
}

fn search_output(query: &str, count: usize, reply: Value) -> Result<ToolOutput, &'static str> {
    Ok(web_search::plugin_output(
        query,
        parse_search(count, reply)?,
    ))
}

fn parse_search(count: usize, reply: Value) -> Result<Vec<web_search::SearchResult>, &'static str> {
    let reply: SearchReply = serde_json::from_value(reply).map_err(|_| BAD_RESULTS)?;
    reply
        .results
        .into_iter()
        .take(count)
        .map(|hit| {
            Ok(web_search::SearchResult {
                title: hit.title,
                url: public_url(&hit.url).ok_or(BAD_RESULTS)?,
                snippet: hit.snippet,
                date: None,
            })
        })
        .collect()
}

pub(super) struct PluginPage {
    pub url: String,
    pub title: String,
    pub text: String,
}

fn parse_page(url: String, reply: Value) -> Result<PluginPage, AppError> {
    #[derive(Deserialize)]
    struct PageReply {
        title: String,
        text: String,
    }
    let page: PageReply =
        serde_json::from_value(reply).map_err(|_| AppError::Agent(BAD_PAGE.into()))?;
    Ok(PluginPage {
        url,
        title: page.title,
        text: page.text,
    })
}

fn custom_origin(raw: &str) -> crate::plugins::Result<String> {
    // URL 中的路径和参数可能含非公开信息。确认时只展示来源，签名仍绑定完整配置。
    let checked = super::deepseek_api::validate_endpoint_url(raw, "plugin")
        .map_err(|_| PluginError::Denied("请先检查设置中自定义服务的地址".into()))?;
    Ok(url::Url::parse(&checked)
        .map_err(|_| PluginError::Denied("请先检查设置中自定义服务的地址".into()))?
        .origin()
        .ascii_serialization())
}

/// 只比较相关设置。切换主题不应中断生图，切换搜索 API 后不能使用旧的确认。
pub(crate) fn builtin_choice(
    kind: ProviderKind,
    exp: &ExperimentalSettings,
) -> crate::plugins::Result<(String, Value)> {
    match kind {
        ProviderKind::WebSearch => {
            let mode = exp.web_search_v2.mode;
            if mode != WebSearchMode::Api {
                let host = match exp.web_search_endpoint {
                    WebSearchEndpoint::Cn => "cn.bing.com",
                    WebSearchEndpoint::Www => "www.bing.com",
                };
                return Ok((
                    format!("内置搜索 · {host}"),
                    json!([mode, exp.web_search_endpoint]),
                ));
            }
            let provider = exp.web_search_v2.provider;
            let name = match provider {
                WebSearchApiProvider::Brave => "Brave",
                WebSearchApiProvider::Tavily => "Tavily",
                WebSearchApiProvider::Keenable => "Keenable",
                WebSearchApiProvider::Deepseek => "DeepSeek",
                WebSearchApiProvider::Custom => {
                    return Ok((
                        format!(
                            "自定义搜索 · {}",
                            custom_origin(&exp.web_search_custom.url)?
                        ),
                        json!([mode, provider, exp.web_search_custom]),
                    ))
                }
            };
            Ok((format!("内置搜索 · {name}"), json!([mode, provider])))
        }
        ProviderKind::WebFetch => {
            let mode = exp.http_fetch_mode;
            Ok(match mode {
                HttpFetchMode::Browser | HttpFetchMode::Html => (
                    "本机读取公开网页 · 不带浏览器登录状态，不跟随跳转".into(),
                    json!(mode),
                ),
                HttpFetchMode::Deepseek => ("网页读取 · DeepSeek".into(), json!(mode)),
                HttpFetchMode::Tavily => (
                    "网页读取 · Tavily".into(),
                    json!([
                        mode,
                        exp.web_search_v2.provider == WebSearchApiProvider::Tavily
                    ]),
                ),
                HttpFetchMode::Custom => (
                    format!(
                        "自定义网页读取 · {}",
                        custom_origin(&exp.http_fetch_custom.url)?
                    ),
                    json!([mode, exp.http_fetch_custom]),
                ),
            })
        }
        _ => Err(PluginError::Denied(
            "请先在本机插件或当前对话组合中选择生图服务".into(),
        )),
    }
}

/// 服务调用不允许借 Agent 工具的 JSON 入口附加其它字段。即使选中内置实现，
/// 也和网页插件一样先检查查询文本、公开网址和敏感参数。
pub(crate) enum WebRequest {
    Search(String, usize),
    Fetch(String),
}

impl WebRequest {
    /// 不探测密钥链；Tavily 读取可能借用同一服务的搜索密钥，所以同时绑定两个槽位。
    pub(crate) fn credentials(
        binding: &ProviderBinding,
        exp: &ExperimentalSettings,
    ) -> WebCredentials {
        let slots = match binding.kind {
            _ if binding.plugin_id.is_some() => Vec::new(),
            ProviderKind::WebSearch if exp.web_search_v2.mode == WebSearchMode::Api => {
                vec![web_search::search_key_slot(exp.web_search_v2.provider)]
            }
            ProviderKind::WebFetch => match exp.http_fetch_mode {
                HttpFetchMode::Custom => vec![SecretSlot::CustomFetchApiKey],
                HttpFetchMode::Deepseek => vec![SecretSlot::DeepseekToolsApiKey],
                HttpFetchMode::Tavily => {
                    http_get::tavily_fetch_slots(exp.web_search_v2.provider).collect()
                }
                HttpFetchMode::Html | HttpFetchMode::Browser => Vec::new(),
            },
            _ => Vec::new(),
        };
        WebCredentials::capture(slots)
    }

    pub(crate) fn parse(kind: ProviderKind, input: &str) -> crate::plugins::Result<Self> {
        let invalid =
            || PluginError::Denied("只能提交非空搜索词或公开网页地址，请移除私有地址和凭据".into());
        if !crate::agent::hooks::visible::shareable(input) {
            return Err(invalid());
        }
        match kind {
            ProviderKind::WebSearch => {
                let (query, count) =
                    search_request(&json!({"query":input})).map_err(|_| invalid())?;
                Ok(Self::Search(query, count))
            }
            ProviderKind::WebFetch => public_url(input.trim())
                .map(Self::Fetch)
                .ok_or_else(invalid),
            _ => Err(invalid()),
        }
    }

    pub(crate) fn parameters(&self) -> Value {
        match self {
            Self::Search(query, count) => json!({"query":query, "count":count}),
            Self::Fetch(url) => json!({"url":url}),
        }
    }

    pub(in crate::agent) fn for_tool(
        kind: ProviderKind,
        params: &Value,
    ) -> crate::plugins::Result<Vec<Self>> {
        let invalid = || PluginError::Denied("网页查询参数无效".into());
        match kind {
            ProviderKind::WebSearch => {
                let (query, count) = search_request(params).map_err(|_| invalid())?;
                Ok(vec![Self::Search(query, count)])
            }
            ProviderKind::WebFetch => {
                let urls = http_get::request_urls(params).map_err(|_| invalid())?;
                if params.get("url").is_some() && params.get("urls").is_some()
                    || params["urls"]
                        .as_array()
                        .is_some_and(|a| a.len() != urls.len())
                    || !urls.iter().all(|url| public_address(url))
                {
                    return Err(invalid());
                }
                urls.into_iter().map(|s| Self::parse(kind, s)).collect()
            }
            _ => Err(invalid()),
        }
    }

    pub(in crate::agent) fn plugin_metadata(&self, reply: Value) -> Option<Value> {
        match self {
            Self::Search(query, count) => search_output(query, *count, reply).ok()?.metadata,
            Self::Fetch(url) => {
                let page = parse_page(url.clone(), reply).ok()?;
                Some(json!({"pages":[http_get::plugin_query_meta(page)]}))
            }
        }
    }

    pub(crate) fn plugin_text(&self, reply: Value) -> crate::plugins::Result<String> {
        let text = match self {
            Self::Search(query, count) => {
                let results = parse_search(*count, reply)
                    .map_err(|_| PluginError::Invalid(BAD_RESULTS.into()))?;
                web_search::service_text(query, &results)
            }
            Self::Fetch(url) => {
                let page = parse_page(url.clone(), reply)
                    .map_err(|_| PluginError::Invalid(BAD_PAGE.into()))?;
                format!("{}\n\n{}", page.title, page.text)
            }
        };
        Self::public_text(text)
    }

    pub(crate) async fn builtin(
        &self,
        exp: &ExperimentalSettings,
        config_dir: &std::path::Path,
        credentials: &WebCredentials,
    ) -> crate::plugins::Result<String> {
        let text = match self {
            Self::Search(query, count) => {
                let mut results =
                    web_search::search_once(exp, config_dir, credentials, query, *count).await?;
                for item in &mut results {
                    item.url = public_url(&item.url).ok_or_else(|| {
                        PluginError::Denied("搜索服务返回了非公开地址，未转交插件".into())
                    })?;
                }
                web_search::service_text(query, &results)
            }
            Self::Fetch(url) => http_get::fetch_once(exp, url, credentials).await?.0,
        };
        Self::public_text(text)
    }

    /// 嵌套查询使用批准时固定的服务和账号。搜索不借用浏览器会话，
    /// 网页读取不跟随重定向，只把标题、状态等交给工具结果投影。
    pub(in crate::agent) async fn confirmed_query(
        &self,
        exp: &ExperimentalSettings,
        config_dir: &std::path::Path,
        credentials: &WebCredentials,
    ) -> crate::plugins::Result<Value> {
        let data = match self {
            Self::Search(query, count) => {
                let mut exp = exp.clone();
                if exp.web_search_v2.mode == WebSearchMode::Browser {
                    exp.web_search_v2.mode = WebSearchMode::Html;
                }
                let results =
                    web_search::search_once(&exp, config_dir, credentials, query, *count).await?;
                let rows = results
                    .into_iter()
                    .map(|r| json!({"title":r.title,"url":r.url,"snippet":r.snippet}))
                    .collect::<Vec<_>>();
                json!({"results":rows})
            }
            Self::Fetch(url) => {
                let (_, meta) = http_get::fetch_once(exp, url, credentials).await?;
                json!({"pages":[meta]})
            }
        };
        Ok(data)
    }

    fn public_text(text: String) -> crate::plugins::Result<String> {
        if text.contains('\0') || !crate::agent::hooks::visible::shareable(&text) {
            return Err(PluginError::Denied(
                "网页结果可能包含私有链接或凭据，未转交插件".into(),
            ));
        }
        Ok(text)
    }
}

#[cfg(test)]
mod tests;
