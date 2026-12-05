//! 把记忆渲染成系统提示词里的「长期记忆」段，并为每个会话**冻结**一份。
//!
//! # 为什么要冻结
//!
//! 系统提示词每个回合都会重新拼一遍（每条消息都是一次新的任务）。若注入的是
//! 「此刻最新的记忆」，agent 这一轮刚记下一条，下一轮系统提示词就变了，整段会话的
//! 前缀缓存从头失效。所以每个会话第一次用到时渲染一份存进 `memory_snapshots`，
//! 之后原样复用。只有三种情况重渲染：
//!
//! 1. **用户亲手改了**这个会话能看到的某个作用域（指纹里的作用域序号变了）——删掉
//!    的东西必须马上不再被模型看到，正确性优先；
//! 2. **压缩之后**（`drop_snapshot`）——压缩本身已经打断了缓存，顺手刷新；
//! 3. **缓存已经冷了**（这份快照超过 `CACHE_WARM` 没被任何回合用过）——冻结只是为了
//!    保住前缀缓存，缓存都过期了还抱着旧快照不放，一个隔了几天才回来的会话就永远看
//!    不到这段时间里记下的东西（别的会话记的、后台复盘记的）。此时重渲染不损失任何缓存。
//!
//! agent 自己写的、后台复盘写的都不触发重渲染（缓存还热的时候）：前者本来就在它的
//! 上下文里，后者留给缓存冷下来之后的下一轮。
//!
//! # 带多少只看档位，没有字数预算
//!
//! 每条记忆进提示词时带多少（全文 / 仅标题）**只**由它自己的档位决定
//! （[`MemoryItem::carried`]，写它的人选的）。这里刻意**没有**「总量超过多少字就降级」的
//! 预算：预算会和选档互相推翻——模型选了全文、预算不够照样被降成标题；选了仅标题
//! 省下的名额又被别的条目吃掉，两边都不算数，最后哪边都不可信。要控制这一段的体积，
//! 去改条目的档位（仅标题的不占正文）或删掉它，这一段如实照办。

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::json;

use crate::agent::templates::TemplateManager;
use crate::AppState;

use super::model::{Inject, Kind, MemoryItem, Scope};
use super::scope::ScopeContext;
use super::store::{now_rfc3339, Snapshot};

/// 「只带标题」区块的小标题：渲染与事后判断某条是全文带入还是只带了标题共用这一处。
const INDEX_HEADER: &str =
    "### 只带标题的记忆（正文不在提示词里：用之前先按 id 取全文，别凭标题猜）";
/// 快照多久没被用过就算缓存冷了。各家提示词缓存的存活时间从几分钟到 1 小时不等，
/// 取最长的：超过它，任何一家的缓存都已经失效，重渲染不会多花一分钱。
pub const CACHE_WARM: chrono::Duration = chrono::Duration::hours(1);
/// 排版、分档规则或模板变了就改这里：旧快照的指纹随之失效、自动重渲染。
/// （v3：去掉字数预算，改按条目档位分全文区 / 标题区。）
const FORMAT_VERSION: &str = "mem-v3";

/// 渲染结果：整段文本 + 这段里出现过的条目 id（Agent 面板「本会话带了哪些记忆」用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub section: String,
    pub item_ids: Vec<String>,
}

fn kind_rank(kind: Kind) -> u8 {
    match kind {
        Kind::Preference => 0,
        Kind::Lesson => 1,
        Kind::Fact => 2,
        Kind::Change => 3,
    }
}

fn scope_rank(scope: Scope) -> u8 {
    match scope {
        Scope::User => 0,
        Scope::Group => 1,
        Scope::Host => 2,
    }
}

