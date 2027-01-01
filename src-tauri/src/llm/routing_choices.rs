//! 模型配置随用户同步，哪些模型可以由路由插件提议使用则由各设备单独决定。
use super::registry::{ApiProtocol, LlmRegistry};

fn protocol(value: &str) -> &str {
    match value.trim() {
        "" => ApiProtocol::ChatCompletions.as_str(),
        value => value,
    }
}

impl LlmRegistry {
    /// 候选序号对齐设置中的勾选顺序。仅清掉已删除、重复和空项，禁用时保留选择。
    pub(crate) fn routing_choices(&self) -> Vec<String> {
        let mut available: std::collections::HashSet<_> =
            self.models.iter().map(|model| model.id.as_str()).collect();
        self.routing_model_ids
            .iter()
            .filter(|id| !id.trim().is_empty() && available.remove(id.as_str()))
            .cloned()
            .collect()
    }

    /// 同步只保留本机主动选择过、且仍指向同一目标的候选。重命名或暂时禁用不影响授权。
    /// 仅比较 ID 不够，另一端可能给同一 ID 改了实际模型、渠道、协议或服务地址。
    pub(crate) fn retain_local_routing(&mut self, previous: &Self) {
        let same_target = |id: &String| {
            let (Some(old), Some(new)) = (previous.find_model(id), self.find_model(id)) else {
                return false;
            };
            if old.channel_id != new.channel_id
                || old.model_name != new.model_name
                || old.extra_body.as_ref().and_then(|body| body.get("model"))
                    != new.extra_body.as_ref().and_then(|body| body.get("model"))
            {
                return false;
            }
            match (
                previous.model_channel(&old.channel_id),
                self.model_channel(&new.channel_id),
            ) {
                (Ok(Some(a)), Ok(Some(b))) => {
                    a.base_url.trim() == b.base_url.trim()
                        && protocol(&a.api_protocol) == protocol(&b.api_protocol)
                }
                _ => false,
            }
        };
        self.routing_model_ids = previous
            .routing_choices()
            .into_iter()
            .filter(same_target)
            .collect();
    }
}
