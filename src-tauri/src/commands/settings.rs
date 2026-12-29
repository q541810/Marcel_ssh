use serde::Serialize;
use tauri::State;

use crate::config::keychain::{self, SecretSlot};
use crate::config::normalize_settings_for_save;
use crate::config::settings::AppSettings;
use crate::error::AppError;
use crate::llm::manager::LlmManager;
use crate::llm::openai::ModelInfo;
use crate::llm::provider::LlmConfig;
use crate::llm::PluginListRequest;
use crate::AppState;

/// 单个渠道的密钥链状态（仅布尔，绝不回传密钥本身）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelKeyStatus {
    pub channel_id: String,
    pub has_key: bool,
}

/// Response type for `config_get_settings`.
/// Separates settings from keychain status to avoid serializing secrets.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsResponse {
    /// Application settings (api keys are excluded from serialization).
    pub settings: AppSettings,
    /// True if the legacy single API key is still stored in the keychain.
    /// 兼容旧字段：新版本以 `channelKeyStatus` 为准。
    #[serde(default)]
    pub has_api_key: bool,
    /// 与启动快照共用，机密同步后也能正确显示各服务的 Key 状态。
    #[serde(flatten)]
    pub feature_keys: keychain::FeatureKeyFlags,
    /// 每个渠道的密钥是否存在（多渠道模型服务）。
    #[serde(default)]
    pub channel_key_status: Vec<ChannelKeyStatus>,
    /// Non-fatal warning surfaced to the user (e.g. settings.json was backed
    /// up because it could not be deserialised). `None` on a clean load.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Check if the given API key looks like a masked placeholder.
/// Front-end displays "sk-******" when a key exists in the keychain but
/// is not sent to the frontend (for security).
fn is_masked_key(key: &str) -> bool {
    key == "sk-******" || key.contains("******") || key.chars().all(|c| c == '*') || key == "sk-"
}

fn changes_channel_endpoint(previous: &AppSettings, candidate: &AppSettings) -> bool {
    candidate.llm_registry.channels.iter().any(|channel| {
        previous
            .llm_registry
            .find_channel(&channel.id)
            .is_some_and(|old| old.base_url.trim() != channel.base_url.trim())
    })
}

/// 与实际任务共用渠道凭据来源，只向前端传是否已保存。
pub fn compute_channel_key_status(settings: &AppSettings) -> Vec<ChannelKeyStatus> {
    settings
        .llm_registry
        .channels
        .iter()
        .map(|c| {
            // 插件授权单独保存在本机，不能把同名普通渠道的凭据算给它。
            let has_key = !c.is_plugin()
                && settings.llm_registry.model_channel(&c.id).is_ok()
                && keychain::has_channel_key(&c.id, &c.base_url);
            ChannelKeyStatus {
                channel_id: c.id.clone(),
                has_key,
            }
        })
        .collect()
}

/// Get the current application settings.
#[tauri::command]
pub async fn config_get_settings(state: State<'_, AppState>) -> Result<SettingsResponse, AppError> {
    let settings = state.settings.read().await.clone();
    // 各功能 Key 的有无由槽位表统一探测，字段名 / 语义与改造前一致：
    // 这里的 `has_api_key` 只看旧版单配置 Key（渠道维度另走 `channel_key_status`）。
    let flags = keychain::FeatureKeyFlags::probe(&state.config_dir);
    let has_api_key = flags.legacy_llm_api_key;
    let channel_key_status = compute_channel_key_status(&settings);
    // Take the warning so the user only sees it once (after a single load).
    let warning = state.settings_warning.write().take();
    Ok(SettingsResponse {
        settings,
        has_api_key,
        feature_keys: flags,
        channel_key_status,
        warning,
    })
}