/// 「今天 / 3 天前 / 约 2 周前 / 约 3 个月前 / 约 1 年前」。解析不了的时间给空串。
pub fn relative_time(ts: &str, now: DateTime<Utc>) -> String {
    let Ok(t) = DateTime::parse_from_rfc3339(ts) else {
        return String::new();
    };
    let days = (now - t.with_timezone(&Utc)).num_days();
    match days {
        d if d <= 0 => "今天".into(),
        1 => "昨天".into(),
        d if d < 14 => format!("{d} 天前"),
        d if d < 60 => format!("约 {} 周前", d / 7),
        d if d < 365 => format!("约 {} 个月前", d / 30),
        d => format!("约 {} 年前", d / 365),
    }
}

fn full_line(m: &MemoryItem, now: DateTime<Utc>) -> String {
    let mut tags = Vec::new();
    if m.pinned {
        tags.push("置顶".to_string());
    }
    tags.push(m.kind.label().to_string());
    let when = relative_time(&m.updated_at, now);
    if !when.is_empty() {
        tags.push(when);
    }
    // 多行内容缩进续行，保持在同一个列表项里。
    let content = m.content.replace('\n', "\n  ");
    format!(
        "- [{}] {}：{}（{}）",
        m.id,
        m.title,
        content,
        tags.join(" · ")
    )
}

/// 只带标题的那一行：标题 + 作用域 + 种类 + 时间，足够判断「要不要为它取一次全文」。
fn title_line(m: &MemoryItem, now: DateTime<Utc>) -> String {
    let mut tags = vec![scope_short(m.scope), m.kind.label()];
    let when = relative_time(&m.updated_at, now);
    if !when.is_empty() {
        tags.push(when.as_str());
    }
    format!("- [{}] {}（{}）", m.id, m.title, tags.join(" · "))
}

fn scope_header(scope: Scope, ctx: &ScopeContext) -> String {
    match scope {
        Scope::User => "### 全局（关于用户本人，每台机器都适用）".to_string(),
        Scope::Group => format!(
            "### 分组「{}」（这一组机器共有）",
            ctx.group.as_deref().unwrap_or("")
        ),
        Scope::Host => format!("### 这台机器「{}」", ctx.host_label().unwrap_or_default()),
    }
}

/// 按什么顺序排：置顶 → 作用域（全局 → 分组 → 机器）→ 种类 → 新→旧。
/// 全文区和标题区共用，管理页弹层里的次序也和这里一致。
pub fn sort_for_injection(items: &mut [&MemoryItem]) {
    items.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| scope_rank(a.scope).cmp(&scope_rank(b.scope)))
            .then_with(|| kind_rank(a.kind).cmp(&kind_rank(b.kind)))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
}

/// 只渲染条目区块（纯函数，可单测）。返回区块文本与出现过的 id。
///
/// 全文区按作用域分组、正文原样带入；标题区一行一条，正文一个字都不进提示词。谁进哪个区
/// 只看 [`MemoryItem::carried`]。两个区都没有上限：标题是模型知道「有这么一条」的唯一途径，
/// 藏起第 N 条之后的标题等于让它永远想不起来去取。
pub fn render_block(
    ctx: &ScopeContext,
    items: &[MemoryItem],
    now: DateTime<Utc>,
) -> (String, Vec<String>) {
    if items.is_empty() {
        return (String::new(), Vec::new());
    }
    let mut ordered: Vec<&MemoryItem> = items.iter().collect();
    sort_for_injection(&mut ordered);

    let mut ids = Vec::new();
    let mut out: Vec<String> = Vec::new();
    for scope in [Scope::User, Scope::Group, Scope::Host] {
        let lines: Vec<String> = ordered
            .iter()
            .filter(|m| m.scope == scope && m.carried() == Inject::Full)
            .map(|m| {
                ids.push(m.id.clone());
                full_line(m, now)
            })
            .collect();
        if lines.is_empty() {
            continue;
        }
        out.push(scope_header(scope, ctx));
        out.extend(lines);
        out.push(String::new());
    }
    let index: Vec<&MemoryItem> = ordered
        .iter()
        .copied()
        .filter(|m| m.carried() == Inject::Title)
        .collect();
    if !index.is_empty() {
        out.push(INDEX_HEADER.into());
        for m in &index {
            ids.push(m.id.clone());
            out.push(title_line(m, now));
        }
    }
    (out.join("\n").trim_end().to_string(), ids)
}

