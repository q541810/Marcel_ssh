//! 长期记忆的数据形状：作用域、条目、写入操作、操作日志、复盘提示行。
//!
//! 这里只有数据与校验，不碰数据库（见 `store.rs`）也不碰提示词（见 `inject.rs`）。

use serde::{Deserialize, Serialize};

/// 标题与正文的长度上限（按字符计）。工具、复盘、整理助手、设置页共用这一处。
///
/// 正文上限**跟着注入方式走**（[`content_limit`]）：全文带入的条目会进**每一次**请求的
/// 系统提示词，必须短；仅标题的不进提示词，长一点没关系。
pub const TITLE_MAX_CHARS: usize = 60;
/// 全文带入的正文上限。
pub const CONTENT_MAX_CHARS: usize = 600;
/// 仅标题的正文上限：细节只在被取回时才进上下文。
pub const TITLE_ONLY_CONTENT_MAX_CHARS: usize = 2000;

/// 搜索结果里长条目给模型看的头、尾各多少字（见 [`preview_content`]）。
pub const PREVIEW_HEAD_CHARS: usize = 200;
pub const PREVIEW_TAIL_CHARS: usize = 200;
/// 按 id 取全文一次最多取几条。
pub const GET_MAX_IDS: usize = 5;
/// 按 id 取全文一次的正文总字数上限（截断的意义就是把上下文占用量管住，取回也得有个顶）。
pub const GET_TOTAL_CHARS: usize = 12_000;

/// 注入方式：这条记忆进系统提示词时带多少。选哪种的判据在 `templates/memory/记忆准则.hbs`
/// （三处写入方共用那一个 partial），这里只有数据与校验。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Inject {
    /// 整条进每一次请求的系统提示词。
    #[default]
    Full,
    /// 系统提示词里只有一行标题，细节由模型用 `memory_recall` 取。
    Title,
}

impl Inject {
    pub fn as_str(self) -> &'static str {
        match self {
            Inject::Full => "full",
            Inject::Title => "title",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "full" => Some(Inject::Full),
            "title" => Some(Inject::Title),
            _ => None,
        }
    }
}

/// 这条正文上限是多少：全文带入 600，仅标题 2000。
pub fn content_limit(inject: Inject) -> usize {
    match inject {
        Inject::Full => CONTENT_MAX_CHARS,
        Inject::Title => TITLE_ONLY_CONTENT_MAX_CHARS,
    }
}

/// 实际生效的注入方式——**唯一判定处**。置顶的和偏好（规矩）永远是全文：前者是用户亲手
/// 要它「每次都看见」，后者漏掉半句就是违反用户的规矩。写入时按它归整、渲染时按它分行，
/// 所以库里存的 `inject` 恒等于实际生效的。
pub fn effective_inject(inject: Inject, pinned: bool, kind: Kind) -> Inject {
    if pinned || kind == Kind::Preference {
        Inject::Full
    } else {
        inject
    }
}

/// 降档被拦下时说的话：存储层的拒绝原因和 `memory` 工具给模型的提示是同一句。
pub const DEMOTION_WITHHELD_REASON: &str =
    "这条记忆是用户亲手记的，不要替他降成仅标题；要改请让用户在记忆管理页里改。";

/// 这次改动里的「降成仅标题」要不要拦下——**唯一判定处**，所有写入都过存储层的这一道
/// （会话里的 `memory` 工具只是提前判一次，好把原因告诉模型）。
///
/// 用户亲手记的条目，没有他点头不降：他写下来是要模型每次都看到的。所以只有用户发起的
/// 改动（管理页、整理助手、外部 MCP 客户端）能降它；会话里的 agent 与后台复盘不替他藏起来。
/// agent 自己记的条目谁都能改档。判的是「全文 → 仅标题」：本来就是仅标题的不算降。
pub fn demotion_withheld(entry: &MemoryItem, patch: &MemoryPatch, writer: Source) -> bool {
    patch.inject == Some(Inject::Title)
        && entry.carried() == Inject::Full
        && entry.source == Source::User
        && !writer.user_initiated()
}

