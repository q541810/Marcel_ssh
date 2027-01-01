//! 声明树由宿主渲染。只沿容器的 children 寻找按钮，文本、模板和子位置
//! 都不能给当前插件增加可调用的操作。安装校验和运行时查找使用同一条遍历路径。
use std::collections::HashSet;

use serde_json::Value;

#[path = "ui_widgets.rs"]
mod widgets;

use super::{
    has_visible_text, identifier, invalid, label, safe_text, valid_pointer, Action, Manifest,
    Result, UiContribution,
};

// 清单解析已限制总字节数和 JSON 嵌套层数。这里用显式栈避免占用手机线程栈。
fn walk(root: &Value, replacements: bool) -> impl Iterator<Item = (&Value, bool)> {
    let mut pending = vec![(root, false)];
    std::iter::from_fn(move || {
        let (node, display_only) = pending.pop()?;
        match node["kind"].as_str() {
            Some("stack" | "row") => {
                if let Some(children) = node["children"].as_array() {
                    pending.extend(children.iter().rev().map(|child| (child, display_only)));
                }
            }
            Some("component" | "outlet") if replacements => {
                if let Some(fallback) = node.get("fallback") {
                    pending.push((fallback, true));
                }
                if let Some(slots) = node["slots"].as_object() {
                    pending.extend(slots.values().map(|child| (child, true)));
                }
            }
            _ => {}
        }
        Some((node, display_only))
    })
}

// 即使清单未经校验，局部替换也不能为普通入口登记按钮或宿主操作。
fn nodes(root: &Value) -> impl Iterator<Item = &Value> {
    walk(root, false).map(|(node, _)| node)
}

pub(super) fn component_nodes(root: &Value) -> impl Iterator<Item = &Value> {
    walk(root, true)
        .map(|(node, _)| node)
        .filter(|node| node["kind"] == "component")
}

pub(super) fn has_action(root: &Value, action: &str) -> bool {
    nodes(root).any(|node| node["kind"] == "button" && node["action"].as_str() == Some(action))
}

pub(super) fn shared_nodes(root: &Value) -> impl Iterator<Item = &Value> {
    nodes(root).filter(|node| node["kind"] == "shared" || node.get("shared").is_some())
}

/// 只从宿主实际挂载的节点取值，不能通过表格行、正文或子位置声明额外的状态。
pub(super) fn store_keys(root: &Value) -> impl Iterator<Item = &str> {
    walk(root, true).filter_map(|(node, _)| match node["kind"].as_str() {
        Some("store") => node["key"].as_str(),
        Some("component") => node["store"].as_str(),
        Some("list" | "table" | "tree" | "chart") if node["from"] == "store" => {
            node["store"].as_str()
        }
        _ => None,
    })
}

pub(super) fn needs_29(root: &Value, new_parts: bool) -> bool {
    nodes(root).any(|node| node["kind"] == "pane" || (new_parts && node["kind"] == "native"))
}

pub(super) fn needs_28(root: &Value) -> bool {
    nodes(root).any(|node| {
        matches!(
            node["kind"].as_str(),
            Some("list" | "table" | "tree" | "chart" | "reset")
        ) || (node["kind"] == "button" && node.get("publish").is_some())
    })
}

pub(super) fn host_operations(root: &Value) -> impl Iterator<Item = &str> {
    nodes(root)
        .filter(|node| node["kind"] == "host")
        .filter_map(|node| node["operation"].as_str())
}

pub(super) fn states(root: &Value) -> impl Iterator<Item = &str> {
    nodes(root)
        .filter(|node| node["kind"] == "state")
        .filter_map(|node| node["signal"].as_str())
}

