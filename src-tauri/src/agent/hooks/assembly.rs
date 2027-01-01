//! 从正在发出的历史快照建立临时块。historyView 可读旧轮正文，contextAssembly
//! 只拿到块的形状。两者均只持有本次局部序号，不能用数据库或工具标识寻址。

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::watch;

use super::{intercepted, meter, transforms, HookEvent, LlmMessage, LoopOutcome, Plan, Projection};
use crate::agent::conversation_persister::ConversationPersister;
use crate::agent::hooks::{visible, Hooks};

#[cfg(test)]
#[path = "assembly_tests.rs"]
mod tests;

enum Block {
    Fixed(Range<usize>),
    Turn { index: usize, range: Range<usize> },
    Task(Range<usize>),
    Summary(Box<LlmMessage>),
    Reference(Box<LlmMessage>),
}

impl Block {
    fn protected(&self) -> bool {
        matches!(self, Self::Fixed(_) | Self::Task(_))
    }

    /// 这里的 index 每次都按当前视图重发。后一个插件拿不到前一个已删除的块。
    fn descriptor(&self, messages: &[LlmMessage], index: usize, group: usize) -> Value {
        let (kind, tokens) = match self {
            Self::Fixed(range) => ("fixed", meter::estimate_messages(&messages[range.clone()])),
            Self::Task(range) => ("task", meter::estimate_messages(&messages[range.clone()])),
            Self::Turn { range, .. } => {
                return json!({"index":index, "kind":"turn", "group":group,
                    "tokens":meter::estimate_messages(&messages[range.clone()])});
            }
            Self::Summary(message) => ("summary", meter::estimate_message(message)),
            Self::Reference(message) => ("reference", meter::estimate_message(message)),
        };
        json!({"index":index, "kind":kind, "tokens":tokens})
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewDecision {
    turns: Option<Vec<Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    index: usize,
    summary: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssemblyDecision {
    blocks: Option<Vec<SelectedBlock>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum SelectedBlock {
    Index(usize),
    Text(String),
}

pub(super) struct Layout(Vec<Block>);

// 插件可在很小的回包里提议许多段短文字。每段都要加真实来源，不能让长插件标识
// 被重复上万次而放大内存。原文计入既有回包上限，这里只计宿主额外分配的部分。
fn material(prefix: &str, text: &str, spare: &mut usize) -> Result<Box<LlmMessage>, LoopOutcome> {
    *spare = spare
        .checked_sub(prefix.len() + std::mem::size_of::<LlmMessage>())
        .ok_or_else(|| intercepted("插件增加的上下文分段过多，请合并后重试".into()))?;
    Ok(Box::new(LlmMessage::user(format!("{prefix}{text}"))))
}

impl Layout {
    pub(super) fn history(len: usize, plan: &Plan) -> Self {
        let mut blocks = Vec::new();
        let mut cursor = 0;
        // 旧版 keep 仍按原顺序裁剪，汇总文字放在第一段省略处。
        let mut summary = (!plan.summaries.is_empty()).then(|| plan.summaries.join("\n\n"));
        for (index, turn) in plan.turns.iter().enumerate() {
            if cursor < turn.range.start {
                blocks.push(Block::Fixed(cursor..turn.range.start));
            }
            if turn.keep {
                blocks.push(Block::Turn {
                    index,
                    range: turn.range.clone(),
                });
            } else if let Some(text) = summary.take() {
                blocks.push(Block::Summary(Box::new(LlmMessage::user(text))));
            }
            cursor = turn.range.end;
        }
        // 当前输入、插话、未完成的工具调用以及宿主补问全部算作同一个受保护块。
        // 已归档的锚点无法安全定位时，整段余下的消息锁定在原位。
        let end = plan.task_start.unwrap_or(len);
        if cursor < end {
            blocks.push(Block::Fixed(cursor..end));
        }
        if end < len {
            blocks.push(Block::Task(end..len));
        }
        Self(blocks)
    }

    pub(super) fn references(&mut self, context: Vec<String>, reference: Option<LlmMessage>) {
        self.0.extend(
            context
                .into_iter()
                .map(LlmMessage::user)
                .chain(reference)
                .map(|message| Block::Reference(Box::new(message))),
        );
    }

    pub(super) async fn history_view(
        &mut self,
        hooks: &Hooks,
        messages: &[LlmMessage],
        window: u64,
        persister: &ConversationPersister,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(), LoopOutcome> {
        let event = HookEvent::HistoryView;
        let Some(targets) = hooks.targets.get(&event) else {
            return Ok(());
        };
        for target in targets {
            let capacity = transforms::history_capacity(hooks, event, target, cancel).await?;
            let slots = self.0.iter().rev().map(|block| match block {
                Block::Turn { index, range } => Some((*index, &messages[range.clone()])),
                _ => None,
            });
            let (input, offered) = Plan::history_payload(event, slots, window, capacity, |turn| {
                if *cancel.borrow() {
                    return Err(LoopOutcome::Cancelled);
                }
                visible::messages(&persister.conv_db, &persister.conversation_id, turn, true)
            })?;
            let view: ViewDecision = hooks.control(target, event, input, cancel).await?;
            if let Some(selected) = view.turns {
                self.select(&target.id, selected, &offered)?;
            }
        }
        Ok(())
    }

    /// group 从最近一组起编号。不能把某轮移动到已压缩、未完成或未交出的内容另一侧。
    fn select(
        &mut self,
        plugin: &str,
        selected: Vec<Value>,
        offered: &HashMap<usize, usize>,
    ) -> Result<(), LoopOutcome> {
        let invalid = || {
            intercepted(format!(
                "插件 {plugin} 选择的历史轮次无效，请核对分组和摘要"
            ))
        };
        let mut eligible = HashMap::new();
        for block in &self.0 {
            if let Block::Turn { index, range } = block {
                if let Some(&group) = offered.get(index) {
                    eligible.insert(*index, (group, range.clone()));
                }
            }
        }
        let mut groups: HashMap<usize, Vec<Block>> = HashMap::new();
        let mut previous = usize::MAX;
        let prefix = format!("[插件 {plugin} 提供的历史概要]\n");
        let mut spare = crate::plugins::MAX_BUFFER_BYTES;
        for entry in selected {
            if !entry.is_object() || entry.get("summary").is_some_and(Value::is_null) {
                return Err(invalid());
            }
            let Selection { index, summary } =
                serde_json::from_value(entry).map_err(|_| invalid())?;
            let (group, range) = eligible.remove(&index).ok_or_else(invalid)?;
            if group > previous {
                return Err(invalid());
            }
            previous = group;
            let block = match summary {
                None => Block::Turn { index, range },
                Some(text) if !text.trim().is_empty() => {
                    Block::Summary(material(&prefix, &text, &mut spare)?)
                }
                _ => return Err(invalid()),
            };
            groups.entry(group).or_default().push(block);
        }
        let mut result = Vec::new();
        for block in self.0.drain(..) {
            if let Block::Turn { index, .. } = &block {
                if let Some(group) = offered.get(index) {
                    if let Some(slots) = groups.remove(group) {
                        result.extend(slots);
                    }
                    continue;
                }
            }
            result.push(block);
        }
        self.0 = result;
        Ok(())
    }

    pub(super) async fn assemble(
        &mut self,
        hooks: &Hooks,
        messages: &[LlmMessage],
        window: u64,
        persister: &ConversationPersister,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(), LoopOutcome> {
        let event = HookEvent::ContextAssembly;
        let Some(targets) = hooks.targets.get(&event) else {
            return Ok(());
        };
        if *cancel.borrow() {
            return Err(LoopOutcome::Cancelled);
        }
        // notice 及内部补问在消息流中同样是 user。仅凭角色不足以确认可移动轮次。
        let starts = self.0.iter().filter_map(|block| match block {
            Block::Turn { index, range } => Some((*index, &messages[range.start])),
            _ => None,
        });
        let movable = persister
            .conv_db
            .movable_turns(&persister.conversation_id, starts)
            .map_err(|_| intercepted("无法核对可组装的旧轮次，请重试".into()))?;
        self.protect(&movable);
        for target in targets {
            let capacity = transforms::history_capacity(hooks, event, target, cancel).await?;
            let input = self.input(messages, window, capacity)?;
            let decision: AssemblyDecision = hooks.control(target, event, input, cancel).await?;
            if let Some(blocks) = decision.blocks {
                self.arrange(&target.id, blocks)?;
            }
        }
        Ok(())
    }

    fn protect(&mut self, movable: &HashSet<usize>) {
        for block in &mut self.0 {
            if let Block::Turn { index, range } = block {
                if !movable.contains(index) {
                    *block = Block::Fixed(range.clone());
                }
            }
        }
    }

    /// 分段列表必须完整，不能截掉当前任务或固定区段。按实际序列化字节逐项计算，
    /// 达到缓冲区上限就停止，避免在手机上白白构造一份过大的 JSON。
    fn input(
        &self,
        messages: &[LlmMessage],
        window: u64,
        capacity: usize,
    ) -> Result<Value, LoopOutcome> {
        let mut input =
            json!({"event":HookEvent::ContextAssembly,"contextWindow":window,"blocks":[]});
        let too_small =
            || intercepted("插件输入容量不足，无法传递完整的上下文分段，请检查组合".into());
        let mut remaining = capacity
            .checked_sub(input.to_string().len())
            .ok_or_else(too_small)?;
        let mut group = 0;
        let mut blocks = Vec::new();
        for (index, block) in self.0.iter().enumerate() {
            let entry = block.descriptor(messages, index, group);
            let needed = entry.to_string().len() + usize::from(index != 0);
            remaining = remaining.checked_sub(needed).ok_or_else(too_small)?;
            group += usize::from(block.protected());
            blocks.push(entry);
        }
        input["blocks"] = Value::Array(blocks);
        Ok(input)
    }

    fn arrange(&mut self, plugin: &str, selected: Vec<SelectedBlock>) -> Result<(), LoopOutcome> {
        let invalid = || {
            intercepted(format!(
                "插件 {plugin} 组装的上下文无效，请保留固定区段和当前任务，旧轮次不能跨组移动"
            ))
        };
        if matches!(self.0.first(), Some(Block::Fixed(_)))
            && !matches!(selected.first(), Some(SelectedBlock::Index(0)))
        {
            return Err(invalid());
        }
        let mut required = Vec::new();
        let mut slots = Vec::with_capacity(self.0.len());
        for (index, block) in self.0.drain(..).enumerate() {
            if block.protected() {
                required.push(index);
            }
            slots.push((required.len(), Some(block)));
        }
        let mut group = 0;
        let prefix = format!("[插件 {plugin} 提供的参考资料]\n");
        let mut spare = crate::plugins::MAX_BUFFER_BYTES;
        for choice in selected {
            match choice {
                SelectedBlock::Index(index) => {
                    let (at, slot) = slots.get_mut(index).ok_or_else(invalid)?;
                    let block = slot.take().ok_or_else(invalid)?;
                    if block.protected() {
                        if required.get(group) != Some(&index) {
                            return Err(invalid());
                        }
                        group += 1;
                    } else if matches!(block, Block::Turn { .. }) && *at != group {
                        return Err(invalid());
                    }
                    self.0.push(block);
                }
                SelectedBlock::Text(text) if !text.trim().is_empty() => {
                    self.0
                        .push(Block::Reference(material(&prefix, &text, &mut spare)?));
                }
                SelectedBlock::Text(_) => return Err(invalid()),
            }
        }
        if group != required.len() {
            return Err(invalid());
        }
        Ok(())
    }

    /// 仅交换消息所有权。目标下标是完整排列，省略的历史按原顺序放到尾部供补图判断。
    /// 在所有组合生效后只换一次，退出时 Projection 反向撤销，不拷贝附件或回程票。
    pub(super) fn project(self, projection: &mut Projection<'_>) {
        let mut destinations = vec![usize::MAX; projection.source.len()];
        let mut next = 0;
        let mut previous = 0;
        for block in self.0 {
            match block {
                Block::Fixed(range) | Block::Turn { range, .. } | Block::Task(range) => {
                    projection.reordered |= range.start < previous;
                    previous = range.end;
                    for destination in &mut destinations[range] {
                        *destination = next;
                        next += 1;
                    }
                }
                Block::Summary(message) | Block::Reference(message) => {
                    projection.source.push(*message);
                    destinations.push(next);
                    next += 1;
                }
            }
        }
        projection.visible = next;
        for destination in &mut destinations {
            if *destination == usize::MAX {
                *destination = next;
                next += 1;
            }
        }
        for i in 0..destinations.len() {
            while destinations[i] != i {
                let j = destinations[i];
                projection.source.swap(i, j);
                projection.swaps.push((i, j));
                destinations.swap(i, j);
            }
        }
    }
}
