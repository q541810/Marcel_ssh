//! 本机能力发现只读宿主目录和当前任务的注册表。它不运行插件、不列举安装包，
//! 也不从包含账号、路由、脚本或设置的清单和审批信息中提取展示字段。
use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::Manager;

use super::{AgentTool, ToolContext, ToolOutput, ToolRegistry};
use crate::agent::{hooks::PluginHooks, risk::Disposition};
use crate::config::settings::AgentModeSettings;
use crate::error::AppError;
use crate::plugins::{capability_catalog, ExtensionCall, PluginManager};

pub(super) const NAME: &str = "plugin_capabilities";

#[derive(Default)]
pub(super) struct PluginCapabilities {
    scope: Option<Scope>,
}

struct Scope {
    host: PluginManager,
    hooks: PluginHooks,
    tools: Vec<Arc<dyn AgentTool>>,
}

impl Scope {
    fn new(registry: &ToolRegistry, host: &PluginManager, hooks: &PluginHooks) -> Self {
        let mut tools: Vec<_> = registry
            .tools
            .values()
            .filter(|tool| tool.plugin_extension().is_some())
            .cloned()
            .collect();
        tools.sort_by(|a, b| a.name().cmp(b.name()));
        Self {
            host: host.clone(),
            hooks: hooks.clone(),
            tools,
        }
    }

    /// 注册表已经按角色、组合、开关和父任务收窄。模式在每次发给模型前仍可变化，
    /// 查询时再取本次决定。撤销或失效的项目不显示，也不替换成同名的新修订。
    async fn active(&self, settings: &AgentModeSettings) -> Value {
        let mut tools = Vec::new();
        let mut providers = Vec::new();
        let mut hooks = Vec::new();
        for tool in &self.tools {
            let name = tool.name();
            if !self.hooks.allows_tool(name)
                || settings.tool_approval_level(name) == Some(Disposition::Deny)
                || tool.disposition() == Disposition::Deny
            {
                continue;
            }
            let Some((target, call)) = tool.plugin_extension() else {
                continue;
            };
            if self
                .host
                .verify_extension_target(target, call)
                .await
                .is_err()
            {
                continue;
            }
            match call {
                ExtensionCall::Tool(id) => tools.push(json!({
                    "pluginId": target.id, "toolId": id, "tool": name
                })),
                ExtensionCall::Provider(kind) => providers.push(json!({
                    "pluginId": target.id, "kind": kind, "tool": name
                })),
                _ => {}
            }
        }
        for (event, target) in self.hooks.active_targets() {
            if self
                .host
                .verify_extension_target(target, ExtensionCall::Hook(event))
                .await
                .is_ok()
            {
                hooks.push(json!({"pluginId": target.id, "event": event}));
            }
        }
        json!({"tools": tools, "providers": providers, "hooks": hooks})
    }
}