pub(super) fn check_nodes(c: &UiContribution, kind: &str, manifest: &Manifest) -> Result<()> {
    let actions = &manifest.actions;
    let page = c.view.is_some() || c.web.is_some();
    match kind {
        "entry" if c.inline.is_some() || !page => {
            return Err(invalid(
                "此界面位置只支持打开 view 或 web 页面，不能声明 inline",
            ));
        }
        "content" | "label" if c.inline.is_none() => {
            return Err(invalid("替换或包裹界面时须声明 inline 节点"));
        }
        "list" if c.inline.is_none() && !page => {
            return Err(invalid("界面入口须提供 inline、view 或 web"));
        }
        _ => {}
    }

    if let Some(root) = &c.inline {
        let native_slot = (c.mode.as_deref() == Some("replace")).then_some(c.slot.as_str());
        let tree = check_tree(root, actions, kind == "label", native_slot, None)?;
        // 面板保持独立的入口和授权，不能把其他页面（含子位置）借到工作区执行。
        // 可选面板允许只适配其中一端，另一端保留主区。
        for id in &tree.panes {
            if !manifest.ui.iter().any(|panel| {
                &panel.id == id
                    && super::ui::supports_pane(&c.slot, &panel.slot)
                    && manifest
                        .platforms
                        .iter()
                        .any(|p| c.supports(p) && panel.supports(p))
            }) {
                return Err(invalid(
                    "pane 只能在主工作区的 inline 中引用同一插件、同一平台的右侧或底部面板",
                ));
            }
        }
        if c.mode.as_deref() == Some("wrap") {
            if tree.content != 1 {
                return Err(invalid("包裹界面时须在 inline 中用一个 content 保留原内容"));
            }
        } else if tree.content != 0 {
            return Err(invalid("只有包裹界面的 inline 可以使用 content"));
        }
        if tree.opens && !page {
            return Err(invalid("open 按钮须有对应的 view 或 web 页面"));
        }
        if page && !tree.opens {
            return Err(invalid(
                "请在 inline 中添加 open 按钮，便于在手机和电脑上打开页面",
            ));
        }
        if tree.source
            && !matches!(
                c.slot.as_str(),
                "agent.message.body" | "agent.tool.body" | "agent.card"
            )
        {
            return Err(invalid(
                "只有消息正文、工具内容和会话卡片的 inline 可使用 source",
            ));
        }
    }
    for root in c.view.iter().chain(&c.narrow) {
        let tree = check_tree(root, actions, false, None, c.is_component().then_some(c))?;
        if tree.content != 0 || tree.opens || tree.source || !tree.panes.is_empty() {
            return Err(invalid(
                "view 页面不能引用宿主原内容、嵌入面板或再次打开自身",
            ));
        }
    }
    Ok(())
}

#[derive(Default)]
struct Tree {
    content: usize,
    opens: bool,
    source: bool,
    panes: HashSet<String>,
}

fn text(value: &Value) -> bool {
    value.as_str().is_some_and(|s| safe_text(s, true))
}