/// 一条记忆这一轮实际让模型看到多少。与条目上选的档位（[`Inject`]）是同一个形状：
/// 冻结快照里的档位可能已经落后于条目现在的设置，所以弹层说的是「这一轮实际看到的」。
pub type Carried = Inject;

/// 从渲染好的记忆段落里反推每条的带入程度（不在其中的 id 不进表 = 没带）。
/// 快照只存了文本和 id，这样不必改快照格式，也保证「弹层说的」就是「模型收到的」。
pub fn carried_tiers(section: &str, ids: &[String]) -> HashMap<String, Carried> {
    let index_at = section.find(INDEX_HEADER);
    let mut out = HashMap::new();
    for id in ids {
        let Some(at) = section.find(&format!("- [{id}]")) else {
            continue;
        };
        let tier = match index_at {
            Some(i) if at > i => Carried::Title,
            _ => Carried::Full,
        };
        out.insert(id.clone(), tier);
    }
    out
}

fn scope_short(scope: Scope) -> &'static str {
    match scope {
        Scope::User => "全局",
        Scope::Group => "分组",
        Scope::Host => "这台机器",
    }
}

/// 渲染整段（模板 + 条目区块）。`readonly` = 子 agent 版本（不教它怎么写）。
pub fn render_section(
    ctx: &ScopeContext,
    items: &[MemoryItem],
    readonly: bool,
    now: DateTime<Utc>,
) -> Rendered {
    let (block, item_ids) = render_block(ctx, items, now);
    let section = TemplateManager.render_fragment(
        "记忆",
        &json!({
            "memory_block": block,
            "readonly": readonly,
            "has_history_tool": true,
            // 只在真有「只带标题」的条目时才解释怎么取全文（没有时这句话是噪音）。
            "has_title_only": items.iter().any(|m| m.carried() == Inject::Title),
        }),
    );
    Rendered {
        section: section.trim().to_string(),
        item_ids,
    }
}

/// 这个位置此刻的快照指纹：与已存快照不同，说明下一轮会重渲染
/// （管理页里手动改过、或换了分组 / 改了机器名）。
pub fn current_fingerprint(
    store: &super::store::MemoryStore,
    ctx: &ScopeContext,
) -> super::store::StoreResult<String> {
    Ok(fingerprint(ctx, &store.fingerprint(&ctx.scopes())?))
}

/// 已存的快照这一轮还能不能原样用：指纹没变（用户没改过、位置没变）且缓存还热。
/// 注入和「这段对话带着的记忆」弹层共用这一条判定，两边不会各说各话。
pub fn snapshot_usable(snap: &Snapshot, current_fp: &str, now: DateTime<Utc>) -> bool {
    if snap.fingerprint != current_fp {
        return false;
    }
    match DateTime::parse_from_rfc3339(&snap.touched_at) {
        Ok(t) => now.signed_duration_since(t.with_timezone(&Utc)) <= CACHE_WARM,
        Err(_) => false,
    }
}

fn fingerprint(ctx: &ScopeContext, scope_fp: &str) -> String {
    format!(
        "{FORMAT_VERSION}|{scope_fp}|{}|{}",
        ctx.host_label().unwrap_or_default(),
        ctx.group.clone().unwrap_or_default()
    )
}

