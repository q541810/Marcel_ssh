use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

use crate::agent::risk::{
    default_custom_risk_rules, CustomRiskRule, Disposition, RiskRuleOverride,
};
use crate::data::JsonPersistable;
use crate::llm::provider::LlmConfig;
use crate::llm::registry::LlmRegistry;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct TerminalColors {
    pub background: String,
    pub foreground: String,
    pub cursor: String,
    pub cursor_accent: String,
    pub selection_background: String,
    pub black: String,
    pub red: String,
    pub green: String,
    pub yellow: String,
    pub blue: String,
    pub magenta: String,
    pub cyan: String,
    pub white: String,
    pub bright_black: String,
    pub bright_red: String,
    pub bright_green: String,
    pub bright_yellow: String,
    pub bright_blue: String,
    pub bright_magenta: String,
    pub bright_cyan: String,
    pub bright_white: String,
}

impl Default for TerminalColors {
    fn default() -> Self {
        Self {
            background: "#18181b".to_string(),
            foreground: "#e4e4e7".to_string(),
            cursor: "#a1a1aa".to_string(),
            cursor_accent: "#18181b".to_string(),
            selection_background: "#3f3f46".to_string(),
            black: "#27272a".to_string(),
            red: "#ef4444".to_string(),
            green: "#22c55e".to_string(),
            yellow: "#eab308".to_string(),
            blue: "#3b82f6".to_string(),
            magenta: "#a855f7".to_string(),
            cyan: "#06b6d4".to_string(),
            white: "#e4e4e7".to_string(),
            bright_black: "#52525b".to_string(),
            bright_red: "#f87171".to_string(),
            bright_green: "#4ade80".to_string(),
            bright_yellow: "#facc15".to_string(),
            bright_blue: "#60a5fa".to_string(),
            bright_magenta: "#c084fc".to_string(),
            bright_cyan: "#22d3ee".to_string(),
            bright_white: "#fafafa".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum CommandListMode {
    /// Whitelist mode — only commands matching the list are permitted.
    Allowlist,
    /// Blacklist mode — commands matching the list are blocked, all others allowed.
    Denylist,
}

impl Default for CommandListMode {
    fn default() -> Self {
        // Sensible default: only block known-dangerous commands rather than
        // forcing the user to enumerate every safe command.
        CommandListMode::Denylist
    }
}

/// 命令审批用哪个引擎（`enableModelCommandApproval` 打开后才生效）。
///
/// 线上格式是与 TS 侧共享的两个小写字符串（`"model"` / `"jev"`），`Deserialize`
/// 手写而不用 derive：**未知取值不能炸掉整个 settings.json**（未来版本加了第三种
/// 引擎后用户回退到本版本时，派生实现会让整个配置文件解析失败 → 用户设置被备份
/// 并重置），依据与原因同 [`UpdateMode`] 那段注释。`Serialize` 仍走 derive，
/// 线上取值由 `approval_engine_serde_values_are_stable` 钉住。
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CommandApprovalEngine {
    /// 走会话模型（或「命令审核」槽位指定的模型），自由文本判定 + JSON 解析。
    /// **旧数据的默认值**——settings.json 里没有这个键时落在这里，
    /// 于是行为与引入 Jev 之前逐字节一致。
    Model,
    /// 走 TypeSafe 的 Jev（System One 决策模型）：一次 POST 返回类型化选项与概率，
    /// 不需要 API Key 之外的模型配置。
    Jev,
}

impl CommandApprovalEngine {
    /// 未知取值（更高版本写入的引擎）→ 会话模型引擎：这是引入 Jev 之前的行为，
    /// 且不需要用户额外配置任何东西，是两者里最保守的选择。
    fn from_wire(raw: &str) -> Self {
        match raw {
            "model" => CommandApprovalEngine::Model,
            "jev" => CommandApprovalEngine::Jev,
            other => {
                log::warn!(
                    "未知的命令审批引擎 {:?}（可能来自更高版本），按会话模型引擎处理",
                    other
                );
                CommandApprovalEngine::Model
            }
        }
    }
}

impl Default for CommandApprovalEngine {
    fn default() -> Self {
        Self::Model
    }
}

impl<'de> Deserialize<'de> for CommandApprovalEngine {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        // 反序列化成 Value 再取字符串：字段缺失不会走到这里（serde default 兜底），
        // 类型不对（数字/对象/数组）也退回保守取值，而不是让整个配置文件解析失败。
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value.as_str() {
            Some(s) => Self::from_wire(s),
            None => {
                log::warn!(
                    "命令审批引擎字段类型异常（{:?}），按会话模型引擎处理",
                    value
                );
                CommandApprovalEngine::Model
            }
        })
    }
}

/// Settings for the AGENT mode's command-execution policy.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentModeSettings {
    /// 命令确认方式里「黑名单 / 白名单」二选一（「每条都确认」是下面的
    /// `confirm_each_command`，两者独立存放）。
    ///
    /// 黑名单 = 只有风险规则（内置 + 自定义）命中的命令才问；白名单 = 只有
    /// `allow_commands` 里的命令不问，其余都问。
    pub list_mode: CommandListMode,
    /// 白名单模式下「不问」的命令（基础命令名，如 "ls"，不含路径或参数，纯字符串匹配）。
    /// 黑名单模式不读它。取代旧的 `commandList`：旧版黑白名单共用一份名单，切换模式时
    /// 同一批条目的含义会翻转（黑名单里的 `rm` 到白名单就成了免审批）。旧配置由
    /// [`AppSettings::migrate_command_list_from_legacy`] 折算。
    pub allow_commands: Vec<String>,
    /// When true (default), AGENT mode still asks the user to confirm every
    /// command (the list mode is ignored). When false, the list mode decides.
    pub confirm_each_command: bool,
    /// 当 true 时，Plan 模式也走命令名单与「每条都手动确认」的人审（旧行为）。
    ///
    /// 默认 false：Plan 的命令审批语义与 Auto 一致 —— 不弹人工审批，只有
    /// `ForceApproval`（系统级命令 / 受保护路径 / sudo…）与 `Deny` 两档照旧拦。
    /// 规划阶段绝大多数命令是只读研究，逐条弹窗是纯摩擦。
    #[serde(default)]
    pub plan_mode_requires_approval: bool,
    /// When true, bash will later run an extra model-based approval
    /// check before execution.
    #[serde(default)]
    pub enable_model_command_approval: bool,
    /// 审批引擎。仅在 `enable_model_command_approval` 为 true 时生效。
    /// 缺该键（旧 settings.json）时取 `Model`，行为不变。
    #[serde(default)]
    pub command_approval_engine: CommandApprovalEngine,
    /// Jev 引擎使用的模型 ID。默认**钉版本号**而不是 `jev-latest` 别名：
    /// 官方文档明说别名会随发布前移，而审批是安全闸门，行为不该悄悄变。
    /// 空值会在构造时回落 `llm::jev::JEV_DEFAULT_MODEL`。
    #[serde(default)]
    pub jev_model_id: String,
    /// Jev 的 API 根地址（企业代理 / 私有网关 / 本地 mock）。**空 = 用官方地址。**
    ///
    /// 与模型服务渠道的 `base_url` 同一个意思：只改「请求打到哪台机器」，
    /// 不改请求契约。空值**不覆盖**默认地址（不是「清空」）——兼容旧数据 =
    /// 保持原样。
    #[serde(default)]
    pub jev_base_url: String,
    /// Jev 引擎的判据（作为 Choice 的 `instructions`，空 = 用内置模板）。
    ///
    /// 与 `model_approval_prompt` **分开存放**是刻意的：chat 的自定义提示词通常
    /// 带「输出严格的 JSON {...}」这类格式要求，而 Jev 不生成文本，喂过去只会
    /// 变成噪音指令、静默劣化判定质量。两个引擎的判据形状不同，不能共用一个输入框。
    #[serde(default)]
    pub jev_approval_prompt: String,
    /// 被判「需要人审 / 应当阻止」之后再打一轮 Jev，专门追问**原因**。
    ///
    /// 为什么需要这一轮：Jev 不生成文本，理由只能来自我们预设的 Noul 标签，而第一轮
    /// 的探针有时全落在阈值以下（实测 `chmod -R 777` 就是），用户会看到「需要确认」
    /// 却没有任何解释。第二轮不带判定问题、只带探针，并把第一轮的结论作为上下文
    /// 告诉它，让它专注于「为什么需要人审」。
    ///
    /// **默认关**：它会让每条需要人审的命令多花一次请求（延迟与成本都翻倍）。
    /// 追问失败**不影响判定**——第一轮的结论始终权威，第二轮只补理由。
    #[serde(default)]
    pub jev_reason_followup: bool,
    /// Optional model name override for the model-based command approval step.
    /// When empty, the main LLM model is used. Set to a smaller/faster model
    /// name to reduce approval latency and cost.
    #[serde(default)]
    pub model_approval_model: String,
    /// Custom system prompt for the model-based command approval step.
    /// When empty, the built-in approval prompt is used.
    #[serde(default)]
    pub model_approval_prompt: String,
    /// User-defined extra content appended to the system prompt sent to the LLM.
    /// Empty means nothing is appended.
    #[serde(default)]
    pub system_prompt: String,
    /// Maximum number of consecutive LLM ↔ tool-execution round-trips per task.
    #[serde(default = "default_max_tool_rounds")]
    pub max_tool_rounds: usize,
    /// Model context window size in tokens. `0` = unset: only the overflow
    /// trigger compacts (after the provider reports a context-length error).
    /// When > 0, pressure-based proactive compaction is enabled (estimated
    /// tokens beyond 80% of this window trigger compaction of old history).
    #[serde(default)]
    pub context_window: u64,
    /// When true, `Disposition::ForceApproval` in Auto mode still opens the
    /// human-approval dialog for system-level commands and protected paths.
    /// Default false: Auto is fully autonomous, including force-approval cases.
    #[serde(default)]
    pub auto_mode_force_approval: bool,
    /// 用户给**某个工具**定的审批档位（键 = 工具名，`local_` 前缀的本机工具与远端
    /// 同名工具共用一条，见 [`tool_approval_key`]）。没出现在表里 = 不额外审批，
    /// 工具照自己声明的档位走。
    ///
    /// 档位与命令风险规则是同一套四档：请求审批（Agent / Plan 下问一次）、强制审批
    /// （Auto 开了「强制审批」时也问）、直接拒绝（不执行）。表里写 `Allow` 等同没写。
    /// 取代旧的 `confirmEditFile` 开关：旧配置读出来时由
    /// [`AppSettings::migrate_tool_approval_from_legacy`] 折算，默认是编辑与写入文件
    /// 都「请求审批」，行为与旧开关打开时逐字一致。
    #[serde(
        default = "default_tool_approval_levels",
        deserialize_with = "crate::agent::risk::lenient_level_map"
    )]
    pub tool_approval_levels: BTreeMap<String, Disposition>,
}

/// 默认要审批的工具：修改文件的两个（编辑、写入），档位「请求审批」。
fn default_tool_approval_levels() -> BTreeMap<String, Disposition> {
    ["edit_file", "write_file"]
        .into_iter()
        .map(|name| (name.to_string(), Disposition::Approval))
        .collect()
}

/// 工具审批档位表的键：本机工具（`local_edit_file`）与远端同名工具（`edit_file`）
/// 是同一件事的两个入口，用户只需要回答一次，所以共用一条。
pub fn tool_approval_key(tool_name: &str) -> &str {
    tool_name.strip_prefix("local_").unwrap_or(tool_name)
}

impl AgentModeSettings {
    /// 用户给这个工具定的审批档位；`None` = 没定（不额外审批）。
    pub fn tool_approval_level(&self, tool_name: &str) -> Option<Disposition> {
        self.tool_approval_levels
            .get(tool_approval_key(tool_name))
            .copied()
            .filter(|level| *level != Disposition::Allow)
    }
}

fn default_max_tool_rounds() -> usize {
    500
}

/// 归档保留天数缺省值：30 天。与前端 `DEFAULT_SETTINGS.archiveRetentionDays`
/// 必须一致（`frontend_default_values_match_backend_defaults` 守着这条）。
fn default_archive_retention_days() -> u64 {
    30
}

