//! 多渠道多模型注册表（LLM Routing Core）。
//!
//! 架构定位：把原来「单渠道单模型」的 `LlmConfig` 提升为三层模型：
//!
//! - **渠道 (Channel)**：普通服务接入点持有 Base URL 与渠道密钥。本机模型插件渠道
//!   只记录插件标识，服务地址与独立授权由本机插件管理器提供。
//! - **模型 (ModelEntry)**：渠道下的一个具体模型。持有模型名、展示名、
//!   vision、上下文窗口（0 = 回落全局）、extra_body。采样参数（如
//!   temperature）不由模型持有：请求体默认不带，需要时写进 extra_body。
//! - **场景槽位 (ModelSlots)**：路由绑定——默认（主对话）、命令审核、
//!   上下文压缩摘要。槽位为空/失效时回落主模型。
//! - **网络与重试策略 (NetPolicy)**：全局共享，所有渠道与模型统一生效
//!   （重试次数、间隔、状态码条件、首字超时、超时自动重试）。
//!
//! `LlmConfig`（`llm/provider.rs`）保持为「解析后的单次请求可执行配置」，
//! `LlmManager` / `OpenAiProvider` 不感知渠道概念，避免重写整个请求链路。
//! 本模块负责：实体建模、解析（含 keychain 兜底）、保存前校验、旧配置迁移。
//!
//! 迁移策略（`migrate_legacy_settings`）：旧版单配置 `llmConfig` 在加载时
//! 转换为「默认渠道 + 单模型 + 槽位绑定」，`modelApprovalModel` 字符串按模型名匹配
//! 迁移为审核槽位。只有本机启动流程能在保存成功后迁移旧密钥。
//! 迁移幂等：已存在渠道或字段已清空时不重复执行。

use serde::{Deserialize, Serialize};

use crate::config::keychain;
use crate::config::settings::AppSettings;
use crate::error::AppError;
use crate::llm::error::validate_retry_conditions;
use crate::llm::provider::{LlmConfig, ProviderType};

fn default_true() -> bool {
    true
}

fn default_max_retries() -> u32 {
    1
}

fn default_retry_delay() -> f32 {
    5.0
}

fn default_retry_http_statuses() -> String {
    "408, 429, 500-599".into()
}

fn default_first_byte_timeout() -> u64 {
    60
}

fn default_retry_on_timeout() -> bool {
    true
}

/// 全局共享的网络与重试策略（所有渠道与模型统一生效）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct NetPolicy {
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_retry_delay")]
    pub retry_delay_secs: f32,
    #[serde(default = "default_retry_http_statuses")]
    pub retry_http_statuses: String,
    #[serde(default = "default_first_byte_timeout")]
    pub first_byte_timeout_secs: u64,
    #[serde(default = "default_retry_on_timeout")]
    pub retry_on_timeout: bool,
}

impl Default for NetPolicy {
    fn default() -> Self {
        Self {
            max_retries: default_max_retries(),
            retry_delay_secs: default_retry_delay(),
            retry_http_statuses: default_retry_http_statuses(),
            first_byte_timeout_secs: default_first_byte_timeout(),
            retry_on_timeout: default_retry_on_timeout(),
        }
    }
}

/// 渠道说哪种「协议」：一个接入点（Base URL）一种，**不按模型名猜、不自动切换**。
///
/// 落盘与同步用的是字符串（见 [`ChannelConfig::api_protocol`]），这里只在解析后用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiProtocol {
    /// OpenAI Chat Completions（`/chat/completions`）：所有「OpenAI 兼容」渠道，默认。
    ChatCompletions,
    /// OpenAI Responses（`/responses`）：OpenAI 的新接口；GPT-5.4 起的推理模型带
    /// 思考强度调工具、GPT-6 Astra / 6.1 Sol 调工具，只有它支持。
    Responses,
    /// 本机插件。渠道只保存按插件标识拼成的占位地址，不可用于 HTTP 请求。
    Plugin,
}

impl ApiProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ChatCompletions => "chat-completions",
            Self::Responses => "responses",
            Self::Plugin => "plugin",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "chat-completions" => Some(Self::ChatCompletions),
            "responses" => Some(Self::Responses),
            "plugin" => Some(Self::Plugin),
            _ => None,
        }
    }

    /// 从落盘值解析。空 = 默认；**不认识的值当默认处理并记一条 warn**——渠道配置
    /// 跨设备同步，新版本写入的新取值不能让这台设备的整份设置解析失败。
    pub fn from_config_value(raw: &str) -> Self {
        let raw = raw.trim();
        if raw.is_empty() {
            return Self::ChatCompletions;
        }
        Self::parse(raw).unwrap_or_else(|| {
            log::warn!(
                "渠道的接口协议 \"{}\" 不认识，按 Chat Completions 处理",
                raw
            );
            Self::ChatCompletions
        })
    }

    /// 这次请求该用哪个协议适配器。
    pub fn provider_type(self) -> ProviderType {
        match self {
            Self::ChatCompletions => ProviderType::OpenAI,
            Self::Responses => ProviderType::OpenAiResponses,
            Self::Plugin => ProviderType::Plugin,
        }
    }
}

// 旧客户端会把陌生协议当 Chat，且设置校验要求 http(s)。这里只同步保留域下的
// 插件标识，旧客户端得不到真实目的地址，也没有可供回落使用的普通渠道密钥。
const PLUGIN_CHANNEL_HOST: &str = "marcel-plugin.invalid";

pub(crate) fn is_plugin_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|parsed| {
        parsed.host_str().is_some_and(|host| {
            host.trim_end_matches('.')
                .eq_ignore_ascii_case(PLUGIN_CHANNEL_HOST)
        })
    })
}

pub(crate) fn plugin_channel_id(url: &str) -> Result<&str, AppError> {
    // ID 取自原串。不接受经路径归一化、去端口、解码转义后才匹配的地址。
    url.strip_prefix("https://")
        .and_then(|s| s.strip_prefix(PLUGIN_CHANNEL_HOST))
        .and_then(|s| s.strip_prefix('/'))
        .filter(|id| crate::plugins::model_channel_parts(id).is_some())
        .ok_or_else(|| AppError::Config("本机插件渠道地址无效，请重新选择插件".into()))
}

pub(super) fn check_plugin_route(url: &str, plugin: bool) -> Result<Option<&str>, AppError> {
    if plugin {
        return plugin_channel_id(url).map(Some);
    }
    if is_plugin_url(url) {
        return Err(AppError::Config(
            "本机插件渠道不能使用普通接口协议，请重新选择插件".into(),
        ));
    }
    Ok(None)
}

/// 一个模型服务的接入点（渠道）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ChannelConfig {
    /// 稳定唯一 ID（uuid）。
    pub id: String,
    /// 展示名称，如「DeepSeek 官方」「硅基流动」。
    pub name: String,
    /// API Base URL，如 `https://api.deepseek.com/v1`。必填（拒绝空值）。
    pub base_url: String,
    /// 仅供保存时传入、旧配置迁移和评测等临时配置使用。应用设置快照不缓存 Key。
    #[serde(skip_serializing, default)]
    pub api_key: String,
    /// 是否启用。禁用的渠道不可被任何槽位解析到。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 接口协议（[`ApiProtocol::as_str`] 的取值；空 = 默认的 Chat Completions）。
    ///
    /// **刻意存字符串而不是枚举**：渠道配置跨设备同步，老版本不认识这个键会直接
    /// 忽略（不会解析失败）；这台设备读到更新的版本写来的、自己不认识的取值时，
    /// 也只当默认处理（见 [`ApiProtocol::from_config_value`]），不炸。
    #[serde(default)]
    pub api_protocol: String,
    pub responses_ws: ResponsesWsOptions,
}

impl ChannelConfig {
    /// 即使同步中只收到一边的标记，也不能读取或写入普通渠道凭据。
    pub(crate) fn is_plugin(&self) -> bool {
        self.api_protocol.trim() == ApiProtocol::Plugin.as_str() || is_plugin_url(&self.base_url)
    }

    pub(crate) fn plugin_id(&self) -> Result<Option<&str>, AppError> {
        let id = check_plugin_route(
            &self.base_url,
            self.api_protocol.trim() == ApiProtocol::Plugin.as_str(),
        )?;
        if id.is_some() && !self.api_key.is_empty() {
            return Err(AppError::Config(
                "请在本机插件的管理页设置密钥，插件渠道不能填写普通 API Key".into(),
            ));
        }
        Ok(id)
    }
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ResponsesWsOptions {
    pub lite_tools: bool,
    pub prewarm: bool,
}

impl Default for ChannelConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            base_url: String::new(),
            api_key: String::new(),
            enabled: true,
            api_protocol: String::new(),
            responses_ws: Default::default(),
        }
    }
}