/// 搜索结果里给模型看的正文。不超过全文上限的原样给（这么长的正文本来就能整条进提示词，
/// 省得模型为四五百字的条目再跑一趟）；更长的只给头尾各一段——先看到的是现象，最后管用的
/// 解法常在结尾，只给开头会让模型以为这条没结论。返回 (正文, 是否截断)。
pub fn preview_content(content: &str) -> (String, bool) {
    let n = content.chars().count();
    if n <= CONTENT_MAX_CHARS {
        return (content.to_string(), false);
    }
    let head: String = content.chars().take(PREVIEW_HEAD_CHARS).collect();
    let tail: String = content.chars().skip(n - PREVIEW_TAIL_CHARS).collect();
    (format!("{head}……{tail}"), true)
}

/// 记忆属于谁。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// 全局：关于用户这个人（偏好、习惯、禁忌），每台机器的对话都带。
    User,
    /// 一组机器的共性：键是连接的分组名。
    Group,
    /// 这台机器：键是 `SavedConnection.id`。
    Host,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::User => "user",
            Scope::Group => "group",
            Scope::Host => "host",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "user" => Some(Scope::User),
            "group" => Some(Scope::Group),
            "host" => Some(Scope::Host),
            _ => None,
        }
    }

    /// 给人（和模型）看的中文名。
    pub fn label(self) -> &'static str {
        match self {
            Scope::User => "全局",
            Scope::Group => "分组",
            Scope::Host => "这台机器",
        }
    }
}

/// 一个具体的作用域：类别 + 键（全局的键恒为空串）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeRef {
    pub scope: Scope,
    pub key: String,
}

impl ScopeRef {
    pub fn user() -> Self {
        Self {
            scope: Scope::User,
            key: String::new(),
        }
    }

    pub fn group(name: impl Into<String>) -> Self {
        Self {
            scope: Scope::Group,
            key: name.into(),
        }
    }

    pub fn host(connection_id: impl Into<String>) -> Self {
        Self {
            scope: Scope::Host,
            key: connection_id.into(),
        }
    }
}

/// 记忆的种类：决定注入时的排序，以及「会不会过期」的口吻。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// 偏好 / 规矩：「回复用中文」「重启服务前先问我」。
    Preference,
    /// 环境事实：「nginx 配置在 /opt/nginx」。
    Fact,
    /// 经验：踩过的坑与最后管用的解法。
    Lesson,
    /// 变更记录：对机器做过的改动（带日期）。
    Change,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Preference => "preference",
            Kind::Fact => "fact",
            Kind::Lesson => "lesson",
            Kind::Change => "change",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "preference" => Some(Kind::Preference),
            "fact" => Some(Kind::Fact),
            "lesson" => Some(Kind::Lesson),
            "change" => Some(Kind::Change),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Preference => "偏好",
            Kind::Fact => "事实",
            Kind::Lesson => "经验",
            Kind::Change => "变更",
        }
    }
}

/// 这次写入是谁发起的。
///
/// 它决定一件事：**改动要不要立刻打进已冻结的注入快照**（见 [`Source::user_initiated`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// 用户在记忆管理页手动改的。
    User,
    /// 对话中的 agent 经 `memory` 工具写的。
    Agent,
    /// 后台复盘写的。
    Reflection,
    /// 记忆管理页的整理助手写的（用户一句话发起）。
    Assistant,
    /// 外部 MCP 客户端或 `remote_subagent` 写入。没有对应的 GUI 对话，
    /// 但像用户改动一样立即刷新热快照：外部删除的东西下一轮不能继续出现。
    Mcp,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::User => "user",
            Source::Agent => "agent",
            Source::Reflection => "reflection",
            Source::Assistant => "assistant",
            Source::Mcp => "mcp",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "user" => Some(Source::User),
            "agent" => Some(Source::Agent),
            "reflection" => Some(Source::Reflection),
            "assistant" => Some(Source::Assistant),
            "mcp" => Some(Source::Mcp),
            _ => None,
        }
    }

    /// 用户亲手（或一句话让整理助手）做的改动：**立刻生效**，进行中的对话下一轮
    /// 就会重新渲染注入段 —— 删掉的东西必须马上不再被模型看到。
    ///
    /// agent 与复盘写的不算：它们不改已冻结的快照（agent 刚写的东西本来就在它的
    /// 上下文里；复盘的结果留给下一次会话），这样一段对话的系统提示词保持稳定，
    /// 前缀缓存不会因为「记了一条」就整段失效。
    pub fn user_initiated(self) -> bool {
        matches!(self, Source::User | Source::Assistant | Source::Mcp)
    }
}