impl Default for AgentModeSettings {
    fn default() -> Self {
        Self {
            list_mode: CommandListMode::Denylist,
            allow_commands: vec![],
            confirm_each_command: default_true(),
            plan_mode_requires_approval: false,
            enable_model_command_approval: false,
            command_approval_engine: CommandApprovalEngine::default(),
            jev_model_id: String::new(),
            jev_base_url: String::new(),
            jev_approval_prompt: String::new(),
            jev_reason_followup: false,
            model_approval_model: String::new(),
            model_approval_prompt: String::new(),
            system_prompt: String::new(),
            max_tool_rounds: default_max_tool_rounds(),
            context_window: 0,
            auto_mode_force_approval: false,
            tool_approval_levels: default_tool_approval_levels(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum WebSearchMode {
    /// Local headless Chrome/Edge via CDP.
    ///
    /// 这是 **V1 字段的默认值**（老客户端的语义）；新安装的默认在
    /// [`WebSearchV2::default`] 里，是 [`WebSearchMode::Api`]。
    #[default]
    Browser,
    /// Independent search-engine HTTP API (Keenable / Brave / Tavily / DeepSeek).
    Api,
    /// Bare Bing HTML scrape (zero config, lower quality).
    Html,
}

/// Backend for `http_get`. Independent from [`WebSearchMode`].
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum HttpFetchMode {
    /// Local headless Chrome/Edge via CDP (rendered DOM, default).
    #[default]
    Browser,
    /// Bare HTTP GET via reqwest.
    Html,
    /// DeepSeek's server-side fetch (`/v1/tools/fetch`): returns clean Markdown,
    /// including JS-rendered pages, and works on mobile. The page is fetched from
    /// DeepSeek's servers, so private/LAN addresses are always read locally instead.
    Deepseek,
    /// Tavily 官方的网页提取（`POST https://api.tavily.com/extract`）：同样返回 Markdown，
    /// 手机上可用。Key 有独立槽位，留空时沿用 Tavily 搜索的 Key。
    Tavily,
    /// 用户自备的抓取服务：协议与地址等见 [`CustomFetchApi`]，Key 有独立槽位。
    Custom,
}

/// 「自定义」网页获取服务所兼容的请求/响应协议。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum FetchApiProtocol {
    /// `POST <url>` 发 `{"url"}`，Key 放 `Authorization: Bearer`，回 `{"title","content"}`。
    #[default]
    Deepseek,
    /// `POST <url>` 发 `{"urls":[..],"format"}`，Key 放 `Authorization: Bearer`，
    /// 回 `{"results":[{"url","raw_content"}],"failed_results":[{"url","error"}]}`。
    Tavily,
}

/// 自定义网页获取服务：完整请求地址 + 兼容的协议（默认 DeepSeek 抓取的格式）。
/// Key 不在这里（密钥链独立槽位，可留空）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomFetchApi {
    /// 完整的抓取端点，如 `https://fetch.example.com/v1/fetch`。留空 = 未配置。
    pub url: String,
    pub protocol: FetchApiProtocol,
    /// 是否也把内网 / 本机地址交给它抓。默认 `false`：这些地址只在本机读取，主机名不外泄；
    /// 自建在同一内网的服务才有理由打开。带账号密码的网址无论如何都不会发出。
    pub send_private: bool,
}

/// Which Bing host `web_search` uses for browser/html modes.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum WebSearchEndpoint {
    /// cn.bing.com — China-region node; stable tokenization for mixed CN/EN queries.
    #[default]
    Cn,
    /// www.bing.com — international CDN node; may degrade on some networks.
    Www,
}

/// 老版本唯一认识的搜索提供商取值（V1 字段 `webSearchApiProvider` 用的就是它）。
///
/// **不要再往这里加新变体给 V1 用**：老客户端反序列化时遇到不认识的变体会让整份
/// `settings.json` 解析失败。新取值一律加进 [`WebSearchV2`]，走新字段。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum WebSearchApiProvider {
    #[default]
    Brave,
    Tavily,
    /// DeepSeek 官方搜索（`POST /v1/tools/search`），Key 即 DeepSeek API Key。
    Deepseek,
    /// Keenable 搜索（`POST https://api.keenable.ai/v1/search`，Key 放 `X-API-Key` 头；
    /// 没有 Key 时走 `/v1/search/public`）。
    Keenable,
    /// 用户自备的服务：地址与所用协议见 [`CustomSearchApi`]，Key 有独立槽位。
    Custom,
}

/// 新版搜索设置：模式 + 提供商。
///
/// 与 V1 的 `webSearchMode` / `webSearchApiProvider` 分开存放，是为了让老客户端
/// **完全看不见**新取值（Keenable）：serde 忽略未知字段，它们继续用自己的 V1 值，
/// 既不解析失败，也不会把新取值写回去。代价是这个设置不跨大版本同步——这是有意的。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct WebSearchV2 {
    pub mode: WebSearchMode,
    /// Only consulted when `mode` is [`WebSearchMode::Api`].
    pub provider: WebSearchApiProvider,
}

impl Default for WebSearchV2 {
    /// 开箱默认：搜索 API + Keenable（不填 Key 走公开接口）。
    fn default() -> Self {
        Self {
            mode: WebSearchMode::Api,
            provider: WebSearchApiProvider::Keenable,
        }
    }
}

/// 「自定义」搜索 API 所兼容的请求/响应协议——决定怎么发请求、怎么认证、怎么读结果。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum SearchApiProtocol {
    /// `GET <url>?q=&count=`，Key 放 `X-Subscription-Token` 头，结果在 `web.results[]`。
    #[default]
    Brave,
    /// `POST <url>`，Key 放请求体 `api_key`，结果在 `results[]`（`content` 作摘要）。
    Tavily,
    /// `POST <url>`，Key 放 `Authorization: Bearer`，结果在 `results[]`（`summary`/`snippet`/`date`）。
    Deepseek,
}

/// 自定义搜索 API：完整请求地址 + 兼容的协议。Key 不在这里（密钥链独立槽位）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomSearchApi {
    /// 完整的搜索端点，如 `https://search.example.com/v1/search`。留空 = 未配置。
    pub url: String,
    pub protocol: SearchApiProtocol,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ExperimentalSettings {
    pub enable_web_search: bool,
    pub enable_http_fetch: bool,
    /// When enabled, the Agent can open the cloud gaming page in the main UI.
    #[serde(default)]
    pub enable_cloud_page: bool,
    /// When enabled, the Agent can render interactive HTML visualizations
    /// directly in the conversation via `render_html` (simulators, charts,
    /// comparison panels, UI mockups). Rendered locally in a sandboxed
    /// iframe; never touches the remote server.
    #[serde(default = "default_true")]
    pub enable_html_render: bool,
    /// Which backend `web_search` uses. Defaults to browser for quality.
    ///
    /// **V1：只为老客户端保留**——新版本只读它做一次迁移，之后一律写
    /// [`Self::web_search_v2`]。老字段不要写通：新取值（Keenable）老客户端解析不了。
    #[serde(default)]
    pub web_search_mode: WebSearchMode,
    /// Which search API vendor to use when `web_search_mode == Api`.
    ///
    /// **V1：同 `web_search_mode`，只读 + 迁移用。**
    #[serde(default)]
    pub web_search_api_provider: WebSearchApiProvider,
    /// 新版搜索设置（模式 + 提供商）。
    ///
    /// 单独一个字段是为了跨版本安全：老客户端不认识它，会整段忽略，既不解析失败，
    /// 也不会把新取值写回去。只有**没有**这个字段的旧配置才从 V1 搬一次。
    #[serde(default)]
    pub web_search_v2: WebSearchV2,
    /// 提供商为「自定义」时使用的地址与协议。
    #[serde(default)]
    pub web_search_custom: CustomSearchApi,
    /// Which Bing host `web_search` uses for browser/html modes.
    #[serde(default)]
    pub web_search_endpoint: WebSearchEndpoint,
    /// Which backend `http_get` uses. Independent of search mode.
    #[serde(default)]
    pub http_fetch_mode: HttpFetchMode,
    /// `http_fetch_mode == Custom` 时使用的地址与内网策略。
    #[serde(default)]
    pub http_fetch_custom: CustomFetchApi,
    /// 多机操控的「可跨机目标机器」集合（SavedConnection id 列表，空 = 仅
    /// 当前机器可执行）。双端多机操控恒开启（无开关），Agent 工具（bash /
    /// upload_file / download_file / subagent）可携带 `host` 参数；目标机器
    /// 必须在此集合内（或为当前会话所在机器），否则拒绝。由用户在 Agent
    /// 面板（桌面顶栏 / 移动 Sheet）勾选维护；后端任务/工具解析时读取同一
    /// 份做白名单。Android 的上传和下载工具仅在任务绑定本机 Linux 后启用。
    #[serde(default)]
    pub multi_host_connection_ids: Vec<String>,
}

impl Default for ExperimentalSettings {
    fn default() -> Self {
        Self {
            enable_web_search: default_true(),
            enable_http_fetch: default_true(),
            enable_cloud_page: false,
            enable_html_render: default_true(),
            web_search_mode: WebSearchMode::Browser,
            // V1 保持老默认（Brave）：它只给老客户端读，新代码一律用 `web_search_v2`。
            web_search_api_provider: WebSearchApiProvider::Brave,
            web_search_v2: WebSearchV2::default(),
            web_search_custom: CustomSearchApi::default(),
            web_search_endpoint: WebSearchEndpoint::Cn,
            http_fetch_mode: HttpFetchMode::Browser,
            http_fetch_custom: CustomFetchApi::default(),
            multi_host_connection_ids: Vec::new(),
        }
    }
}

/// Notification preferences.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct NotificationSettings {
    #[serde(default = "default_true")]
    pub agent_approval: bool,
    #[serde(default = "default_true")]
    pub agent_question: bool,
    #[serde(default = "default_true")]
    pub agent_task_done: bool,
    #[serde(default = "default_true")]
    pub agent_task_failed: bool,
    #[serde(default = "default_volume")]
    pub notification_volume: u8,
}

impl NotificationSettings {
    pub(crate) fn flags(&self) -> crate::notification::NotificationFlags {
        crate::notification::NotificationFlags {
            agent_approval: self.agent_approval,
            agent_question: self.agent_question,
            agent_task_done: self.agent_task_done,
            agent_task_failed: self.agent_task_failed,
        }
    }
}

fn default_volume() -> u8 {
    70
}

fn default_true() -> bool {
    true
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            agent_approval: default_true(),
            agent_question: default_true(),
            agent_task_done: default_true(),
            agent_task_failed: default_true(),
            notification_volume: default_volume(),
        }
    }
}

/// 移动端独立通知开关。
///
/// 与桌面端 `NotificationSettings` 完全隔离：
/// - 不包含 `notification_volume`（移动端不发提示音，走系统通知通道，无声）
/// - 设备本地，桌面端修改不影响移动端，反之亦然
///
/// Agent 事件通知由 Rust 侧 `send_notification` 在 `#[cfg(mobile)]` 分支下
/// 通过 `window.AndroidBridge.sendAgentNotification` 发出，走 `marcel_agent` 通道。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct MobileNotificationSettings {
    #[serde(default = "default_true")]
    pub agent_approval: bool,
    #[serde(default = "default_true")]
    pub agent_question: bool,
    #[serde(default = "default_true")]
    pub agent_task_done: bool,
    #[serde(default = "default_true")]
    pub agent_task_failed: bool,
    /// 实时活动（状态栏胶囊 / 灵动岛 / 超级岛）：Agent 干活或等确认时显示。
    /// 系统不支持时不会发任何东西，开关只在支持的手机上有意义。
    #[serde(default = "default_true")]
    pub live_activity_enabled: bool,
}

impl Default for MobileNotificationSettings {
    fn default() -> Self {
        Self {
            agent_approval: true,
            agent_question: true,
            agent_task_done: true,
            agent_task_failed: true,
            live_activity_enabled: true,
        }
    }
}

/// 移动端后台保活设置。
///
/// 开启后 App 启动即启动 Android 前台服务（ForegroundService），切后台维持
/// SSH 会话与 Agent 任务运行。常驻通知为 Android 系统硬性要求，无法去除。
///
/// 设备本地行为：保活每台设备独立设置。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct MobileBackgroundSettings {
    /// 是否启用后台保活（前台服务）。默认关闭，用户主动开启。
    #[serde(default)]
    pub keep_alive_enabled: bool,
}

impl Default for MobileBackgroundSettings {
    fn default() -> Self {
        Self {
            keep_alive_enabled: false,
        }
    }
}

/// Saved workspace layout intent. The frontend treats these as user-preferred
/// base widths, then scales them against the current window size.
/// `terminal_base_width` is the width of the right-hand dock when it holds the
/// terminal, which happens while `agent_primary` is on (the two panes swap).
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceLayoutSettings {
    #[serde(default = "default_sidebar_base_width")]
    pub sidebar_base_width: u16,
    #[serde(default = "default_agent_base_width")]
    pub agent_base_width: u16,
    #[serde(default = "default_terminal_base_width")]
    pub terminal_base_width: u16,
    #[serde(default = "default_true")]
    pub sidebar_open: bool,
    #[serde(default = "default_true")]
    pub agent_open: bool,
    /// 主区域放谁：false = 终端（默认），true = Agent 面板（与终端互换位置）。
    #[serde(default)]
    pub agent_primary: bool,
    #[serde(default)]
    pub show_host_info: bool,
}

fn default_sidebar_base_width() -> u16 {
    280
}

fn default_agent_base_width() -> u16 {
    460
}

fn default_terminal_base_width() -> u16 {
    460
}

fn legacy_ratio_to_base_width(ratio: Option<f64>, fallback: u16) -> u16 {
    let Some(ratio) = ratio else {
        return fallback;
    };
    if !ratio.is_finite() || ratio <= 0.0 {
        return fallback;
    }
    (1144.0 * ratio.clamp(0.12, 0.45)).round() as u16
}

impl<'de> Deserialize<'de> for WorkspaceLayoutSettings {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Helper {
            sidebar_base_width: Option<u16>,
            agent_base_width: Option<u16>,
            terminal_base_width: Option<u16>,
            sidebar_ratio: Option<f64>,
            agent_ratio: Option<f64>,
            sidebar_open: Option<bool>,
            agent_open: Option<bool>,
            agent_primary: Option<bool>,
            show_host_info: Option<bool>,
        }

        let helper = Helper::deserialize(deserializer)?;
        Ok(Self {
            sidebar_base_width: helper.sidebar_base_width.unwrap_or_else(|| {
                legacy_ratio_to_base_width(helper.sidebar_ratio, default_sidebar_base_width())
            }),
            agent_base_width: helper.agent_base_width.unwrap_or_else(|| {
                legacy_ratio_to_base_width(helper.agent_ratio, default_agent_base_width())
            }),
            terminal_base_width: helper
                .terminal_base_width
                .unwrap_or_else(default_terminal_base_width),
            sidebar_open: helper.sidebar_open.unwrap_or(true),
            agent_open: helper.agent_open.unwrap_or(true),
            agent_primary: helper.agent_primary.unwrap_or(false),
            show_host_info: helper.show_host_info.unwrap_or(false),
        })
    }
}

