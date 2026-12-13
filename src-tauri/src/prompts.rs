//! 提示词模板注册表与渲染：整份 agent 提示词、审批提示词、片段与多机段共用同一个
//! Handlebars 入口。
//!
//! 放在根层：它只认识 `templates/` 里的文本与传入的 JSON，不依赖 agent 的类型，
//! 所以记忆、多机这些领域模块能直接渲染自己的片段，不必反向依赖 agent。
//! 与 agent 类型相关的整份系统提示词组装仍在 `agent::templates::render_agent_prompt`。

use handlebars::Handlebars;
use serde_json::json;

/// 模板注册表的进程级缓存。两个构建函数的全部输入都是 `include_str!` 编译期
/// 常量、无任何运行时入参；此前 `render_agent_prompt`（每回合）与
/// 片段与审批渲染（每条 Jev 审批）每次调用都重建并重新编译
/// 整套模板，纯白付。Handlebars 渲染只走 `&self`，缓存后并发共享安全；
/// 构建器本身保持纯函数，测试照旧直测（见 `every_template_file_is_registered`）。
static AGENT_TEMPLATES: std::sync::OnceLock<Handlebars<'static>> = std::sync::OnceLock::new();
static APPROVAL_TEMPLATES: std::sync::OnceLock<Handlebars<'static>> = std::sync::OnceLock::new();

/// 全项目唯一的 Handlebars 实例创建点（agent / 审批两个 registry 都从这里来）。
///
/// 提示词不是 HTML，所以关掉默认的 HTML 转义：否则 `{{user_prompt}}`、
pub(crate) fn agent_registry() -> &'static Handlebars<'static> {
    AGENT_TEMPLATES.get_or_init(build_agent_registry)
}

pub(crate) fn approval_registry() -> &'static Handlebars<'static> {
    APPROVAL_TEMPLATES.get_or_init(build_approval_registry)
}

/// `{{this.label}}` 里的 `< > & " ' ` =` 会变成 `&lt;` 等实体，模型看到的是
/// 被污染的文本。新建 registry 一律走这里，别再直接 `Handlebars::new()`。
pub(crate) fn new_registry() -> Handlebars<'static> {
    let mut reg = Handlebars::new();
    reg.set_strict_mode(false);
    reg.register_escape_fn(handlebars::no_escape);
    reg
}

pub(crate) fn build_agent_registry() -> Handlebars<'static> {
    let mut reg = new_registry();
    let _ = reg.register_template_string("角色", include_str!("../templates/agent/角色.hbs"));
    let _ = reg.register_template_string("沟通", include_str!("../templates/agent/沟通.hbs"));
    let _ = reg.register_template_string("会话", include_str!("../templates/agent/会话.hbs"));
    let _ =
        reg.register_template_string("联网搜索", include_str!("../templates/agent/联网搜索.hbs"));
    let _ =
        reg.register_template_string("网页访问", include_str!("../templates/agent/网页访问.hbs"));
    let _ = reg.register_template_string("技能", include_str!("../templates/agent/技能.hbs"));
    let _ =
        reg.register_template_string("规划模式", include_str!("../templates/agent/规划模式.hbs"));
    let _ = reg.register_template_string("子agent", include_str!("../templates/agent/子agent.hbs"));
    let _ =
        reg.register_template_string("用户指令", include_str!("../templates/agent/用户指令.hbs"));
    let _ =
        reg.register_template_string("插件指令", include_str!("../templates/agent/插件指令.hbs"));
    let _ = reg.register_template_string("多机", include_str!("../templates/agent/多机.hbs"));
    // 系统指令类片段：不经 render_agent_prompt 组装，由各自的调用点用
    // `render_fragment` 渲染（子 agent 约束、压缩指令与前言、技能平台说明、
    // 可视化手机端规则）。
    let _ = reg.register_template_string(
        "子agent_只读",
        include_str!("../templates/agent/子agent_只读.hbs"),
    );
    let _ = reg.register_template_string(
        "子agent_执行",
        include_str!("../templates/agent/子agent_执行.hbs"),
    );
    // 子 agent 把情况交回主 agent 的行为规则（什么时候交回、先自己查什么）：partial，
    // 由 `子agent_只读` / `子agent_执行` 引用（本机子 agent 也走这两份）——规则只在这个
    // 文件里写一遍，`hand_back` 的工具描述只说它做什么。
    let _ = reg.register_template_string(
        "子agent_交回",
        include_str!("../templates/agent/子agent_交回.hbs"),
    );
    // 本机子 agent 的环境交代（目标机器 / shell 事实 / 残余进程收尾），与子
    // agent 约束段同路：`AgentSpec.prompt_extra` 注入，不走工具提示词段。
    let _ = reg.register_template_string(
        "本机Linux",
        include_str!("../templates/agent/本机Linux.hbs"),
    );
    let _ = reg.register_template_string(
        "本机子agent",
        include_str!("../templates/agent/本机子agent.hbs"),
    );
    let _ = reg.register_template_string(
        "压缩指令",
        include_str!("../templates/context/压缩指令.hbs"),
    );
    let _ = reg.register_template_string(
        "压缩前言",
        include_str!("../templates/context/压缩前言.hbs"),
    );
    let _ =
        reg.register_template_string("平台说明", include_str!("../templates/skill/平台说明.hbs"));
    let _ = reg.register_template_string(
        "可视化_移动端",
        include_str!("../templates/skill/可视化_移动端.hbs"),
    );
    // 长期记忆：「记忆」是 system prompt 段（由 `memory::inject` 渲染并冻结成
    // 会话快照，经 `AgentPromptVars.memory_section` 原样拼进来）；「复盘」「整理
    // 助手」是各自专用 LLM 调用的系统指令；「记忆准则」是三者共用的 partial
    // （记什么、不记什么、机密只记位置）—— 这条规则只在那一个文件里写。
    let _ =
        reg.register_template_string("记忆准则", include_str!("../templates/memory/记忆准则.hbs"));
    let _ = reg.register_template_string("记忆", include_str!("../templates/agent/记忆.hbs"));
    let _ = reg.register_template_string("复盘", include_str!("../templates/memory/复盘.hbs"));
    let _ =
        reg.register_template_string("整理助手", include_str!("../templates/memory/整理助手.hbs"));
    reg
}