fn check_tree(
    root: &Value,
    actions: &[Action],
    label_only: bool,
    native_slot: Option<&str>,
    definition: Option<&UiContribution>,
) -> Result<Tree> {
    let mut tree = Tree::default();
    let mut components = super::ui::ComponentTree::new(definition);
    let mut fields = HashSet::new();
    let mut local_inputs = HashSet::new();
    let mut targets = HashSet::new();
    let mut slots = HashSet::new();
    let mut parts = HashSet::new();
    let mut publishes = false;
    let mut has_host_target = false;
    for (node, display_only) in walk(root, true) {
        let Some(kind) = node["kind"].as_str() else {
            return Err(invalid("界面节点必须是带有 kind 的对象"));
        };
        if label_only
            && !matches!(
                kind,
                "stack" | "row" | "text" | "title" | "badge" | "code" | "content"
            )
        {
            return Err(invalid(
                "模型名称只能放文字、布局和原内容，不能添加交互控件",
            ));
        }
        components.check_node(node, kind, display_only)?;
        let allowed: &[&str] = match kind {
            "component" => &[
                "id", "version", "props", "on", "slots", "fallback", "store", "path",
            ],
            "emit" => &["label", "event", "value"],
            "outlet" => &["id", "fallback"],
            "stack" | "row" => {
                if node["children"].as_array().is_none_or(Vec::is_empty) {
                    return Err(invalid("界面布局的 children 须为非空节点数组"));
                }
                &["children"]
            }
            "title" | "text" | "badge" | "code" => {
                if !text(&node["text"]) || !node["text"].as_str().is_some_and(has_visible_text) {
                    return Err(invalid(
                        "请检查界面文字节点的 text，不能留空或含有方向控制符",
                    ));
                }
                &["text"]
            }
            "button" => {
                if !node["action"]
                    .as_str()
                    .is_some_and(|id| actions.iter().any(|a| a.id == id))
                {
                    return Err(invalid("界面按钮的 action 须引用本插件已声明的手动操作"));
                }
                if !node.get("input").is_none_or(text) {
                    return Err(invalid("界面按钮的 input 须为文本"));
                }
                if let Some(channel) = node.get("publish") {
                    if !channel.as_str().is_some_and(identifier) {
                        return Err(invalid("请为按钮的 publish 填写有效的频道标识"));
                    }
                    publishes = true;
                }
                &["label", "action", "input", "publish"]
            }
            "reset" => &["label"],
            "shared" => &["key", "label"],
            "list" | "table" | "tree" | "chart" | "store" => {
                let allowed = widgets::validate(node, kind)?;
                tree.source |= node["from"] == "source";
                if let Some(field) = node["field"].as_str() {
                    targets.insert(field);
                }
                allowed
            }
            "state" => {
                if !node["signal"].as_str().is_some_and(super::ui::known_state) {
                    return Err(invalid("请在 state 节点的 signal 中填写受支持的状态名"));
                }
                &["signal"]
            }
            "host" => {
                let Some(target) = node["operation"]
                    .as_str()
                    .and_then(super::ui::host_operation_target)
                else {
                    return Err(invalid("请在 host 按钮的 operation 中填写受支持的宿主操作"));
                };
                has_host_target |= target != "local";
                if !node.get("input").is_none_or(text) {
                    return Err(invalid("宿主操作的 input 须为文本"));
                }
                if let Some(field) = node.get("field") {
                    let id = field
                        .as_str()
                        .ok_or_else(|| invalid("宿主操作的 field 须为输入框标识"))?;
                    targets.insert(id);
                }
                &["label", "operation", "input", "field"]
            }
            "input" | "toggle" | "select" => {
                let Some(id) = node["id"]
                    .as_str()
                    .filter(|id| identifier(id) && fields.insert(*id))
                else {
                    return Err(invalid("请检查表单字段 id，同一表单中的标识不能重复"));
                };
                if kind == "input" && node.get("shared").is_none() {
                    local_inputs.insert(id);
                }
                check_field(node, kind)?
            }
            "open" => {
                tree.opens = true;
                &["label"]
            }
            "slot" => {
                if !node["id"]
                    .as_str()
                    .is_some_and(|id| identifier(id) && slots.insert(id))
                {
                    return Err(invalid("请检查子位置 id，同一界面中的子位置标识不能重复"));
                }
                &["id"]
            }
            "content" => {
                tree.content += 1;
                &[]
            }
            "pane" => {
                if !node["id"]
                    .as_str()
                    .is_some_and(|id| identifier(id) && tree.panes.insert(id.to_owned()))
                {
                    return Err(invalid("请检查 pane 的面板入口 id，在同一布局中不能重复"));
                }
                &["id"]
            }
            // 同一个原生控件只有一份焦点、草稿或滚动状态，不允许重复挂载。
            // 原生控件不是表单字段，其 id 不进入 values，也不能作为 host.field 的目标。
            "native" => {
                if !node["id"].as_str().is_some_and(|id| {
                    native_slot.is_some_and(|slot| super::ui::known_native_part(slot, id))
                        && parts.insert(id)
                }) {
                    return Err(invalid(
                        "native 只能在替换位置的 inline 中引用该位置支持的原生控件，且不能重复",
                    ));
                }
                &["id"]
            }
            "source" => {
                tree.source = true;
                if !node
                    .get("path")
                    .is_none_or(|p| p.as_str().is_some_and(valid_pointer))
                {
                    return Err(invalid(
                        "source 的 path 须为 JSON Pointer，非空时以 / 开头，转义用 ~0 或 ~1",
                    ));
                }
                if !node
                    .get("format")
                    .is_none_or(|f| matches!(f.as_str(), Some("text" | "code" | "badge")))
                {
                    return Err(invalid("source 仅支持 text、code 或 badge 格式"));
                }
                &["path", "format"]
            }
            "output" => &[],
            "progress" => {
                if !node["value"].as_str().is_some_and(label) {
                    return Err(invalid("进度条的 value 须为非空文本或模板"));
                }
                &["label", "value"]
            }
            _ => return Err(invalid("此插件界面使用了当前接口不支持的节点")),
        };
        if allowed.contains(&"label") && !node["label"].as_str().is_some_and(label) {
            return Err(invalid("界面控件须有非空的单行 label"));
        }
        if node.as_object().is_some_and(|obj| {
            obj.keys()
                .any(|key| key != "kind" && !allowed.contains(&key.as_str()))
        }) {
            return Err(invalid("界面节点包含不支持的字段，请核对 kind 和对应属性"));
        }
    }
    components.finish()?;
    // 绑定宿主目标的表单可能保留仅准本次使用的原文。通知、菜单和打开页面不接触目标。
    if has_host_target && publishes {
        return Err(invalid(
            "含会话、终端或文件操作的表单不能发布共享结果，请在独立表单中使用 publish",
        ));
    }
    // 可先声明按钮再声明输入框。宿主原文和数据控件结果都不允许写入共享字段。
    if !targets.is_subset(&local_inputs) {
        return Err(invalid("field 须指向同一表单中未声明 shared 的文本输入框"));
    }
    Ok(tree)
}

