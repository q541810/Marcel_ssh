use super::*;
use crate::agent::context::pairing;
use crate::llm::provider::{LlmRole, ToolCall};
use SelectedBlock::{Index, Text};

fn user(id: &str) -> LlmMessage {
    let mut message = LlmMessage::user(id);
    message.db_id = Some(id.to_owned());
    message
}

fn source() -> Vec<LlmMessage> {
    let mut call = LlmMessage::assistant("不要发送工具参数");
    call.tool_calls = Some(vec![ToolCall {
        id: "opaque".into(),
        name: "read_file".into(),
        arguments: json!({"path":"private"}),
    }]);
    call.provider_output = Some("ticket".into());
    let mut tool = LlmMessage::assistant("不要发送工具结果");
    tool.role = LlmRole::Tool;
    tool.tool_call_id = Some("opaque".into());
    tool.image_paths = Some(vec!["cache.png".into()]);
    vec![
        LlmMessage::system("保留角色"),
        LlmMessage::user("<compacted-summary>归档边界</compacted-summary>"),
        user("a"),
        call,
        tool,
        LlmMessage::assistant("答复 a"),
        user("b"),
        LlmMessage::assistant("答复 b"),
        user("c"),
        LlmMessage::assistant("答复 c"),
        user("task"),
        user("插话"),
    ]
}

fn layout(source: &[LlmMessage]) -> Layout {
    Layout::history(source.len(), &Plan::history(source, Some("task")))
}

#[test]
fn moves_whole_turns_once_and_restores_tickets_images_and_progress_on_drop() {
    let mut source = source();
    let before = serde_json::to_value(&source).unwrap();
    let ticket = source[3].provider_output.as_ref().unwrap().as_ptr();
    let image = source[4].image_paths.as_ref().unwrap()[0].as_ptr();
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        for mask in 0..8 {
            let mut order_plan = layout(&source);
            let keep = order.into_iter().filter(|index| mask & (1 << index) != 0);
            let mut selected = vec![Index(0), Text("开头参考".into())];
            selected.extend(keep.clone().map(|index| Index(index + 1)));
            selected.extend([Index(4), Text("结尾参考".into())]);
            order_plan.arrange("unit", selected).ok().unwrap();
            let mut projection = Projection::edited(&mut source, Vec::new(), "临时模式")
                .ok()
                .unwrap();
            order_plan.project(&mut projection);
            projection.add_engine_context("引擎附加".into());
            let mut checked = false;
            projection.ensure_plan(|_| {
                checked = true;
                Some("真实计划".into())
            });
            assert_eq!(checked, mask != 7 || order != [0, 1, 2]);
            let view = projection.messages();
            assert_eq!(view[0].content, "保留角色临时模式");
            assert!(view[1].content.contains("归档边界"));
            assert!(view[2].content.contains("开头参考") && view[2].role == LlmRole::User);
            let expected: Vec<_> = keep
                .map(|index| ["a", "b", "c"][index])
                .chain(["task", "插话"])
                .collect();
            let actual: Vec<_> = view.iter().filter_map(|m| m.db_id.as_deref()).collect();
            assert_eq!(actual, expected);
            assert_eq!(pairing::cut_balance(view).unwrap().last(), Some(&true));
            let tail = view.len() - usize::from(checked);
            assert!(view[tail - 2].content.contains("结尾参考"));
            assert_eq!(view[tail - 1].content, "引擎附加");
            let containing = if mask & 1 == 0 {
                projection.omitted()
            } else {
                view
            };
            let call = containing
                .iter()
                .position(|msg| msg.tool_calls.is_some())
                .unwrap();
            assert_eq!(
                containing[call].provider_output.as_ref().unwrap().as_ptr(),
                ticket
            );
            assert_eq!(
                containing[call + 1].image_paths.as_ref().unwrap()[0].as_ptr(),
                image
            );
            drop(projection);
            assert_eq!(serde_json::to_value(&source).unwrap(), before);
            assert_eq!(source[3].provider_output.as_ref().unwrap().as_ptr(), ticket);
            assert_eq!(source[4].image_paths.as_ref().unwrap()[0].as_ptr(), image);
        }
    }
}