pub(crate) fn build_approval_registry() -> Handlebars<'static> {
    let mut reg = new_registry();
    let _ = reg.register_template_string("审批", include_str!("../templates/approval/审批.hbs"));
    let _ = reg.register_template_string(
        "审批规划",
        include_str!("../templates/approval/审批规划.hbs"),
    );
    let _ =
        reg.register_template_string("审批Jev", include_str!("../templates/approval/审批Jev.hbs"));
    reg
}

/// 渲染任意已注册的提示词片段。给不经 `render_agent_prompt` 组装的那几段
/// 系统指令用（子 agent 约束、压缩指令与前言、技能平台说明），让它们的文本
/// 也留在 `templates/` 里，而不是散在 Rust 字符串常量中。
///
/// 与 `render_multi_host` 同款兜底：渲染失败只记日志并返回空串——
/// 一段提示词坏掉不该让整个任务起不来。
pub fn render_fragment(name: &str, ctx: &serde_json::Value) -> String {
    agent_registry().render(name, ctx).unwrap_or_else(|e| {
        log::warn!("模板 [{}] 渲染失败: {}", name, e);
        String::new()
    })
}

/// Render the base approval system prompt.
pub fn render_approval_base() -> String {
    approval_registry()
        .render("审批", &json!({}))
        .unwrap_or_default()
}

/// Render the plan-mode addition for the approval prompt.
///
/// 两个审批引擎共用这一份：它是纯约束描述、不含任何输出格式，所以既适合
/// 追加在 chat 引擎的 system prompt 后，也适合作为 Jev 的 `instructions` 追加段。
/// **不要再写第二份**——同一条「Plan 模式不得改系统」的规则只能有一个来源。
pub fn render_approval_plan() -> String {
    build_approval_registry()
        .render("审批规划", &json!({}))
        .unwrap_or_default()
}

/// Render the built-in `instructions` for the Jev approval engine.
///
/// Jev 不是 chat 模型：它没有 system prompt、不生成文本，判定的可选值由
/// Choice 的 `criteria` 定义，这里渲染的是「要判断什么」的问题本身。
/// 因此这份模板里**不得出现 JSON 输出格式说明**（那是 chat 引擎的事，
/// 对 Jev 只会变成噪音指令）。护栏测试 `approval_jev_template_has_no_json_format`。
pub fn render_approval_jev() -> String {
    build_approval_registry()
        .render("审批Jev", &json!({}))
        .unwrap_or_default()
}

/// Render the multi-host control section（动态机器清单 + 操作策略）。
/// `machines` = [{label: 展示名(含消歧后缀), status: "在线"|"离线，将自动连接"|"当前会话"}]
/// 由调用方（multi_host）收集数据；模板文本外置于 templates/agent/多机.hbs。
/// `can_transfer`：是否注入跨机文件中转说明（桌面或已绑定本机 Linux）。
pub fn render_multi_host(
    current_host: &str,
    machines: &[serde_json::Value],
    can_transfer: bool,
) -> String {
    let reg = agent_registry();
    reg.render(
        "多机",
        &json!({
            "current_host": current_host,
            "machines": machines,
            "can_transfer": can_transfer,
            "android_linux":cfg!(target_os="android"),
        }),
    )
    .unwrap_or_else(|e| {
        log::warn!("模板 [多机] 渲染失败: {}", e);
        String::new()
    })
}