impl Default for WorkspaceLayoutSettings {
    fn default() -> Self {
        Self {
            sidebar_base_width: default_sidebar_base_width(),
            agent_base_width: default_agent_base_width(),
            terminal_base_width: default_terminal_base_width(),
            sidebar_open: true,
            agent_open: true,
            agent_primary: false,
            show_host_info: false,
        }
    }
}

/// MCP 调用方能怎样使用长期记忆。
///
/// 外部客户端与 `remote_subagent` 各持有一份：前者由外部模型决定何时调用，
/// 后者是 Marcel 自己的无头任务，可以默认读写同一份经验。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum McpMemoryAccess {
    Off,
    #[default]
    ReadOnly,
    ReadWrite,
}

impl McpMemoryAccess {
    pub fn can_read(self) -> bool {
        self != Self::Off
    }

    pub fn can_write(self) -> bool {
        self == Self::ReadWrite
    }
}

/// 长期记忆设置（`memory/` 模块）。
///
/// 记忆模型不在这里：它是 `llm_registry.slots.memory_model_id`，与其它场景模型
/// 槽位同处一地（空 = 跟随会话主模型）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct MemorySettings {
    /// 总开关。关掉后不注入记忆、不注册记忆工具、不做后台复盘；已有记忆保留，
    /// 管理页照常可看可改。
    ///
    /// 默认开。旧配置里没有这个字段的按新默认走，写过的照旧（用户关掉过的不会被改回去）。
    pub enabled: bool,
    /// 后台复盘：一段对话告一段落后，用记忆模型在后台整理值得长期记住的东西。
    /// 默认关：每次复盘都是一次额外的模型调用，主 agent 平时已经会在对话里自己记；
    /// 用户在设置里打开后，第一次复盘时会在对话里出一张说明卡。
    pub auto_reflect: bool,
    /// 外部 MCP 客户端的权限，默认只读。记忆总开关关闭时，无论此项为何都不可用。
    pub mcp_access: McpMemoryAccess,
    /// Marcel 自己的无头 `remote_subagent` 默认读写，并自动带上目标机器的相关记忆。
    pub mcp_subagent_access: McpMemoryAccess,
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_reflect: false,
            mcp_access: McpMemoryAccess::ReadOnly,
            mcp_subagent_access: McpMemoryAccess::ReadWrite,
        }
    }
}

/// 更新方式（三态）：自动更新 / 仅提醒 / 关闭。
///
/// 取代此前的单一 `auto_update` 布尔开关 —— 那个开关只切「要不要自动下载」，
/// 新版本检查永远在跑，用户想「彻底不查新版本」时没有任何入口。三态把两种
/// 语义分开：
///
/// - `Auto`：检查 + 自动后台下载 + 就绪后自动安装（桌面退出即静默装）；
/// - `Notify`：只检查并在药丸/浮层提示，下载与安装都由用户手动发起；
/// - `Off`：不检查新版本，也不自动下载/安装（设置页的手动「检查更新」仍可用，
///   「手动检查是你主动发起的」不该被自己的开关锁死）。
///
/// 线上格式是与 TS 侧共享的三个小写字符串（`"auto"` / `"notify"` / `"off"`），
/// 手写 Serialize/Deserialize 而不用 derive：**未知取值不能炸掉整个
/// settings.json**（未来版本加了第四种模式后用户回退到本版本时，派生实现会
/// 让整个配置文件解析失败 → 用户设置被备份并重置）。未知值按最保守的
/// 「仅提醒」处理并记日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateMode {
    #[default]
    Auto,
    Notify,
    Off,
}

impl UpdateMode {
    pub fn as_str(self) -> &'static str {
        match self {
            UpdateMode::Auto => "auto",
            UpdateMode::Notify => "notify",
            UpdateMode::Off => "off",
        }
    }

    /// 未知取值（更高版本写入的模式）→ 仅提醒：不自动下载、不自动安装，
    /// 但保留新版本提示，是三者里最保守且不丢信息的选择。
    fn from_wire(raw: &str) -> Self {
        match raw {
            "auto" => UpdateMode::Auto,
            "notify" => UpdateMode::Notify,
            "off" => UpdateMode::Off,
            other => {
                log::warn!(
                    "未知的更新方式 {:?}（可能来自更高版本），按「仅提醒」处理",
                    other
                );
                UpdateMode::Notify
            }
        }
    }

    /// 是否要自动检查新版本（关闭模式下连检查都不做）。
    pub fn checks_for_updates(self) -> bool {
        !matches!(self, UpdateMode::Off)
    }

    /// 是否允许自动后台下载（只有自动更新模式会下载，其余等用户手动发起）。
    pub fn auto_downloads(self) -> bool {
        matches!(self, UpdateMode::Auto)
    }
}

impl Serialize for UpdateMode {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for UpdateMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        // 反序列化成 Value 再取字符串：字段缺失不会走到这里（serde default 兜底），
        // 类型不对（数字/对象）也退回上面的保守取值，而不是让整个配置文件解析失败。
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value.as_str() {
            Some(s) => Self::from_wire(s),
            None => {
                log::warn!("更新方式字段类型异常（{:?}），按「仅提醒」处理", value);
                UpdateMode::Notify
            }
        })
    }
}

/// 应用主题：预设 id + 各分区颜色。分区与色阶推导语义在前端 `lib/uiTheme.ts`，
/// 后端只持久化；未知分区 id / 非法颜色不会在这里拦（前端 normalize 会丢弃）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct UiThemeSettings {
    /// 当前预设 id（`obsidian` / `daylight` / … / `custom`）。
    pub preset_id: String,
    /// 分区 id → hex 颜色。缺分区由前端按默认值补齐。
    pub zones: HashMap<String, String>,
}

impl Default for UiThemeSettings {
    fn default() -> Self {
        Self {
            preset_id: "obsidian".to_string(),
            zones: HashMap::new(),
        }
    }
}

/// 对话图片从别的设备取用的策略。默认「随用随取」：大多数人只在偶尔回看时才会看到旧图，
/// 预先全下会把几百 MB 的图片在加入同步的第一时间全拉下来。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConversationImagesMode {
    #[default]
    OnDemand,
    PrefetchAll,
}

/// 手机端新建 SSH 连接成功后打开的页签。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MobileTabAfterConnect {
    #[default]
    Terminal,
    Agent,
}

impl<'de> Deserialize<'de> for MobileTabAfterConnect {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // 回退版本时遇到不认识的页签仍打开终端，不能导致整份设置加载失败。
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value.as_str() {
            Some("agent") => Self::Agent,
            _ => Self::Terminal,
        })
    }
}

/// Application-wide settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AppSettings {
    #[serde(default)]
    pub terminal_colors: TerminalColors,
    #[serde(default = "default_font_size")]
    pub font_size: u16,
    #[serde(default = "default_font_family")]
    pub font_family: String,
    /// 界面字体（CSS 字体栈）。空串 = 跟随系统默认栈（`globals.css` 的 `--font-sans`）。
    ///
    /// **不参与云端同步**（`sync/scopes.rs` 标 `Local`）：字体装没装是本机事实，同步到
    /// 别的设备只会静默回退成默认栈。语义定义与应用的唯一来源在前端 `lib/uiFont.ts`，
    /// 后端只负责持久化。
    #[serde(default)]
    pub ui_font_family: String,
    #[serde(default = "default_agent_mode_str")]
    pub default_agent_mode: String,
    #[serde(default = "default_llm_config")]
    pub llm_config: Option<LlmConfig>,
    /// 多渠道多模型注册表（渠道/模型/场景槽位）。旧 `llm_config` 迁移后恒为 None。
    #[serde(default)]
    pub llm_registry: LlmRegistry,
    #[serde(default)]
    pub agent_mode_settings: AgentModeSettings,
    #[serde(default)]
    pub experimental_settings: ExperimentalSettings,
    /// 长期记忆（总开关 + 后台复盘开关）。
    #[serde(default)]
    pub memory_settings: MemorySettings,
    /// File manager last browsed path.
    ///
    /// 旧版本的目录记忆，现在只读兜底：新的目录记忆在前端 localStorage
    /// （`lib/fileManagerPathMemory.ts`），切目录不再整份保存设置。字段保留是为了
    /// 让已有用户的记忆继续生效，并且不丢旧配置。
    #[serde(default = "default_file_manager_path")]
    pub file_manager_path: String,
    /// File manager last browsed path per SSH connection key（同上，只读兜底）。
    #[serde(default)]
    pub file_manager_paths: HashMap<String, String>,
    /// File manager show hidden files
    #[serde(default)]
    pub file_manager_show_hidden: bool,
    /// Desktop file-manager directory tree width in pixels.
    #[serde(default = "default_file_manager_tree_width")]
    pub file_manager_tree_width: u16,
    /// User forced the directory tree closed (panel still auto-hides when narrow).
    #[serde(default)]
    pub file_manager_tree_user_hidden: bool,
    /// Zip compression level for folder uploads (0 fastest/largest, 9 slowest/smallest).
    #[serde(default = "default_folder_upload_compression_level")]
    pub folder_upload_compression_level: i64,
    /// Bottom panel height in pixels
    #[serde(default = "default_panel_height")]
    pub panel_height: u16,
    /// Whether to hide thinking/reasoning content in the UI.
    /// Note: This only affects display. The thinking content is still
    /// processed and returned to the API as required by some models.
    #[serde(default)]
    pub hide_thinking_display: bool,
    /// 归档会话自动清理天数（**0 = 永不清理**），默认 30 天。
    ///
    /// 权威值在前端（设置页），后端只负责持久化；清理由前端启动时把天数传给
    /// `agent_purge_expired_archived`。缺这个字段的话设置页写进来的值会被
    /// serde 静默丢弃，重启即失效。
    #[serde(default = "default_archive_retention_days")]
    pub archive_retention_days: u64,
    /// Notification preferences.
    #[serde(default)]
    pub notification_settings: NotificationSettings,
    /// 移动端独立通知开关（不参与云端同步）。
    /// 桌面端读写本字段无副作用，但 UI 不暴露；仅移动端设置页可改。
    #[serde(default)]
    pub mobile_notification_settings: MobileNotificationSettings,
    /// 对话图片的同步取用方式（三期）：
    /// - `onDemand`（默认）：随用随取，别处同步来的图片等到真的要显示时才下载；
    /// - `prefetchAll`：全部预先下载，适合「经常离线看历史对话」的场景，代价是流量与磁盘。
    #[serde(default)]
    pub conversation_images_mode: ConversationImagesMode,
    /// 移动端后台保活设置（不参与云端同步）。
    #[serde(default)]
    pub mobile_background_settings: MobileBackgroundSettings,
    /// 仅本机生效，不改变桌面端布局或其他手机的选择。
    #[serde(default)]
    pub mobile_tab_after_connect: MobileTabAfterConnect,
    /// Workspace layout intent for left/main/right columns.
    #[serde(default)]
    pub workspace_layout: WorkspaceLayoutSettings,
    /// 应用主题（分区颜色映射，前端 `lib/uiTheme.ts` 是语义定义的唯一来源）。
    /// 后端不读它，只负责持久化 —— 缺字段走 `UiThemeSettings::default`，
    /// 分区内容的合法性由前端 normalize 兜底。
    #[serde(default)]
    pub ui_theme: UiThemeSettings,
    /// User-defined protected paths. Writes to anything under these paths
    /// require explicit user approval, same as built-in `/etc`, `/boot`, etc.
    #[serde(default)]
    pub custom_protected_paths: Vec<String>,
    /// 用户对命令风险规则的改动（改档、开关、名单），只存与内置默认不同的项。
    /// 规则本身与默认值在 `agent::risk::rules`，那是唯一来源；缺字段 = 全部默认。
    #[serde(default)]
    pub risk_rule_overrides: HashMap<String, RiskRuleOverride>,
    /// 用户自己加的命令风险规则（命令名 + 可选参数关键字 → 档位）。出厂带五条
    /// （原「禁止的命令」名单），缺字段时同样是这五条。
    #[serde(default = "default_custom_risk_rules")]
    pub custom_risk_rules: Vec<CustomRiskRule>,
    /// Command execution timeout in seconds for Agent tools.
    #[serde(default = "default_command_timeout")]
    pub command_timeout_secs: u64,
    /// Whether the user has completed the onboarding wizard.
    #[serde(default)]
    pub has_completed_onboarding: bool,
    /// 折叠「已完成且过程较长」的回合（前端 `ConversationDisplaySection`）。
    /// 后端不读它，只负责持久化 —— 但**必须有这个字段**，否则前端写进来会被
    /// serde 静默丢弃、重启即失效。
    #[serde(default = "default_true")]
    pub fold_completed_turns: bool,
    /// 隐私模式：连接名/地址在界面上打码（前端 `usePrivacyMode`）。
    /// 同上：后端不读，只负责持久化。
    #[serde(default)]
    pub privacy_mode: bool,
    /// 显示吉祥物玛瑟尔（Agent 面板空白页与消息区右下角的像素小人）。
    /// 后端不读，只负责持久化。
    #[serde(default = "default_true")]
    pub show_mascot: bool,
    /// 更新方式（三态）：自动更新 / 仅提醒 / 关闭。旧配置（1.4.0 及更早）没有
    /// 这个字段，由下面的 `auto_update` 推导 —— 见 `migrate_update_mode_from_legacy`。
    #[serde(default)]
    pub update_mode: UpdateMode,
    /// **旧字段（只读镜像）**：给还在用它的旧版本客户端读的兼容字段，一律由
    /// `update_mode` 派生（自动更新 = true，其余 = false），前端不再直接写它。
    /// 保持镜像一致，是为了让用户回退到旧版本时至少不会「关了更新却开始自动下载」。
    #[serde(default = "default_true")]
    pub auto_update: bool,
}