/// 一条记忆。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryItem {
    pub id: String,
    pub scope: Scope,
    pub scope_key: String,
    pub kind: Kind,
    pub title: String,
    pub content: String,
    pub pinned: bool,
    /// 进系统提示词的方式。写入时已经按 [`effective_inject`] 归整过，所以它就是实际生效的；
    /// `#[serde(default)]` 是为了读旧操作日志（撤销要拿改前的快照原样写回去）。
    #[serde(default)]
    pub inject: Inject,
    pub source: Source,
    pub source_conversation_id: Option<String>,
    pub source_message_id: Option<String>,
    /// RFC3339。
    pub created_at: String,
    pub updated_at: String,
    /// 每次改动 +1；整理助手 / 设置页带它做乐观并发校验。
    pub version: i64,
    /// 管理页的「新」标记（后台复盘 / agent 写入后置位，用户看过即清）。
    pub is_new: bool,
}

impl MemoryItem {
    pub fn scope_ref(&self) -> ScopeRef {
        ScopeRef {
            scope: self.scope,
            key: self.scope_key.clone(),
        }
    }

    /// 这条记忆进系统提示词的方式（渲染、搜索结果标注都以它为准）。
    pub fn carried(&self) -> Inject {
        effective_inject(self.inject, self.pinned, self.kind)
    }

    /// 搜索结果里给模型看的正文，见 [`preview_content`]。
    pub fn preview(&self) -> (String, bool) {
        preview_content(&self.content)
    }
}

/// 新增一条记忆的请求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewMemory {
    pub scope: Scope,
    #[serde(default)]
    pub scope_key: String,
    pub kind: Kind,
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub inject: Inject,
    #[serde(default)]
    pub source_conversation_id: Option<String>,
    #[serde(default)]
    pub source_message_id: Option<String>,
}

/// 修改一条记忆（只改给了的字段）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryPatch {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub kind: Option<Kind>,
    /// 改作用域（整理助手「这条其实是全局的」）。
    #[serde(default)]
    pub scope: Option<ScopeRef>,
    #[serde(default)]
    pub pinned: Option<bool>,
    /// 改注入方式（全文 / 仅标题）。
    #[serde(default)]
    pub inject: Option<Inject>,
}

impl MemoryPatch {
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.content.is_none()
            && self.kind.is_none()
            && self.scope.is_none()
            && self.pinned.is_none()
            && self.inject.is_none()
    }

    /// 只给了档位，别的字段都没给。拦下一次「降成仅标题」时，这种改动就没有剩下可做的了。
    pub fn is_tier_only(&self) -> bool {
        self.inject.is_some()
            && MemoryPatch {
                inject: None,
                ..self.clone()
            }
            .is_empty()
    }
}

/// 一次写入里的一个操作。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum WriteOp {
    Add {
        #[serde(flatten)]
        memory: NewMemory,
    },
    Update {
        id: String,
        /// 给了就做乐观并发校验：与库里的版本不一致 → 整批失败（别人刚改过它）。
        #[serde(default)]
        expected_version: Option<i64>,
        #[serde(flatten)]
        patch: MemoryPatch,
    },
    Delete {
        id: String,
        #[serde(default)]
        expected_version: Option<i64>,
    },
}

/// 一批写入的身份：同一批共用一个 batch id（撤销「这一次」就是撤销这一批）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchContext {
    pub batch_id: String,
    pub source: Source,
    pub conversation_id: Option<String>,
}