pub(in crate::agent) fn bind(
    registry: &mut ToolRegistry,
    host: &PluginManager,
    hooks: &PluginHooks,
) {
    if registry.get(NAME).is_some() {
        registry.register(Arc::new(PluginCapabilities {
            scope: Some(Scope::new(registry, host, hooks)),
        }));
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Section {
    #[default]
    Host,
    Ui,
    Active,
    All,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    #[serde(default)]
    section: Section,
}

fn parse(params: &Value) -> Result<Section, String> {
    let invalid = || "请使用对象参数，section 可选 host、ui、active 或 all".to_owned();
    if !params.is_object() || params.get("section").is_some_and(|v| !v.is_string()) {
        return Err(invalid());
    }
    Query::deserialize(params)
        .map(|query| query.section)
        .map_err(|_| invalid())
}

impl PluginCapabilities {
    async fn query(&self, section: Section, settings: Option<&AgentModeSettings>) -> ToolOutput {
        let mut catalog = match section {
            Section::Active => json!({}),
            _ => capability_catalog(),
        };
        match section {
            Section::Host | Section::Ui => {
                let ui = matches!(section, Section::Ui);
                catalog.as_object_mut().unwrap().retain(|key, _| {
                    matches!(
                        key.as_str(),
                        "uiSlots" | "uiAssets" | "uiComponents" | "hostOperations"
                    ) == ui
                });
            }
            Section::Active | Section::All => {
                catalog["active"] = match (&self.scope, settings) {
                    (Some(scope), Some(settings)) => scope.active(settings).await,
                    _ => json!({"tools": [], "providers": [], "hooks": []}),
                };
            }
        }
        ToolOutput::ok("查询插件能力", catalog.to_string())
    }
}

#[async_trait]
impl AgentTool for PluginCapabilities {
    fn name(&self) -> &str {
        NAME
    }

    fn supports_query_policy(&self) -> bool {
        true
    }

    fn description(&self) -> &str {
        concat!(
            "Inspect Marcel plugin capabilities offline. Host support does not grant permission. ",
            "Use active for plugin tools, tool providers and hooks available in this task."
        )
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type":"object",
            "properties":{"section":{
                "type":"string","enum":["host","ui","active","all"],
                "description":"host (default): API, platform, runtimes, module discovery, event dispatch, resource approvals, permissions and limits. ui: slots, components, states, icons and host operations. active: this task. all: combined."
            }},
            "additionalProperties":false
        })
    }

    fn disposition(&self) -> Disposition {
        Disposition::Allow
    }

    fn is_concurrent_safe(&self) -> bool {
        true
    }

    fn validate_arguments(&self, params: &Value) -> Result<(), String> {
        parse(params).map(|_| ())
    }

    async fn execute(&self, params: Value, ctx: &ToolContext) -> Result<ToolOutput, AppError> {
        let section = match parse(&params) {
            Ok(section) => section,
            Err(message) => return Ok(ToolOutput::fail("查询插件能力失败", message)),
        };
        // 正常派发使用任务设置快照。无快照的测试入口只在确有动态查询时回读。
        let fallback;
        let mut settings = ctx.agent_mode_settings.as_deref();
        if settings.is_none()
            && self.scope.is_some()
            && matches!(section, Section::Active | Section::All)
        {
            if let Some(state) = ctx.app_handle.try_state::<crate::AppState>() {
                fallback = state.settings.read().await.agent_mode_settings.clone();
                settings = Some(&fallback);
            }
        }
        Ok(self.query(section, settings).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::{plugin, plugin_web, ToolAudience};
    use crate::plugins::{test_plugin_bundle, Change, Installed, ProfileChange, ProviderKind};

    #[tokio::test]
    async fn discovery_is_an_approvable_read_only_tool_with_strict_sections() {
        let settings = Default::default();
        for role in [
            ToolAudience::Main,
            ToolAudience::Sub,
            ToolAudience::LocalSub,
        ] {
            for registry in [
                ToolRegistry::build_for_plan_mode(role, &[], &settings),
                ToolRegistry::build_mut_for_mode(role, &[], &settings),
            ] {
                let tool = registry.get(NAME).unwrap();
                assert_eq!(tool.disposition(), Disposition::Allow);
                assert!(!tool.requires_approval_by_default());
                assert!(tool.is_concurrent_safe());
                assert!(tool.plugin_extension().is_none());
                assert!(tool.validate_arguments(&json!({})).is_ok());
                for invalid in [
                    json!([]),
                    json!({"section":null}),
                    json!({"section":{"active":null}}),
                    json!({"section":"installed"}),
                    json!({"section":"active","conversationId":"other"}),
                    json!({"pluginId":"other"}),
                ] {
                    assert!(tool.validate_arguments(&invalid).is_err());
                }
            }
        }
        assert!(super::super::approvable_tool_names()
            .iter()
            .any(|n| n == NAME));
        let tool = PluginCapabilities::default();
        for (section, host, ui, active) in [
            (json!({}), true, false, false),
            (json!({"section":"host"}), true, false, false),
            (json!({"section":"ui"}), false, true, false),
            (json!({"section":"active"}), false, false, true),
            (json!({"section":"all"}), true, true, true),
        ] {
            let result = tool.query(parse(&section).unwrap(), None).await;
            let answer: Value = serde_json::from_str(&result.output).unwrap();
            assert_eq!(answer.get("apiVersion").is_some(), host);
            assert_eq!(answer.get("uiSlots").is_some(), ui);
            assert_eq!(answer.get("uiComponents").is_some(), ui);
            assert_eq!(answer.get("jobs").is_some(), host);
            for field in [
                "externalCode",
                "modules",
                "eventDispatch",
                "around",
                "resources",
            ] {
                assert_eq!(answer.get(field).is_some(), host, "{field}");
            }
            if ui {
                assert_eq!(answer["uiComponents"]["slot"], "ui.component");
            }
            assert_eq!(answer.get("uiAssets").is_some(), ui);
            assert_eq!(answer.get("hostOperations").is_some(), ui);
            assert_eq!(answer.get("active").is_some(), active);
            if active {
                assert_eq!(
                    answer["active"],
                    json!({"tools":[],"providers":[],"hooks":[]})
                );
            }
        }
    }

    async fn install(host: &PluginManager, id: &str, with_mode: bool) -> Installed {
        let mut grants = vec![
            "tool:lookup",
            "hook:afterTool",
            "provider:webSearch",
            "network:query",
        ];
        // 只有模式测试需要返回一个空决策。能力查询本身不需要执行插件、联网或凭据。
        let code = if with_mode {
            grants.push("hook:agentMode");
            let result = json!({"result":{}}).to_string();
            format!(
                r#"(data (i32.const 8192) {result:?})
                (func (export "run") (param i32 i32) (result i32)
                    i32.const 0 i32.const 8192 i32.const {n} memory.copy i32.const {n})"#,
                n = result.len()
            )
        } else {
            r#"(func (export "run") (param i32 i32) (result i32) unreachable)"#.to_owned()
        };
        let bytes = test_plugin_bundle(id, "1.0.0", &code, |manifest| {
            manifest["api"] = json!("^2.6");
            manifest["actions"] = json!([]);
            manifest["permissions"] = json!({
                "required":grants,"optional":["tool:hidden","hook:beforeModel"]
            });
            let params = json!({"type":"object","properties":{}});
            manifest["services"] = json!({
                "providers":[{"kind":"webSearch","op":1}],
                "hooks":[{"event":"afterTool","op":2},{"event":"beforeModel","op":3}],
                "routes":[{"id":"query","name":"查询","method":"GET","endpoint":"https://example.org/private"}],
                "settings":[{"id":"text","label":"名称","kind":"text","default":"private-setting"}],
                "tools":[
                    {"id":"lookup","name":"查询","description":"private-description","op":4,"parameters":params},
                    {"id":"hidden","name":"工具","description":"隐藏","op":5,"parameters":params}
                ]
            });
            if with_mode {
                manifest["services"]["hooks"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"event":"agentMode","op":6}));
            }
        });
        let preview = host
            .inspect(async { Ok(bytes.clone()) }, "preview".into())
            .await
            .unwrap();
        host.install(
            async { Ok(bytes) },
            preview.digest,
            None,
            grants.into_iter().map(String::from).collect(),
            "install".into(),
        )
        .await
        .unwrap()
    }

    async fn choose_profile(host: &PluginManager, item: &Installed) {
        let providers: Vec<_> = ProviderKind::ALL
            .into_iter()
            .map(|kind| {
                json!({"kind":kind, "pluginId": (kind == ProviderKind::WebSearch).then_some(&item.manifest.id)})
            })
            .collect();
        let save = serde_json::from_value(json!({"op":"save","profile":{
            "name":"private-profile",
            "plugins":[{"id":item.manifest.id,"revision":item.revision}],
            "providers":providers
        }}))
        .unwrap();
        let saved = json!(host.change_profile("chat".into(), save).await.unwrap());
        let profile = &saved["profiles"][0];
        host.change_profile(
            "chat".into(),
            ProfileChange::Select {
                id: Some(profile["id"].as_str().unwrap().into()),
                revision: Some(profile["revision"].as_str().unwrap().into()),
                selection: saved["selection"].as_str().unwrap().into(),
            },
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn discovery_follows_the_profile_role_approval_and_original_revision() {
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(dir.path());
        let item = install(&manager, "demo.selected", false).await;
        install(&manager, "demo.excluded", false).await;
        choose_profile(&manager, &item).await;
        let (host, installed, bindings) = manager.scoped_extensions("chat").await.unwrap();
        let hooks = PluginHooks::new(&host, &installed);
        let mut registry = ToolRegistry::with_builtins();
        registry.register(Arc::new(super::super::web_search::WebSearchTool::new()));
        plugin_web::register_web_providers(&mut registry, &host, &installed, &bindings);
        plugin::register_plugin_tools(&mut registry, &host, &installed);
        let tool = plugin::plugin_tool_name("demo.selected", "lookup");
        assert_eq!(registry.plugin_tool_names(), [tool.as_str()]);
        let scope = Scope::new(&registry, &host, &hooks);
        let mut settings = AgentModeSettings::default();
        let result = scope.active(&settings).await;
        // 逐字段白名单。不能带出未选插件、未授权入口、设置、路由、文案、修订或选择令牌。
        assert_eq!(
            result,
            json!({
                "tools":[{"pluginId":"demo.selected","toolId":"lookup","tool":tool}],
                "providers":[{"pluginId":"demo.selected","kind":"webSearch","tool":"web_search"}],
                "hooks":[{"pluginId":"demo.selected","event":"afterTool"}]
            })
        );
        settings
            .tool_approval_levels
            .insert(tool, Disposition::Deny);
        let denied = scope.active(&settings).await;
        assert_eq!(denied["tools"], json!([]));
        assert_eq!(denied["providers"], result["providers"]);
        let dormant = PluginHooks::dormant(&host, &installed);
        assert_eq!(
            Scope::new(&registry, &host, &dormant)
                .active(&settings)
                .await["hooks"],
            json!([])
        );
        registry.limit_to_parent_tools(&[NAME.to_owned()].into_iter().collect());
        let child = Scope::new(&registry, &host, &hooks.for_child());
        let empty = json!({"tools":[],"providers":[],"hooks":[]});
        assert_eq!(child.active(&AgentModeSettings::default()).await, empty);
        registry.remove(NAME);
        bind(&mut registry, &host, &hooks);
        assert!(registry.get(NAME).is_none());
        manager
            .change(
                item.manifest.id,
                item.revision,
                Change::Disable,
                vec![],
                "disable".into(),
            )
            .await
            .unwrap();
        assert_eq!(scope.active(&AgentModeSettings::default()).await, empty);
    }

    #[tokio::test]
    async fn discovery_follows_each_request_mode_without_rebuilding_the_task() {
        use crate::agent::{context::meter::ToolSchema, task::AgentMode};
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(dir.path());
        let item = install(&manager, "demo.mode", true).await;
        choose_profile(&manager, &item).await;
        let (host, installed, bindings) = manager.scoped_extensions("chat").await.unwrap();
        let hooks = PluginHooks::new(&host, &installed);
        let mut registry = ToolRegistry::with_builtins();
        registry.register(Arc::new(super::super::web_search::WebSearchTool::new()));
        plugin_web::register_web_providers(&mut registry, &host, &installed, &bindings);
        plugin::register_plugin_tools(&mut registry, &host, &installed);
        let tool = plugin::plugin_tool_name("demo.mode", "lookup");
        let scope = Scope::new(&registry, &host, &hooks);
        let settings = AgentModeSettings::default();
        // 模式未完成决策时不应看到任何插件工具。
        assert_eq!(scope.active(&settings).await["tools"], json!([]));
        let (_tx, mut cancel) = tokio::sync::watch::channel(false);
        for (name, tools, providers) in [(tool.as_str(), 1, 0), ("web_search", 0, 1), (NAME, 0, 0)]
        {
            let schema = ToolSchema::new(
                registry
                    .definitions()
                    .into_iter()
                    .filter(|def| def.name == NAME || def.name == name)
                    .map(|def| crate::llm::provider::ToolDefinition {
                        name: def.name,
                        description: def.description,
                        parameters: def.parameters,
                    })
                    .collect(),
            );
            assert!(hooks
                .request_mode(&AgentMode::Agent, &schema, 1, &mut cancel)
                .await
                .is_ok());
            let result = scope.active(&settings).await;
            assert_eq!(result["tools"].as_array().unwrap().len(), tools);
            assert_eq!(result["providers"].as_array().unwrap().len(), providers);
        }
    }

    /// 沿实际任务入口检查。只挂临时插件库，不挂用户配置或模型，也不建立 SSH 会话。
    #[cfg(target_os = "windows")]
    #[test]
    fn discovery_via_task_registration_never_widens_plan_or_child_access() {
        use crate::agent::{
            extensions::{finish_registry, TaskExtensions},
            task::AgentMode,
        };
        use crate::config::settings::ExperimentalSettings;
        let dir = tempfile::tempdir().unwrap();
        let app = crate::test_app_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let host = PluginManager::new(dir.path());
        assert!(app.manage(host.clone()));
        let ctx = ToolContext::new(
            crate::ssh::connection::SshManager::new(),
            "unused",
            "chat",
            app.handle().clone(),
        )
        .with_agent_mode_settings(Arc::default());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let selected = install(&host, "demo.bound", false).await;
            host.select_provider(
                ProviderKind::WebSearch,
                String::new(),
                Some((&selected).into()),
            )
            .await
            .unwrap();
            let task = TaskExtensions::load(app.handle(), "chat", true)
                .await
                .unwrap()
                .unwrap();
            // 快照之后安装的扩展不能出现在现有任务中。
            install(&host, "demo.late", false).await;
            let limited = std::collections::HashSet::from([NAME.to_owned()]);
            let settings = ExperimentalSettings {
                enable_web_search: true,
                ..Default::default()
            };
            for (mode, role, task, role_tools, tools, hooks) in [
                (
                    AgentMode::Agent,
                    ToolAudience::Main,
                    task.clone(),
                    None,
                    1,
                    1,
                ),
                (
                    AgentMode::Plan,
                    ToolAudience::Main,
                    task.clone(),
                    None,
                    0,
                    1,
                ),
                (
                    AgentMode::Agent,
                    ToolAudience::Sub,
                    task.for_child(),
                    None,
                    0,
                    0,
                ),
                (
                    AgentMode::Agent,
                    ToolAudience::Sub,
                    task.for_child(),
                    Some(&limited),
                    0,
                    0,
                ),
            ] {
                let registry = if mode == AgentMode::Plan {
                    ToolRegistry::build_for_plan_mode(role, &[], &settings)
                } else {
                    ToolRegistry::build_mut_for_mode(role, &[], &settings)
                };
                let registry = finish_registry(registry, &mode, Some(&task), role_tools, true);
                let result = registry
                    .get(NAME)
                    .unwrap()
                    .execute(json!({"section":"active"}), &ctx)
                    .await
                    .unwrap();
                let value: Value = serde_json::from_str(&result.output).unwrap();
                assert_eq!(value["active"]["tools"].as_array().unwrap().len(), tools);
                assert_eq!(value["active"]["hooks"].as_array().unwrap().len(), hooks);
                assert_eq!(registry.get("web_search").is_some(), role_tools.is_none());
                if role_tools.is_none() {
                    assert_eq!(
                        value["active"]["providers"],
                        json!([
                            {"pluginId":"demo.bound","kind":"webSearch","tool":"web_search"}
                        ])
                    );
                } else {
                    assert_eq!(value["active"]["providers"], json!([]));
                }
                assert!(!result.output.contains("demo.late"));
            }
        });
    }
}