fn default_file_manager_path() -> String {
    "/".to_string()
}
fn default_file_manager_tree_width() -> u16 {
    200
}
fn default_font_size() -> u16 {
    14
}
fn default_font_family() -> String {
    "JetBrains Mono, Fira Code, Consolas, \"Microsoft YaHei\", monospace".to_string()
}
fn default_agent_mode_str() -> String {
    "agent".to_string()
}
fn default_folder_upload_compression_level() -> i64 {
    6
}
fn default_panel_height() -> u16 {
    256
}
fn default_command_timeout() -> u64 {
    180
}

/// 旧单配置 `llm_config` 的默认值。
///
/// 它同时承担「新装用户预置一个默认渠道」的职责：启动时
/// `llm::registry::migrate_legacy_settings` 会把这里的旧配置铺成「默认渠道 +
/// 默认模型」（仅当注册表里一个渠道都没有时），用户只需填 API Key 即可用。
/// 因此它的默认值必须与 `AppSettings::default()` 一致，不能单方面退化成 `None`
/// —— 那会让全新安装的注册表变成空的。`serde_defaults_match_default_impl`
/// 守着这条一致性。
fn default_llm_config() -> Option<LlmConfig> {
    Some(LlmConfig::default())
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            conversation_images_mode: ConversationImagesMode::default(),
            terminal_colors: TerminalColors::default(),
            // 这几个字段一律调默认值函数，**不再内联抄一遍**：抄过的代价是
            // `font_family`（"monospace" vs 长字体栈）与 `max_tool_rounds`
            // （80 vs 500）两处漂移 —— serde 缺字段路径读函数、新装路径读内联值，
            // 于是「新装」和「读到没有该字段的旧配置」拿到不同默认值。
            font_size: default_font_size(),
            font_family: default_font_family(),
            // 空串 = 跟随系统默认栈；与 serde 的 `#[serde(default)]` 一致（`serde_defaults_match_default_impl` 守着）。
            ui_font_family: String::new(),
            default_agent_mode: default_agent_mode_str(),
            llm_config: default_llm_config(),
            llm_registry: LlmRegistry::default(),
            agent_mode_settings: AgentModeSettings::default(),
            experimental_settings: ExperimentalSettings::default(),
            memory_settings: MemorySettings::default(),
            file_manager_path: default_file_manager_path(),
            file_manager_paths: HashMap::new(),
            file_manager_show_hidden: false,
            file_manager_tree_width: default_file_manager_tree_width(),
            file_manager_tree_user_hidden: false,
            folder_upload_compression_level: default_folder_upload_compression_level(),
            panel_height: default_panel_height(),
            hide_thinking_display: false,
            notification_settings: NotificationSettings::default(),
            mobile_notification_settings: MobileNotificationSettings::default(),
            mobile_background_settings: MobileBackgroundSettings::default(),
            mobile_tab_after_connect: MobileTabAfterConnect::default(),
            workspace_layout: WorkspaceLayoutSettings::default(),
            ui_theme: UiThemeSettings::default(),
            custom_protected_paths: vec![],
            risk_rule_overrides: HashMap::new(),
            custom_risk_rules: default_custom_risk_rules(),
            command_timeout_secs: default_command_timeout(),
            archive_retention_days: default_archive_retention_days(),
            has_completed_onboarding: false,
            fold_completed_turns: true,
            privacy_mode: false,
            show_mascot: true,
            update_mode: UpdateMode::Auto,
            auto_update: default_true(),
        }
    }
}

impl AppSettings {
    /// 把旧字段镜像同步到当前模式（幂等）：`auto_update` 只是给旧版本客户端读的
    /// 兼容字段，真实语义以 `update_mode` 为准。保存设置与加载配置时都调用，
    /// 保证落盘的配置不会出现「模式说关闭、镜像说开着」这种自相矛盾的状态。
    pub fn sync_update_mode_mirror(&mut self) {
        self.auto_update = self.update_mode.auto_downloads();
    }

    /// 旧配置迁移 + 镜像同步（幂等）：
    ///
    /// 1. 配置文件里**没有** `updateMode` 键（1.4.0 及更早写出的配置）→ 按旧的
    ///    `autoUpdate` 推导：`true` → 自动更新，`false` → 仅提醒。旧语义下
    ///    「关掉开关」就是「不自动下载、仍然提示」，迁移后行为逐字保持不变；
    ///    `autoUpdate` 也缺失时用默认（自动更新，与 serde default 一致）。
    /// 2. 同步旧的 `auto_update` 镜像字段。
    ///
    /// 之所以要带原始文本：`updateMode` **缺失**才是迁移信号，而 serde 的
    /// 字段默认值会把「缺失」和「显式写了 auto」压成同一个值，解析结果里
    /// 分不出来。
    pub fn migrate_update_mode_from_legacy(&mut self, raw: &str) {
        let explicit = serde_json::from_str::<serde_json::Value>(raw)
            .ok()
            .and_then(|v| v.get("updateMode").map(|_| ()))
            .is_some();
        if !explicit {
            self.update_mode = if self.auto_update {
                UpdateMode::Auto
            } else {
                UpdateMode::Notify
            };
        }
        self.sync_update_mode_mirror();
    }
}

impl AppSettings {
    /// 搜索设置 V1 → V2 迁移（幂等）。
    ///
    /// 只有配置里**没有** `webSearchV2` 键才是旧文件（新版每次保存都会写出它）。
    ///
    /// - V1 恰好是老默认（`browser` + `brave`）= 用户一直用的就是默认选项 →
    ///   升级后拿到新默认（搜索 API + Keenable）。这类用户本来就没有偏好可言，
    ///   默认值换了他就跟着换。
    /// - 其它组合 = 用户显式改过某一项 → 原样搬进 V2，不覆盖他的选择。
    ///
    /// 全新安装没有配置文件，直接落 `WebSearchV2::default()`。
    /// 返回是否从明确选用 Tavily 的旧配置升级，供启动时一次性迁移旧 Key。
    fn migrate_web_search_v2_from_legacy(&mut self, raw: &str) -> bool {
        let has_v2 = serde_json::from_str::<serde_json::Value>(raw)
            .ok()
            .and_then(|v| v.get("experimentalSettings").cloned())
            .and_then(|e| e.get("webSearchV2").map(|_| ()))
            .is_some();
        if has_v2 {
            return false;
        }
        let exp = &mut self.experimental_settings;
        let used_old_defaults = exp.web_search_mode == WebSearchMode::Browser
            && exp.web_search_api_provider == WebSearchApiProvider::Brave;
        exp.web_search_v2 = if used_old_defaults {
            WebSearchV2::default()
        } else {
            WebSearchV2 {
                mode: exp.web_search_mode,
                provider: exp.web_search_api_provider,
            }
        };
        exp.web_search_api_provider == WebSearchApiProvider::Tavily
    }

    /// 旧的共用名单 `commandList` → 白名单名单 / 自定义规则。
    ///
    /// 只有配置里**没有** `allowCommands` 键才是旧文件（新版每次保存都会写出它）：
    /// - 白名单模式：名单原样成为 `allow_commands`；
    /// - 黑名单模式：名单里每个命令变成一条「请求审批」的自定义规则（与旧名单命中即问
    ///   同效），`allow_commands` 保持空 —— 不把黑名单条目留给白名单当免审批名单。
    ///   配置里没有 `customRiskRules` 键时先去掉出厂的那五条，以用户自己的名单为准。
    pub fn migrate_command_list_from_legacy(&mut self, raw: &str) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
            return;
        };
        let Some(agent) = value.get("agentModeSettings") else {
            return;
        };
        if agent.get("allowCommands").is_some() {
            return;
        }
        let Some(list) = agent.get("commandList").and_then(|v| v.as_array()) else {
            return;
        };
        let names: Vec<String> = list
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        if self.agent_mode_settings.list_mode == CommandListMode::Allowlist {
            self.agent_mode_settings.allow_commands = names;
            return;
        }
        if value.get("customRiskRules").is_none() {
            self.custom_risk_rules.clear();
        }
        for name in names {
            let has = self
                .custom_risk_rules
                .iter()
                .any(|c| c.command == name && c.arg_contains.trim().is_empty());
            if !has {
                self.custom_risk_rules.push(CustomRiskRule::approval_for(
                    format!("legacy-list-{name}"),
                    &name,
                ));
            }
        }
    }

    /// 旧的「文件修改审批」开关 `confirmEditFile` → 按工具的审批档位表。
    ///
    /// 只有配置里**没有** `toolApprovalLevels` 键、且旧开关明确是关着的，才需要动手：
    /// 表的默认值（编辑 / 写入文件都请求审批）正好对应旧开关打开，开关关着则清空。
    /// 带原文判断是因为 serde 的默认值会把「缺失」和「显式写了默认值」压成同一个。
    pub fn migrate_tool_approval_from_legacy(&mut self, raw: &str) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
            return;
        };
        let Some(agent) = value.get("agentModeSettings") else {
            return;
        };
        if agent.get("toolApprovalLevels").is_some() {
            return;
        }
        if agent.get("confirmEditFile").and_then(|v| v.as_bool()) == Some(false) {
            self.agent_mode_settings.tool_approval_levels.clear();
        }
    }
}

impl JsonPersistable for AppSettings {
    const SOURCE: crate::data::DataSourceId = crate::data::DataSourceId::Settings;

    fn before_persist(path: &std::path::Path) -> Result<(), crate::error::AppError> {
        super::tavily_migration::before_settings_save(path)
    }

    /// 覆盖默认加载：解析后补一次三态更新方式的迁移（见
    /// `migrate_update_mode_from_legacy`）。原始文本读不到时跳过迁移 ——
    /// 此时保持 serde 的默认值（自动更新），与旧版本行为一致。
    fn load_from_path(path: &std::path::Path) -> Result<Self, crate::error::AppError> {
        Self::load_with_search_migration(path).map(|(settings, _)| settings)
    }
}

impl AppSettings {
    /// 只在本地启动时消费迁移标记。同步来的提供商选择不能触发密钥复制。
    pub(crate) fn load_with_search_migration(
        path: &std::path::Path,
    ) -> Result<(Self, bool), crate::error::AppError> {
        Self::load_for_startup(path).map(|(settings, search, _)| (settings, search))
    }

    /// 同一次本机读取确认旧搜索与旧模型的来源。缺文件、空文件及省略 llmConfig
    /// 时会补默认配置，但只有原文显式存在的旧配置才能发起密钥迁移。
    pub(crate) fn load_for_startup(
        path: &std::path::Path,
    ) -> Result<(Self, bool, bool), crate::error::AppError> {
        // 与 `load_parsed` 同一套读取/解析语义，但原文只读一次（迁移判定还要
        // 用它判「字段是否显式存在」，原来为这一步把整个文件重读一遍）。
        if !path.exists() {
            return Ok((Self::default(), false, false));
        }
        let raw = zeroize::Zeroizing::new(
            std::fs::read_to_string(path)
                .map_err(|e| crate::error::AppError::Config(format!("读取配置文件失败: {}", e)))?,
        );
        if raw.trim().is_empty() {
            return Ok((Self::default(), false, false));
        }
        let (settings, search) = Self::parse_with_search_migration(&raw)?;
        // 只取顶层键，值由上面的类型化解析校验，避免额外复制敏感内容。
        let legacy_llm = settings.llm_config.is_some()
            && serde_json::from_str::<HashMap<String, serde::de::IgnoredAny>>(&raw)
                .is_ok_and(|fields| fields.contains_key("llmConfig"));
        Ok((settings, search, legacy_llm))
    }
}

impl AppSettings {
    /// 原始 JSON 文本 → 设置，并补上依赖原文的几项迁移（`updateMode` / `toolApprovalLevels` /
    /// `commandList`：要区分「键缺失」与「显式写了默认值」，所以要看原文）。
    ///
    /// **读配置文件与跨设备同步落地共用这一个入口**——同步落地出来的 JSON 也要走完全一样的
    /// 迁移，否则「从文件读」和「从云端合并」会得到不同的设置。
    pub fn parse_with_migrations(raw: &str) -> Result<Self, crate::error::AppError> {
        Self::parse_with_search_migration(raw).map(|(settings, _)| settings)
    }

    fn parse_with_search_migration(raw: &str) -> Result<(Self, bool), crate::error::AppError> {
        let mut parsed: Self = serde_json::from_str(raw)
            .map_err(|e| crate::error::AppError::Config(format!("解析配置文件失败: {}", e)))?;
        parsed.migrate_update_mode_from_legacy(raw);
        parsed.migrate_tool_approval_from_legacy(raw);
        parsed.migrate_command_list_from_legacy(raw);
        let legacy_tavily = parsed.migrate_web_search_v2_from_legacy(raw);
        Ok((parsed, legacy_tavily))
    }