/// Save updated application settings. Persists to disk.
///
/// 多渠道模型服务：
/// - 各渠道 API Key 独立存入系统密钥链（account = `llm_channel_{id}`），
///   `ChannelConfig.api_key` 不落盘（`skip_serializing`）；
/// - 前端回传掩码/空值时不改密钥链，设置快照不持有渠道 Key；
/// - 被删除渠道的密钥从 keychain 清理，避免孤儿条目。
#[tauri::command]
pub async fn config_save_settings(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    settings: AppSettings,
) -> Result<(), AppError> {
    // 去重 / 归一化 / 校验：与跨设备同步落地共用同一个函数（`normalize_settings_for_save`），
    // 「保存」和「同步来的」两条路径得到的设置满足同样的不变量。
    let mut candidate = settings;
    normalize_settings_for_save(&mut candidate)?;
    // 与 JsonStore 一样，调用方取消不能把写盘或失败回滚留在半途。
    let store = state.settings.clone();
    let config_dir = state.config_dir.clone();
    let (previous_update_mode, update_mode) = tokio::spawn(async move {
        let mut update = store.begin_update().await;
        let previous = std::mem::replace(update.candidate_mut(), candidate);
        update.candidate().check_plugin_bindings(&previous)?;
        // 只改地址也要等旧地址读者结束，避免紧接着另存新 Key 时被旧快照读走。
        let _channel_lock = if changes_channel_endpoint(&previous, update.candidate()) {
            Some(
                tokio::task::spawn_blocking(move || keychain::channel_change_lock(&config_dir))
                    .await
                    .map_err(|e| AppError::Config(format!("渠道配置锁任务失败：{e}")))??,
            )
        } else {
            None
        };
        let mut changes = Vec::new();
        let result = async {
            for channel in &mut update.candidate_mut().llm_registry.channels {
                let input = zeroize::Zeroizing::new(std::mem::take(&mut channel.api_key));
                if channel.is_plugin() || input.is_empty() || is_masked_key(&input) {
                    continue;
                }
                match previous.llm_registry.find_channel(&channel.id) {
                    Some(old) if old.base_url.trim() != channel.base_url.trim() => {
                        changes.push(keychain::replace_channel_endpoint(
                            &channel.id,
                            &old.base_url,
                            &channel.base_url,
                            input,
                        )?);
                    }
                    _ => keychain::save_channel_key(&channel.id, &channel.base_url, &input)?,
                }
            }
            let snapshot = update.candidate().clone();
            update.commit().await?;
            Ok::<_, AppError>(snapshot)
        }
        .await;
        let snapshot = match result {
            Ok(snapshot) => snapshot,
            Err(error) => {
                for change in changes.into_iter().rev() {
                    if let Err(e) = keychain::restore_channel_endpoint(change) {
                        log::error!("恢复渠道密钥失败：{e}");
                    }
                }
                return Err(error);
            }
        };
        for old in &previous.llm_registry.channels {
            if old.is_plugin() {
                continue;
            }
            if let Some(new) = snapshot.llm_registry.find_channel(&old.id) {
                keychain::move_channel_endpoint(&old.id, &old.base_url, &new.base_url);
            } else {
                let _ = keychain::delete(&SecretSlot::LlmChannel(old.id.clone()));
                let _ = keychain::delete(&SecretSlot::LlmChannelHeaders(old.id.clone()));
            }
        }
        Ok((previous.update_mode, snapshot.update_mode))
    })
    .await
    .map_err(|e| AppError::Config(format!("设置保存任务失败：{e}")))??;

    // 更新方式变了 → 让更新器立刻按新模式行事：切到「关闭」要停掉进行中的
    // 下载并收回提示，从「关闭」切回来要马上检查一次（否则用户刚打开开关还要
    // 等最多 4 小时，看起来像没生效）。
    if update_mode != previous_update_mode {
        crate::updater::on_update_mode_changed(&app, previous_update_mode, update_mode);
    }

    Ok(())
}

/// Validate a candidate list of user-defined protected paths.
/// Returns the first error message, or Ok(()) if all entries are well-formed.
#[tauri::command]
pub async fn config_validate_custom_protected_paths(paths: Vec<String>) -> Result<(), String> {
    for raw in &paths {
        let path = raw.trim();
        if path.is_empty() {
            return Err("路径不能为空".into());
        }
        if !path.starts_with('/') {
            return Err(format!("路径必须以 / 开头：{}", path));
        }
        if path.contains('\0') {
            return Err(format!("路径不能包含 NUL 字节：{}", path));
        }
        if path.split('/').any(|c| c == "..") {
            return Err(format!("路径不能包含 .. 段：{}", path));
        }
    }
    Ok(())
}

/// 普通渠道用自己的凭据访问 /models，模型插件可通过已授权的路由获取列表。
/// 已保存的渠道不允许通过草稿切换类型或改绑另一插件。
#[tauri::command]
pub async fn llm_list_models(
    state: State<'_, AppState>,
    channel_id: Option<String>,
    base_url: Option<String>,
    api_key: Option<String>,
    plugin_request: Option<PluginListRequest>,
) -> Result<Vec<ModelInfo>, AppError> {
    let saved = match channel_id.as_deref() {
        Some(id) => state
            .settings
            .read()
            .await
            .llm_registry
            .model_channel(id)?
            .cloned(),
        None => None,
    };
    let config = model_list_config(
        saved.as_ref(),
        channel_id.as_deref(),
        base_url,
        api_key,
        plugin_request.as_ref(),
    )?;
    if let Some(request) = plugin_request {
        return crate::llm::list_plugin_models_at(config, request).await;
    }
    LlmManager::new(config)?.list_models().await
}