/// 渠道下的一个具体模型条目。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelEntry {
    /// 稳定唯一 ID（uuid）。
    pub id: String,
    /// 所属渠道 ID（外键 → `ChannelConfig.id`）。
    pub channel_id: String,
    /// 实际请求 API 时使用的模型名，如 `deepseek-ai/DeepSeek-V3`。
    pub model_name: String,
    /// 展示别名（可选）。空时 UI 用 `model_name` 展示。
    #[serde(default)]
    pub display_name: String,
    /// 是否支持图片输入（多模态）。
    #[serde(default)]
    pub vision: bool,
    /// 模型上下文窗口（tokens）。0 = 未设置，回落全局
    /// `agentModeSettings.contextWindow`（兼容旧数据语义）。
    #[serde(default)]
    pub context_window: u64,
    /// 该模型特有的请求体参数覆写（如 `thinking`、`top_p`）。与旧
    /// `LlmConfig.extra_body` 语义一致。
    #[serde(default)]
    pub extra_body: Option<serde_json::Value>,
    /// 该模型支持的「思考强度」档位（自填字符串列表，如
    /// `["low", "medium", "high"]`）。空 = 模型未启用思考强度选择
    /// （会话输入条不显示强度选择器，请求体不注入 `reasoning_effort`）。
    /// 值原样透传为请求体顶层 `reasoning_effort`。
    #[serde(default)]
    pub reasoning_efforts: Vec<String>,
    /// 「非首位系统消息转为普通消息」：开启后，构建请求体时把消息列表里
    /// **不在第一位**的 system 消息以 user 角色发送并加声明前缀（见
    /// `stream_common::DEMOTED_SYSTEM_NOTICE`），供「系统消息必须位于开头」的严格
    /// chat template 后端（如按 Qwen 模板渲染的服务）使用。只改发出去的
    /// 形状，内存消息/落库/前端展示不受影响。默认关。
    #[serde(default)]
    pub demote_non_leading_system: bool,
}

impl Default for ModelEntry {
    fn default() -> Self {
        Self {
            id: String::new(),
            channel_id: String::new(),
            model_name: String::new(),
            display_name: String::new(),
            vision: false,
            context_window: 0,
            extra_body: None,
            reasoning_efforts: Vec::new(),
            demote_non_leading_system: false,
        }
    }
}

/// 子agent 可选模型候选（用户在「模型服务」设置里配置）。
///
/// 主 agent 派发 `subagent` / `local_subagent` 时可从清单里按任务难度选一个；
/// 清单为空 = 不向 LLM 暴露 model 参数（子agent 恒继承会话模型，旧行为）。
/// `model_id` 指向 [`LlmRegistry::models`] 的条目 id；引用已删除/渠道禁用的
/// 模型时该候选在派发侧被过滤（不在清单里出现），设置里保留原样。
///
/// **思考强度不在这里配**：候选能选哪些档位完全取决于被引用模型自己的
/// [`ModelEntry::reasoning_efforts`]。派发侧把它带到工具描述与
/// `reasoning_effort` 参数说明里；主 agent 选不选、选哪一档，由 spawn 按
/// 真实落地模型的声明判定（见 `apply_reasoning_effort`）。这里加字段会让
/// 「档位」有两个权威来源，所以刻意没有。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SubagentModelChoice {
    #[serde(default)]
    pub model_id: String,
    /// 给主 agent 看的选型提示（如「小模型，适合搜索等简单任务」），可空。
    #[serde(default)]
    pub description: String,
}

/// 场景槽位：把「辅助用途」绑定到具体模型。
///
/// 两个槽位均允许为空字符串：审核/摘要槽位为空 → 回落会话主模型
/// （旧行为：审核复用主模型）。「全局主模型」不再是槽位，而是
/// `LlmRegistry.last_used_model_id`（最近一次在任意会话选择的模型）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelSlots {
    /// （遗留，只读）旧版「默认模型」槽位。仅在旧数据迁移读取一次后清空，
    /// 之后永不持久化（`skip_serializing`）：反序列化可读旧 JSON 里的值，
    /// 序列化时丢弃，使新写入的 settings.json 不再携带该键。
    #[serde(default, skip_serializing)]
    pub default_model_id: String,
    /// 命令审核模型（`enableModelCommandApproval` 开启时使用）。
    /// 空 = 跟随会话主模型。
    #[serde(default)]
    pub model_approval_model_id: String,
    /// 上下文压缩摘要模型。空 = 跟随会话主模型。
    #[serde(default)]
    pub summarizer_model_id: String,
    /// 长期记忆模型：后台复盘与记忆整理助手用它。空 = 跟随主模型
    /// （**不**回落压缩模型——两件事的取舍不同，用户拍板过）。
    #[serde(default)]
    pub memory_model_id: String,
}

/// 多渠道多模型注册表（AppSettings 内嵌，随设置持久化与同步）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct LlmRegistry {
    #[serde(default)]
    pub channels: Vec<ChannelConfig>,
    #[serde(default)]
    pub models: Vec<ModelEntry>,
    #[serde(default)]
    pub slots: ModelSlots,
    /// 子agent 可选模型候选（主 agent 派发子agent 时按 label 选择）。
    /// 空 = 不暴露 model 参数，子agent 恒继承会话模型。
    #[serde(default)]
    pub subagent_models: Vec<SubagentModelChoice>,
    /// 主对话插件可提议切换的模型，顺序即候选顺序。启用服务和逐次确认仍由本机决定。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routing_model_ids: Vec<String>,
    /// 全局主模型：最近一次在任意会话选择的模型（「最后使用」）。
    /// 空/失效 → 解析时回落第一个模型（尽力可用）。
    /// 取代旧版 `slots.default_model_id` 的「默认模型」语义。
    #[serde(default)]
    pub last_used_model_id: String,
    /// 全局共享的网络与重试策略（所有渠道/模型统一生效）。
    #[serde(default)]
    pub net_policy: NetPolicy,
}

/// 解析完成的模型：可执行配置 + 路由元信息。
#[derive(Debug, Clone)]
pub struct ResolvedModel {
    /// 可直接交给 `LlmManager::new` 的可执行配置。
    pub config: LlmConfig,
    pub channel_id: String,
    /// 和普通渠道凭据在同一临界区读取。路由确认等待期间换过凭据就不能复用旧请求。
    pub(crate) credential_version: Option<u64>,
    pub responses_ws: ResponsesWsOptions,
    /// 有效上下文窗口：模型级覆写（>0）优先，否则 0（调用方回落全局设置）。
    pub context_window: u64,
    pub model_id: String,
    /// 展示标签（display_name 优先，否则 model_name）。
    pub display_label: String,
    /// 该模型声明的可用思考强度档位（空 = 未启用思考强度选择）。
    pub reasoning_efforts: Vec<String>,
}

impl LlmRegistry {
    pub fn is_empty(&self) -> bool {
        self.channels.is_empty() && self.models.is_empty()
    }

    pub fn find_channel(&self, id: &str) -> Option<&ChannelConfig> {
        self.channels.iter().find(|c| c.id == id)
    }

    /// 同一 ID 若既像普通渠道又像插件，绝不能因列表顺序不同而向另一服务发请求。
    /// 普通渠道之间的历史重复记录仍沿用 find_channel 的首项行为。
    pub(crate) fn model_channel(&self, id: &str) -> Result<Option<&ChannelConfig>, AppError> {
        let mut matches = self.channels.iter().filter(|c| c.id == id);
        let Some(first) = matches.next() else {
            return Ok(None);
        };
        if matches.any(|other| first.is_plugin() || other.is_plugin()) {
            return Err(AppError::Config(
                "本机插件渠道的 ID 与其他渠道重复，请重新添加渠道".into(),
            ));
        }
        Ok(Some(first))
    }

    pub fn find_model(&self, id: &str) -> Option<&ModelEntry> {
        self.models.iter().find(|m| m.id == id)
    }

    pub fn model_label(&self, model: &ModelEntry) -> String {
        if model.display_name.trim().is_empty() {
            model.model_name.clone()
        } else {
            model.display_name.clone()
        }
    }

    /// 某渠道下的全部模型（保持注册顺序）。
    pub fn models_of_channel(&self, channel_id: &str) -> Vec<&ModelEntry> {
        self.models
            .iter()
            .filter(|m| m.channel_id == channel_id)
            .collect()
    }

    /// 主模型：最近使用槽位优先；槽位为空/失效时回落第一个模型（尽力可用）。
    /// 完全没有模型时返回 None。
    pub fn default_model(&self) -> Option<&ModelEntry> {
        if !self.last_used_model_id.is_empty() {
            if let Some(m) = self.find_model(&self.last_used_model_id) {
                return Some(m);
            }
            log::warn!(
                "最近使用模型槽位指向不存在的模型 ({})，回落第一个可用模型",
                self.last_used_model_id
            );
        }
        self.models.first()
    }