impl BatchContext {
    pub fn new(source: Source, conversation_id: Option<String>) -> Self {
        Self {
            batch_id: format!("b_{}", uuid::Uuid::new_v4().simple()),
            source,
            conversation_id,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OpKind {
    Add,
    Update,
    Delete,
}

impl OpKind {
    pub fn as_str(self) -> &'static str {
        match self {
            OpKind::Add => "add",
            OpKind::Update => "update",
            OpKind::Delete => "delete",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "add" => Some(OpKind::Add),
            "update" => Some(OpKind::Update),
            "delete" => Some(OpKind::Delete),
            _ => None,
        }
    }
}

/// 操作日志的一行：改之前、改之后各一份完整快照（撤销就是把 before 写回去）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryOpRecord {
    pub id: i64,
    pub batch_id: String,
    pub memory_id: String,
    pub op: OpKind,
    pub before: Option<MemoryItem>,
    pub after: Option<MemoryItem>,
    pub source: Source,
    pub conversation_id: Option<String>,
    pub created_at: String,
    pub reverted: bool,
}

/// 对话里那一行「📝 记住 N 条」：挂在被复盘那段的最后一条消息之后。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReflectionNote {
    pub id: String,
    pub conversation_id: String,
    /// 被复盘那段的最后一条消息 id —— 前端把这一行渲染在它后面。
    pub anchor_message_id: String,
    pub batch_id: Option<String>,
    /// 第一次后台复盘：附带「这是什么、花多少、怎么关」的说明卡。
    pub intro: bool,
    pub created_at: String,
    /// 这一批里的操作（列出时联表填上；撤销过的也在，带 `reverted`）。
    #[serde(default)]
    pub ops: Vec<MemoryOpRecord>,
}

/// 校验失败的原因（直接给模型 / 用户看）。
pub type ValidationError = String;

/// 规整并校验标题与正文：去首尾空白、拒空、拒超长。
///
/// 超长**拒绝而不是截断**：截掉的那半句可能正是关键，模型拿到明确的错误会自己改短或拆开。
/// 正文上限跟着注入方式走（[`content_limit`]）：全文带入超长时把两条出路都写在错误里，
/// 模型不必猜——要么真的缩成结论，要么保留细节改成仅标题。
///
/// `inject` 传**实际生效的**（[`effective_inject`]）。
pub fn normalize_text(
    title: &str,
    content: &str,
    inject: Inject,
) -> Result<(String, String), ValidationError> {
    let title = title.trim().to_string();
    let content = content.trim().to_string();
    if title.is_empty() {
        return Err("标题不能为空".into());
    }
    if content.is_empty() {
        return Err("内容不能为空".into());
    }
    let tc = title.chars().count();
    if tc > TITLE_MAX_CHARS {
        return Err(format!(
            "标题太长（{tc} 字，上限 {TITLE_MAX_CHARS}）：标题是一眼能认出这条的短语"
        ));
    }
    let cc = content.chars().count();
    let limit = content_limit(inject);
    if cc > limit {
        return Err(match inject {
            Inject::Full => format!(
                "内容太长（{cc} 字，全文带入的上限 {limit} 字）：要么缩写成结论、保持全文带入；\
                 要么保留细节并改成仅标题（inject=title，上限 {TITLE_ONLY_CONTENT_MAX_CHARS} 字，\
                 细节由模型按需取回）。拿不准就选仅标题"
            ),
            Inject::Title => {
                format!("内容太长（{cc} 字，仅标题的上限 {limit} 字）：拆成几条，或只留结论")
            }
        });
    }
    Ok((title, content))
}

/// 校验作用域键：全局必须为空，分组 / 机器必须非空。
pub fn validate_scope(scope: Scope, key: &str) -> Result<(), ValidationError> {
    match scope {
        Scope::User if !key.is_empty() => Err("全局记忆不该带作用域键".into()),
        Scope::Group | Scope::Host if key.trim().is_empty() => {
            Err(format!("{}记忆缺少作用域键", scope.label()))
        }
        _ => Ok(()),
    }
}