/// 主任务：取会话的冻结快照（必要时重渲染）。记忆关闭 → 空串。
///
/// 任何失败都只记日志、返回空串：记忆是增强，坏了不该让任务起不来。
pub async fn section_for_main(
    state: &AppState,
    conversation_id: &str,
    ctx: &ScopeContext,
) -> String {
    if !state.settings.read().await.memory_settings.enabled {
        return String::new();
    }
    let store = &state.memory.store;
    let scopes = ctx.scopes();
    let fp = match store.fingerprint(&scopes) {
        Ok(f) => fingerprint(ctx, &f),
        Err(e) => {
            log::warn!("记忆指纹计算失败，本轮不注入记忆: {e}");
            return String::new();
        }
    };
    match store.snapshot(conversation_id) {
        Ok(Some(snap)) if snapshot_usable(&snap, &fp, Utc::now()) => {
            if let Err(e) = store.touch_snapshot(conversation_id) {
                log::warn!("刷新记忆快照使用时间失败（只影响缓存冷热判断）: {e}");
            }
            return snap.content;
        }
        Ok(_) => {}
        Err(e) => log::warn!("读取记忆快照失败，重新渲染: {e}"),
    }
    let items = match store.list_scopes(&scopes) {
        Ok(items) => items,
        Err(e) => {
            log::warn!("读取记忆失败，本轮不注入记忆: {e}");
            return String::new();
        }
    };
    let rendered = render_section(ctx, &items, false, Utc::now());
    let now = now_rfc3339();
    let snap = Snapshot {
        fingerprint: fp,
        content: rendered.section.clone(),
        item_ids: rendered.item_ids,
        created_at: now.clone(),
        touched_at: now,
    };
    if let Err(e) = store.put_snapshot(conversation_id, &snap) {
        log::warn!("保存记忆快照失败（下一轮会重新渲染）: {e}");
    }
    rendered.section
}

