use super::settings::AppSettings;
use crate::error::AppError;
use crate::llm::registry::{migrate_legacy_settings, plugin_channel_id, ApiProtocol};

impl AppSettings {
    /// 旧版编辑器保存渠道名时会把未知协议写回默认值。仅在读取旧数据时修复
    /// 完整的保留地址，不能在新建、保存或执行时用地址猜协议。没有可核对的
    /// 旧绑定时，保留渠道与模型，但要用户显式启用后才允许向插件发送对话。
    pub(crate) fn repair_legacy_plugin_protocols(&mut self, previous: Option<&Self>) -> bool {
        let mut changed = false;
        for channel in &mut self.llm_registry.channels {
            let protocol = channel.api_protocol.trim();
            if (!protocol.is_empty() && protocol != ApiProtocol::ChatCompletions.as_str())
                || !channel.api_key.is_empty()
                || plugin_channel_id(&channel.base_url).is_err()
            {
                continue;
            }
            let known_enabled = previous
                .and_then(|old| old.llm_registry.model_channel(&channel.id).ok().flatten())
                .is_some_and(|old| {
                    old.enabled
                        && old.base_url == channel.base_url
                        && old.plugin_id().is_ok_and(|id| id.is_some())
                });
            channel.api_protocol = ApiProtocol::Plugin.as_str().into();
            channel.enabled &= known_enabled;
            changed = true;
        }
        changed
    }

    /// 预热与机密同步共用这份目录。插件密钥只属于本机安装修订，不属于渠道。
    pub(crate) fn ordinary_channel_ids(&self) -> Vec<String> {
        let plugin_ids: std::collections::HashSet<_> = self
            .llm_registry
            .channels
            .iter()
            .filter(|channel| channel.is_plugin())
            .map(|channel| channel.id.as_str())
            .collect();
        self.llm_registry
            .channels
            .iter()
            .filter(|channel| !plugin_ids.contains(channel.id.as_str()))
            .map(|channel| channel.id.clone())
            .collect()
    }