/// 查重用的规整：小写、去掉空白与常见标点。
pub fn dedup_key(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && !is_punct(*c))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn is_punct(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(
            c,
            '，' | '。'
                | '、'
                | '：'
                | '；'
                | '！'
                | '？'
                | '（'
                | '）'
                | '「'
                | '」'
                | '“'
                | '”'
                | '‘'
                | '’'
                | '《'
                | '》'
                | '【'
                | '】'
                | '—'
                | '…'
                | '·'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_rejects_empty_and_too_long() {
        assert!(normalize_text("", "x", Inject::Full).is_err());
        assert!(normalize_text("x", "  ", Inject::Full).is_err());
        assert!(normalize_text(&"字".repeat(TITLE_MAX_CHARS + 1), "x", Inject::Full).is_err());
        assert!(normalize_text("x", &"字".repeat(CONTENT_MAX_CHARS + 1), Inject::Full).is_err());
        assert!(normalize_text(
            "x",
            &"字".repeat(TITLE_ONLY_CONTENT_MAX_CHARS + 1),
            Inject::Title
        )
        .is_err());
        assert_eq!(
            normalize_text("  标题 ", " 正文\n", Inject::Full).unwrap(),
            ("标题".to_string(), "正文".to_string())
        );
    }

    #[test]
    fn content_limit_follows_inject_and_the_error_names_both_ways_out() {
        let long: String = "字".repeat(CONTENT_MAX_CHARS + 1);
        // 同一段正文：全文带入放不下，仅标题放得下。
        let err = normalize_text("x", &long, Inject::Full).unwrap_err();
        assert!(err.contains("全文带入的上限"));
        assert!(
            err.contains("inject=title"),
            "错误里要写明另一条出路：{err}"
        );
        assert!(normalize_text("x", &long, Inject::Title).is_ok());
        // 刚好到上限的可以用。
        assert!(normalize_text(
            "x",
            &"字".repeat(TITLE_ONLY_CONTENT_MAX_CHARS),
            Inject::Title
        )
        .is_ok());
    }

    #[test]
    fn pinned_and_preference_are_always_full() {
        assert_eq!(
            effective_inject(Inject::Title, true, Kind::Fact),
            Inject::Full
        );
        assert_eq!(
            effective_inject(Inject::Title, false, Kind::Preference),
            Inject::Full
        );
        assert_eq!(
            effective_inject(Inject::Title, false, Kind::Fact),
            Inject::Title
        );
        assert_eq!(
            effective_inject(Inject::Full, true, Kind::Preference),
            Inject::Full
        );
    }

    #[test]
    fn only_the_user_can_demote_what_he_wrote_himself() {
        let mut entry = MemoryItem {
            id: "m1".into(),
            scope: Scope::Host,
            scope_key: "c1".into(),
            kind: Kind::Fact,
            title: "t".into(),
            content: "c".into(),
            pinned: false,
            inject: Inject::Full,
            source: Source::User,
            source_conversation_id: None,
            source_message_id: None,
            created_at: String::new(),
            updated_at: String::new(),
            version: 1,
            is_new: false,
        };
        let demote = MemoryPatch {
            inject: Some(Inject::Title),
            ..Default::default()
        };
        assert!(demote.is_tier_only());

        // 没有用户点头的两类写入（会话里的 agent、后台复盘）：拦。
        assert!(demotion_withheld(&entry, &demote, Source::Agent));
        assert!(demotion_withheld(&entry, &demote, Source::Reflection));
        // 用户发起的三类（管理页、整理助手、外部 MCP 客户端）：放行。
        assert!(!demotion_withheld(&entry, &demote, Source::User));
        assert!(!demotion_withheld(&entry, &demote, Source::Assistant));
        assert!(!demotion_withheld(&entry, &demote, Source::Mcp));

        // agent 自己记的条目，agent 能改档——不然它写长了就再也收不成全文。
        entry.source = Source::Agent;
        assert!(!demotion_withheld(&entry, &demote, Source::Agent));
        // 不是降档的改动不拦：升回全文、本来就是仅标题。
        entry.source = Source::User;
        let promote = MemoryPatch {
            inject: Some(Inject::Full),
            ..Default::default()
        };
        assert!(!demotion_withheld(&entry, &promote, Source::Agent));
        entry.inject = Inject::Title;
        assert!(!demotion_withheld(&entry, &demote, Source::Agent));

        // 带着别的字段一起来的，不算「只改档」。
        assert!(!MemoryPatch {
            inject: Some(Inject::Title),
            content: Some("新".into()),
            ..Default::default()
        }
        .is_tier_only());
        assert!(!MemoryPatch::default().is_tier_only());
    }

    #[test]
    fn inject_field_defaults_to_full_for_old_json() {
        // 旧操作日志里的快照没有 inject 这一列：撤销时读回来必须是「全文」。
        let item: MemoryItem = serde_json::from_value(serde_json::json!({
            "id": "m1", "scope": "user", "scopeKey": "", "kind": "fact",
            "title": "t", "content": "c", "pinned": false, "source": "user",
            "sourceConversationId": null, "sourceMessageId": null,
            "createdAt": "2026-01-01T00:00:00Z", "updatedAt": "2026-01-01T00:00:00Z",
            "version": 1, "isNew": false
        }))
        .unwrap();
        assert_eq!(item.inject, Inject::Full);
        let patch: MemoryPatch =
            serde_json::from_value(serde_json::json!({"inject": "title"})).unwrap();
        assert_eq!(patch.inject, Some(Inject::Title));
        assert!(patch.inject.is_some() && !patch.is_empty());
        let add: NewMemory = serde_json::from_value(serde_json::json!({
            "scope": "host", "kind": "fact", "title": "t", "content": "c"
        }))
        .unwrap();
        assert_eq!(add.inject, Inject::Full);
        assert_eq!(Inject::parse(" title "), Some(Inject::Title));
        assert_eq!(Inject::parse("everything"), None);
    }

    #[test]
    fn preview_keeps_short_content_whole_and_gives_head_and_tail_of_long() {
        let (short, cut) = preview_content(&"短".repeat(CONTENT_MAX_CHARS));
        assert!(!cut);
        assert_eq!(short.chars().count(), CONTENT_MAX_CHARS);
        // 头 + 尾 + 省略号，且顺序不乱：结尾（最后管用的解法）必须在。
        let long: String = format!(
            "{}{}{}",
            "头".repeat(300),
            "中".repeat(300),
            "尾".repeat(300)
        );
        let (preview, cut) = preview_content(&long);
        assert!(cut);
        assert!(preview.starts_with(&"头".repeat(PREVIEW_HEAD_CHARS)));
        assert!(preview.ends_with(&"尾".repeat(PREVIEW_TAIL_CHARS)));
        assert!(!preview.contains('中'), "中间省略");
        assert_eq!(
            preview.chars().count(),
            PREVIEW_HEAD_CHARS + PREVIEW_TAIL_CHARS + "……".chars().count()
        );
        // 省略号内是「头……尾」
        assert!(preview.contains("头……尾"));
    }

    #[test]
    fn scope_key_rules() {
        assert!(validate_scope(Scope::User, "").is_ok());
        assert!(validate_scope(Scope::User, "x").is_err());
        assert!(validate_scope(Scope::Host, "").is_err());
        assert!(validate_scope(Scope::Group, "prod").is_ok());
    }

    #[test]
    fn dedup_key_ignores_case_space_and_punct() {
        assert_eq!(dedup_key("Nginx 配置，位置"), dedup_key("nginx配置位置"));
        assert_ne!(dedup_key("nginx 配置"), dedup_key("nginx 日志"));
    }

    #[test]
    fn write_op_serde_shape() {
        let op: WriteOp = serde_json::from_value(serde_json::json!({
            "op": "update", "id": "m1", "content": "新内容", "expectedVersion": 3
        }))
        .unwrap();
        assert_eq!(
            op,
            WriteOp::Update {
                id: "m1".into(),
                expected_version: Some(3),
                patch: MemoryPatch {
                    content: Some("新内容".into()),
                    ..Default::default()
                }
            }
        );
        let add: WriteOp = serde_json::from_value(serde_json::json!({
            "op": "add", "scope": "host", "scopeKey": "c1", "kind": "fact",
            "title": "t", "content": "c"
        }))
        .unwrap();
        assert!(matches!(add, WriteOp::Add { .. }));
    }

    #[test]
    fn only_user_and_assistant_are_user_initiated() {
        assert!(Source::User.user_initiated());
        assert!(Source::Assistant.user_initiated());
        assert!(Source::Mcp.user_initiated(), "外部删改必须立即刷新热快照");
        assert!(!Source::Agent.user_initiated());
        assert!(!Source::Reflection.user_initiated());
    }

    #[test]
    fn mcp_source_roundtrip_is_not_misattributed() {
        assert_eq!(Source::Mcp.as_str(), "mcp");
        assert_eq!(Source::parse("mcp"), Some(Source::Mcp));
    }
}