    /// [`Self::parse_with_migrations`] 的 JSON 值版本（同步落地用）。
    pub fn from_json_value(value: &serde_json::Value) -> Result<Self, crate::error::AppError> {
        Self::parse_with_migrations(&value.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn startup_requires_an_explicit_local_llm_config_to_claim_legacy_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = AppSettings::default_file(dir.path());
        assert!(!AppSettings::load_for_startup(&path).unwrap().2);
        for raw in [
            "",
            "   ",
            "{}",
            r#"{"llmConfig":null}"#,
            r#"{"other":{"llmConfig":{"model":"ignored"}}}"#,
        ] {
            std::fs::write(&path, raw).unwrap();
            let (mut settings, _, explicit) = AppSettings::load_for_startup(&path).unwrap();
            assert!(!explicit);
            let (_, target) =
                crate::llm::registry::migrate_startup_settings(&mut settings, explicit);
            assert!(target.is_none());
        }
        std::fs::write(&path, r#"{"llmConfig":{}"#).unwrap();
        assert!(AppSettings::load_for_startup(&path).is_err());

        std::fs::write(
            &path,
            r#"{"llmConfig":{"model":"old"},"experimentalSettings":{"webSearchApiProvider":"tavily"}}"#,
        )
        .unwrap();
        let (mut settings, search, explicit) = AppSettings::load_for_startup(&path).unwrap();
        assert!(search && explicit);
        let (_, target) = crate::llm::registry::migrate_startup_settings(&mut settings, explicit);
        assert_eq!(target.as_ref(), Some(&settings.llm_registry.channels[0].id));
        std::fs::write(&path, serde_json::to_vec(&settings).unwrap()).unwrap();
        assert!(!AppSettings::load_for_startup(&path).unwrap().2);
    }

    #[test]
    fn mcp_memory_access_defaults_are_compatible_with_existing_settings() {
        let parsed: AppSettings =
            serde_json::from_str(r#"{"memorySettings":{"enabled":true}}"#).unwrap();
        assert!(parsed.memory_settings.enabled);
        assert_eq!(parsed.memory_settings.mcp_access, McpMemoryAccess::ReadOnly);
        assert_eq!(
            parsed.memory_settings.mcp_subagent_access,
            McpMemoryAccess::ReadWrite
        );
        assert!(McpMemoryAccess::ReadOnly.can_read());
        assert!(!McpMemoryAccess::ReadOnly.can_write());
        assert!(!McpMemoryAccess::Off.can_read());
        assert!(McpMemoryAccess::ReadWrite.can_write());
    }

    #[test]
    fn app_settings_default_roundtrip_json() {
        let settings = AppSettings::default();
        let json = serde_json::to_string(&settings).expect("serialize");
        let parsed: AppSettings = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, settings);
    }

    #[test]
    fn workspace_layout_reads_legacy_ratios_as_base_widths() {
        let json = r#"{
            "sidebarRatio": 0.22,
            "agentRatio": 0.3,
            "sidebarOpen": true,
            "agentOpen": false
        }"#;
        let parsed: WorkspaceLayoutSettings = serde_json::from_str(json).expect("deserialize");

        assert_eq!(parsed.sidebar_base_width, 252);
        assert_eq!(parsed.agent_base_width, 343);
        assert!(parsed.sidebar_open);
        assert!(!parsed.agent_open);
        assert!(!parsed.show_host_info);
    }

    #[test]
    fn workspace_layout_persists_host_info_opt_in() {
        let layout = WorkspaceLayoutSettings {
            show_host_info: true,
            ..Default::default()
        };
        let saved = serde_json::to_value(&layout).expect("serialize");
        assert_eq!(saved["showHostInfo"], true);
        let restored: WorkspaceLayoutSettings = serde_json::from_value(saved).expect("deserialize");
        assert_eq!(restored, layout);
    }

    #[test]
    fn workspace_layout_reads_swap_fields() {
        // 自定义 Deserialize 只认 Helper 里列出的键：新字段漏进 Helper 就是
        // 「保存后重启，设置被打回默认」——序列化再反序列化必须闭环。
        let json = r#"{
            "agentPrimary": true,
            "terminalBaseWidth": 700,
            "agentBaseWidth": 480
        }"#;
        let parsed: WorkspaceLayoutSettings = serde_json::from_str(json).expect("deserialize");

        assert!(parsed.agent_primary);
        assert_eq!(parsed.terminal_base_width, 700);
        assert_eq!(parsed.agent_base_width, 480);
        assert_eq!(parsed.sidebar_base_width, default_sidebar_base_width());

        let roundtrip: WorkspaceLayoutSettings =
            serde_json::from_str(&serde_json::to_string(&parsed).expect("serialize"))
                .expect("deserialize");
        assert_eq!(roundtrip, parsed);

        // 旧配置没有这两个键：位置不换（false），宽度走默认
        let legacy: WorkspaceLayoutSettings =
            serde_json::from_str(r#"{"agentBaseWidth": 480}"#).expect("deserialize");
        assert!(!legacy.agent_primary);
        assert_eq!(legacy.terminal_base_width, default_terminal_base_width());
    }

    #[test]
    fn terminal_colors_default_has_all_fields() {
        let c = TerminalColors::default();
        assert!(!c.background.is_empty());
        assert!(!c.foreground.is_empty());
        assert!(!c.cursor.is_empty());
        assert!(c.background.starts_with('#'));
    }

    #[test]
    fn agent_mode_settings_default_is_denylist() {
        let s = AgentModeSettings::default();
        assert_eq!(s.list_mode, CommandListMode::Denylist);
        assert!(s.allow_commands.is_empty(), "白名单默认不放行任何命令");
    }

    /// 旧 settings.json（没有 Jev 那三个键）必须落回「会话模型引擎」，
    /// 也就是与引入 Jev 之前**完全一样**的行为。
    ///
    /// 这是「兼容 = 保持原样」的硬护栏：反序列化一旦误判成 Jev，用户会在
    /// 毫无察觉的情况下把所有 bash 审批切到一个他还没配 Key 的引擎上。
    #[test]
    fn settings_without_jev_fields_fall_back_to_model_engine() {
        let old = r#"{
            "listMode": "denylist",
            "commandList": ["rm"],
            "confirmEachCommand": true,
            "enableModelCommandApproval": true,
            "modelApprovalModel": "",
            "modelApprovalPrompt": "我的老提示词",
            "systemPrompt": "",
            "maxToolRounds": 500,
            "contextWindow": 0,
            "confirmEditFile": true
        }"#;
        let s: AgentModeSettings = serde_json::from_str(old).expect("旧配置必须能反序列化");
        assert_eq!(
            s.command_approval_engine,
            CommandApprovalEngine::Model,
            "缺 commandApprovalEngine 时必须是会话模型引擎"
        );
        assert_eq!(s.jev_model_id, "", "不得替用户凭空填上一个 Jev 型号");
        assert_eq!(s.jev_approval_prompt, "");
        assert!(
            !s.jev_reason_followup,
            "缺 jevReasonFollowup 时必须关着——开着会让每条人审命令都多打一次请求，\
             这种花费不能由一次升级替用户决定"
        );
        assert!(
            !s.auto_mode_force_approval,
            "旧配置没有这个键时必须保持 Auto 全自主（不弹强制审批）"
        );
        // 旧字段原样保留，不被新字段挤掉。
        assert!(s.enable_model_command_approval);
        assert_eq!(s.model_approval_prompt, "我的老提示词");
    }