fn model_list_config(
    saved: Option<&crate::llm::registry::ChannelConfig>,
    channel_id: Option<&str>,
    base_url: Option<String>,
    api_key: Option<String>,
    plugin_request: Option<&PluginListRequest>,
) -> Result<LlmConfig, AppError> {
    use crate::llm::provider::ProviderType;
    use crate::llm::registry::{is_plugin_url, plugin_channel_id};
    let raw_url = base_url.unwrap_or_default();
    let base_url = raw_url.trim();
    let mut input = zeroize::Zeroizing::new(api_key.unwrap_or_default());
    if base_url.is_empty() {
        return Err(AppError::Config(
            "请先填写 Base URL 再获取模型列表（空 URL 无法确定接入哪个服务）".into(),
        ));
    }
    if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
        return Err(AppError::Config(
            "Base URL 须以 http:// 或 https:// 开头".into(),
        ));
    }

    let plugin = if is_plugin_url(base_url) {
        Some(plugin_channel_id(&raw_url)?)
    } else {
        // 在任何密钥链读取前拒绝混用插件请求和普通渠道。
        if plugin_request.is_some() {
            return Err(AppError::Config(
                "普通渠道不能使用本机插件的列表请求".into(),
            ));
        }
        None
    };
    if let Some(channel) = saved {
        if channel.plugin_id()? != plugin {
            return Err(AppError::Config(
                "渠道来源已变化，请重新打开渠道设置".into(),
            ));
        }
    }
    let (provider_type, resolved_key) = if plugin.is_some() {
        if !input.is_empty() {
            return Err(AppError::Config("获取本机插件模型列表无需 API Key".into()));
        }
        (ProviderType::Plugin, String::new())
    } else {
        // 只有不带渠道的旧调用才允许用旧单配置凭据。新建或已删除的渠道不能借用孤儿密钥。
        let key = if !input.is_empty() && !is_masked_key(&input) {
            Some(std::mem::take(&mut *input))
        } else {
            match channel_id {
                Some(id) if saved.is_some() => keychain::channel_key(id, base_url)?,
                Some(_) => None,
                None => keychain::get(&SecretSlot::LegacyLlmApiKey)?,
            }
        }
        .ok_or_else(|| AppError::Llm("未配置 API Key，请先在设置中输入 API Key".into()))?;
        (ProviderType::OpenAI, key)
    };

    // Minimal config: model/retry fields are unused by list_models,
    // but LlmConfig requires them. Empty/zero values are harmless here.
    Ok(LlmConfig {
        provider_type,
        api_key: resolved_key,
        model: String::new(),
        base_url: Some(base_url.to_owned()),
        max_retries: 0,
        retry_delay_secs: 0.0,
        retry_http_statuses: String::new(),
        first_byte_timeout_secs: 60,
        retry_on_timeout: true,
        vision: false,
        extra_body: None,
        demote_non_leading_system: false,
        extra_headers: Default::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::provider::ProviderType;
    use crate::llm::registry::ChannelConfig;
    use tokio::runtime::Runtime;

    #[test]
    fn cancellable_list_request_requires_a_matching_plugin_channel() {
        let request: PluginListRequest =
            serde_json::from_str(r#"{"revision":"selected","requestId":"picker"}"#).unwrap();
        for invalid in [
            r#"{"revision":"selected"}"#,
            r#"{"requestId":"picker"}"#,
            r#"{"revision":"selected","requestId":"picker","endpoint":"https://other.invalid"}"#,
        ] {
            assert!(serde_json::from_str::<PluginListRequest>(invalid).is_err());
        }
        let plugin = ChannelConfig {
            id: "saved".into(),
            api_protocol: "plugin".into(),
            base_url: "https://marcel-plugin.invalid/bound".into(),
            ..Default::default()
        };
        let http = ChannelConfig {
            id: "ordinary".into(),
            base_url: "https://service.example/v1".into(),
            ..Default::default()
        };
        let config = |saved: Option<&ChannelConfig>, url: &str, key: Option<&str>| {
            model_list_config(
                saved,
                saved.map(|channel| channel.id.as_str()),
                Some(url.to_owned()),
                key.map(str::to_owned),
                Some(&request),
            )
        };
        for stored in [Some(&plugin), None] {
            assert_eq!(
                config(stored, &plugin.base_url, None)
                    .unwrap()
                    .provider_type,
                ProviderType::Plugin
            );
            assert!(config(stored, &plugin.base_url, Some("ordinary")).is_err());
            assert!(config(stored, &http.base_url, Some("draft")).is_err());
        }
        assert!(config(Some(&plugin), "https://marcel-plugin.invalid/other", None).is_err());
        assert!(config(Some(&http), &plugin.base_url, None).is_err());
        assert!(config(Some(&http), &http.base_url, Some("draft")).is_err());
    }

    #[test]
    fn list_models_routes_new_and_saved_plugin_channels_without_a_key() {
        let plugin = ChannelConfig {
            id: "test-local".into(),
            api_protocol: "plugin".into(),
            base_url: "https://marcel-plugin.invalid/example".into(),
            ..Default::default()
        };
        for (stored, id) in [
            (None, None),
            (None, Some("new-channel")),
            (Some(&plugin), Some(plugin.id.as_str())),
        ] {
            let cfg =
                model_list_config(stored, id, Some(plugin.base_url.clone()), None, None).unwrap();
            assert_eq!(cfg.provider_type, ProviderType::Plugin);
            assert!(cfg.api_key.is_empty());
            assert!(cfg.extra_headers.is_empty());
            assert_eq!(cfg.base_url.as_deref(), Some(plugin.base_url.as_str()));
        }
        for key in ["sk-******", "ordinary-key"] {
            let result = model_list_config(
                None,
                None,
                Some(plugin.base_url.clone()),
                Some(key.into()),
                None,
            );
            assert!(matches!(result, Err(AppError::Config(_))));
        }
        let mut settings = AppSettings::default();
        settings.llm_registry.channels.push(plugin);
        assert!(!compute_channel_key_status(&settings)[0].has_key);
    }

    #[test]
    fn list_models_rejects_rebinding_or_missing_markers_before_reading_channel_keys() {
        let plugin = ChannelConfig {
            id: "test-local".into(),
            api_protocol: "plugin".into(),
            base_url: "https://marcel-plugin.invalid/example".into(),
            ..Default::default()
        };
        let http = ChannelConfig {
            id: "test-http".into(),
            base_url: "https://service.example/v1".into(),
            ..Default::default()
        };
        for (stored, draft) in [
            (&http, plugin.base_url.as_str()),
            (&plugin, http.base_url.as_str()),
            (&plugin, ""),
            (&plugin, "https://marcel-plugin.invalid/other"),
            (&plugin, "https://marcel-plugin.invalid/one/../example"),
            (&plugin, "http://marcel-plugin.invalid/example"),
        ] {
            let result = model_list_config(
                Some(stored),
                Some(&stored.id),
                Some(draft.into()),
                None,
                None,
            );
            assert!(matches!(result, Err(AppError::Config(_))));
        }
        let mut malformed = plugin.clone();
        malformed.api_protocol = "chat-completions".into();
        assert!(model_list_config(
            Some(&malformed),
            Some(&plugin.id),
            Some(plugin.base_url.clone()),
            None,
            None,
        )
        .is_err());

        // 普通渠道改地址、带新 Key 拉列表仍走普通请求。
        let cfg = model_list_config(
            Some(&http),
            Some(&http.id),
            Some(" https://new.example/v1 ".into()),
            Some("draft".into()),
            None,
        )
        .unwrap();
        assert_eq!(cfg.provider_type, ProviderType::OpenAI);
        assert_eq!(cfg.base_url.as_deref(), Some("https://new.example/v1"));
        assert_eq!(cfg.api_key, "draft");
        assert!(model_list_config(None, Some("removed"), Some(http.base_url), None, None).is_err());
    }

    #[test]
    fn channel_keys_lock_for_existing_address_changes_including_separate_saves() {
        let settings = |url: &str, key: &str| {
            let mut settings = AppSettings::default();
            settings
                .llm_registry
                .channels
                .push(crate::llm::registry::ChannelConfig {
                    id: "a".to_owned(),
                    base_url: url.to_owned(),
                    api_key: key.to_owned(),
                    ..Default::default()
                });
            settings
        };
        let old = settings("first", "");
        assert!(!changes_channel_endpoint(&old, &old));
        assert!(!changes_channel_endpoint(&old, &settings("first", "new")));
        let moved = settings("second", "");
        assert!(changes_channel_endpoint(&old, &moved));
        assert!(!changes_channel_endpoint(
            &moved,
            &settings("second", "new")
        ));
        assert!(changes_channel_endpoint(
            &old,
            &settings("second", "sk-******")
        ));
        assert!(!changes_channel_endpoint(
            &AppSettings::default(),
            &settings("first", "new")
        ));
        assert!(changes_channel_endpoint(&old, &settings("second", "new")));
    }

    #[test]
    fn keenable_and_tavily_flags_survive_settings_refresh() {
        let response = SettingsResponse {
            settings: AppSettings::default(),
            has_api_key: false,
            feature_keys: keychain::FeatureKeyFlags {
                has_keenable_search_api_key: true,
                has_tavily_search_api_key: true,
                ..Default::default()
            },
            channel_key_status: vec![],
            warning: None,
        };
        let value = serde_json::to_value(response).unwrap();
        assert_eq!(value["hasKeenableSearchApiKey"], true);
        assert_eq!(value["hasTavilySearchApiKey"], true);
        assert_eq!(value["hasWebSearchApiKey"], false);
        assert!(value.get("legacyLlmApiKey").is_none());
    }

    /// 设置的**有效默认值**锚点。**故意不放在 `config/settings.rs` 里。**
    ///
    /// 2026-09-19 一次误操作把 `config/settings.rs` 整份还原成 HEAD：那边 `mod tests`
    /// 里的三个契约测试**跟着文件一起消失了** —— 全量 963 条测试里零条 settings 失败，
    /// 因为 HEAD 那版自己是自洽的（`font_family: "monospace"` 配它自己的 `Default`、
    /// `max_tool_rounds: 80`、`llm_config` 的 serde 默认是 `None`）。
    ///
    /// 所以这里放一份**不在被审文件里**的锚：只要整份还原（或任何把这几条改回旧值的
    /// 编辑）发生，这条测试立刻红。下面每一条都是当时真的被抹掉过的。
    #[test]
    fn effective_settings_defaults_are_pinned() {
        let s = AppSettings::default();

        // 长字体栈（HEAD 是 "monospace"；serde 缺字段路径读 `default_font_family()`，
        // 两边不是同一个来源就会「新装」与「旧配置」拿到不同字体）
        assert_eq!(
            s.font_family,
            "JetBrains Mono, Fira Code, Consolas, \"Microsoft YaHei\", monospace"
        );
        // 500（HEAD 的 AppSettings 内联是 80，而 serde 侧读函数返回 500）
        assert_eq!(s.agent_mode_settings.max_tool_rounds, 500);
        // 新装必须预置一个默认渠道（serde 侧若退化成 None，全新安装的注册表是空的）
        assert!(
            s.llm_config.is_some(),
            "llm_config 的 serde/Default 默认值必须都是 Some"
        );
        // 两个幽灵字段：后端不读它们、只负责持久化，缺了就是「前端写进去、重启即失效」
        assert!(s.fold_completed_turns);
        assert!(!s.privacy_mode);

        // 并且与 `{}` 反序列化路径逐字段一致（同一条链路的另一半）
        let from_empty: AppSettings = serde_json::from_str("{}").expect("deserialize {}");
        assert_eq!(
            from_empty, s,
            "serde 缺字段路径与 Default::default() 不一致"
        );
    }

    fn validate(paths: Vec<String>) -> Result<(), String> {
        Runtime::new()
            .unwrap()
            .block_on(config_validate_custom_protected_paths(paths))
    }

    #[test]
    fn rejects_empty_path() {
        assert!(validate(vec!["/etc".into(), "".into()]).is_err());
    }

    #[test]
    fn rejects_relative_path() {
        assert!(validate(vec!["etc".into()]).is_err());
        assert!(validate(vec!["./etc".into()]).is_err());
    }

    #[test]
    fn rejects_nul_byte() {
        assert!(validate(vec!["/etc\0".into()]).is_err());
    }

    #[test]
    fn rejects_dotdot_component() {
        assert!(validate(vec!["/etc/../shadow".into()]).is_err());
        assert!(validate(vec!["/etc/foo/..".into()]).is_err());
    }

    #[test]
    fn accepts_valid_paths() {
        assert!(validate(vec!["/etc".into(), "/home/user/.ssh".into()]).is_ok());
        assert!(validate(vec!["/var/log".into()]).is_ok());
    }

    #[test]
    fn accepts_empty_list() {
        assert!(validate(vec![]).is_ok());
    }
}