#[test]
fn unverified_and_truncated_turns_are_neither_disclosed_nor_selected() {
    let source = source();
    let slots = layout(&source);
    let build = |capacity| {
        let slots = slots.0.iter().rev().map(|block| match block {
            Block::Turn { index, range } => Some((*index, &source[range.clone()])),
            _ => None,
        });
        Plan::history_payload(HookEvent::HistoryView, slots, 4096, capacity, |turn| {
            let mut result = vec![None; turn.len()];
            if turn[0].content != "b" {
                result[0] = Some(turn[0].content.clone());
            }
            Ok(result)
        })
        .ok()
        .unwrap()
    };
    let (input, offered) = build(usize::MAX);
    assert_eq!(offered, HashMap::from([(0, 1), (2, 0)]));
    assert_eq!(input["turns"][0]["group"], 1);
    assert_eq!(input["turns"][1]["group"], 0);
    let size = input.to_string().len();
    assert_eq!(build(size).0, input);
    let (partial, limited) = build(size - 1);
    assert_eq!(partial["truncated"], true);
    assert_eq!(limited, HashMap::from([(2, 0)]));
    assert!(partial.to_string().len() < size);
    for bad in [
        vec![json!({"index":1})],
        vec![json!({"index":2}), json!({"index":0})],
        vec![json!({"index":0}), json!({"index":0})],
        vec![json!({"index":0,"summary":null})],
        vec![json!({"index":0,"summary":" "})],
        vec![json!({"index":0,"role":"system"})],
        vec![json!([0, "假对象"])],
    ] {
        assert!(layout(&source).select("bad", bad, &offered).is_err());
    }
    let mut order = layout(&source);
    order.select("one", vec![], &limited).ok().unwrap();
    // 伪造历史输入也不能复活上一步已删掉的块。
    assert!(order
        .select("two", vec![json!({"index":2})], &offered)
        .is_err());
    let remaining = order.input(&source, 4096, usize::MAX).ok().unwrap();
    assert_eq!(remaining["blocks"].as_array().unwrap().len(), 4);
    let exact = remaining.to_string().len();
    assert_eq!(order.input(&source, 4096, exact).ok().unwrap(), remaining);
    assert!(order.input(&source, 4096, exact - 1).is_err());
}

#[test]
fn invalid_layout_cannot_erase_current_task_or_move_history_across_host_notices() {
    let source = source();
    let movable = HashSet::from([0, 2]);
    for invalid in [
        vec![],
        vec![Index(0), Index(2)],
        vec![Index(0), Index(4)],
        vec![Index(0), Index(4), Index(2)],
        vec![Index(0), Index(1), Index(1), Index(2), Index(4)],
        vec![Index(0), Index(3), Index(2), Index(4)],
        vec![Index(0), Index(2), Index(4), Index(3)],
        vec![Index(0), Index(2), Index(4), Index(5)],
        vec![Index(0), Index(2), Text("  ".into()), Index(4)],
        vec![Text("假冒系统".into()), Index(0), Index(2), Index(4)],
    ] {
        let mut order = layout(&source);
        order.protect(&movable);
        assert!(order.arrange("bad", invalid).is_err());
    }
    for value in [
        json!({"blocks":[{"role":"system","text":"伪造"}]}),
        json!({"blocks":[{"index":0,"text":"伪造"}]}),
        json!({"blocks":[{"index":null}]}),
        json!({"blocks":[[0]]}),
    ] {
        assert!(serde_json::from_value::<AssemblyDecision>(value).is_err());
    }
    let no_anchor = Layout::history(source.len(), &Plan::history(&source, None));
    assert!(matches!(&no_anchor.0[..], [Block::Fixed(range)] if range == &(0..source.len())));
}

#[test]
fn short_text_cannot_amplify_long_plugin_names_without_bound() {
    let mut layout = layout(&source());
    let mut selection = vec![Index(0), Index(4)];
    selection.extend((0..40).map(|_| Text("OK".into())));
    assert!(layout.arrange(&"x".repeat(32 * 1024), selection).is_err());
}