    /// 解析主模型配置。
    pub fn resolve_default(&self) -> Result<ResolvedModel, AppError> {
        let model = self
            .default_model()
            .ok_or_else(|| AppError::Llm("尚未配置模型，请前往设置添加渠道与模型".into()))?;
        self.build_resolved(model)
    }

    /// 按模型 ID 解析配置。模型不存在/所属渠道异常时返回错误。
    pub fn resolve_model(&self, model_id: &str) -> Result<ResolvedModel, AppError> {
        let model = self
            .find_model(model_id)
            .ok_or_else(|| AppError::Llm(format!("模型不存在或已被删除：{}", model_id)))?;
        self.build_resolved(model)
    }

    /// 场景槽位解析：`slot_model_id` 为空或指向失效模型时回落主模型。
    /// 用于审核/摘要等辅助用途，失败也尽量不炸任务。
    pub fn resolve_slot(&self, slot_model_id: &str) -> Result<ResolvedModel, AppError> {
        let id = slot_model_id.trim();
        if id.is_empty() {
            return self.resolve_default();
        }
        match self.find_model(id) {
            Some(m) => self.build_resolved(m),
            None => {
                log::warn!("场景槽位指向不存在的模型 ({})，回落主模型", id);
                self.resolve_default()
            }
        }
    }

    /// 子任务模型覆盖：按「模型 ID」或「模型名」匹配（父模型由 LLM 生成参数，
    /// 可能传名字）。匹配不到时回落主模型并告警，保持子任务可用。
    pub fn resolve_override(&self, id_or_name: &str) -> Result<ResolvedModel, AppError> {
        let found = self
            .find_model(id_or_name)
            .or_else(|| self.models.iter().find(|m| m.model_name == id_or_name));
        match found {
            Some(m) => self.build_resolved(m),
            None => {
                log::warn!(
                    "子任务模型覆盖未匹配到任何已配置模型 ({})，回落主模型",
                    id_or_name
                );
                self.resolve_default()
            }
        }
    }

    fn build_resolved(&self, model: &ModelEntry) -> Result<ResolvedModel, AppError> {
        let channel = self.model_channel(&model.channel_id)?.ok_or_else(|| {
            AppError::Llm(format!(
                "模型 \"{}\" 所属渠道不存在，请检查模型服务设置",
                self.model_label(model)
            ))
        })?;
        if !channel.enabled {
            return Err(AppError::Llm(format!(
                "渠道 \"{}\" 已禁用，无法使用其模型 \"{}\"",
                channel.name,
                self.model_label(model)
            )));
        }
        if channel.base_url.trim().is_empty() {
            return Err(AppError::Llm(format!(
                "渠道 \"{}\" 未配置 Base URL，请前往设置填写接口地址",
                channel.name
            )));
        }
        // 先核对本机插件的两项标记。这里只解析路由，安装、授权与修订由插件适配器
        // 在真正调用时复查，避免本机插件暂不可用触发辅助模型向主模型回退。
        let plugin = channel.plugin_id()?.is_some();
        // 取 Key 和请求头期间不能切换地址，旧快照不能拼上新地址的鉴权头。
        let _credentials_guard = (!plugin).then(keychain::write_guard);
        let api_protocol = ApiProtocol::from_config_value(&channel.api_protocol);
        // 评测等临时注册表可直接传入 Key。应用任务每次解析都取当前渠道凭据。
        let api_key = if plugin {
            String::new()
        } else if !channel.api_key.is_empty() {
            channel.api_key.clone()
        } else {
            match keychain::channel_key(&channel.id, &channel.base_url)? {
                Some(key) => key,
                None => {
                    return Err(AppError::Llm(format!(
                        "渠道 \"{}\" 尚未配置 API Key，请前往设置填写",
                        channel.name
                    )))
                }
            }
        };
        // 自定义请求头：读密钥链（account = llm_channel_headers_{id}）。
        // 读失败不阻断请求——头是可选的增强，缺了照常能聊；解析失败也只是记一条
        // warn 后按「没有自定义头」走，不能让一段坏 JSON 把整个渠道锁死。
        let extra_headers = if plugin {
            Default::default()
        } else {
            match keychain::get(&keychain::SecretSlot::LlmChannelHeaders(channel.id.clone())) {
                Ok(Some(json)) => match serde_json::from_str(&zeroize::Zeroizing::new(json)) {
                    Ok(map) => map,
                    Err(_) => {
                        log::warn!("渠道自定义请求头无法解析，按无自定义头处理");
                        Default::default()
                    }
                },
                Ok(None) => Default::default(),
                Err(e) => {
                    log::warn!(
                        "读取渠道 \"{}\" 的自定义请求头失败，按无自定义头处理: {}",
                        channel.name,
                        e
                    );
                    Default::default()
                }
            }
        };
        let config = LlmConfig {
            provider_type: api_protocol.provider_type(),
            api_key,
            model: model.model_name.clone(),
            base_url: Some(channel.base_url.trim().to_string()),
            // 网络与重试策略：全局共享（NetPolicy），所有渠道/模型统一生效
            max_retries: self.net_policy.max_retries,
            retry_delay_secs: self.net_policy.retry_delay_secs,
            retry_http_statuses: self.net_policy.retry_http_statuses.clone(),
            first_byte_timeout_secs: self.net_policy.first_byte_timeout_secs,
            retry_on_timeout: self.net_policy.retry_on_timeout,
            vision: model.vision,
            extra_body: model.extra_body.clone(),
            demote_non_leading_system: model.demote_non_leading_system,
            extra_headers,
        };
        Ok(ResolvedModel {
            config,
            channel_id: channel.id.clone(),
            credential_version: (!plugin)
                .then(|| keychain::channel_credential_version(&channel.id)),
            responses_ws: if plugin {
                ResponsesWsOptions::default()
            } else {
                channel.responses_ws
            },
            context_window: model.context_window,
            model_id: model.id.clone(),
            display_label: self.model_label(model),
            reasoning_efforts: model.reasoning_efforts.clone(),
        })
    }

    /// 删除渠道（级联删除其模型；清理指向被删模型的槽位）。
    /// 返回被删除的模型 ID 列表，供调用方清理对应 keychain 条目。
    pub fn remove_channel(&mut self, channel_id: &str) -> Vec<String> {
        self.channels.retain(|c| c.id != channel_id);
        let removed_models: Vec<String> = self
            .models
            .iter()
            .filter(|m| m.channel_id == channel_id)
            .map(|m| m.id.clone())
            .collect();
        self.models.retain(|m| m.channel_id != channel_id);
        for id in &removed_models {
            self.clear_slot_references(id);
        }
        removed_models
    }

    /// 删除单个模型（清理指向它的槽位与最近使用槽位）。返回是否删除成功。
    pub fn remove_model(&mut self, model_id: &str) -> bool {
        let before = self.models.len();
        self.models.retain(|m| m.id != model_id);
        let removed = self.models.len() != before;
        if removed {
            self.clear_slot_references(model_id);
        }
        removed
    }

    fn clear_slot_references(&mut self, model_id: &str) {
        if self.last_used_model_id == model_id {
            self.last_used_model_id.clear();
        }
        if self.slots.model_approval_model_id == model_id {
            self.slots.model_approval_model_id.clear();
        }
        if self.slots.summarizer_model_id == model_id {
            self.slots.summarizer_model_id.clear();
        }
        if self.slots.memory_model_id == model_id {
            self.slots.memory_model_id.clear();
        }
    }

    /// 自愈：按模型 ID 去重（保留**最后出现**的一条，维持其余相对顺序）。
    ///
    /// 背景：历史「保存渠道」合并逻辑会把仍在草稿中的旧模型原样保留、又整体
    /// 追加草稿，写出同 id 重复条目（UI 表现为同一模型出现两次）。重复中靠后
    /// 的条目通常是草稿中较新的编辑版本（编辑 = 保留原 id 的新对象），故保留
    /// 最后出现者，避免丢掉用户最近的编辑。无 id 条目不处理（交由 validate 拦截）。
    /// 幂等：无重复时不做任何改动。返回是否发生改动。
    pub fn dedupe_duplicate_models(&mut self) -> bool {
        // 记录每个 id 最后一次出现的位置（保持原相对顺序）
        let mut last_seen: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        for (i, m) in self.models.iter().enumerate() {
            if !m.id.is_empty() {
                last_seen.insert(m.id.as_str(), i);
            }
        }
        let mut keep: std::collections::HashSet<usize> = last_seen.values().copied().collect();
        for (i, m) in self.models.iter().enumerate() {
            if m.id.is_empty() {
                keep.insert(i); // 无 id 条目不丢弃（保持原样，validate 会拦截）
            }
        }
        let before = self.models.len();
        self.models = self
            .models
            .iter()
            .enumerate()
            .filter(|(i, _)| keep.contains(i))
            .map(|(_, m)| m.clone())
            .collect();
        self.models.len() != before
    }

