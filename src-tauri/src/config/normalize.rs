use super::settings::AppSettings;
use crate::error::AppError;
use crate::llm::registry::migrate_legacy_settings;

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
    // 兜底迁移（理论上前端不会再带旧字段，防御旧端/历史数据）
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

    // 校验多渠道配置（含渠道重试参数、引用完整性与模型 ID 唯一性）
    candidate.llm_registry.validate()
}