fn check_field(node: &Value, kind: &str) -> Result<&'static [&'static str]> {
    let initial = node.get("initial");
    match kind {
        "input" => {
            if !initial.is_none_or(text)
                || !node.get("placeholder").is_none_or(text)
                || !node.get("multiline").is_none_or(Value::is_boolean)
            {
                return Err(invalid("输入框的初值和提示须为文本，multiline 须为布尔值"));
            }
            Ok(&[
                "id",
                "label",
                "placeholder",
                "initial",
                "multiline",
                "shared",
                "emit",
            ])
        }
        "toggle" => {
            if !initial.is_none_or(Value::is_boolean) {
                return Err(invalid("开关的 initial 须为布尔值"));
            }
            Ok(&["id", "label", "initial", "shared", "emit"])
        }
        _ => {
            let mut options = HashSet::new();
            if !node["options"].as_array().is_some_and(|items| {
                !items.is_empty()
                    && items
                        .iter()
                        .all(|v| v.as_str().is_some_and(|s| label(s) && options.insert(s)))
            }) || !initial.is_none_or(|v| v.as_str().is_some_and(|s| options.contains(s)))
            {
                return Err(invalid("下拉框选项须为不重复的非空文字，初值须在选项中"));
            }
            Ok(&["id", "label", "options", "initial", "shared", "emit"])
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::super::{
        parse,
        tests::{archive, manifest},
        Device,
    };
    use super::has_action;

    fn package_json(slot: &str, mut declaration: Value) -> String {
        let mut package = serde_json::to_value(manifest()).unwrap();
        declaration["slot"] = json!(slot);
        declaration["id"] = json!("demo");
        declaration["label"] = json!("演示");
        package["api"] = json!("^2.4");
        package["permissions"]["required"] = json!(["ui:demo"]);
        package["ui"] = json!([declaration]);
        package.to_string()
    }

    fn accepts(slot: &str, declaration: Value) -> bool {
        parse(&archive(package_json(slot, declaration).as_bytes())).is_ok()
    }

    #[test]
    fn data_widgets_require_28_on_both_platforms_and_only_registered_buttons_dispatch() {
        let widgets = [
            json!({"kind":"reset","label":"重置"}),
            json!({"kind":"button","label":"加载","publish":"stats","action":"echo"}),
            json!({"kind":"row","children":[{"kind":"list","label":"结果","channel":"stats","path":"/labels"}]}),
            json!({"kind":"table","label":"机器","columns":[{"key":"host","label":"名称"}],"field":"target","selectKey":"host"}),
            json!({"kind":"tree","label":"项目","data":[{"label":"测试","children":["一", "二"]}]}),
            json!({"kind":"chart","label":"数据","variant":"line","data":[1,-2,{"label":"三","value":0}]}),
            json!({"kind":"chart","label":"数据","variant":"bar","path":"/~0/~1"}),
        ];
        for widget in widgets {
            let view = json!({"kind":"stack","children":[widget,{"kind":"input","label":"目标","id":"target"}]});
            let package = package_json("app.workspace", json!({"view":view}));
            let mut manifest = parse(&archive(package.as_bytes())).unwrap().manifest;
            manifest.platforms = vec!["windows".to_owned(), "android".to_owned()];
            for platform in ["windows", "android"] {
                let current = Device {
                    platform,
                    ..Device::CURRENT
                };
                let old = Device {
                    api: "2.7.99",
                    ..current
                };
                assert!(manifest.check_for(current).is_ok(), "{widget}");
                assert!(manifest.check_for(old).is_err(), "{widget}");
            }
            assert_eq!(has_action(&view, "echo"), widget["kind"] == "button");
        }
    }

    #[test]
    fn source_widgets_only_display_the_original_inline_content() {
        let replace = |node: Value| json!({"mode":"replace","key":"lookup","inline":node});
        let chart = json!({"kind":"chart","label":"进度","from":"source","variant":"line","path":"/samples"});
        assert!(accepts("agent.tool.body", replace(chart.clone())));
        assert!(!accepts("app.workspace", json!({"view":chart})));
        assert!(!accepts("settings.inline", json!({"inline":chart})));
        for item in [
            json!({"kind":"tree","label":"列表","from":"source","data":["值"]}),
            json!({"kind":"list","label":"列表","from":"source","field":"target"}),
            json!({"kind":"list","label":"列表","from":"source","channel":"stats"}),
            json!({"kind":"table","label":"列表","from":"source","field":"target","selectKey":"x","columns":[{"key":"x","label":"项目"}]}),
            json!({"kind":"list","label":"列表","from":"host"}),
        ] {
            let node = json!({"kind":"stack","children":[item,{"kind":"input","label":"目标","id":"target"}]});
            assert!(!accepts("agent.tool.body", replace(node)), "{item}");
        }
    }

    #[test]
    fn data_cannot_register_actions_read_host_results_or_overwrite_other_forms() {
        let input = json!({"kind":"input","label":"目标","id":"target"});
        let columns = json!([{"key":"host","label":"名称"}]);
        for widget in [
            json!({"kind":"list","label":"结果","field":"missing"}),
            json!({"kind":"list","label":"结果","channel":"feed","field":"target"}),
            json!({"kind":"tree","label":"项目","data":[{"label":"一","children":["a",false]}]}),
            json!({"kind":"tree","label":"项目","data":[{"label":"一","kind":"button","action":"echo"}]}),
            json!({"kind":"tree","label":"结果","data":[],"path":"/items"}),
            json!({"kind":"list","label":"结果","path":"/oops~9"}),
            json!({"kind":"chart","label":"图","variant":"line","data":[{"label":"一","value":"NaN"}]}),
            json!({"kind":"chart","label":"图","variant":"pie"}),
            json!({"kind":"table","label":"标题","columns":[]}),
            json!({"kind":"table","label":"标题","columns":[columns[0], columns[0]]}),
            json!({"kind":"table","label":"标题","columns":columns,"selectKey":"host"}),
            json!({"kind":"table","label":"标题","columns":columns,"field":"target","selectKey":"private"}),
            json!({"kind":"reset","label":"清空","action":"echo"}),
            json!({"kind":"button","label":"更新","action":"echo","publish":"*"}),
        ] {
            let view = json!({"kind":"stack","children":[input,widget]});
            assert!(!accepts("app.workspace", json!({"view":view})), "{widget}");
        }
        let mut view = json!({"kind":"stack","children":[
            {"kind":"host","label":"读取","operation":"draft.read"},
            {"kind":"row","children":[{"kind":"button","label":"发布","action":"echo","publish":"preview"}]}
        ]});
        let actions = [super::Action {
            id: "echo".into(),
            name: "回声".into(),
            op: 1,
        }];
        for operation in ["draft.read", "chat.read", "terminal.inspect", "files.list"] {
            view["children"][0]["operation"] = json!(operation);
            assert!(super::check_tree(&view, &actions, false, None, None).is_err());
        }
        for operation in ["ui.notify", "ui.menu", "ui.open"] {
            view["children"][0]["operation"] = json!(operation);
            assert!(super::check_tree(&view, &actions, false, None, None).is_ok());
        }
    }

    #[test]
    fn native_parts_belong_to_one_replacement_and_are_never_form_fields() {
        let accepts_current = |slot: &str, declaration: Value| {
            let package = package_json(slot, declaration).replace("^2.4", "^2.7");
            parse(&archive(package.as_bytes())).is_ok()
        };
        let native = |id: &str| json!({"kind":"native","id":id});
        let replace = |inline: Value| json!({"mode":"replace","inline":inline});
        let composer = "agent.composer";
        let timeline = "agent.timeline";
        for (slot, first, second) in [
            (composer, "tools", "editor"),
            (timeline, "status", "messages"),
        ] {
            let layout = replace(json!({"kind":"stack","children":[
                native(first), {"kind":"row","children":[native(second)]}
            ]}));
            assert!(accepts_current(slot, layout.clone()));
            // 范围很宽的 ^2.4 仍要按实际声明拦截旧宿主。
            let bytes = archive(package_json(slot, layout).as_bytes());
            let old = Device {
                api: "2.6.9",
                ..Device::CURRENT
            };
            assert!(parse(&bytes).unwrap().manifest.check_for(old).is_err());
            assert!(!accepts_current(
                slot,
                replace(json!({"kind":"row","children":[
                    native(first), {"kind":"stack","children":[native(first)]}
                ]}))
            ));
            assert!(!accepts_current(
                slot,
                json!({"mode":"wrap","inline":{
                    "kind":"stack","children":[native(second), {"kind":"content"}]
                }})
            ));
            assert!(!accepts_current(
                slot,
                json!({"mode":"replace",
                    "inline":{"kind":"open","label":"打开"},"view":native(first)
                })
            ));
        }
        for id in ["messages", "send", "unknown", "__proto__"] {
            assert!(!accepts_current(composer, replace(native(id))));
        }
        assert!(!accepts_current(timeline, replace(native("editor"))));
        assert!(!accepts_current("agent.empty", replace(native("messages"))));
        assert!(!accepts_current(
            "plugin:other:part",
            json!({"inline":native("editor")})
        ));
        for node in [
            json!({"kind":"native"}),
            json!({"kind":"native","id":"editor","field":"raw"}),
            json!({"kind":"native","id":"editor","children":[
                {"kind":"button","label":"提交","action":"echo"}
            ]}),
        ] {
            assert!(!has_action(&node, "echo"));
            assert!(!accepts_current(composer, replace(node)));
        }
        let layout = replace(json!({"kind":"stack","children":[
            native("editor"),
            {"kind":"host","operation":"draft.read","field":"editor","label":"读取"}
        ]}));
        let mut package: Value = serde_json::from_str(&package_json(composer, layout)).unwrap();
        package["api"] = json!("^2.7");
        package["permissions"]["required"] = json!(["ui:demo", "host:draft.read"]);
        assert!(parse(&archive(package.to_string().as_bytes())).is_err());
    }

    #[test]
    fn inline_and_view_are_separate_forms_with_scoped_buttons() {
        let input = json!({"kind":"input","id":"work.topic","label":"主题",
                           "multiline":true,"initial":"一\n二","placeholder":"写点什么"});
        let inline = json!({"kind":"row","children":[input,{"kind":"open","label":"展开"}]});
        let page = json!({"kind":"stack","children":[
            {"kind":"title","text":"示例"},
            input,
            {"kind":"toggle","id":"enabled","label":"记录","initial":false},
            {"kind":"select","id":"style","label":"样式","options":["大","小"],"initial":"小"},
            {"kind":"row","children":[
                {"kind":"button","label":"提交","action":"echo","input":"{{values.work.topic}}"},
                {"kind":"progress","label":"完成比例","value":"{{result.percent}}"}
            ]},
            {"kind":"slot","id":"other"},
            {"kind":"code","text":"{{output}}"},
            {"kind":"output"}
        ]});
        assert!(accepts(
            "agent.input.left",
            json!({"inline":inline,"view":page})
        ));
        assert!(has_action(&page, "echo"));
        assert!(!has_action(&inline, "echo"));
        assert!(!has_action(&page, "other"));
        assert!(!has_action(&page, "ech"));
        // 未识别节点下的伪造按钮，或文字中的同名字段，都不构成操作声明。
        let hidden = json!({"kind":"text","action":"echo","children":[
            {"kind":"button","label":"提交","action":"echo"}
        ]});
        assert!(!has_action(&hidden, "echo"));
    }

    #[test]
    fn wraps_exactly_one_host_node_and_keeps_the_model_button_noninteractive() {
        let content = json!({"kind":"content"});
        let text = json!({"kind":"badge","text":"{{context.model}}"});
        let row = |children: Value| json!({"kind":"row","children":children});
        let wrap = |inline: Value| json!({"mode":"wrap","inline":inline});
        let model = "agent.model.label";
        assert!(accepts(model, wrap(row(json!([text, content])))));
        assert!(accepts(model, json!({"mode":"replace","inline":text})));
        assert!(!accepts(model, wrap(text.clone())));
        assert!(!accepts(model, wrap(row(json!([content, content])))));
        assert!(!accepts(model, json!({"mode":"replace","inline":content})));
        assert!(!accepts(model, json!({"mode":"replace","view":text})));
        let action = json!({"kind":"button","label":"执行","action":"echo"});
        let action_wrap = wrap(row(json!([content, action])));
        assert!(accepts("agent.message.body", action_wrap.clone()));
        assert!(!accepts(model, action_wrap));
        assert!(!accepts(
            model,
            wrap(row(json!([content,{"kind":"slot","id":"x"}])))
        ));
    }

    #[test]
    fn pages_have_an_entry_and_cannot_reopen_themselves() {
        let text = json!({"kind":"text","text":"示例"});
        let open = json!({"kind":"open","label":"打开"});
        let menu = "terminal.menu";
        let list = "app.status";
        assert!(accepts(menu, json!({"view":text})));
        assert!(!accepts(menu, json!({"inline":open,"view":text})));
        assert!(!accepts(menu, json!({"view":open})));
        assert!(!accepts(menu, json!({"view":{"kind":"content"}})));
        assert!(!accepts(list, json!({})));
        assert!(!accepts(list, json!({"inline":{"kind":"content"}})));
        assert!(!accepts(list, json!({"inline":open})));
        assert!(!accepts(list, json!({"inline":text,"view":text})));
        assert!(!accepts(
            list,
            json!({"inline":text,"view":text,"shortcut":"Alt+J"})
        ));
        assert!(accepts(
            list,
            json!({"inline":open,"view":text,"shortcut":"Alt+J"})
        ));
        assert!(accepts(
            list,
            json!({"inline":open,"web":{"html":"<b>示例</b>"}})
        ));
    }

    #[test]
    fn local_source_is_only_available_inline_on_message_and_tool_bodies() {
        let source = json!({"kind":"source","format":"badge","path":"/菜单/0/~01~1"});
        let replace = |node: Value| json!({"mode":"replace","inline":node});
        for slot in ["agent.tool.body", "agent.message.body"] {
            assert!(accepts(slot, replace(source.clone())));
            assert!(accepts(slot, replace(json!({"kind":"source"}))));
            assert!(accepts(
                slot,
                replace(json!({"kind":"source","path":"","format":"text"}))
            ));
            assert!(accepts(
                slot,
                replace(json!({"kind":"source","path":"/","format":"code"}))
            ));
            assert!(!accepts(
                slot,
                json!({
                    "mode":"replace","inline":{"kind":"open","label":"打开"},
                    "view":{"kind":"stack","children":[source]}
                })
            ));
        }
        for slot in ["files.preview", "agent.model.label"] {
            assert!(!accepts(slot, replace(source.clone())));
        }
        for slot in [
            "app.status",
            "agent.tool.after",
            "agent.message.after",
            "plugin:other:body",
        ] {
            assert!(!accepts(slot, json!({"inline":source})));
        }
        for path in [
            json!(null),
            json!(42),
            json!("field"),
            json!("/~"),
            json!("/x~2y"),
            json!("#/field"),
        ] {
            assert!(!accepts(
                "agent.tool.body",
                replace(json!({"kind":"source","path":path}))
            ));
        }
        for node in [
            json!({"kind":"source","format":"html"}),
            json!({"kind":"source","format":null}),
            json!({"kind":"source","action":"echo"}),
            json!({"kind":"source","children":[{"kind":"button","label":"提交","action":"echo"}]}),
        ] {
            assert!(!has_action(&node, "echo"));
            assert!(!accepts("agent.tool.body", replace(node)));
        }
    }

    #[test]
    fn rejects_ambiguous_or_malformed_nested_fields() {
        let select = |options: Value| {
            json!({"kind":"select","label":"选择","id":"name",
            "options":options,"initial":"一"})
        };
        for node in [
            json!(null),
            json!(["badge", "演示"]),
            json!({"kind":"row","children":[]}),
            json!({"kind":"stack","children":{}}),
            json!({"kind":"unknown"}),
            json!({"kind":"text","text":"\u{200b}"}),
            json!({"kind":"output","html":"额外字段"}),
            json!({"kind":"progress","label":"进度","value":20}),
            json!({"kind":"button","label":"确定","action":"unknown"}),
            json!({"kind":"button","label":"确定","action":"echo","input":null}),
            json!({"kind":"button","label":"确定\n取消","action":"echo"}),
            json!({"kind":"toggle","label":"是否","id":"yes","initial":1}),
            json!({"kind":"input","label":"输入","id":"__proto__"}),
            json!({"kind":"input","label":"输入","id":"name","multiline":"true"}),
            json!({"kind":"input","label":"输入","id":"name","placeholder":null}),
            select(json!([])),
            select(json!(["一", "一"])),
            select(json!(["二"])),
            json!({"kind":"row","children":[
                {"kind":"slot","id":"tools"},{"kind":"slot","id":"tools"}]}),
            json!({"kind":"stack","children":[
                {"kind":"input","id":"name","label":"输入"},
                {"kind":"row","children":[{"kind":"toggle","id":"name","label":"是否"}]}]}),
        ] {
            let view = json!({"kind":"row","children":[node]});
            assert!(!accepts("app.workspace", json!({"view":view})), "{node}");
        }
    }

    #[test]
    fn raw_json_cannot_hide_an_earlier_action_or_exceed_the_parser_depth() {
        let package = package_json(
            "app.workspace",
            json!({"view":{"kind":"button","label":"提交","action":"echo"}}),
        );
        assert!(parse(&archive(package.as_bytes())).is_ok());
        let duplicate =
            package.replace(r#""action":"echo""#, r#""action":"hidden","action":"echo""#);
        assert!(parse(&archive(duplicate.as_bytes())).is_err());
        let template = package_json("app.workspace", json!({"view":"tree"}));
        let too_deep = template.replace(
            r#""tree""#,
            &format!(
                "{}{}{}",
                r#"{"kind":"stack","children":["#.repeat(128),
                r#"{"kind":"output"}"#,
                "]}".repeat(128)
            ),
        );
        assert!(parse(&archive(too_deep.as_bytes())).is_err());
    }
}