    /// 自愈：归一化每个模型的思考强度档位（trim + 丢空 + 按 trim 后值去重，保留首次顺序）。
    ///
    /// 语义与前端 `textToEfforts` 完全一致。背景：旧数据/脏数据可能携带首尾空格
    /// 的档位（如 `" high "`）。validate 判空/判重用 trimmed 值、但**不写回**，
    /// 导致带空格档位能通过校验并持久化；而任务启动注入（`apply_reasoning_effort`）
    /// 用**原始值全等比较**，前端按 trim 后值展示并提交的档位因此永远匹配不上 →
    /// 档位被静默忽略。此处把声明数组归一为干净值，使「展示、持久化、注入比较」
    /// 三处语义一致。幂等：无改动时返回 false。
    pub fn normalize_reasoning_efforts(&mut self) -> bool {
        let mut any_changed = false;
        for model in &mut self.models {
            let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
            let mut normalized: Vec<String> = Vec::with_capacity(model.reasoning_efforts.len());
            let mut model_changed = false;
            for e in &model.reasoning_efforts {
                let trimmed = e.trim();
                if trimmed.is_empty() {
                    model_changed = true; // 空项/纯空白项：丢弃（脏数据自愈）
                    continue;
                }
                if !seen.insert(trimmed) {
                    model_changed = true; // trim 后重复（如 "low" 与 " low "）
                    continue;
                }
                if trimmed != e.as_str() {
                    model_changed = true; // 有首尾空格，归一
                }
                normalized.push(trimmed.to_string());
            }
            if model_changed {
                model.reasoning_efforts = normalized;
                any_changed = true;
            }
        }
        any_changed
    }

    /// 自愈：子agent 候选清单去空、trim 描述并按模型 id 去重（保留首次出现）。
    ///
    /// 语义：每条候选是「一个模型 + 一句选型提示」，同一模型出现两条没有意义
    /// （派发侧 [`crate::agent::tools::subagent::resolve_subagent_candidates`]
    /// 第一遍同样按 model_id 只保留第一条）；空 model_id 是 UI 半成品行或脏
    /// 数据。悬挂引用（模型已删）不在此处删——消费侧会过滤，与槽位「解析时
    /// 回落」同口径。幂等：无改动时返回 false。
    pub fn normalize_subagent_models(&mut self) -> bool {
        let mut changed = false;
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut normalized: Vec<SubagentModelChoice> =
            Vec::with_capacity(self.subagent_models.len());
        for choice in &self.subagent_models {
            if choice.model_id.trim().is_empty() {
                changed = true; // 空 id：丢弃
                continue;
            }
            let model_id = choice.model_id.trim();
            if !seen.insert(model_id) {
                changed = true; // 同模型重复条目：只保留第一条
                continue;
            }
            let description = choice.description.trim().to_string();
            if model_id != choice.model_id || description != choice.description {
                changed = true;
            }
            normalized.push(SubagentModelChoice {
                model_id: model_id.to_string(),
                description,
            });
        }
        if changed {
            self.subagent_models = normalized;
        }
        changed
    }

    /// 保存前校验：渠道/模型字段合法、Base URL 必填且为 http(s)、引用完整、
    /// 槽位指向存在模型、全局网络策略参数合法、模型 ID 全局唯一。
    /// `config_save_settings` 在落盘前调用。
    pub fn validate(&self) -> Result<(), AppError> {
        let mut channel_ids = std::collections::HashSet::new();
        for channel in &self.channels {
            if channel.id.trim().is_empty() {
                return Err(AppError::Config("渠道 ID 不能为空".into()));
            }
            if !channel_ids.insert(channel.id.as_str()) {
                self.model_channel(&channel.id)?;
            }
            if channel.name.trim().is_empty() {
                return Err(AppError::Config("渠道名称不能为空".into()));
            }
            channel.plugin_id()?;
            let url = channel.base_url.trim();
            if url.is_empty() {
                return Err(AppError::Config(format!(
                    "渠道 \"{}\" 的 Base URL 不能为空，请填写 OpenAI 兼容端点",
                    channel.name
                )));
            }
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return Err(AppError::Config(format!(
                    "渠道 \"{}\" 的 Base URL 须以 http:// 或 https:// 开头",
                    channel.name
                )));
            }
        }

        // 全局网络与重试策略校验
        if let Err(err) = validate_retry_conditions(&self.net_policy.retry_http_statuses) {
            return Err(AppError::Config(format!(
                "网络策略重试条件格式错误: {}",
                err
            )));
        }
        if self.net_policy.max_retries > 10 {
            return Err(AppError::Config(
                "网络策略最大重试次数须为 0-10 的整数".into(),
            ));
        }
        if !self.net_policy.retry_delay_secs.is_finite()
            || self.net_policy.retry_delay_secs < 1.0
            || self.net_policy.retry_delay_secs > 60.0
        {
            return Err(AppError::Config(
                "网络策略重试间隔须为 1-60 的有限数字".into(),
            ));
        }
        if self.net_policy.first_byte_timeout_secs < 20
            || self.net_policy.first_byte_timeout_secs > 250
        {
            return Err(AppError::Config(
                "网络策略首字超时须为 20-250 的整数".into(),
            ));
        }

        let mut seen_model_ids: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for model in &self.models {
            if model.id.trim().is_empty() {
                return Err(AppError::Config("模型 ID 不能为空".into()));
            }
            // 模型 ID 全局唯一：重复 id 会令 UI 出现同一模型两次，且解析歧义
            if !seen_model_ids.insert(model.id.as_str()) {
                return Err(AppError::Config(format!(
                    "模型 \"{}\" 存在重复记录（ID: {}），请删除重复项后重试",
                    model.model_name, model.id
                )));
            }
            if model.model_name.trim().is_empty() {
                return Err(AppError::Config(
                    "模型名称不能为空（每个模型须填写 API 模型名）".into(),
                ));
            }
            if !channel_ids.contains(model.channel_id.as_str()) {
                return Err(AppError::Config(format!(
                    "模型 \"{}\" 所属渠道不存在，请先创建渠道或修正归属",
                    model.model_name
                )));
            }
            // 思考强度档位：允许为空（未启用），非空时每项须非空且去重
            let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for e in &model.reasoning_efforts {
                let trimmed = e.trim();
                if trimmed.is_empty() {
                    return Err(AppError::Config(format!(
                        "模型 \"{}\" 的思考强度档位含空项，请移除空行",
                        model.model_name
                    )));
                }
                if !seen.insert(trimmed) {
                    return Err(AppError::Config(format!(
                        "模型 \"{}\" 的思考强度档位重复：\"{}\"",
                        model.model_name, trimmed
                    )));
                }
            }
        }

        // 最近使用主模型：允许为空（回落第一个模型），非空时校验引用存在
        if !self.last_used_model_id.is_empty()
            && self.find_model(&self.last_used_model_id).is_none()
        {
            return Err(AppError::Config(
                "最近使用模型指向不存在的模型，请重新选择".into(),
            ));
        }

        for (label, slot_id) in [
            ("命令审核模型", &self.slots.model_approval_model_id),
            ("上下文压缩模型", &self.slots.summarizer_model_id),
            ("记忆模型", &self.slots.memory_model_id),
        ] {
            if !slot_id.is_empty() && self.find_model(slot_id).is_none() {
                return Err(AppError::Config(format!(
                    "{}槽位指向不存在的模型，请重新选择",
                    label
                )));
            }
        }
        Ok(())
    }
}

/// 本机启动时单独标出需要承接旧密钥的新渠道。这里不访问密钥链，调用方必须
/// 先成功保存设置。默认值也会生成渠道，但不能用它认领旧槽位的密钥。
pub(crate) fn migrate_startup_settings(
    settings: &mut AppSettings,
    explicit_legacy_llm: bool,
) -> (bool, Option<String>) {
    let from_legacy = explicit_legacy_llm
        && settings.llm_config.is_some()
        && settings.llm_registry.channels.is_empty();
    let changed = migrate_legacy_settings(settings);
    let target = settings
        .llm_registry
        .channels
        .first()
        .filter(|c| from_legacy && c.api_key.is_empty() && !c.is_plugin())
        .filter(|c| {
            url::Url::parse(&c.base_url)
                .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
        })
        .map(|c| c.id.clone());
    (changed, target)
}