    /// 旧开关 `confirmEditFile` 折算成按工具的档位表：开着（或缺失）= 默认的编辑 / 写入文件
    /// 都「请求审批」，关着 = 空表；新配置里已有档位表时不再理会旧开关。
    #[test]
    fn legacy_confirm_edit_file_migrates_to_tool_levels() {
        let load = |agent_json: &str| {
            let raw = format!(r#"{{"agentModeSettings": {agent_json}}}"#);
            let mut s: AppSettings = serde_json::from_str(&raw).expect("解析");
            s.migrate_tool_approval_from_legacy(&raw);
            s.agent_mode_settings.tool_approval_levels
        };
        let default_levels = AgentModeSettings::default().tool_approval_levels;
        assert_eq!(default_levels.len(), 2, "默认是编辑、写入文件各一条");

        assert_eq!(load(r#"{"confirmEditFile": true}"#), default_levels);
        assert_eq!(load(r#"{}"#), default_levels, "缺字段 = 默认");
        assert!(
            load(r#"{"confirmEditFile": false}"#).is_empty(),
            "旧开关关着 → 不再审批文件修改"
        );
        assert_eq!(
            load(r#"{"confirmEditFile": false, "toolApprovalLevels": {"read_file": "Approval"}}"#)
                .keys()
                .collect::<Vec<_>>(),
            vec!["read_file"],
            "新表存在时以新表为准"
        );
    }

    /// 档位表里读不懂的档位（更高版本写入）按强制审批处理，而不是让整份配置解析失败。
    #[test]
    fn unknown_tool_level_is_parsed_as_force_approval() {
        let s: AgentModeSettings = serde_json::from_str(
            r#"{"toolApprovalLevels": {"edit_file": "Deny", "write_file": "SuperDeny"}}"#,
        )
        .expect("不许整份失败");
        assert_eq!(
            s.tool_approval_levels.get("edit_file"),
            Some(&Disposition::Deny)
        );
        assert_eq!(
            s.tool_approval_levels.get("write_file"),
            Some(&Disposition::ForceApproval)
        );
    }

    /// 新键的序列化取值必须稳定——前端 TS 映射与它逐字对齐。
    #[test]
    fn approval_engine_serde_values_are_stable() {
        assert_eq!(
            serde_json::to_string(&CommandApprovalEngine::Model).unwrap(),
            "\"model\""
        );
        assert_eq!(
            serde_json::to_string(&CommandApprovalEngine::Jev).unwrap(),
            "\"jev\""
        );
        assert_eq!(
            serde_json::from_str::<CommandApprovalEngine>("\"jev\"").unwrap(),
            CommandApprovalEngine::Jev
        );
    }

    /// 未知取值（更高版本写入的第三种引擎）不能让整个 settings.json 解析失败，
    /// 按引入 Jev 之前的「会话模型引擎」处理（同
    /// `unknown_update_mode_degrades_to_notify_without_failing`）。
    #[test]
    fn unknown_command_approval_engine_degrades_to_model_without_failing() {
        let json =
            "{\"fontSize\":15,\"agentModeSettings\":{\"commandApprovalEngine\":\"llm-judge\"}}";
        let parsed: AppSettings = serde_json::from_str(json).expect("unknown engine should load");
        assert_eq!(
            parsed.agent_mode_settings.command_approval_engine,
            CommandApprovalEngine::Model
        );
        assert_eq!(parsed.font_size, 15, "同文件其他字段照常生效");
    }

    /// 类型异常（数字）同样退化到会话模型引擎，不炸整个配置。
    #[test]
    fn malformed_command_approval_engine_type_degrades_to_model() {
        let json = "{\"agentModeSettings\":{\"commandApprovalEngine\":3}}";
        let parsed: AppSettings = serde_json::from_str(json).expect("malformed engine should load");
        assert_eq!(
            parsed.agent_mode_settings.command_approval_engine,
            CommandApprovalEngine::Model
        );
    }

    /// 容错反序列化不得把合法取值也一起吞掉：jev 必须原样读出，
    /// 且同文件其他审批字段照常生效。
    #[test]
    fn known_command_approval_engine_values_still_parse() {
        let json = r#"{"agentModeSettings":{"commandApprovalEngine":"jev","jevModelId":"jev-x","modelApprovalPrompt":"p"}}"#;
        let parsed: AppSettings = serde_json::from_str(json).expect("known engine should load");
        assert_eq!(
            parsed.agent_mode_settings.command_approval_engine,
            CommandApprovalEngine::Jev
        );
        assert_eq!(parsed.agent_mode_settings.jev_model_id, "jev-x");
        assert_eq!(parsed.agent_mode_settings.model_approval_prompt, "p");
    }

    /// 出厂的「要问的命令」不再是看不见的名单，而是五条摆在自定义规则里的普通规则。
    #[test]
    fn app_settings_default_ships_the_old_denylist_as_custom_rules() {
        let s = AppSettings::default();
        let cmds: Vec<&str> = s
            .custom_risk_rules
            .iter()
            .map(|c| c.command.as_str())
            .collect();
        assert_eq!(cmds, ["rm", "mkfs", "dd", "shutdown", "reboot"]);
        assert!(s
            .custom_risk_rules
            .iter()
            .all(|c| c.level == Disposition::Approval && c.enabled));
    }

    fn load_legacy(raw: &str) -> AppSettings {
        let mut s: AppSettings = serde_json::from_str(raw).unwrap();
        s.migrate_command_list_from_legacy(raw);
        s
    }

    /// 旧黑名单（默认模式）：名单里每个命令变成一条「请求审批」的自定义规则，
    /// 用户删过的命令不会被出厂规则偷偷加回来；白名单名单保持空。
    #[test]
    fn legacy_denylist_becomes_custom_rules() {
        let s = load_legacy(
            r#"{"agentModeSettings": {"listMode": "denylist", "commandList": ["rm", "kubectl"]}}"#,
        );
        let cmds: Vec<&str> = s
            .custom_risk_rules
            .iter()
            .map(|c| c.command.as_str())
            .collect();
        assert_eq!(cmds, ["rm", "kubectl"]);
        assert!(s
            .custom_risk_rules
            .iter()
            .all(|c| c.level == Disposition::Approval && c.arg_contains.is_empty()));
        assert!(s.agent_mode_settings.allow_commands.is_empty());
    }

    /// 已有自定义规则的配置：保留它们，只补上名单里还没有对应规则的命令。
    #[test]
    fn legacy_denylist_merges_with_existing_custom_rules() {
        let s = load_legacy(
            r#"{"customRiskRules": [{"id": "a", "command": "rm", "level": "ForceApproval"}],
                "agentModeSettings": {"commandList": ["rm", "dd"]}}"#,
        );
        let got: Vec<(&str, Disposition)> = s
            .custom_risk_rules
            .iter()
            .map(|c| (c.command.as_str(), c.level))
            .collect();
        assert_eq!(
            got,
            [
                ("rm", Disposition::ForceApproval),
                ("dd", Disposition::Approval)
            ]
        );
    }

    /// 旧白名单：名单原样成为「不问」的命令，不产生任何自定义规则。
    #[test]
    fn legacy_allowlist_keeps_its_names() {
        let s = load_legacy(
            r#"{"customRiskRules": [], "agentModeSettings": {"listMode": "allowlist", "commandList": ["ls", "cat"]}}"#,
        );
        assert_eq!(s.agent_mode_settings.allow_commands, ["ls", "cat"]);
        assert!(s.custom_risk_rules.is_empty());
    }

    /// 新格式（有 `allowCommands`）不再迁移：不然用户在白名单里加的命令切回黑名单后会
    /// 被误当成旧名单、变成一批「请求审批」规则。
    #[test]
    fn new_format_is_not_migrated_again() {
        let s = load_legacy(
            r#"{"customRiskRules": [], "agentModeSettings": {"allowCommands": ["ls"], "commandList": ["rm"]}}"#,
        );
        assert!(s.custom_risk_rules.is_empty());
        assert_eq!(s.agent_mode_settings.allow_commands, ["ls"]);
    }

    #[test]
    fn custom_rule_display_name_falls_back_to_command_and_argument() {
        let mut rule = CustomRiskRule::approval_for("x".into(), "docker");
        assert_eq!(rule.display_name(), "docker");
        rule.arg_contains = "prune".into();
        assert_eq!(rule.display_name(), "docker prune");
        rule.name = "清理镜像".into();
        assert_eq!(rule.display_name(), "清理镜像");
    }

    #[test]
    fn experimental_settings_default_enables_web_and_http() {
        let s = ExperimentalSettings::default();
        assert!(s.enable_web_search);
        assert!(s.enable_http_fetch);
        assert!(!s.enable_cloud_page);
        // V1 保持老默认（只给老客户端读）；新版默认在 V2。
        assert_eq!(s.web_search_mode, WebSearchMode::Browser);
        assert_eq!(s.web_search_api_provider, WebSearchApiProvider::Brave);
        assert_eq!(
            s.web_search_v2,
            WebSearchV2 {
                mode: WebSearchMode::Api,
                provider: WebSearchApiProvider::Keenable,
            }
        );
        assert_eq!(s.web_search_endpoint, WebSearchEndpoint::Cn);
        assert_eq!(s.http_fetch_mode, HttpFetchMode::Browser);
    }

    #[test]
    fn keenable_never_inherits_a_brave_key_and_tavily_only_migrates_once() {
        for raw in [
            r#"{}"#,
            r#"{"experimentalSettings":{"webSearchApiProvider":"brave"}}"#,
            r#"{"experimentalSettings":{"webSearchV2":{"mode":"api","provider":"keenable"}}}"#,
            r#"{"experimentalSettings":{"webSearchApiProvider":"tavily","webSearchV2":{"mode":"api","provider":"keenable"}}}"#,
        ] {
            let (_, migrate) = AppSettings::parse_with_search_migration(raw).unwrap();
            assert!(!migrate);
        }
        let legacy = r#"{"experimentalSettings":{"webSearchApiProvider":"tavily"}}"#;
        let (settings, migrate) = AppSettings::parse_with_search_migration(legacy).unwrap();
        assert!(migrate);
        let saved = serde_json::to_string(&settings).unwrap();
        let (_, migrate_again) = AppSettings::parse_with_search_migration(&saved).unwrap();
        assert!(!migrate_again);
    }

    /// 旧配置没有 `webSearchV2` 时的两条路：
    /// - V1 就是老默认（browser + brave）→ 用新默认（api + keenable）；
    /// - 改过任何一项 → 原样搬进 V2，不覆盖他的选择。
    #[test]
    fn web_search_v2_switches_only_users_who_kept_the_old_defaults() {
        // 一直用默认：升级后拿到新默认。
        let raw = r#"{"experimentalSettings":{"webSearchMode":"browser","webSearchApiProvider":"brave"}}"#;
        let parsed = AppSettings::parse_with_migrations(raw).expect("default config should load");
        assert_eq!(
            parsed.experimental_settings.web_search_v2,
            WebSearchV2 {
                mode: WebSearchMode::Api,
                provider: WebSearchApiProvider::Keenable,
            }
        );

        // 只改了模式：保留。
        let raw =
            r#"{"experimentalSettings":{"webSearchMode":"html","webSearchApiProvider":"brave"}}"#;
        let parsed = AppSettings::parse_with_migrations(raw).expect("html config should load");
        assert_eq!(
            parsed.experimental_settings.web_search_v2,
            WebSearchV2 {
                mode: WebSearchMode::Html,
                provider: WebSearchApiProvider::Brave,
            }
        );

        // 改了提供商：保留（哪怕模式还是 browser）。
        let raw = r#"{"experimentalSettings":{"webSearchMode":"browser","webSearchApiProvider":"tavily"}}"#;
        let parsed = AppSettings::parse_with_migrations(raw).expect("tavily config should load");
        assert_eq!(
            parsed.experimental_settings.web_search_v2,
            WebSearchV2 {
                mode: WebSearchMode::Browser,
                provider: WebSearchApiProvider::Tavily,
            }
        );

        // 已经有 V2 就不动它——哪怕 V1 是老默认。
        let raw = r#"{
            "experimentalSettings": {
                "webSearchMode": "browser",
                "webSearchApiProvider": "brave",
                "webSearchV2": {"mode": "browser", "provider": "brave"}
            }
        }"#;
        let parsed = AppSettings::parse_with_migrations(raw).expect("v2 config should load");
        assert_eq!(
            parsed.experimental_settings.web_search_v2,
            WebSearchV2 {
                mode: WebSearchMode::Browser,
                provider: WebSearchApiProvider::Brave,
            }
        );
    }

    #[test]
    fn experimental_settings_loads_old_format_without_web_search_mode() {
        let json = r#"{"enableWebSearch":true,"enableHttpFetch":true}"#;
        let parsed: ExperimentalSettings =
            serde_json::from_str(json).expect("old experimental settings should load");
        assert!(parsed.enable_web_search);
        assert_eq!(parsed.web_search_mode, WebSearchMode::Browser);
        assert_eq!(parsed.web_search_api_provider, WebSearchApiProvider::Brave);
        // 直接反序列化不走迁移，V2 就是默认值。
        assert_eq!(parsed.web_search_v2, WebSearchV2::default());
        assert_eq!(parsed.web_search_endpoint, WebSearchEndpoint::Cn);
        assert_eq!(parsed.http_fetch_mode, HttpFetchMode::Browser);
        // 多机操控：旧数据无集合字段 → 空集合（不报错、不改写）。
        assert!(parsed.multi_host_connection_ids.is_empty());
    }

    #[test]
    fn experimental_settings_multi_host_fields_roundtrip() {
        let mut s = ExperimentalSettings::default();
        s.multi_host_connection_ids = vec!["c1".to_string(), "c2".to_string()];
        let json = serde_json::to_string(&s).expect("serialize");
        assert!(json.contains("\"multiHostConnectionIds\":[\"c1\",\"c2\"]"));
        let parsed: ExperimentalSettings = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed.multi_host_connection_ids, vec!["c1", "c2"]);
    }

    #[test]
    fn experimental_settings_http_fetch_mode_independent_of_search() {
        let json = r#"{
            "enableWebSearch": true,
            "enableHttpFetch": true,
            "webSearchMode": "api",
            "webSearchApiProvider": "tavily",
            "httpFetchMode": "html"
        }"#;
        let parsed: ExperimentalSettings =
            serde_json::from_str(json).expect("mixed modes should load");
        assert_eq!(parsed.web_search_mode, WebSearchMode::Api);
        assert_eq!(parsed.web_search_api_provider, WebSearchApiProvider::Tavily);
        assert_eq!(parsed.http_fetch_mode, HttpFetchMode::Html);
    }

    /// The frontend's `WebSearchApiProvider` union spells this `'keenable'`.
    #[test]
    fn experimental_settings_keenable_search_provider_wire_name() {
        let s = ExperimentalSettings {
            web_search_api_provider: WebSearchApiProvider::Keenable,
            ..Default::default()
        };
        let json = serde_json::to_string(&s).expect("serialize");
        assert!(
            json.contains("\"webSearchApiProvider\":\"keenable\""),
            "{json}"
        );
        let parsed: ExperimentalSettings = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(
            parsed.web_search_api_provider,
            WebSearchApiProvider::Keenable
        );
    }

    /// The frontend's `WebSearchApiProvider` union spells this `'deepseek'`;
    /// a variant named `DeepSeek` would silently become `"deepSeek"` on the wire.
    #[test]
    fn experimental_settings_deepseek_search_provider_wire_name() {
        let s = ExperimentalSettings {
            web_search_api_provider: WebSearchApiProvider::Deepseek,
            ..Default::default()
        };
        let json = serde_json::to_string(&s).expect("serialize");
        assert!(
            json.contains("\"webSearchApiProvider\":\"deepseek\""),
            "{json}"
        );
        let parsed: ExperimentalSettings = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(
            parsed.web_search_api_provider,
            WebSearchApiProvider::Deepseek
        );
    }

    #[test]
    fn experimental_settings_deepseek_fetch_mode_wire_name() {
        let s = ExperimentalSettings {
            http_fetch_mode: HttpFetchMode::Deepseek,
            ..Default::default()
        };
        let json = serde_json::to_string(&s).expect("serialize");
        assert!(json.contains("\"httpFetchMode\":\"deepseek\""), "{json}");
        let parsed: ExperimentalSettings = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed.http_fetch_mode, HttpFetchMode::Deepseek);
    }

    #[test]
    fn experimental_settings_custom_search_api_roundtrip_and_old_config_default() {
        let s = ExperimentalSettings {
            web_search_api_provider: WebSearchApiProvider::Custom,
            web_search_custom: CustomSearchApi {
                url: "https://search.example.com/v1/search".into(),
                protocol: SearchApiProtocol::Tavily,
            },
            ..Default::default()
        };
        let json = serde_json::to_string(&s).expect("serialize");
        assert!(
            json.contains("\"webSearchApiProvider\":\"custom\""),
            "{json}"
        );
        assert!(
            json.contains("\"webSearchCustom\":{\"url\":\"https://search.example.com/v1/search\",\"protocol\":\"tavily\"}"),
            "{json}"
        );
        let parsed: ExperimentalSettings = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, s);

        // 旧配置没有这个字段：回落为「未配置」，不报错。
        let old: ExperimentalSettings =
            serde_json::from_str(r#"{"webSearchApiProvider":"brave"}"#).expect("old config");
        assert_eq!(old.web_search_custom, CustomSearchApi::default());
        assert!(old.web_search_custom.url.is_empty());
    }

    #[test]
    fn experimental_settings_custom_fetch_api_roundtrip_and_old_config_default() {
        let s = ExperimentalSettings {
            http_fetch_mode: HttpFetchMode::Custom,
            http_fetch_custom: CustomFetchApi {
                url: "https://fetch.example.com/v1/fetch".into(),
                protocol: FetchApiProtocol::Tavily,
                send_private: true,
            },
            ..Default::default()
        };
        let json = serde_json::to_string(&s).expect("serialize");
        assert!(json.contains("\"httpFetchMode\":\"custom\""), "{json}");
        assert!(
            json.contains("\"httpFetchCustom\":{\"url\":\"https://fetch.example.com/v1/fetch\",\"protocol\":\"tavily\",\"sendPrivate\":true}"),
            "{json}"
        );
        let parsed: ExperimentalSettings = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, s);

        // 旧配置没有这个字段：回落为「未配置」且内网地址不外发（最保守的默认）。
        let old: ExperimentalSettings =
            serde_json::from_str(r#"{"httpFetchMode":"deepseek"}"#).expect("old config");
        assert_eq!(old.http_fetch_custom, CustomFetchApi::default());
        assert!(old.http_fetch_custom.url.is_empty());
        assert!(!old.http_fetch_custom.send_private);
        // 只填了地址的配置：send_private 缺省为 false，不是 true。
        let partial: ExperimentalSettings =
            serde_json::from_str(r#"{"httpFetchCustom":{"url":"https://x.example/f"}}"#)
                .expect("partial");
        assert!(!partial.http_fetch_custom.send_private);
        // 协议缺省为 DeepSeek 抓取的格式（上一版本只有这一种，已存的配置必须照旧可用）。
        assert_eq!(
            partial.http_fetch_custom.protocol,
            FetchApiProtocol::Deepseek
        );
    }

    #[test]
    fn experimental_settings_tavily_fetch_mode_wire_name() {
        let s = ExperimentalSettings {
            http_fetch_mode: HttpFetchMode::Tavily,
            ..Default::default()
        };
        let json = serde_json::to_string(&s).expect("serialize");
        assert!(json.contains("\"httpFetchMode\":\"tavily\""), "{json}");
        let parsed: ExperimentalSettings = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed.http_fetch_mode, HttpFetchMode::Tavily);
    }

    #[test]
    fn experimental_settings_http_fetch_mode_roundtrip() {
        let mut s = ExperimentalSettings::default();
        s.http_fetch_mode = HttpFetchMode::Html;
        let json = serde_json::to_string(&s).expect("serialize");
        assert!(json.contains("\"httpFetchMode\":\"html\""));
        let parsed: ExperimentalSettings = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed.http_fetch_mode, HttpFetchMode::Html);
        assert_eq!(parsed.web_search_mode, WebSearchMode::Browser);
    }

    #[test]
    fn command_list_mode_default_is_denylist() {
        assert_eq!(CommandListMode::default(), CommandListMode::Denylist);
    }

    #[test]
    fn app_settings_default_values() {
        let s = AppSettings::default();
        assert_eq!(s.font_size, 14);
        // 钉**字面量**而不是调 `default_font_family()` 自比（那样永不可能失败）：
        // 历史上这里是 "monospace"，而 serde 缺字段路径走函数 → 同一批默认值两份。
        assert_eq!(
            s.font_family,
            "JetBrains Mono, Fira Code, Consolas, \"Microsoft YaHei\", monospace"
        );
        assert_eq!(s.default_agent_mode, "agent");
        assert_eq!(s.panel_height, 256);
        assert_eq!(s.file_manager_path, "/");
        assert!(s.file_manager_paths.is_empty());
        assert!(!s.file_manager_show_hidden);
        assert_eq!(s.file_manager_tree_width, 200);
        assert!(!s.file_manager_tree_user_hidden);
        assert_eq!(s.folder_upload_compression_level, 6);
        assert!(!s.hide_thinking_display);
    }

    /// Old configs (before fileManagerPaths was added) should still load — the
    /// struct-level `#[serde(default)]` fills missing fields from AppSettings::default().
    #[test]
    fn app_settings_loads_old_format_without_file_manager_paths() {
        let json = "{
            \"terminalColors\": {\"background\":\"#000\",\"foreground\":\"#fff\",\"cursor\":\"#fff\",
                \"cursorAccent\":\"#000\",\"selectionBackground\":\"#444\",\"black\":\"#000\",\"red\":\"#f00\",
                \"green\":\"#0f0\",\"yellow\":\"#ff0\",\"blue\":\"#00f\",\"magenta\":\"#f0f\",\"cyan\":\"#0ff\",
                \"white\":\"#fff\",\"brightBlack\":\"#888\",\"brightRed\":\"#f88\",\"brightGreen\":\"#8f8\",
                \"brightYellow\":\"#ff8\",\"brightBlue\":\"#88f\",\"brightMagenta\":\"#f8f\",\"brightCyan\":\"#8ff\",
                \"brightWhite\":\"#fff\"},
            \"fontSize\": 16,
            \"fontFamily\": \"Comic Sans\",
            \"defaultAgentMode\": \"auto\"
        }";
        let parsed: AppSettings =
            serde_json::from_str(json).expect("old format should load via struct default");
        assert_eq!(parsed.font_size, 16);
        assert_eq!(parsed.font_family, "Comic Sans");
        assert_eq!(parsed.default_agent_mode, "auto");
        // Missing nested objects filled from AppSettings::default().
        assert_eq!(parsed.file_manager_path, "/");
        assert!(parsed.file_manager_paths.is_empty());
        assert!(parsed.notification_settings.agent_approval);
    }