    /// 与当前有效设置比较，防止另一个编辑器或旧客户端给现有渠道换掉数据接收者。
    /// 普通渠道仍可修改 URL，插件和普通渠道之间、不同插件之间必须分开建渠道。
    pub(crate) fn check_plugin_bindings(&self, previous: &Self) -> Result<(), AppError> {
        for channel in &self.llm_registry.channels {
            if let Some(old) = previous.llm_registry.model_channel(&channel.id)? {
                if (old.is_plugin() || channel.is_plugin())
                    && old.plugin_id()? != channel.plugin_id()?
                {
                    return Err(AppError::Config(
                        "已有渠道不能更换绑定的本机插件或改成普通渠道，请另建渠道".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    /// 已保存的普通渠道才能读取对应的凭据。新渠道的密钥和请求头随设置提交。
    pub(crate) fn check_ordinary_credentials(&self, channel_id: &str) -> Result<(), AppError> {
        let channel = self
            .llm_registry
            .model_channel(channel_id)?
            .ok_or_else(|| AppError::Config("渠道尚未保存或已删除".into()))?;
        if channel.is_plugin() {
            return Err(AppError::Config(
                "本机插件不使用普通渠道密钥或请求头，请在本机插件中管理授权".into(),
            ));
        }
        Ok(())
    }
}

/// 设置落盘前的「迁移 / 去重 / 归一化 / 校验」，**保存命令与跨设备同步落地共用**。
///
/// 顺序与效果就是原来 `config_save_settings` 里那一串，一字不改地搬了出来：
/// - 旧单配置 `llmConfig` 的兜底迁移（前端理论上不会再带旧字段，防御旧端 / 历史数据）；
/// - 更新方式三态：`autoUpdate` 只是旧版本客户端读的兼容镜像，真值以 `updateMode` 为准；
/// - 去重同 id 重复模型 / 归一化思考强度档位 / 子 agent 候选清单（自愈兜底）；
/// - 校验多渠道配置（渠道重试参数、引用完整性与模型 ID 唯一性）。
///
/// 校验失败返回 `Err`，候选值不应被提交。
pub(crate) fn normalize_settings_for_save(candidate: &mut AppSettings) -> Result<(), AppError> {
    // 常规保存和同步只接受显式的渠道凭据。旧字段可能是反序列化补出的默认值，
    // 不允许把本机环境变量或旧配置中的 Key 当作本次输入写入新渠道。
    if let Some(legacy) = &mut candidate.llm_config {
        zeroize::Zeroize::zeroize(&mut legacy.api_key);
    }
    migrate_legacy_settings(candidate);

    // 更新方式三态（auto / notify / off）：`autoUpdate` 只是给旧版本客户端读的
    // 兼容镜像，真值以 `updateMode` 为准，保存前统一派生，避免落盘出现
    // 「模式说关闭、镜像说开着」的矛盾配置。
    candidate.sync_update_mode_mirror();

    // 自愈兜底：去重同 id 重复模型（历史「保存渠道」合并 bug 可能仍让前端
    // 内存里带重复条目；先去重再校验，避免合法保存被重复数据拦住）
    if candidate.llm_registry.dedupe_duplicate_models() {
        log::warn!("保存设置前检测到重复模型记录（同 id），已自动去重");
    }

    // 自愈兜底：归一化思考强度档位（trim + 丢空 + 去重）。旧数据可能携带
    // 首尾空格档位，会令任务注入（原始值全等比较）匹配失败而被静默忽略；
    // 归一后再校验，使「展示、持久化、注入」三处语义一致。
    if candidate.llm_registry.normalize_reasoning_efforts() {
        log::warn!("保存设置前检测到思考强度档位含空格/重复/空项，已自动归一化");
    }

    // 自愈兜底：子agent 候选清单去空、trim 描述并按模型 id 去重（保留首次）。
    if candidate.llm_registry.normalize_subagent_models() {
        log::warn!("保存设置前检测到子agent 候选清单含空引用/重复条目，已自动归一化");
    }
    candidate.llm_registry.routing_model_ids = candidate.llm_registry.routing_choices();

    // 校验多渠道配置（含渠道重试参数、引用完整性与模型 ID 唯一性）
    candidate.llm_registry.validate()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::registry::ChannelConfig;

    fn with_channel(protocol: &str, url: &str) -> AppSettings {
        let mut settings = AppSettings::default();
        settings.llm_registry.channels.push(ChannelConfig {
            id: "saved".into(),
            name: "同一渠道".into(),
            base_url: url.into(),
            api_protocol: protocol.into(),
            ..Default::default()
        });
        settings
    }

    #[test]
    fn normalizing_a_draft_never_treats_legacy_input_as_a_channel_key() {
        let mut draft = AppSettings::default();
        draft.llm_config.as_mut().unwrap().api_key = "temporary-input".into();
        normalize_settings_for_save(&mut draft).unwrap();
        assert!(draft.llm_config.is_none());
        assert!(draft.llm_registry.channels[0].api_key.is_empty());

        // 用户本轮给已选渠道显式填写的新值仍由设置提交处理。
        draft.llm_registry.channels[0].api_key = "submitted-key".into();
        normalize_settings_for_save(&mut draft).unwrap();
        assert_eq!(draft.llm_registry.channels[0].api_key, "submitted-key");
    }

    #[test]
    fn legacy_plugin_protocol_repair_preserves_data_but_never_guesses_a_new_binding() {
        let url = "https://marcel-plugin.invalid/example.provider";
        for protocol in ["", "chat-completions"] {
            let mut old = with_channel(protocol, url);
            assert!(old.llm_registry.channels[0].plugin_id().is_err());
            assert!(normalize_settings_for_save(&mut old).is_err());
            assert!(old.repair_legacy_plugin_protocols(None));
            assert!(!old.repair_legacy_plugin_protocols(None));
            let channel = &old.llm_registry.channels[0];
            assert_eq!(channel.plugin_id().unwrap(), Some("example.provider"));
            assert!(!channel.enabled);
            normalize_settings_for_save(&mut old).unwrap();
        }
        let mut keyed = with_channel("", url);
        keyed.llm_registry.channels[0].api_key = "synthetic".into();
        assert!(!keyed.repair_legacy_plugin_protocols(None));
        for mut other in [
            with_channel("responses", url),
            with_channel("future", url),
            with_channel(
                "chat-completions",
                "https://example.invalid/example.provider",
            ),
            with_channel("", "https://marcel-plugin.invalid/example.provider?query"),
            with_channel("", "https://marcel-plugin.invalid/bad/../example.provider"),
        ] {
            assert!(!other.repair_legacy_plugin_protocols(None));
        }
    }

    #[test]
    fn model_plugin_channels_cannot_reuse_a_different_binding_or_ordinary_keys() {
        let ordinary = with_channel("", "https://example.invalid/v1");
        let moved = with_channel("responses", "https://example.invalid/v2");
        let plugin = with_channel("plugin", "https://marcel-plugin.invalid/example.provider");
        let other = with_channel("plugin", "https://marcel-plugin.invalid/example.other");
        let named = with_channel(
            "plugin",
            "https://marcel-plugin.invalid/marcel-model-v26-16-example.provider-first",
        );
        let sibling = with_channel(
            "plugin",
            "https://marcel-plugin.invalid/marcel-model-v26-16-example.provider-second",
        );
        assert!(named.check_plugin_bindings(&named).is_ok());
        assert!(named.check_plugin_bindings(&sibling).is_err());
        assert!(named.check_plugin_bindings(&plugin).is_err());
        assert!(named.ordinary_channel_ids().is_empty());
        assert!(named.check_ordinary_credentials("saved").is_err());
        let mut legacy = named.clone();
        legacy.llm_registry.channels[0].api_protocol.clear();
        assert!(legacy.repair_legacy_plugin_protocols(Some(&named)));
        assert!(legacy.check_plugin_bindings(&named).is_ok());
        assert_eq!(ordinary.ordinary_channel_ids(), ["saved"]);
        assert!(plugin.ordinary_channel_ids().is_empty());
        assert!(ordinary.check_ordinary_credentials("saved").is_ok());
        assert!(plugin.check_ordinary_credentials("saved").is_err());
        assert!(plugin.check_ordinary_credentials("new").is_err());
        assert!(ordinary.check_ordinary_credentials("removed").is_err());
        let mut duplicate = ordinary.clone();
        duplicate
            .llm_registry
            .channels
            .extend(plugin.llm_registry.channels.clone());
        assert!(duplicate.ordinary_channel_ids().is_empty());
        assert!(duplicate.check_ordinary_credentials("saved").is_err());
        assert!(plugin.check_plugin_bindings(&ordinary).is_err());
        assert!(ordinary.check_plugin_bindings(&plugin).is_err());
        assert!(other.check_plugin_bindings(&plugin).is_err());
        assert!(moved.check_plugin_bindings(&ordinary).is_ok());
        assert!(plugin.check_plugin_bindings(&plugin).is_ok());
        assert!(plugin
            .check_plugin_bindings(&AppSettings::default())
            .is_ok());
        assert!(AppSettings::default()
            .check_plugin_bindings(&plugin)
            .is_ok());
    }
}
