//! 记忆复盘可能把旧消息交给记忆插件的下游。只比较本次可触达的数据接收方，
//! 不让显示名、无关选择、同一账号下的普通设置改动清掉待处理消息。
use std::collections::{BTreeSet, HashMap, HashSet};

use rusqlite::Connection;

use super::{bindings, registry, ExchangeBinding, ExchangeKind, Installed, Result, Scope};

/// 发送插件、能力或事件、接收插件及其当前账号。没有下游时为空。
pub(in crate::plugins) type Reach = BTreeSet<(String, String, String, Option<String>)>;

#[derive(Default)]
struct Node {
    account: Option<String>,
    outgoing: Vec<(String, String)>,
    required_by: Vec<String>,
}

/// 写事务内按变更前后各取一次。多个会话组合只遍历内存里的有效连接。
#[derive(Default)]
pub(in crate::plugins) struct Impact(HashMap<String, Node>);

pub(in crate::plugins) fn impact(db: &Connection) -> Result<Impact> {
    let items = registry::exchange_items(db)?;
    Ok(Impact::new(&items, &bindings(db, &items, Scope::Backend)?))
}

impl Impact {
    /// bindings 已按实际授权、版本、修订及必需依赖完成匹配。一个订阅者若另有
    /// 缺失的必需项，它的订阅行本身仍可有版本，但运行时不会给它投递事件。
    pub(super) fn new(items: &[Installed], rows: &[ExchangeBinding]) -> Self {
        let mut nodes: HashMap<_, _> = items
            .iter()
            .filter(|item| item.services_available())
            .map(|item| {
                (
                    item.manifest.id.clone(),
                    Node {
                        account: item
                            .services
                            .as_ref()
                            .and_then(|s| s.active_account.clone()),
                        ..Node::default()
                    },
                )
            })
            .collect();
        // 保存协作选择时传入的设置列表还含界面组件，不能视为记忆复盘的数据去向。
        let backend = rows
            .iter()
            .filter(|row| row.kind != ExchangeKind::Component);
        for row in backend
            .clone()
            .filter(|r| r.required && r.revision.is_none())
        {
            nodes.remove(&row.consumer_id);
        }
        for row in backend.filter(|r| r.granted && r.revision.is_some()) {
            let Some(provider) = &row.plugin_id else {
                continue;
            };
            let consumer = &row.consumer_id;
            if !nodes.contains_key(consumer) || !nodes.contains_key(provider) {
                continue;
            }
            // 就绪依赖总是由选择者指向被选者，事件的数据方向则相反。
            if row.required {
                if let Some(node) = nodes.get_mut(provider) {
                    node.required_by.push(consumer.clone());
                }
            }
            let (source, target) = row.kind.direction(consumer, provider);
            if let Some(node) = nodes.get_mut(source) {
                node.outgoing
                    .push((format!("{}:{}", row.kind.as_str(), row.id), target.clone()));
            }
        }
        Self(nodes)
    }

    /// 组合排除一个伙伴时，它的所有必需上游都不可用。可选依赖则只移去这一条。
    fn excluded(&self, allowed: Option<&HashSet<String>>) -> HashSet<&str> {
        let mut excluded = HashSet::new();
        let Some(allowed) = allowed else {
            return excluded;
        };
        let mut pending: Vec<&str> = self
            .0
            .keys()
            .filter(|id| !allowed.contains(*id))
            .map(String::as_str)
            .collect();
        while let Some(id) = pending.pop() {
            if excluded.insert(id) {
                pending.extend(self.0[id].required_by.iter().map(String::as_str));
            }
        }
        excluded
    }

    pub(in crate::plugins) fn reach(&self, root: &str, allowed: Option<&HashSet<String>>) -> Reach {
        let mut reach = Reach::new();
        if self.0.get(root).is_none_or(|node| node.outgoing.is_empty()) {
            return reach;
        }
        let excluded = self.excluded(allowed);
        let mut pending = vec![root];
        let mut visited = HashSet::new();
        while let Some(source) = pending.pop() {
            if !visited.insert(source) || excluded.contains(source) {
                continue;
            }
            for (action, target) in &self.0[source].outgoing {
                if target == root || excluded.contains(target.as_str()) {
                    continue;
                }
                reach.insert((
                    source.into(),
                    action.clone(),
                    target.clone(),
                    self.0[target].account.clone(),
                ));
                pending.push(target);
            }
        }
        reach
    }
}