    /// Old configs that have a partial terminalColors (missing fields) should
    /// still load via field-level `#[serde(default)]` on the inner struct.
    #[test]
    fn terminal_colors_loads_with_missing_fields() {
        let json = "{\"background\": \"#000\", \"foreground\": \"#fff\"}";
        let parsed: TerminalColors =
            serde_json::from_str(json).expect("partial terminalColors should load");
        assert_eq!(parsed.background, "#000");
        assert_eq!(parsed.foreground, "#fff");
        // Missing fields fall back to TerminalColors::default() values.
        assert_eq!(parsed.cursor, "#a1a1aa");
        assert_eq!(parsed.bright_white, "#fafafa");
    }

    /// notificationSettings is entirely missing — should use Default.
    #[test]
    fn app_settings_loads_without_notification_settings() {
        let json = "{\"fontSize\": 14}";
        let parsed: AppSettings =
            serde_json::from_str(json).expect("missing notificationSettings should load");
        assert!(parsed.notification_settings.agent_approval);
        assert!(parsed.notification_settings.agent_task_done);
        assert!(parsed.notification_settings.agent_task_failed);
    }

    /// hasCompletedOnboarding should default to false for old configs.
    #[test]
    fn app_settings_loads_old_format_without_onboarding() {
        let json = "{\"fontSize\": 14}";
        let parsed: AppSettings =
            serde_json::from_str(json).expect("missing hasCompletedOnboarding should load");
        assert!(!parsed.has_completed_onboarding);
    }

    /// hasCompletedOnboarding should roundtrip correctly.
    #[test]
    fn app_settings_onboarding_roundtrip() {
        let mut settings = AppSettings::default();
        settings.has_completed_onboarding = true;
        let json = serde_json::to_string(&settings).expect("serialize");
        assert!(json.contains("\"hasCompletedOnboarding\":true"));
        let parsed: AppSettings = serde_json::from_str(&json).expect("deserialize");
        assert!(parsed.has_completed_onboarding);
    }

    /// 旧配置里遗留的字段（如已废弃的 hasAcceptedSyncDisclaimer）应被忽略加载。
    #[test]
    fn app_settings_ignores_removed_legacy_fields() {
        let json = "{\"fontSize\": 14, \"hasAcceptedSyncDisclaimer\": true}";
        let parsed: AppSettings =
            serde_json::from_str(json).expect("legacy fields should be ignored");
        assert_eq!(parsed.font_size, 14);
    }

    #[test]
    fn retired_extensions_do_not_affect_settings_on_upgrade() {
        let old = serde_json::json!({
            "fontSize": 16,
            "disabledPlugins": ["old"],
            "authorizedCapabilities": {"old": ["ssh.exec"]},
            "disableAllInjections": true
        });
        let parsed: AppSettings = serde_json::from_value(old).expect("load existing settings");
        assert_eq!(parsed.font_size, 16);
        let saved = serde_json::to_value(parsed).unwrap();
        for key in [
            "disabledPlugins",
            "authorizedCapabilities",
            "disableAllInjections",
        ] {
            assert!(saved.get(key).is_none());
        }
    }

    /// 长期记忆：总开关默认开、后台复盘默认关；已经保存过开关状态的配置照旧。
    #[test]
    fn memory_defaults_for_old_configs() {
        let parsed: AppSettings = serde_json::from_str("{\"fontSize\": 14}").expect("old config");
        assert!(parsed.memory_settings.enabled);
        assert!(!parsed.memory_settings.auto_reflect);
        let saved: AppSettings = serde_json::from_str("{\"memorySettings\": {\"enabled\": false}}")
            .expect("saved config");
        assert!(
            !saved.memory_settings.enabled,
            "用户关掉过的不能被新默认改回开"
        );
    }

    #[test]
    fn mobile_tab_after_connect_preserves_agent_and_defaults_to_terminal() {
        for (raw, expected) in [
            (r#"{}"#, "terminal"),
            (r#"{"mobileTabAfterConnect":"agent"}"#, "agent"),
            (r#"{"mobileTabAfterConnect":"future"}"#, "terminal"),
            (r#"{"mobileTabAfterConnect":1}"#, "terminal"),
        ] {
            let parsed: AppSettings = serde_json::from_str(raw).unwrap();
            let saved = serde_json::to_value(parsed).unwrap();
            assert_eq!(saved["mobileTabAfterConnect"], expected);
        }
    }

    /// autoUpdate 旧配置缺失 → 默认开启（serde default），不改动用户现状。
    #[test]
    fn auto_update_defaults_true_for_old_configs() {
        let json = "{\"fontSize\": 14}";
        let parsed: AppSettings = serde_json::from_str(json).expect("old config should load");
        assert!(parsed.auto_update);
    }

    #[test]
    fn auto_update_roundtrip() {
        let mut settings = AppSettings::default();
        settings.auto_update = false;
        let json = serde_json::to_string(&settings).expect("serialize");
        assert!(json.contains("\"autoUpdate\":false"));
        let parsed: AppSettings = serde_json::from_str(&json).expect("deserialize");
        assert!(!parsed.auto_update);
    }

    // ── 更新方式三态（updateMode） ──────────────────────────────

    /// 新装/无此字段且无旧字段 → 自动更新（与三态引入前的默认行为一致）。
    #[test]
    fn update_mode_defaults_to_auto() {
        assert_eq!(AppSettings::default().update_mode, UpdateMode::Auto);
        let mut s = AppSettings::default();
        s.migrate_update_mode_from_legacy("{\"fontSize\":14}");
        assert_eq!(s.update_mode, UpdateMode::Auto);
        assert!(s.auto_update);
    }

    /// 旧配置 `autoUpdate:false`（旧语义 = 仅提醒）→ 迁移成「仅提醒」，
    /// 行为逐字不变：仍然检查并提示，只是不自动下载。
    #[test]
    fn legacy_auto_update_false_migrates_to_notify() {
        let json = "{\"autoUpdate\":false}";
        let mut parsed: AppSettings = serde_json::from_str(json).expect("old config should load");
        parsed.migrate_update_mode_from_legacy(json);
        assert_eq!(parsed.update_mode, UpdateMode::Notify);
        assert!(!parsed.auto_update, "镜像字段应保持 false");
    }

    /// 旧配置 `autoUpdate:true` → 自动更新。
    #[test]
    fn legacy_auto_update_true_migrates_to_auto() {
        let json = "{\"autoUpdate\":true}";
        let mut parsed: AppSettings = serde_json::from_str(json).expect("old config should load");
        parsed.migrate_update_mode_from_legacy(json);
        assert_eq!(parsed.update_mode, UpdateMode::Auto);
    }

    /// 显式写了 updateMode 时不被旧字段覆盖，且旧字段镜像被同步成一致值
    /// （否则用户回退旧版本会看到「关了更新却仍开着自动下载」的矛盾配置）。
    #[test]
    fn explicit_update_mode_wins_over_legacy_flag() {
        let json = "{\"autoUpdate\":true,\"updateMode\":\"off\"}";
        let mut parsed: AppSettings = serde_json::from_str(json).expect("config should load");
        parsed.migrate_update_mode_from_legacy(json);
        assert_eq!(parsed.update_mode, UpdateMode::Off);
        assert!(!parsed.auto_update, "镜像需同步为 false");
    }

    /// 未知取值（更高版本写入的第四种模式）不能让整个 settings.json 解析失败，
    /// 按最保守的「仅提醒」处理。
    #[test]
    fn unknown_update_mode_degrades_to_notify_without_failing() {
        let json = "{\"fontSize\":15,\"updateMode\":\"quiet\"}";
        let parsed: AppSettings = serde_json::from_str(json).expect("unknown mode should load");
        assert_eq!(parsed.update_mode, UpdateMode::Notify);
        assert_eq!(parsed.font_size, 15, "同文件其他字段照常生效");
    }

    /// 类型异常（数字）同样退化为「仅提醒」，不炸整个配置。
    #[test]
    fn malformed_update_mode_type_degrades_to_notify() {
        let parsed: AppSettings =
            serde_json::from_str("{\"updateMode\":3}").expect("malformed mode should load");
        assert_eq!(parsed.update_mode, UpdateMode::Notify);
    }

    #[test]
    fn update_mode_roundtrips_as_camel_case() {
        for (mode, wire) in [
            (UpdateMode::Auto, "\"updateMode\":\"auto\""),
            (UpdateMode::Notify, "\"updateMode\":\"notify\""),
            (UpdateMode::Off, "\"updateMode\":\"off\""),
        ] {
            let mut settings = AppSettings::default();
            settings.update_mode = mode;
            let json = serde_json::to_string(&settings).expect("serialize");
            assert!(json.contains(wire), "{} 应含 {}", json, wire);
            let parsed: AppSettings = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(parsed.update_mode, mode);
        }
    }

    /// 三态的能力划分：只有「自动更新」自动下载；只有「关闭」不检查。
    #[test]
    fn update_mode_capabilities() {
        assert!(UpdateMode::Auto.checks_for_updates());
        assert!(UpdateMode::Auto.auto_downloads());
        assert!(UpdateMode::Notify.checks_for_updates());
        assert!(!UpdateMode::Notify.auto_downloads());
        assert!(!UpdateMode::Off.checks_for_updates());
        assert!(!UpdateMode::Off.auto_downloads());
    }

    /// 读 `src/lib/types.ts`，取 `export interface NAME { ... }` 的字段名。
    /// 跳过块注释 / 行注释，去掉可选标记 `?`。
    fn extract_interface_fields(source: &str, name: &str) -> std::collections::BTreeSet<String> {
        let mut fields = std::collections::BTreeSet::new();
        let mut lines = source.lines();
        let needle = format!("export interface {name}");
        let mut in_block_comment = false;
        let mut inside = false;
        let mut depth = 0usize;

        while let Some(line) = lines.next() {
            let trimmed = line.trim();
            if in_block_comment {
                if trimmed.contains("*/") {
                    in_block_comment = false;
                }
                continue;
            }
            if !inside {
                if !trimmed.starts_with(&needle) {
                    continue;
                }
                inside = true;
                depth = trimmed.matches('{').count();
                continue;
            }
            if trimmed.starts_with("/*") {
                if !trimmed.contains("*/") {
                    in_block_comment = true;
                }
                continue;
            }
            if trimmed.starts_with("//") {
                continue;
            }
            depth += trimmed.matches('{').count();
            depth = depth.saturating_sub(trimmed.matches('}').count());
            if depth == 0 {
                break;
            }
            let field = trimmed.split([':', '?']).next().unwrap_or("").trim();
            if !field.is_empty() && field.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                fields.insert(field.to_string());
            }
        }
        fields
    }

    fn read_frontend_app_settings_interface() -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/lib/types.ts");
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("读不到 {}: {e}", path.display()))
    }

    /// 后端存在但前端 `AppSettings` 里没有的字段（后端自用，不参与前端往返）。
    const BACKEND_ONLY_SETTINGS_FIELDS: &[&str] = &["llmConfig"];

    /// **嵌套**结构的 serde 默认值也必须与 `Default::default()` 一致。
    ///
    /// 顶层那条（`serde_defaults_match_default_impl`）管不到嵌套结构：字段属性写
    /// `#[serde(default = "default_true")]`，而 `impl Default` 里内联 `true`，就是
    /// 同一批默认值的两个来源。这种漂移的后果与 `max_tool_rounds` 80/500 那次一模
    /// 一样 ——「读到缺该键的旧配置」与「新装」拿到不同的默认值，而没有任何测试会红
    /// （实测：把 `default_max_tool_rounds()` 改成 800 后 37 条全绿）。
    /// 现在两处都调同一个函数，这条测试守的是「别再有人把它写回内联字面量」。
    #[test]
    fn nested_serde_defaults_match_their_default_impl() {
        fn assert_same<T>(name: &str)
        where
            T: serde::de::DeserializeOwned + Default + PartialEq + std::fmt::Debug,
        {
            let from_empty: T = serde_json::from_str("{}")
                .unwrap_or_else(|e| panic!("{name} 反序列化 {{}} 失败：{e}"));
            assert_eq!(
                from_empty,
                T::default(),
                "{name}：serde 缺字段默认值与 Default impl 不一致（同一个默认值两个来源）"
            );
        }

        assert_same::<AgentModeSettings>("AgentModeSettings");
        assert_same::<ExperimentalSettings>("ExperimentalSettings");
        assert_same::<NotificationSettings>("NotificationSettings");
        assert_same::<MobileNotificationSettings>("MobileNotificationSettings");
        assert_same::<MobileBackgroundSettings>("MobileBackgroundSettings");
        assert_same::<WorkspaceLayoutSettings>("WorkspaceLayoutSettings");
        assert_same::<UiThemeSettings>("UiThemeSettings");
        assert_same::<TerminalColors>("TerminalColors");
        // LlmRegistry 含 Vec 嵌套字段（subagent_models 等），靠全量 serde
        // defaults 测试传递覆盖；这里补一条直指失败点的断言。
        assert_same::<crate::llm::registry::LlmRegistry>("LlmRegistry");
    }

    /// 后端 `AppSettings` 的 serde 默认值必须与 `Default::default()` 一致。
    ///
    /// 两者是**两条独立路径**：`serde_json::from_str("{}")` 走 `#[serde(default = ...)]`
    /// 属性，而新装 / 重置走 `Default::default()`。同一批默认值写两遍，抄错就是
    /// 「新装是 A、读到缺字段的旧配置是 B」。`llm_config` 就这么漂过一次
    /// （serde 侧 `None`／Default 侧 `Some`），后果是全新安装的模型注册表是空的
    /// ——「新装预置一个默认渠道」那条路径直接失效。
    #[test]
    fn serde_defaults_match_default_impl() {
        let from_empty: AppSettings = serde_json::from_str("{}").expect("deserialize {}");
        let explicit = AppSettings::default();
        assert_eq!(
            from_empty, explicit,
            "serde 缺字段默认值与 Default impl 不一致：某个字段有两份默认值"
        );
    }

    /// 前端 `types.ts` 的 `AppSettings` 字段必须都在后端存在。
    ///
    /// 前端写进去、后端不认识的字段会被 serde **静默丢弃**，重启即失效 ——
    /// `privacyMode` / `foldCompletedTurns` 就这么幽灵过：前端有开关、能写进
    /// 配置文件？不能，后端根本没有这个字段。反方向（后端有、前端没暴露）也查，
    /// 否则「后端加了字段但忘了给前端」会一直没人发现。
    #[test]
    fn frontend_settings_fields_must_exist_in_backend() {
        let backend: serde_json::Value =
            serde_json::to_value(AppSettings::default()).expect("序列化 AppSettings");
        let backend_keys: std::collections::BTreeSet<String> = backend
            .as_object()
            .expect("AppSettings 应序列化为 JSON 对象")
            .keys()
            .cloned()
            .collect();

        let source = read_frontend_app_settings_interface();
        let frontend_keys = extract_interface_fields(&source, "AppSettings");
        assert!(
            frontend_keys.len() > 20,
            "只从 types.ts 解析出 {} 个 AppSettings 字段，解析器可能已失效",
            frontend_keys.len()
        );

        let dropped: Vec<&String> = frontend_keys.difference(&backend_keys).collect();
        assert!(
            dropped.is_empty(),
            "前端 AppSettings 存在后端没有的字段，保存时会被静默丢弃：{:?}。\
             要么给后端补上字段，要么从 types.ts 里删掉它。",
            dropped
        );

        let unexposed: Vec<&String> = backend_keys
            .difference(&frontend_keys)
            .filter(|k| !BACKEND_ONLY_SETTINGS_FIELDS.contains(&k.as_str()))
            .collect();
        assert!(
            unexposed.is_empty(),
            "后端 AppSettings 有字段没暴露给前端：{:?}。\
             要么加进 types.ts，要么登记进 BACKEND_ONLY_SETTINGS_FIELDS。",
            unexposed
        );
    }

    // ── 前端默认值 ↔ 后端默认值 ──────────────────────────────────────────

    /// 读前端 settingsStore 源码（那份手写的 DEFAULT 对象在里面）。
    fn read_frontend_settings_store() -> String {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/stores/settingsStore.ts");
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("读不到 {}: {e}", path.display()))
    }