/// 旧版单配置 → 多渠道多模型 迁移。
///
/// 幂等；返回是否发生了任何改动。调用方在改动为 true 时应持久化。
/// 覆盖两个旧字段：
/// 1. `AppSettings.llm_config`（旧单配置）→ 渠道 + 模型 + 槽位；
/// 2. `AgentModeSettings.model_approval_model`（旧审核模型名字符串）→ 审核槽位。
///
/// 只转换传入的数据，不读写密钥链。保存草稿和同步配置也会调用此函数。
pub fn migrate_legacy_settings(settings: &mut AppSettings) -> bool {
    let mut changed = false;

    // 1. 旧 llmConfig → 注册表（仅当尚无任何渠道，避免覆盖已有配置）
    if let Some(mut legacy) = settings.llm_config.take() {
        // 请求头只接受独立提交，旧单配置从未将它们带到新渠道。
        for value in legacy.extra_headers.values_mut() {
            zeroize::Zeroize::zeroize(value);
        }
        // 旧单配置没有插件语义。不能向这样的地址迁移旧密钥，或把它改写成默认 HTTP 渠道。
        if legacy.provider_type == ProviderType::Plugin
            || legacy.base_url.as_deref().is_some_and(is_plugin_url)
        {
            drop(zeroize::Zeroizing::new(legacy.api_key));
            log::warn!("旧版 llmConfig 不能绑定本机插件，请在模型服务中重新添加渠道");
        } else if settings.llm_registry.channels.is_empty() {
            let channel_id = uuid::Uuid::new_v4().to_string();
            let model_id = uuid::Uuid::new_v4().to_string();
            // 旧配置可能没有 base_url（空 = 当时默认 OpenAI 官方端点）；
            // 新约束 Base URL 必填，迁移时补上等价默认值，保持旧数据可用。
            let base_url = legacy
                .base_url
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
            // 旧重试策略搬入全局共享策略（本分支渠道必为空，直接采用旧值）
            let net = &mut settings.llm_registry.net_policy;
            net.max_retries = legacy.max_retries;
            net.retry_delay_secs = legacy.retry_delay_secs;
            net.retry_http_statuses = legacy.retry_http_statuses.clone();
            net.first_byte_timeout_secs = legacy.first_byte_timeout_secs;
            net.retry_on_timeout = legacy.retry_on_timeout;
            let channel = ChannelConfig {
                id: channel_id.clone(),
                name: "默认渠道".into(),
                base_url,
                api_key: legacy.api_key,
                enabled: true,
                api_protocol: String::new(),
                responses_ws: Default::default(),
            };
            let model = ModelEntry {
                id: model_id.clone(),
                channel_id: channel_id.clone(),
                model_name: legacy.model.clone(),
                display_name: String::new(),
                // legacy.temperature 不再迁移：采样温度默认不发（见
                // `provider::LlmConfig` 的说明），旧值直接作废。
                vision: legacy.vision,
                context_window: 0,
                extra_body: legacy.extra_body.clone(),
                reasoning_efforts: Vec::new(),
                demote_non_leading_system: false,
            };
            settings.llm_registry.last_used_model_id = model_id.clone();
            settings.llm_registry.channels.push(channel);
            settings.llm_registry.models.push(model);
            log::info!("旧版 LLM 单配置已迁移为「默认渠道 + {}」", legacy.model);
        } else {
            drop(zeroize::Zeroizing::new(legacy.api_key));
            log::warn!("检测到旧版 llmConfig 但已存在渠道配置，忽略旧配置（保持现有渠道）");
        }
        changed = true;
    }

    // 2. 旧审核模型名字符串 → 审核槽位（按模型名匹配，匹配不到回落主模型）
    if !settings.agent_mode_settings.model_approval_model.is_empty() {
        let name = settings.agent_mode_settings.model_approval_model.clone();
        settings.agent_mode_settings.model_approval_model.clear();
        changed = true;
        if settings
            .llm_registry
            .slots
            .model_approval_model_id
            .is_empty()
        {
            match settings
                .llm_registry
                .models
                .iter()
                .find(|m| m.model_name == name)
            {
                Some(m) => {
                    settings.llm_registry.slots.model_approval_model_id = m.id.clone();
                    log::info!("旧命令审核模型 \"{}\" 已迁移为审核槽位", name);
                }
                None => log::warn!(
                    "旧命令审核模型 \"{}\" 未匹配到任何已配置模型，已回落主模型",
                    name
                ),
            }
        }
    }

    // 3. 旧「默认模型」槽位 → 全局最近使用（last_used_model_id）。
    //    旧版 `slots.default_model_id` 曾持久化在主对话槽位上；新版把主对话
    //    模型收敛为全局「最近一次选择」。字段已标记 skip_serializing，这里
    //    把它搬到 last_used_model_id（last_used 为空时），并清空遗留字段，
    //    使后续 save 不再写回该键。
    if !settings.llm_registry.slots.default_model_id.is_empty() {
        let old_default = settings.llm_registry.slots.default_model_id.clone();
        settings.llm_registry.slots.default_model_id.clear();
        changed = true;
        if settings.llm_registry.last_used_model_id.is_empty() {
            if settings.llm_registry.find_model(&old_default).is_some() {
                settings.llm_registry.last_used_model_id = old_default;
                log::info!("旧默认模型槽位已迁移为全局最近使用模型");
            } else {
                log::warn!(
                    "旧默认模型槽位指向不存在的模型 ({}), 已清空并回落第一个模型",
                    old_default
                );
            }
        }
    }

    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_registry() -> LlmRegistry {
        let mut r = LlmRegistry::default();
        r.channels.push(ChannelConfig {
            id: "ch-1".into(),
            name: "DeepSeek".into(),
            base_url: "https://api.deepseek.com/v1".into(),
            api_key: "sk-test".into(),
            enabled: true,
            ..Default::default()
        });
        r.models.push(ModelEntry {
            id: "m-1".into(),
            channel_id: "ch-1".into(),
            model_name: "deepseek-chat".into(),
            display_name: "DeepSeek Chat".into(),
            vision: false,
            context_window: 0,
            extra_body: None,
            ..Default::default()
        });
        r.models.push(ModelEntry {
            id: "m-2".into(),
            channel_id: "ch-1".into(),
            model_name: "deepseek-reasoner".into(),
            display_name: "".into(),
            vision: false,
            context_window: 64000,
            extra_body: None,
            ..Default::default()
        });
        r.last_used_model_id = "m-1".into();
        r
    }

    #[test]
    fn resolve_default_uses_last_used() {
        let r = sample_registry();
        let resolved = r.resolve_default().unwrap();
        assert_eq!(resolved.config.model, "deepseek-chat");
        assert_eq!(resolved.config.api_key, "sk-test");
        assert_eq!(
            resolved.config.base_url.as_deref(),
            Some("https://api.deepseek.com/v1")
        );
        assert_eq!(resolved.display_label, "DeepSeek Chat");
    }

    #[test]
    fn resolve_model_by_id() {
        let r = sample_registry();
        let resolved = r.resolve_model("m-2").unwrap();
        assert_eq!(resolved.config.model, "deepseek-reasoner");
        assert_eq!(resolved.context_window, 64000);
        assert_eq!(resolved.display_label, "deepseek-reasoner"); // 无展示名回落模型名
    }

    #[test]
    fn resolve_override_matches_id_or_name() {
        let r = sample_registry();
        let by_id = r.resolve_override("m-2").unwrap();
        let by_name = r.resolve_override("deepseek-reasoner").unwrap();
        assert_eq!(by_id.config.model, "deepseek-reasoner");
        assert_eq!(by_name.config.model, "deepseek-reasoner");
        // 未匹配回落主模型
        let fallback = r.resolve_override("no-such-model").unwrap();
        assert_eq!(fallback.config.model, "deepseek-chat");
    }

    #[test]
    fn resolve_slot_set_model_when_present() {
        let r = sample_registry();
        // 槽位为空/失效按契约由调用方决定是否回主模型；此处显式槽位解析可用
        let set = r.resolve_slot("m-2").unwrap();
        assert_eq!(set.config.model, "deepseek-reasoner");
    }

    #[test]
    fn default_model_falls_back_to_first_when_last_used_empty() {
        let mut r = sample_registry();
        r.last_used_model_id = "".into();
        let resolved = r.resolve_default().unwrap();
        assert_eq!(resolved.config.model, "deepseek-chat");
    }

    #[test]
    fn default_model_falls_back_to_first_when_last_used_dangling() {
        let mut r = sample_registry();
        r.last_used_model_id = "ghost-id".into();
        let resolved = r.resolve_default().unwrap();
        assert_eq!(resolved.config.model, "deepseek-chat");
    }

    #[test]
    fn resolve_default_errors_when_no_models() {
        let r = LlmRegistry::default();
        assert!(r.resolve_default().is_err());
    }

    #[test]
    fn disabled_channel_errors() {
        let mut r = sample_registry();
        r.channels[0].enabled = false;
        assert!(r.resolve_default().is_err());
    }

    #[test]
    fn empty_base_url_errors() {
        let mut r = sample_registry();
        r.channels[0].base_url = "  ".into();
        assert!(r.resolve_default().is_err());
        assert!(r.validate().is_err());
    }

    #[test]
    fn net_policy_is_global_across_channels() {
        let mut r = sample_registry();
        r.net_policy.max_retries = 3;
        r.net_policy.retry_delay_secs = 2.0;
        r.net_policy.retry_http_statuses = "429, 500-599".into();
        r.net_policy.first_byte_timeout_secs = 120;
        r.net_policy.retry_on_timeout = false;
        let resolved = r.resolve_default().unwrap();
        assert_eq!(resolved.config.max_retries, 3);
        assert_eq!(resolved.config.retry_delay_secs, 2.0);
        assert_eq!(resolved.config.retry_http_statuses, "429, 500-599");
        assert_eq!(resolved.config.first_byte_timeout_secs, 120);
        assert!(!resolved.config.retry_on_timeout);
    }

    #[test]
    fn validate_rejects_empty_net_policy_values() {
        let mut r = sample_registry();
        r.net_policy.retry_http_statuses = "abc".into();
        assert!(r.validate().is_err());
        r.net_policy.retry_http_statuses = "429".into();
        r.net_policy.max_retries = 99;
        assert!(r.validate().is_err());
        r.net_policy.max_retries = 1;
        r.net_policy.first_byte_timeout_secs = 10;
        assert!(r.validate().is_err());
    }

    #[test]
    fn remove_channel_cascades_models_and_clears_slots() {
        let mut r = sample_registry();
        r.slots.model_approval_model_id = "m-2".into();
        r.slots.summarizer_model_id = "m-1".into();
        let removed = r.remove_channel("ch-1");
        assert_eq!(removed.len(), 2);
        assert!(r.channels.is_empty());
        assert!(r.models.is_empty());
        assert!(r.last_used_model_id.is_empty());
        assert!(r.slots.model_approval_model_id.is_empty());
        assert!(r.slots.summarizer_model_id.is_empty());
    }

    #[test]
    fn remove_model_clears_last_used_and_slots() {
        let mut r = sample_registry();
        r.slots.model_approval_model_id = "m-1".into();
        assert!(r.remove_model("m-1"));
        assert!(r.last_used_model_id.is_empty());
        assert!(r.slots.model_approval_model_id.is_empty());
        assert!(!r.remove_model("m-1"));
    }

    #[test]
    fn validate_rejects_dangling_last_used() {
        let mut r = sample_registry();
        r.last_used_model_id = "ghost".into();
        assert!(r.validate().is_err());
    }

    #[test]
    fn validate_rejects_bad_channel_url() {
        let mut r = sample_registry();
        r.channels[0].base_url = "ftp://x".into();
        assert!(r.validate().is_err());
    }

    #[test]
    fn validate_rejects_dangling_model_channel() {
        let mut r = sample_registry();
        r.models[0].channel_id = "ghost".into();
        assert!(r.validate().is_err());
    }

    #[test]
    fn validate_rejects_dangling_slot() {
        let mut r = sample_registry();
        r.slots.summarizer_model_id = "ghost".into();
        assert!(r.validate().is_err());
    }

    #[test]
    fn validate_ok_on_sample() {
        let r = sample_registry();
        assert!(r.validate().is_ok());
    }

    #[test]
    fn startup_only_marks_new_local_ordinary_channels_without_an_inline_key() {
        let mut settings = AppSettings::default();
        let (changed, target) = migrate_startup_settings(&mut settings, false);
        assert!(changed && target.is_none());
        assert_eq!(settings.llm_registry.channels.len(), 1);
        assert_eq!(migrate_startup_settings(&mut settings, true), (false, None));

        let mut settings = AppSettings::default();
        let (changed, target) = migrate_startup_settings(&mut settings, true);
        assert!(changed);
        assert_eq!(target.as_ref(), Some(&settings.llm_registry.channels[0].id));
        assert!(settings.llm_registry.channels[0].api_key.is_empty());
        assert_eq!(migrate_startup_settings(&mut settings, true), (false, None));
        settings.llm_config = Some(LlmConfig::default());
        assert_eq!(migrate_startup_settings(&mut settings, true), (true, None));

        for url in [
            "not a url",
            "ftp://example.invalid",
            "https://marcel-plugin.invalid/test",
        ] {
            let mut settings = AppSettings::default();
            settings.llm_config.as_mut().unwrap().base_url = Some(url.to_owned());
            assert_eq!(migrate_startup_settings(&mut settings, true), (true, None));
        }
        let mut settings = AppSettings::default();
        settings.llm_config.as_mut().unwrap().api_key = "explicit-only".into();
        assert_eq!(migrate_startup_settings(&mut settings, true), (true, None));
        assert_eq!(settings.llm_registry.channels[0].api_key, "explicit-only");
        assert!(!serde_json::to_string(&settings)
            .unwrap()
            .contains("explicit-only"));
    }

    #[test]
    fn migration_converts_legacy_config() {
        let mut settings = AppSettings::default();
        let legacy = settings.llm_config.as_mut().unwrap();
        legacy.model = "gpt-4o".into();
        legacy.base_url = Some("https://api.openai.com/v1".into());
        legacy.api_key = "sk-legacy".into();
        legacy.vision = true;
        legacy.max_retries = 3;
        legacy.retry_delay_secs = 2.0;
        legacy.retry_http_statuses = "429".into();
        legacy.first_byte_timeout_secs = 120;
        legacy.retry_on_timeout = false;

        let changed = migrate_legacy_settings(&mut settings);
        assert!(changed);
        assert!(settings.llm_config.is_none());
        assert_eq!(settings.llm_registry.channels.len(), 1);
        assert_eq!(settings.llm_registry.models.len(), 1);
        assert_eq!(settings.llm_registry.models[0].model_name, "gpt-4o");
        assert!(settings.llm_registry.models[0].vision);
        assert_eq!(settings.llm_registry.channels[0].api_key, "sk-legacy");
        assert_eq!(
            settings.llm_registry.last_used_model_id,
            settings.llm_registry.models[0].id
        );
        // 旧重试策略搬入全局共享策略
        assert_eq!(settings.llm_registry.net_policy.max_retries, 3);
        assert_eq!(settings.llm_registry.net_policy.retry_delay_secs, 2.0);
        assert_eq!(settings.llm_registry.net_policy.retry_http_statuses, "429");
        assert_eq!(
            settings.llm_registry.net_policy.first_byte_timeout_secs,
            120
        );
        assert!(!settings.llm_registry.net_policy.retry_on_timeout);

        // 幂等：再跑一次不再变化
        let before = settings.clone();
        let changed_again = migrate_legacy_settings(&mut settings);
        assert!(!changed_again);
        assert_eq!(settings, before);
    }

    #[test]
    fn migration_fills_openai_endpoint_for_empty_base_url() {
        let mut settings = AppSettings::default();
        let legacy = settings.llm_config.as_mut().unwrap();
        legacy.model = "gpt-4o".into();
        legacy.base_url = None;
        legacy.api_key = "sk".into();

        migrate_legacy_settings(&mut settings);
        assert_eq!(
            settings.llm_registry.channels[0].base_url,
            "https://api.openai.com/v1"
        );
        // 迁移后 validate 通过（Base URL 必填约束被满足）
        assert!(settings.llm_registry.validate().is_ok());
    }

    #[test]
    fn migration_matches_approval_model_by_name() {
        let mut settings = AppSettings::default();
        let legacy = settings.llm_config.as_mut().unwrap();
        legacy.model = "main-model".into();
        legacy.api_key = "sk".into();
        settings.agent_mode_settings.model_approval_model = "main-model".into();

        let changed = migrate_legacy_settings(&mut settings);
        assert!(changed);
        assert_eq!(
            settings.llm_registry.slots.model_approval_model_id,
            settings.llm_registry.models[0].id
        );
        assert!(settings.agent_mode_settings.model_approval_model.is_empty());
    }

    #[test]
    fn legacy_configuration_never_migrates_a_plugin_marker_to_http() {
        for (provider_type, url) in [
            (ProviderType::Plugin, "https://service.example/v1"),
            (ProviderType::OpenAI, "https://marcel-plugin.invalid/local"),
        ] {
            let mut settings = AppSettings::default();
            let legacy = settings.llm_config.as_mut().unwrap();
            legacy.provider_type = provider_type;
            legacy.base_url = Some(url.to_owned());
            legacy.api_key = "test-only".into();
            assert!(migrate_legacy_settings(&mut settings));
            assert!(settings.llm_config.is_none());
            assert!(settings.llm_registry.channels.is_empty());
            assert!(settings.llm_registry.models.is_empty());
        }
    }

    #[test]
    fn migration_keeps_existing_registry_untouched() {
        let mut settings = AppSettings::default();
        settings.llm_registry = sample_registry();
        let mut legacy = LlmConfig::default();
        legacy.model = "intruder".into();
        settings.llm_config = Some(legacy);

        migrate_legacy_settings(&mut settings);
        // 已有渠道时旧配置被丢弃，注册表保持原样
        assert_eq!(settings.llm_registry.models.len(), 2);
        assert_eq!(settings.llm_registry.models[0].model_name, "deepseek-chat");
        assert!(settings.llm_config.is_none());
    }

    #[test]
    fn migration_moves_old_default_slot_to_last_used() {
        // 旧版 settings.json 的 slots.defaultModelId 会被反序列化进遗留字段，
        // 迁移后应搬到 last_used_model_id 并清空遗留字段（不再写回）。
        let mut settings = AppSettings::default();
        settings.llm_config = None; // 排除旧单配置迁移干扰，专注测旧默认槽位搬家
        let model_id = uuid::Uuid::new_v4().to_string();
        let channel_id = uuid::Uuid::new_v4().to_string();
        settings.llm_registry.channels.push(ChannelConfig {
            id: channel_id.clone(),
            name: "DeepSeek".into(),
            base_url: "https://api.deepseek.com/v1".into(),
            api_key: "sk".into(),
            enabled: true,
            ..Default::default()
        });
        settings.llm_registry.models.push(ModelEntry {
            id: model_id.clone(),
            channel_id,
            model_name: "deepseek-chat".into(),
            display_name: "".into(),
            vision: false,
            context_window: 0,
            extra_body: None,
            reasoning_efforts: Vec::new(),
            demote_non_leading_system: false,
        });
        settings.llm_registry.slots.default_model_id = model_id.clone();

        let changed = migrate_legacy_settings(&mut settings);
        assert!(changed);
        assert_eq!(settings.llm_registry.last_used_model_id, model_id);
        assert!(settings.llm_registry.slots.default_model_id.is_empty());
        // 序列化不再携带旧默认槽位键（skip_serializing）
        let json = serde_json::to_string(&settings.llm_registry).unwrap();
        assert!(
            !json.contains("defaultModelId"),
            "defaultModelId 不应再被序列化: {json}"
        );
        assert!(json.contains("lastUsedModelId"));
        // 幂等
        let changed_again = migrate_legacy_settings(&mut settings);
        assert!(!changed_again);
    }

    #[test]
    fn migration_drops_dangling_old_default_slot() {
        // 无旧单配置（llm_config 已 None），只有悬挂的旧默认槽位 → 只清空不搬
        let mut settings = AppSettings::default();
        settings.llm_config = None;
        settings.llm_registry.slots.default_model_id = "ghost".into();
        let changed = migrate_legacy_settings(&mut settings);
        assert!(changed);
        assert!(settings.llm_registry.last_used_model_id.is_empty());
        assert!(settings.llm_registry.slots.default_model_id.is_empty());
    }

    #[test]
    fn reasoning_efforts_defaults_empty_and_serializes() {
        let mut r = sample_registry();
        // 默认空 = 未启用
        assert!(r.models[0].reasoning_efforts.is_empty());
        // 序列化应携带字段（空数组），反序列化旧 JSON（缺字段）回落空
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.contains("reasoningEfforts"));
        let parsed: LlmRegistry = serde_json::from_str(
            r#"{"channels":[],"models":[{"id":"x","channelId":"c","modelName":"m"}],"slots":{},"netPolicy":{}}"#,
        )
        .unwrap();
        assert!(parsed.models[0].reasoning_efforts.is_empty());
    }

    /// 「非首位系统消息转为普通消息」默认关：旧设置 JSON（缺字段）反序列化为
    /// false，序列化时字段名稳定（camelCase），开启值能完整往返。
    #[test]
    fn demote_non_leading_system_defaults_off_and_round_trips() {
        let mut r = sample_registry();
        assert!(!r.models[0].demote_non_leading_system);
        let parsed: LlmRegistry = serde_json::from_str(
            r#"{"channels":[],"models":[{"id":"x","channelId":"c","modelName":"m"}],"slots":{},"netPolicy":{}}"#,
        )
        .unwrap();
        assert!(!parsed.models[0].demote_non_leading_system);
        r.models[0].demote_non_leading_system = true;
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.contains("demoteNonLeadingSystem\":true"));
        let parsed: LlmRegistry = serde_json::from_str(&json).unwrap();
        assert!(parsed.models[0].demote_non_leading_system);
    }

    /// 渠道的接口协议：缺省（老配置没有这个键）= Chat Completions；写 `responses`
    /// 就走 Responses 适配器；**不认识的取值照常解析、当默认处理**——渠道配置跨设备
    /// 同步，别的设备写了新取值不能让这台设备的设置解析失败。
    #[test]
    fn channel_api_protocol_defaults_and_picks_the_adapter() {
        let mut r = sample_registry();
        assert_eq!(r.channels[0].api_protocol, "");
        // 老版本写的 JSON：没有 apiProtocol 键
        let parsed: LlmRegistry = serde_json::from_str(
            r#"{"channels":[{"id":"c","name":"n","baseUrl":"https://x/v1"}],"models":[],"slots":{},"netPolicy":{}}"#,
        )
        .unwrap();
        assert_eq!(parsed.channels[0].api_protocol, "");
        assert_eq!(
            parsed.channels[0].responses_ws,
            ResponsesWsOptions::default()
        );

        // 缺省 → Chat Completions
        assert_eq!(
            r.resolve_default().unwrap().config.provider_type,
            ProviderType::OpenAI
        );
        // Responses：落盘写 apiProtocol: "responses"，读回来仍选 Responses 适配器
        r.channels[0].api_protocol = "responses".into();
        r.channels[0].responses_ws = ResponsesWsOptions {
            lite_tools: true,
            prewarm: true,
        };
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.contains("\"apiProtocol\":\"responses\""), "{json}");
        assert_eq!(
            r.resolve_default().unwrap().config.provider_type,
            ProviderType::OpenAiResponses
        );
        let parsed: LlmRegistry = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.channels[0].api_protocol, "responses");
        assert_eq!(parsed.channels[0].responses_ws, r.channels[0].responses_ws);
        let resolved = r.resolve_default().unwrap();
        assert_eq!(resolved.responses_ws, r.channels[0].responses_ws);
        assert_eq!(resolved.channel_id, r.channels[0].id);
        // 显式写默认值
        r.channels[0].api_protocol = "chat-completions".into();
        assert_eq!(
            r.resolve_default().unwrap().config.provider_type,
            ProviderType::OpenAI
        );
        // 未来版本写来的新取值：不炸，当默认
        let future = r#"{"channels":[{"id":"c","name":"n","baseUrl":"https://x/v1","apiProtocol":"anthropic-messages"}],"models":[],"slots":{},"netPolicy":{}}"#;
        let parsed: LlmRegistry = serde_json::from_str(future).unwrap();
        assert_eq!(
            ApiProtocol::from_config_value(&parsed.channels[0].api_protocol),
            ApiProtocol::ChatCompletions
        );
    }

    #[test]
    fn plugin_routes_survive_sync_without_a_local_install_or_channel_credentials() {
        let mut r = sample_registry();
        let url = "https://marcel-plugin.invalid/example..adapter_go-2";
        r.channels[0].api_key.clear();
        r.channels[0].base_url = url.into();
        r.channels[0].api_protocol = "plugin".into();
        r.channels[0].responses_ws.prewarm = true;
        r.net_policy.max_retries = 3;
        let raw = serde_json::to_string(&r).unwrap();
        assert!(raw.contains(r#""apiProtocol":"plugin""#));
        assert!(!raw.contains("apiKey"));
        let saved: LlmRegistry = serde_json::from_str(&raw).unwrap();
        saved.validate().unwrap();
        assert_eq!(
            saved.channels[0].plugin_id().unwrap(),
            Some("example..adapter_go-2")
        );
        for resolved in [
            saved.resolve_default().unwrap(),
            saved.resolve_slot("m-2").unwrap(),
            saved.resolve_override("deepseek-chat").unwrap(),
            saved.resolve_model("m-1").unwrap(),
        ] {
            assert_eq!(resolved.config.provider_type, ProviderType::Plugin);
            assert_eq!(resolved.config.base_url.as_deref(), Some(url));
            assert_eq!(resolved.config.max_retries, 3);
            assert!(resolved.config.api_key.is_empty());
            assert!(resolved.config.extra_headers.is_empty());
            assert_eq!(resolved.responses_ws, ResponsesWsOptions::default());
        }
    }

    #[test]
    fn plugin_route_requires_a_canonical_address_and_the_matching_protocol() {
        for (protocol, url) in [
            ("plugin", "https://service.example/v1"),
            ("plugin", "http://marcel-plugin.invalid/example"),
            ("plugin", "https://marcel-plugin.invalid/"),
            ("plugin", "https://marcel-plugin.invalid/A"),
            ("plugin", "https://marcel-plugin.invalid/example?other"),
            ("plugin", "https://marcel-plugin.invalid/x/../example"),
            ("plugin", "https://marcel-plugin.invalid/%65xample"),
            ("plugin", "https://marcel-plugin.invalid/example/"),
            ("plugin", "https://marcel-plugin.invalid/example/providers/"),
            (
                "plugin",
                "https://marcel-plugin.invalid/example/providers/first",
            ),
            (
                "plugin",
                "https://marcel-plugin.invalid/marcel-model-v26-7-example",
            ),
            (
                "plugin",
                "https://marcel-plugin.invalid/marcel-model-v26-07-example-first",
            ),
            (
                "plugin",
                "https://marcel-plugin.invalid/marcel-model-v26-6-example-first",
            ),
            (
                "plugin",
                "https://marcel-plugin.invalid/marcel-model-v26-0--first",
            ),
            (
                "plugin",
                "https://marcel-plugin.invalid/marcel-model-v26-9999999999999999999999-x-first",
            ),
            (
                "plugin",
                "https://marcel-plugin.invalid/marcel-model-v26-1-x-marcel-model-v26-1-a-b",
            ),
            (
                "plugin",
                "https://marcel-plugin.invalid/example/providers/Name",
            ),
            (
                "plugin",
                "https://marcel-plugin.invalid/example/providers/nested/providers/also",
            ),
            (
                "plugin",
                "https://marcel-plugin.invalid/example/providers/x/../y",
            ),
            (
                "plugin",
                "https://marcel-plugin.invalid/example/providers/%65xample",
            ),
            ("plugin", "https://user@marcel-plugin.invalid/example"),
            ("plugin", "https://marcel-plugin.invalid:443/example"),
            ("plugin", "https://marcel-plugin.invalid/example "),
            ("", "https://marcel-plugin.invalid/example"),
            ("responses", "https://MARCEL-plugin.invalid.:443/example"),
            ("future", "https://%6darcel-plugin.invalid/example"),
        ] {
            let mut r = sample_registry();
            let channel = &mut r.channels[0];
            channel.api_key.clear();
            channel.api_protocol = protocol.into();
            channel.base_url = url.into();
            assert!(channel.is_plugin(), "{protocol} {url}");
            assert!(r.validate().is_err(), "{protocol} {url}");
            assert!(matches!(r.resolve_default(), Err(AppError::Config(_))));
        }
        let mut r = sample_registry();
        r.channels[0].api_protocol = "plugin".into();
        r.channels[0].base_url = "https://marcel-plugin.invalid/example".into();
        // 即使保留了内存里的普通渠道 Key，也不允许带着它切换到插件。
        assert!(r.validate().is_err());
        assert!(matches!(r.resolve_default(), Err(AppError::Config(_))));
        assert!(!is_plugin_url(
            "https://service.example/marcel-plugin.invalid"
        ));
    }

    #[test]
    fn plugin_channel_id_collisions_cannot_be_resolved_by_order() {
        let mut r = sample_registry();
        let mut duplicate = r.channels[0].clone();
        duplicate.name = "Another".into();
        r.channels.push(duplicate);
        // 普通渠道之间的历史重复记录仍可保存。
        r.validate().unwrap();
        assert_eq!(r.model_channel("ch-1").unwrap().unwrap().name, "DeepSeek");
        r.channels[1].api_key.clear();
        r.channels[1].api_protocol = "plugin".into();
        r.channels[1].base_url = "https://marcel-plugin.invalid/example".into();
        for _ in 0..2 {
            assert!(r.validate().is_err());
            assert!(r.resolve_default().is_err());
            r.channels.reverse();
        }
    }

    #[test]
    fn validate_rejects_bad_reasoning_efforts() {
        // 空项
        let mut r = sample_registry();
        r.models[0].reasoning_efforts = vec!["low".into(), "".into()];
        assert!(r.validate().is_err());
        // 重复
        let mut r = sample_registry();
        r.models[0].reasoning_efforts = vec!["low".into(), "low".into()];
        assert!(r.validate().is_err());
        // 合法列表通过
        let mut r = sample_registry();
        r.models[0].reasoning_efforts = vec!["low".into(), "high".into(), "max".into()];
        assert!(r.validate().is_ok());
    }

    #[test]
    fn normalize_reasoning_efforts_trims_drops_dups_and_is_idempotent() {
        // 脏数据：首尾空格 + trim 后重复 + 空项/纯空白项 → 归一为干净保序列表
        let mut r = sample_registry();
        r.models[0].reasoning_efforts = vec![
            " high ".into(),
            "low".into(),
            "  ".into(),
            "".into(),
            "low".into(),
            "max".into(),
        ];
        assert!(r.normalize_reasoning_efforts());
        assert_eq!(
            r.models[0].reasoning_efforts,
            vec!["high".to_string(), "low".to_string(), "max".to_string()]
        );
        // 归一后 validate 通过（trim 后无空项无重复）
        assert!(r.validate().is_ok());
        // 幂等：再跑无改动
        assert!(!r.normalize_reasoning_efforts());
    }

    #[test]
    fn normalize_reasoning_efforts_untouched_returns_false() {
        // 干净列表：无改动返回 false
        let mut r = sample_registry();
        r.models[0].reasoning_efforts = vec!["low".into(), "high".into()];
        assert!(!r.normalize_reasoning_efforts());
        assert_eq!(
            r.models[0].reasoning_efforts,
            vec!["low".to_string(), "high".to_string()]
        );
    }

    /// 旧数据没有 `subagentModels` 键 → 空 vec（零迁移）：反序列化后行为与
    /// 引入子agent 候选前完全一致。
    #[test]
    fn missing_subagent_models_key_defaults_to_empty() {
        let json = serde_json::json!({
            "channels": [],
            "models": [],
            "slots": { "modelApprovalModelId": "", "summarizerModelId": "" },
            "lastUsedModelId": "",
        });
        let registry: LlmRegistry = serde_json::from_value(json).unwrap();
        assert!(registry.subagent_models.is_empty());
        // 序列化往返保持为空（不凭空造出条目）
        let round: LlmRegistry =
            serde_json::from_str(&serde_json::to_string(&registry).unwrap()).unwrap();
        assert!(round.subagent_models.is_empty());
    }

    #[test]
    fn normalize_subagent_models_drops_empty_and_dupes() {
        let mut r = LlmRegistry::default();
        r.subagent_models = vec![
            SubagentModelChoice {
                model_id: " m1 ".into(),
                description: " 小模型，适合搜索 ".into(),
            },
            SubagentModelChoice {
                model_id: "m1".into(),
                description: "同模型重复条目".into(),
            },
            SubagentModelChoice {
                model_id: String::new(),
                description: "空引用".into(),
            },
        ];
        assert!(r.normalize_subagent_models());
        assert_eq!(r.subagent_models.len(), 1, "重复与空引用被丢掉");
        assert_eq!(r.subagent_models[0].model_id, "m1");
        assert_eq!(r.subagent_models[0].description, "小模型，适合搜索");
        // 幂等：干净清单不再改动
        assert!(!r.normalize_subagent_models());
        // 悬挂引用不删（消费侧过滤，与槽位「解析时回落」同口径）
        r.subagent_models.push(SubagentModelChoice {
            model_id: "deleted-model".into(),
            description: String::new(),
        });
        assert!(!r.normalize_subagent_models());
        assert_eq!(r.subagent_models.len(), 2);
    }

    #[test]
    fn validate_rejects_duplicate_model_ids() {
        // 同 id 重复条目（历史「保存渠道」合并 bug 的产物）应被保存前校验拦下
        let mut r = sample_registry();
        let dup = r.models[0].clone(); // 同 id
        r.models.push(dup);
        assert!(r.validate().is_err());
    }

    #[test]
    fn dedupe_duplicate_models_keeps_last_occurrence() {
        // 模拟历史 bug 产物：同 id 出现两次（第二份是草稿较新的编辑版本）
        let mut r = sample_registry();
        let mut edited = r.models[0].clone();
        edited.model_name = "deepseek-chat-edited".into();
        r.models.push(edited);
        assert_eq!(r.models.len(), 3);

        let changed = r.dedupe_duplicate_models();
        assert!(changed);
        assert_eq!(r.models.len(), 2);
        // 保留最后出现者（含用户最近的编辑），其余条目维持原相对顺序
        assert_eq!(r.models[0].id, "m-2");
        assert_eq!(r.models[1].id, "m-1");
        assert_eq!(r.models[1].model_name, "deepseek-chat-edited");
    }

    #[test]
    fn dedupe_duplicate_models_is_idempotent() {
        let mut r = sample_registry();
        assert!(!r.dedupe_duplicate_models());
        // 同 id 重复 + 无 id 条目：无 id 条目不丢弃
        let mut r2 = sample_registry();
        let mut no_id = r2.models[1].clone();
        no_id.id = "".into();
        r2.models.push(r2.models[0].clone());
        r2.models.push(no_id);
        assert!(r2.dedupe_duplicate_models());
        // 去重后：m-1 保留一份、m-2 保留一份、无 id 的保留
        assert_eq!(r2.models.len(), 3);
        // 幂等：再次执行无改动
        assert!(!r2.dedupe_duplicate_models());
    }

    #[test]
    fn dedupe_duplicate_models_keeps_distinct_ids_untouched() {
        let mut r = sample_registry();
        assert!(!r.dedupe_duplicate_models());
        assert_eq!(r.models.len(), 2);
    }
}