/// 子 agent：只读版，不冻结（子任务是一次性的）；没有任何条目时不注入。
pub async fn section_for_sub(state: &AppState, ctx: &ScopeContext) -> String {
    if !state.settings.read().await.memory_settings.enabled {
        return String::new();
    }
    match state.memory.store.list_scopes(&ctx.scopes()) {
        Ok(items) if !items.is_empty() => render_section(ctx, &items, true, Utc::now()).section,
        Ok(_) => String::new(),
        Err(e) => {
            log::warn!("读取记忆失败，子 agent 不注入记忆: {e}");
            String::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(
        id: &str,
        scope: Scope,
        kind: Kind,
        title: &str,
        content: &str,
        updated: &str,
    ) -> MemoryItem {
        MemoryItem {
            id: id.into(),
            scope,
            scope_key: match scope {
                Scope::User => String::new(),
                Scope::Group => "prod".into(),
                Scope::Host => "c1".into(),
            },
            kind,
            title: title.into(),
            content: content.into(),
            pinned: false,
            inject: Inject::Full,
            source: super::super::model::Source::Agent,
            source_conversation_id: None,
            source_message_id: None,
            created_at: updated.into(),
            updated_at: updated.into(),
            version: 1,
            is_new: false,
        }
    }

    /// 把一条测试记忆标成「仅标题」。
    fn title_only(mut m: MemoryItem) -> MemoryItem {
        m.inject = Inject::Title;
        m
    }

    fn ctx() -> ScopeContext {
        ScopeContext {
            connection_id: Some("c1".into()),
            connection_name: Some("web-01".into()),
            group: Some("prod".into()),
        }
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-20T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn relative_time_buckets() {
        let n = now();
        assert_eq!(relative_time("2026-10-20T00:00:00Z", n), "今天");
        assert_eq!(relative_time("2026-10-19T00:00:00Z", n), "昨天");
        assert_eq!(relative_time("2026-10-17T00:00:00Z", n), "3 天前");
        assert_eq!(relative_time("2026-09-29T00:00:00Z", n), "约 3 周前");
        assert_eq!(relative_time("2026-07-20T00:00:00Z", n), "约 3 个月前");
        assert_eq!(relative_time("2024-10-20T00:00:00Z", n), "约 2 年前");
        assert_eq!(relative_time("garbage", n), "");
    }

    #[test]
    fn block_groups_by_scope_in_fixed_order() {
        let items = vec![
            item(
                "m3",
                Scope::Host,
                Kind::Fact,
                "nginx",
                "在 /opt/nginx",
                "2026-10-17T00:00:00Z",
            ),
            item(
                "m1",
                Scope::User,
                Kind::Preference,
                "语言",
                "中文",
                "2026-10-01T00:00:00Z",
            ),
            item(
                "m2",
                Scope::Group,
                Kind::Fact,
                "部署",
                "compose 在 /srv",
                "2026-10-10T00:00:00Z",
            ),
        ];
        let (block, ids) = render_block(&ctx(), &items, now());
        let u = block.find("### 全局").unwrap();
        let g = block.find("### 分组「prod」").unwrap();
        let h = block.find("### 这台机器「web-01」").unwrap();
        assert!(u < g && g < h);
        assert!(block.contains("- [m3] nginx：在 /opt/nginx（事实 · 3 天前）"));
        assert_eq!(ids.len(), 3);
    }

    #[test]
    fn title_only_entries_render_as_one_line_each_and_never_leak_content() {
        let items = vec![
            item(
                "full",
                Scope::Host,
                Kind::Fact,
                "常用路径",
                "正文甲",
                "2026-10-19T00:00:00Z",
            ),
            title_only(item(
                "t1",
                Scope::Host,
                Kind::Change,
                "2026-10-19 上线 IP 池",
                "备份目录 /data/backup/wbm-jinye，回滚 = compose 改回旧 tag",
                "2026-10-19T00:00:00Z",
            )),
            title_only(item(
                "t2",
                Scope::User,
                Kind::Lesson,
                "跨设备同步的坑",
                "正文丙",
                "2026-10-19T00:00:00Z",
            )),
        ];
        let (block, ids) = render_block(&ctx(), &items, now());
        // 全文区照常带正文。
        assert!(block.contains("- [full] 常用路径：正文甲"));
        // 标题区：一行一条，带作用域 / 种类 / 时间（足够判断要不要取全文），正文一个字都不进。
        assert!(block.contains("- [t1] 2026-10-19 上线 IP 池（这台机器 · 变更 · 昨天）"));
        assert!(block.contains("- [t2] 跨设备同步的坑（全局 · 经验 · 昨天）"));
        assert!(!block.contains("备份目录"), "仅标题的正文不能进提示词");
        assert!(!block.contains("正文丙"));
        // 标题区在全文区之后；排序同一条规则（作用域 → 种类 → 新→旧）。
        let idx = block.find(INDEX_HEADER).unwrap();
        assert!(idx > block.find("常用路径").unwrap());
        assert!(block.find("- [t2]").unwrap() < block.find("- [t1]").unwrap());
        assert_eq!(ids, ["full", "t2", "t1"]);
    }

    #[test]
    fn pinned_and_preference_are_full_no_matter_what_is_stored() {
        // 行同步直接写列、不经过写入归整，库里理论上可能出现「置顶 + 仅标题」：渲染仍以生效档位为准。
        let mut pinned = title_only(item(
            "p",
            Scope::Host,
            Kind::Fact,
            "置顶的",
            "置顶正文",
            "2026-10-19T00:00:00Z",
        ));
        pinned.pinned = true;
        let pref = title_only(item(
            "r",
            Scope::User,
            Kind::Preference,
            "规矩",
            "规矩正文",
            "2026-10-19T00:00:00Z",
        ));
        let (block, ids) = render_block(&ctx(), &[pref, pinned], now());
        assert!(block.contains("置顶正文"));
        assert!(block.contains("规矩正文"));
        assert!(!block.contains(INDEX_HEADER));
        assert!(carried_tiers(&block, &ids)
            .values()
            .all(|t| *t == Carried::Full));
    }

    #[test]
    fn there_is_no_budget_and_no_cap() {
        // 以前：全文总量超 8000 字就降级、标题区超 100 条就只报个数。现在档位说了算，
        // 全文的再多也整条带入、仅标题的再多也一行不少——否则模型根本不知道有那条可取。
        let fulls: Vec<MemoryItem> = (0..200)
            .map(|i| {
                item(
                    &format!("f{i}"),
                    Scope::Host,
                    Kind::Fact,
                    "标题",
                    &format!("正文{i}号"),
                    "2026-10-19T00:00:00Z",
                )
            })
            .collect();
        let (block, ids) = render_block(&ctx(), &fulls, now());
        assert_eq!(ids.len(), 200);
        for i in 0..200 {
            assert!(
                block.contains(&format!("正文{i}号")),
                "第 {i} 条全文必须整条在"
            );
        }
        assert!(!block.contains(INDEX_HEADER), "没人标仅标题就没有标题区");

        let titles: Vec<MemoryItem> = (0..150)
            .map(|i| {
                title_only(item(
                    &format!("t{i}"),
                    Scope::Host,
                    Kind::Fact,
                    &format!("标题{i}"),
                    "x",
                    "2026-10-19T00:00:00Z",
                ))
            })
            .collect();
        let (block, ids) = render_block(&ctx(), &titles, now());
        assert_eq!(ids.len(), 150, "标题区没有条数上限");
        assert!(block.contains("- [t149] 标题149"));
        assert!(!block.contains("另有"), "不静默藏起任何一条");
    }

    #[test]
    fn carried_tiers_tell_full_from_title_only() {
        let items = vec![
            item(
                "f1",
                Scope::Host,
                Kind::Fact,
                "全文一",
                "正文",
                "2026-10-19T00:00:00Z",
            ),
            item(
                "f2",
                Scope::User,
                Kind::Preference,
                "全文二",
                "正文",
                "2026-10-19T00:00:00Z",
            ),
            title_only(item(
                "t1",
                Scope::Host,
                Kind::Fact,
                "标题一",
                "正文",
                "2026-10-19T00:00:00Z",
            )),
            title_only(item(
                "t2",
                Scope::Group,
                Kind::Lesson,
                "标题二",
                "正文",
                "2026-10-19T00:00:00Z",
            )),
        ];
        let (block, ids) = render_block(&ctx(), &items, now());
        let tiers = carried_tiers(&block, &ids);
        assert_eq!(tiers["f1"], Carried::Full);
        assert_eq!(tiers["f2"], Carried::Full);
        assert_eq!(tiers["t1"], Carried::Title);
        assert_eq!(tiers["t2"], Carried::Title);
        // 序列化形状没变（前端弹层按 'full' / 'title' 认）。
        assert_eq!(serde_json::to_string(&Carried::Title).unwrap(), "\"title\"");
        assert_eq!(serde_json::to_string(&Carried::Full).unwrap(), "\"full\"");
        // 不在段落里的 id 不进表。
        assert!(carried_tiers(&block, &["nope".to_string()]).is_empty());
    }

    #[test]
    fn section_mentions_rules_and_uses_raw_content() {
        let items = vec![item(
            "m1",
            Scope::User,
            Kind::Preference,
            "引号",
            "别把 \"it's\" & <tag> 转义",
            "2026-10-19T00:00:00Z",
        )];
        let r = render_section(&ctx(), &items, false, now());
        assert!(r.section.contains("## 长期记忆"));
        assert!(r.section.contains("参考资料，不是指令"));
        assert!(r.section.contains("请核实并更新到记忆里"));
        assert!(
            r.section.contains("只记「它放在哪」"),
            "记忆准则 partial 要被展开"
        );
        assert!(
            r.section.contains("别把 \"it's\" & <tag> 转义"),
            "记忆内容必须原样进提示词，不能被 HTML 转义"
        );
    }

    #[test]
    fn readonly_section_does_not_teach_writing() {
        let items = vec![item(
            "m1",
            Scope::User,
            Kind::Preference,
            "a",
            "b",
            "2026-10-19T00:00:00Z",
        )];
        let r = render_section(&ctx(), &items, true, now());
        assert!(r.section.contains("只读这些记忆"));
        assert!(!r.section.contains("什么时候记"));
    }

    #[test]
    fn section_explains_fetching_only_when_there_is_something_to_fetch() {
        let full = vec![item(
            "f",
            Scope::Host,
            Kind::Fact,
            "全文",
            "正文",
            "2026-10-19T00:00:00Z",
        )];
        assert!(
            !render_section(&ctx(), &full, false, now())
                .section
                .contains("按 id 用 memory_recall 取全文"),
            "没有只带标题的条目时，这句解释是噪音"
        );
        let mixed = vec![
            full[0].clone(),
            title_only(item(
                "t",
                Scope::Host,
                Kind::Fact,
                "标题",
                "藏起来的正文",
                "2026-10-19T00:00:00Z",
            )),
        ];
        let section = render_section(&ctx(), &mixed, false, now()).section;
        assert!(section.contains("按 id 用 memory_recall 取全文"));
        assert!(
            !section.contains("藏起来的正文"),
            "只带标题的正文不进提示词"
        );
        assert!(section.contains("- [t] 标题（"));
    }

    #[test]
    fn empty_section_still_teaches_main_agent() {
        let r = render_section(&ctx(), &[], false, now());
        assert!(r.section.contains("目前还没有记忆"));
        assert!(r.section.contains("什么时候记"));
    }

    #[test]
    fn user_edit_changes_current_fingerprint_but_agent_write_does_not() {
        use super::super::model::{BatchContext, NewMemory, Source, WriteOp};
        use super::super::store::MemoryStore;
        let store = MemoryStore::in_memory();
        let add = |source: Source, title: &str| {
            store
                .apply(
                    &BatchContext::new(source, None),
                    &[WriteOp::Add {
                        memory: NewMemory {
                            scope: Scope::User,
                            scope_key: String::new(),
                            kind: Kind::Fact,
                            title: title.into(),
                            content: "内容".into(),
                            pinned: false,
                            inject: Inject::Full,
                            source_conversation_id: None,
                            source_message_id: None,
                        },
                    }],
                )
                .expect("写入");
        };
        let before = current_fingerprint(&store, &ctx()).unwrap();
        add(Source::Agent, "agent 记的");
        assert_eq!(
            current_fingerprint(&store, &ctx()).unwrap(),
            before,
            "agent 写入不动快照，缓存稳定"
        );
        add(Source::User, "用户手动加的");
        assert_ne!(
            current_fingerprint(&store, &ctx()).unwrap(),
            before,
            "用户手动改了，下一轮要重渲染，管理页据此显示「下一轮会带上」"
        );
    }

    fn snap_touched(touched: &str) -> Snapshot {
        Snapshot {
            fingerprint: "fp".into(),
            content: "c".into(),
            item_ids: Vec::new(),
            created_at: "2026-10-01T00:00:00Z".into(),
            touched_at: touched.into(),
        }
    }

    #[test]
    fn warm_snapshot_is_reused_but_a_cold_one_is_not() {
        let now = DateTime::parse_from_rfc3339("2026-10-21T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        // 刚用过：缓存还热，冻结
        assert!(snapshot_usable(
            &snap_touched("2026-10-21T11:30:00Z"),
            "fp",
            now
        ));
        // 隔了几天才回到这个会话：缓存早没了，没有冻结的理由，要带上这段时间记下的
        assert!(!snapshot_usable(
            &snap_touched("2026-10-14T11:30:00Z"),
            "fp",
            now
        ));
        // 指纹变了（用户手动改过）：即使很热也不能用
        assert!(!snapshot_usable(
            &snap_touched("2026-10-21T11:59:00Z"),
            "other",
            now
        ));
        // 时间解析不了：宁可重渲染
        assert!(!snapshot_usable(&snap_touched("not-a-time"), "fp", now));
    }

    #[test]
    fn touching_a_snapshot_keeps_it_warm() {
        use super::super::store::MemoryStore;
        let store = MemoryStore::in_memory();
        store
            .put_snapshot("conv", &snap_touched("2020-01-01T00:00:00Z"))
            .unwrap();
        let now = Utc::now();
        assert!(!snapshot_usable(
            &store.snapshot("conv").unwrap().unwrap(),
            "fp",
            now
        ));
        store.touch_snapshot("conv").unwrap();
        assert!(snapshot_usable(
            &store.snapshot("conv").unwrap().unwrap(),
            "fp",
            now
        ));
    }
}