    /// 去掉 TS 注释（`//` 与块注释）。字符串内部的斜杠不算注释。
    fn strip_ts_comments(source: &str) -> String {
        let chars: Vec<char> = source.chars().collect();
        let mut out = String::with_capacity(source.len());
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            let next = chars.get(i + 1).copied();
            if c == '/' && next == Some('/') {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            if c == '/' && next == Some('*') {
                i += 2;
                while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                i += 2;
                continue;
            }
            if c == '"' || c == '\'' || c == '`' {
                let quote = c;
                out.push(c);
                i += 1;
                while i < chars.len() {
                    if chars[i] == '\\' {
                        out.push(chars[i]);
                        if let Some(n) = chars.get(i + 1) {
                            out.push(*n);
                        }
                        i += 2;
                        continue;
                    }
                    out.push(chars[i]);
                    let done = chars[i] == quote;
                    i += 1;
                    if done {
                        break;
                    }
                }
                continue;
            }
            out.push(c);
            i += 1;
        }
        out
    }

    /// `key: <标量字面量>` → (key, 值)；不是标量（数组 / 对象 / 引用常量 / 展开）则 None。
    fn split_scalar_field(chunk: &str) -> Option<(String, serde_json::Value)> {
        let (key, value) = chunk.split_once(':')?;
        let key = key.trim();
        if key.is_empty() || key.contains("...") {
            return None;
        }
        let value = value.trim().trim_end_matches(',').trim();
        let single = value.strip_prefix('\'').and_then(|v| v.strip_suffix('\''));
        let double = value.strip_prefix('"').and_then(|v| v.strip_suffix('"'));
        let parsed = if let Some(inner) = single.or(double) {
            Some(serde_json::Value::String(unescape_ts(inner)))
        } else if value == "true" {
            Some(serde_json::Value::Bool(true))
        } else if value == "false" {
            Some(serde_json::Value::Bool(false))
        } else if !value.is_empty() && value.chars().all(|c| c.is_ascii_digit() || c == '-') {
            value.parse::<i64>().ok().map(serde_json::Value::from)
        } else {
            None
        };
        parsed.map(|v| (key.to_string(), v))
    }

    fn unescape_ts(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    /// 取 TS 源里 `OBJECT_NAME ... = { ... }` 那个对象**直属**的标量字段。
    ///
    /// 只收数字 / 字符串 / 布尔：数组与对象要么是空集合、要么引用别的常量
    /// （`DEFAULT_TERMINAL_COLORS` / `DEFAULT_WORKSPACE_LAYOUT`），它们不是
    /// 「同一个默认值被抄成两遍」，比不了也不该比。
    fn ts_object_scalars(source: &str, object_name: &str) -> BTreeMap<String, serde_json::Value> {
        let code = strip_ts_comments(source);
        let name_at = code
            .find(object_name)
            .unwrap_or_else(|| panic!("settingsStore.ts 里找不到 {object_name}"));
        let open = name_at
            + code[name_at..]
                .find("= {")
                .unwrap_or_else(|| panic!("{object_name} 后面没有 `= {{`"))
            + 2;

        // 先扫到配对的 '}'（跳过字符串里的花括号），拿到对象体。
        let chars: Vec<char> = code[open..].chars().collect();
        let mut depth = 0usize;
        let mut end = chars.len();
        let mut i = 0;
        while i < chars.len() {
            match chars[i] {
                '"' | '\'' | '`' => {
                    let q = chars[i];
                    i += 1;
                    while i < chars.len() {
                        if chars[i] == '\\' {
                            i += 2;
                            continue;
                        }
                        let done = chars[i] == q;
                        i += 1;
                        if done {
                            break;
                        }
                    }
                    continue;
                }
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = i;
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }

        // 按顶层逗号切块，逐块解析 `key: value`。
        let mut body: Vec<char> = chars[1..end].iter().copied().collect();
        body.push(',');
        let mut fields = BTreeMap::new();
        let mut chunk = String::new();
        let mut depth = 0usize;
        let mut i = 0;
        while i < body.len() {
            let c = body[i];
            match c {
                '"' | '\'' | '`' => {
                    let q = c;
                    chunk.push(c);
                    i += 1;
                    while i < body.len() {
                        if body[i] == '\\' {
                            chunk.push(body[i]);
                            if let Some(n) = body.get(i + 1) {
                                chunk.push(*n);
                            }
                            i += 2;
                            continue;
                        }
                        chunk.push(body[i]);
                        let done = body[i] == q;
                        i += 1;
                        if done {
                            break;
                        }
                    }
                    continue;
                }
                '{' | '[' | '(' => depth += 1,
                '}' | ']' | ')' => depth = depth.saturating_sub(1),
                ',' if depth == 0 => {
                    if let Some((k, v)) = split_scalar_field(&chunk) {
                        fields.insert(k, v);
                    }
                    chunk.clear();
                    i += 1;
                    continue;
                }
                _ => {}
            }
            chunk.push(c);
            i += 1;
        }
        fields
    }

    /// 把后端默认值序列化成 `字段名 → 标量值`（对象 / 数组字段跳过）。
    fn json_scalar_fields(value: &serde_json::Value) -> BTreeMap<String, serde_json::Value> {
        value
            .as_object()
            .expect("默认值应序列化为 JSON 对象")
            .iter()
            .filter(|(_, v)| v.is_number() || v.is_string() || v.is_boolean())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// 前端那份手写的默认值必须与后端权威默认值一致。
    ///
    /// 为什么需要：前端**没法**等后端才渲染（首帧就要有值），所以同一批默认值被抄了
    /// 两遍 —— 而后端才是权威。抄错时没有任何提示，表现是「界面显示 80、后端按 500
    /// 跑」，用户一保存就把自己的设置改小了：`max_tool_rounds`(500 vs 80) 与
    /// `font_family`(长字体栈 vs `"monospace"`) 就是这么坏过一次的。
    ///
    /// 口径：只比**两边都有**的**标量**字段。数组 / 对象 / 引用常量的键跳过；前端多
    /// 出来的字段由 `frontend_settings_fields_must_exist_in_backend` 负责。
    #[test]
    fn frontend_default_values_match_backend_defaults() {
        let source = read_frontend_settings_store();

        let cases: Vec<(&str, serde_json::Value)> = vec![
            (
                "DEFAULT_AGENT_MODE_SETTINGS",
                serde_json::to_value(AgentModeSettings::default()).unwrap(),
            ),
            (
                "DEFAULT_EXPERIMENTAL_SETTINGS",
                serde_json::to_value(ExperimentalSettings::default()).unwrap(),
            ),
            (
                "DEFAULT_NOTIFICATION_SETTINGS",
                serde_json::to_value(NotificationSettings::default()).unwrap(),
            ),
            (
                "DEFAULT_MOBILE_NOTIFICATION_SETTINGS",
                serde_json::to_value(MobileNotificationSettings::default()).unwrap(),
            ),
            (
                "DEFAULT_MOBILE_BACKGROUND_SETTINGS",
                serde_json::to_value(MobileBackgroundSettings::default()).unwrap(),
            ),
            (
                "DEFAULT_SETTINGS",
                serde_json::to_value(AppSettings::default()).unwrap(),
            ),
        ];

        let mut compared = 0usize;
        let mut mismatches: Vec<String> = Vec::new();
        for (object_name, backend_default) in &cases {
            let frontend = ts_object_scalars(&source, object_name);
            assert!(
                !frontend.is_empty(),
                "{object_name} 一个标量字段都没解析出来 —— 解析器可能已失效（不许空跑通过）"
            );
            let backend = json_scalar_fields(backend_default);
            for (key, frontend_value) in &frontend {
                let Some(backend_value) = backend.get(key) else {
                    continue; // 前端独有的键：交给字段存在性测试
                };
                compared += 1;
                if frontend_value != backend_value {
                    mismatches.push(format!(
                        "{object_name}.{key}: 前端 {frontend_value} ≠ 后端 {backend_value}"
                    ));
                }
            }
        }

        assert!(
            compared >= 30,
            "只比对了 {compared} 个字段（预期 30+）—— 解析器可能已失效，不许空跑通过"
        );
        assert!(
            mismatches.is_empty(),
            "前端默认值与后端权威默认值不一致（前端抄的那份要跟着后端改）：\n  {}",
            mismatches.join("\n  ")
        );
    }
}

#[cfg(test)]
mod ui_theme_tests {
    use super::*;

    #[test]
    fn ui_theme_defaults_and_roundtrips() {
        let s = AppSettings::default();
        assert_eq!(s.ui_theme.preset_id, "obsidian");
        assert!(s.ui_theme.zones.is_empty());

        let settings = AppSettings {
            ui_theme: UiThemeSettings {
                preset_id: "custom".to_string(),
                zones: [("bg".to_string(), "#abcdef".to_string())]
                    .into_iter()
                    .collect(),
            },
            ..AppSettings::default()
        };
        let json = serde_json::to_string(&settings).expect("serialize");
        assert!(json.contains("\"uiTheme\""));
        assert!(json.contains("\"presetId\":\"custom\""));
        let back: AppSettings = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.ui_theme.preset_id, "custom");
        assert_eq!(
            back.ui_theme.zones.get("bg").map(String::as_str),
            Some("#abcdef")
        );

        // 旧配置缺字段 → 默认值，不报错
        let legacy: AppSettings = serde_json::from_str("{\"fontSize\":14}").expect("legacy config");
        assert_eq!(legacy.ui_theme, UiThemeSettings::default());
    }
}
