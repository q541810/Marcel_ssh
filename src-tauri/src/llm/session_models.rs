use std::collections::HashMap;

use super::registry::LlmRegistry;

/// 本次启动前的对话共用一个固定的起点，不必枚举整个会话库。
/// 新建、分叉和手选只改对应对话。整个对象随进程退出丢弃。
#[derive(Default)]
pub struct SessionModels {
    initial: Option<String>,
    choices: HashMap<String, String>,
}

impl SessionModels {
    pub fn new(registry: &LlmRegistry) -> Self {
        Self {
            initial: registry.default_model().map(|m| m.id.clone()),
            choices: HashMap::new(),
        }
    }

    pub fn get(&self, id: &str) -> Option<&String> {
        self.choices
            .get(id)
            .or(self.initial.as_ref())
            .filter(|s| !s.is_empty())
    }

    pub fn insert(&mut self, id: String, model: String) {
        self.choices.insert(id, model);
    }

    pub fn remove(&mut self, id: &str) {
        self.choices.remove(id);
    }

    /// 创建请求可能紧跟在切模型之后，此时最近选择还在保存，以点击新建时的值为准。
    pub fn created(&mut self, id: String, model: Option<&str>, registry: &LlmRegistry) {
        if let Some(entry) = model
            .and_then(|mid| registry.find_model(mid))
            .or_else(|| registry.default_model())
        {
            self.insert(id, entry.id.clone());
        }
    }

    /// 启动时还未配置模型或原模型已删除时，在更新全局最近选择之前记住旧的兜底值。
    pub fn select(&mut self, id: String, model: Option<String>, registry: &LlmRegistry) {
        if let Some(default) = registry.default_model() {
            if self
                .initial
                .as_deref()
                .and_then(|mid| registry.find_model(mid))
                .is_none()
            {
                self.initial = Some(default.id.clone());
            }
            for choice in self.choices.values_mut() {
                if registry.find_model(choice).is_none() {
                    choice.clone_from(&default.id);
                }
            }
        }
        self.insert(id, model.unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::registry::ModelEntry;

    fn registry() -> LlmRegistry {
        LlmRegistry {
            models: ["one", "two", "three"]
                .into_iter()
                .map(|id| ModelEntry {
                    id: id.into(),
                    ..Default::default()
                })
                .collect(),
            last_used_model_id: "one".into(),
            ..Default::default()
        }
    }

    #[test]
    fn existing_and_new_conversations_keep_their_models_until_restart() {
        let mut reg = registry();
        let mut models = SessionModels::new(&reg);
        models.created("a".into(), None, &reg);
        models.select("b".into(), Some("two".into()), &reg);
        models.created("during-save".into(), Some("two"), &reg);
        reg.last_used_model_id = "two".into();
        models.created("c".into(), None, &reg);
        models.select("b".into(), Some("three".into()), &reg);
        reg.last_used_model_id = "three".into();
        let current = |id| models.get(id).map(String::as_str);
        assert_eq!(current("unopened"), Some("one"));
        assert_eq!(current("a"), Some("one"));
        assert_eq!(current("b"), Some("three"));
        assert_eq!(current("during-save"), Some("two"));
        assert_eq!(current("c"), Some("two"));
        let restarted = SessionModels::new(&reg);
        for id in ["unopened", "a", "b", "c"] {
            assert_eq!(restarted.get(id), Some(&reg.last_used_model_id));
        }
    }

    #[test]
    fn first_configuration_and_deleted_models_keep_the_previous_fallback() {
        let mut models = SessionModels::default();
        models.created("empty".into(), None, &LlmRegistry::default());
        assert_eq!(models.get("empty"), None);
        let mut reg = registry();
        models.insert("gone".into(), "removed".into());
        models.select("b".into(), Some("two".into()), &reg);
        reg.last_used_model_id = "two".into();
        for id in ["empty", "gone"] {
            assert_eq!(models.get(id).map(String::as_str), Some("one"));
        }
    }
}
