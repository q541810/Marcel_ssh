//! 本次进程内的运行记录。只接受宿主定义的分类和计数，不保存调用参数、
//! 返回值、错误详情或请求标识。模型流和多步服务均以整次操作为单位。
use std::collections::VecDeque;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{
    manager::blocking, registry, Device, ExtensionCall, HookEvent, Installed, PluginError,
    PluginManager, ProviderKind, Result,
};

const PER_REVISION: usize = 50;
const TOTAL: usize = 500;

#[derive(Serialize)]
pub struct PluginDiagnostics {
    catalog: serde_json::Value,
    compatible: bool,
    issue: Option<&'static str>,
    records: Vec<Record>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    at: i64,
    kind: Kind,
    elapsed_ms: u64,
    peak_bytes: Option<usize>,
    outcome: Outcome,
}

#[derive(Clone, Copy, Serialize)]
#[serde(transparent)]
pub(super) struct Kind(&'static str);

impl Kind {
    pub(super) const MANUAL: Self = Self("手动操作");
    pub(super) const UI: Self = Self("界面操作");
    pub(super) const MODEL: Self = Self("模型请求");
    pub(super) const MODELS: Self = Self("模型列表");
    pub(super) const CALL: Self = Self("插件间调用");
    pub(super) const EVENT: Self = Self("插件间事件");
    pub(super) const POINT: Self = Self("插件扩展点");
}

impl From<ExtensionCall<'_>> for Kind {
    fn from(call: ExtensionCall<'_>) -> Self {
        Self(match call {
            ExtensionCall::Catalog => "刷新扩展",
            ExtensionCall::Quota(_) => "额度查询",
            ExtensionCall::Automation(_) => "自动化",
            ExtensionCall::Job(..) => "长任务步骤",
            ExtensionCall::Tool(_) => "插件工具",
            ExtensionCall::Provider(kind) => match kind {
                ProviderKind::Memory => "长期记忆",
                ProviderKind::WebSearch => "联网搜索",
                ProviderKind::WebFetch => "读取网页",
                ProviderKind::ImageGeneration => "图片生成",
                ProviderKind::ConversationTitle => "对话标题",
                ProviderKind::HistorySummary => "历史摘要",
                ProviderKind::HistorySearch => "历史搜索",
                ProviderKind::FilePreview => "文件预览",
                ProviderKind::FileEdit => "文件编辑",
                ProviderKind::FileTransfer => "文件传输",
                ProviderKind::ModelRouting => "模型路由",
                ProviderKind::Notification => "通知",
                ProviderKind::TaskPolicy => "任务策略",
                ProviderKind::ToolSearchFiles => "替换文件搜索",
                ProviderKind::ToolReadFile => "替换文件读取",
                ProviderKind::ToolListDirectory => "替换目录列表",
                ProviderKind::ToolSystemInfo => "替换系统信息",
                ProviderKind::ToolConnectionInfo => "替换连接信息",
            },
            ExtensionCall::Hook(event) => match event {
                HookEvent::UserMessage => "发送前检查",
                HookEvent::BeforeModel => "请求模型前检查",
                HookEvent::BeforeTool => "调用工具前检查",
                HookEvent::AfterTool => "调用工具后通知",
                HookEvent::TaskFinished => "任务结束通知",
                HookEvent::ConversationEnd => "对话结束通知",
                HookEvent::AgentMode => "对话模式",
                HookEvent::AgentContext => "上下文选择",
                HookEvent::Workflow => "任务流程",
                HookEvent::PromptSections => "提示词调整",
                HookEvent::HistoryText => "历史正文",
                HookEvent::RequestTransform => "转换请求",
                HookEvent::ReplyTransform => "转换回复",
                HookEvent::ToolPlan => "工具计划",
                HookEvent::ToolResult => "工具结果",
                HookEvent::AgentDriver => "对话控制",
                HookEvent::ModelRequest => "请求控制",
                HookEvent::ReplyStream => "处理回复片段",
                HookEvent::ToolPolicy => "工具执行策略",
                HookEvent::ToolOutput => "处理指定工具的结果",
                HookEvent::AgentTeam => "多角色任务",
                HookEvent::AgentEngine => "任务引擎",
                HookEvent::HistoryView => "历史编排",
                HookEvent::ContextAssembly => "上下文组装",
                HookEvent::ToolRegistry => "工具编排",
                HookEvent::ToolChain => "顺序处理工具调用",
            },
        })
    }
}

#[derive(Clone, Copy, Serialize, PartialEq, Eq, Debug)]
pub(crate) enum Outcome {
    #[serde(rename = "成功")]
    Success,
    /// 插件已交回结果，外层业务还要检查本次结果能否使用。
    #[serde(rename = "已返回")]
    Returned,
    #[serde(rename = "已取消")]
    Cancelled,
    #[serde(rename = "数据无效")]
    Invalid,
    #[serde(rename = "不兼容")]
    Incompatible,
    #[serde(rename = "操作被拒绝")]
    Denied,
    #[serde(rename = "运行失败")]
    Runtime,
    #[serde(rename = "超出运行限制")]
    Limit,
    #[serde(rename = "状态已变化")]
    Conflict,
    #[serde(rename = "本机读写失败")]
    Storage,
    #[serde(rename = "服务请求失败")]
    Service,
    #[serde(rename = "服务超时")]
    Timeout,
}

impl From<&PluginError> for Outcome {
    fn from(error: &PluginError) -> Self {
        match error {
            PluginError::Invalid(_) => Self::Invalid,
            PluginError::Incompatible(_) => Self::Incompatible,
            PluginError::Denied(_) => Self::Denied,
            PluginError::Runtime(_) => Self::Runtime,
            PluginError::ModelNetwork => Self::Service,
            PluginError::ModelTimeout => Self::Timeout,
            PluginError::Limit(_) => Self::Limit,
            PluginError::Cancelled => Self::Cancelled,
            PluginError::Conflict => Self::Conflict,
            PluginError::Storage => Self::Storage,
        }
    }
}

// 标识没有固定长度。用分段摘要索引使每条记录的空间固定，且无法由任一
// 调用者把未经核对的字符串塞进记录。查询还要读库复核当前修订。
type Key = [u8; 32];

fn key(id: &str, revision: &str) -> Key {
    Sha256::new()
        .chain_update((id.len() as u64).to_le_bytes())
        .chain_update(id.as_bytes())
        .chain_update(revision.as_bytes())
        .finalize()
        .into()
}

#[derive(Default)]
pub(super) struct Diagnostics(Mutex<VecDeque<(Key, Record)>>);

impl Diagnostics {
    pub(super) fn start(self: &Arc<Self>, id: &str, revision: &str, kind: Kind) -> Trace {
        Trace {
            log: self.clone(),
            key: key(id, revision),
            kind,
            start: Instant::now(),
            peak: Peak::default(),
            outcome: None,
        }
    }

    fn push(&self, key: Key, record: Record) {
        let mut records = self.0.lock();
        records.push_front((key, record));
        if let Some((index, _)) = records
            .iter()
            .enumerate()
            .filter(|(_, (k, _))| k == &key)
            .nth(PER_REVISION)
        {
            records.remove(index);
        }
        records.truncate(TOTAL);
    }

    fn read(&self, key: Key, clear: bool) -> Vec<Record> {
        let mut records = self.0.lock();
        if clear {
            records.retain(|(k, _)| k != &key);
            Vec::new()
        } else {
            records
                .iter()
                .filter_map(|(k, record)| (k == &key).then_some(*record))
                .collect()
        }
    }
}

/// 初始化、各步骤及流式事件采样。暂停再恢复沿用同一个计数，子调用有独立计数。
/// WASM 为线性内存，JS 为堆估值，不包括宿主、解释器和网络开销。
#[derive(Clone, Default)]
pub(super) struct Peak(Arc<AtomicUsize>);

impl Peak {
    pub(super) fn sample(&self, bytes: usize) {
        self.0.fetch_max(bytes, Ordering::Relaxed);
    }
}

pub(super) struct Trace {
    log: Arc<Diagnostics>,
    key: Key,
    pub(super) kind: Kind,
    start: Instant,
    pub(super) peak: Peak,
    outcome: Option<Outcome>,
}

impl Trace {
    /// 模型会话可跨多次请求转换。保留更具体的插件错误，外层只回填模型终态。
    pub(super) fn stage<T>(&mut self, result: Result<T>) -> Result<T> {
        result.inspect_err(|error| self.outcome = Some(error.into()))
    }

    pub(super) fn complete(mut self, outcome: Outcome) {
        self.outcome.get_or_insert(outcome);
    }

    pub(super) async fn record<T>(
        mut self,
        run: impl Future<Output = Result<T>>,
        success: Outcome,
    ) -> Result<T> {
        let result = self.stage(run.await);
        self.complete(success);
        result
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        let peak = self.peak.0.load(Ordering::Relaxed);
        self.log.push(
            self.key,
            Record {
                at: chrono::Utc::now().timestamp_millis(),
                kind: self.kind,
                elapsed_ms: self.start.elapsed().as_millis() as u64,
                peak_bytes: (peak != 0).then_some(peak),
                // 外层取消会直接丢弃 Future，无法走到正常的结果交付。
                outcome: self.outcome.unwrap_or(Outcome::Cancelled),
            },
        );
    }
}

fn compatibility(
    db: &rusqlite::Connection,
    item: &Installed,
) -> Result<(bool, Option<&'static str>)> {
    // 复用安装时的完整校验。只把固定的处理建议交给页面，避免透出清单字段。
    if item.manifest.format_version == 0 {
        return Ok((false, Some("本机清单损坏，请重新导入或回退版本")));
    }
    if let Err(error) = item.manifest.check() {
        let reason = if !item
            .manifest
            .platforms
            .iter()
            .any(|p| p == Device::CURRENT.platform)
        {
            "插件未声明支持当前平台，请选择适合这台设备的版本"
        } else if matches!(error, PluginError::Incompatible(_)) {
            "当前应用版本、接口或权限不满足要求，请检查更新或更换兼容版本"
        } else {
            "插件声明无效，请重新导入或回退版本"
        };
        return Ok((false, Some(reason)));
    }
    if !registry::ui_archive_matches(db, item)? {
        return Ok((false, Some("插件包与安装记录不符，请重新导入")));
    }
    let issue = if item.needs_regrant {
        Some("授权记录无效，请重新授权")
    } else if item.problem.is_some() {
        Some("本机设置不可用，请在插件管理中核对")
    } else if !item.enabled {
        Some("插件已停用，需要运行时请先启用")
    } else {
        None
    };
    Ok((true, issue))
}

impl PluginManager {
    pub async fn diagnostics(
        &self,
        id: String,
        revision: String,
        clear: bool,
    ) -> Result<PluginDiagnostics> {
        let registry = self.registry.clone();
        let log = self.diagnostics.clone();
        blocking(move || {
            let (compatible, issue, records) = registry.with_db(|db| {
                let tx = db.transaction()?;
                let item = registry::current(&tx, &id)?
                    .filter(|item| item.revision == revision)
                    .ok_or(PluginError::Conflict)?;
                let (compatible, issue) = compatibility(&tx, &item)?;
                tx.commit()?;
                Ok((compatible, issue, log.read(key(&id, &revision), clear)))
            })?;
            Ok(PluginDiagnostics {
                catalog: super::capability_catalog(),
                compatible,
                issue,
                records,
            })
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{
        tests::{bundle_with, install_with_grants, ECHO},
        Change, ExtensionContext, ExtensionTarget, MODEL_PROVIDER,
    };
    use serde_json::json;

    #[test]
    fn logs_are_bounded_and_cleared_independently_by_plugin_and_revision() {
        let log = Arc::new(Diagnostics::default());
        for id in 0..=TOTAL {
            log.start(&id.to_string(), "a", Kind::UI)
                .complete(Outcome::Success);
        }
        assert_eq!(log.0.lock().len(), TOTAL);
        assert!(log.read(key("0", "a"), false).is_empty());
        assert_ne!(key("ab", "c"), key("a", "bc"));
        drop(log.start("first", "one", Kind::MANUAL));
        for i in 0..=PER_REVISION {
            let trace = log.start("first", "two", Kind::MANUAL);
            trace.peak.sample(i + 8);
            trace.peak.sample(1);
            trace.complete(Outcome::Success);
        }
        let records = log.read(key("first", "two"), false);
        assert_eq!(records.len(), PER_REVISION);
        assert_eq!(records[0].peak_bytes, Some(PER_REVISION + 8));
        assert_eq!(records.last().unwrap().peak_bytes, Some(9));
        assert!(log.read(key("first", "two"), true).is_empty());
        assert!(log.read(key("first", "two"), false).is_empty());
        assert_eq!(
            log.read(key("first", "one"), false)[0].outcome,
            Outcome::Cancelled
        );
        assert_eq!(log.read(key(&TOTAL.to_string(), "a"), false).len(), 1);
    }

    #[tokio::test]
    async fn manual_diagnostics_capture_traps_and_memory_without_retaining_content() {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let code = r#"(func (export "run") (param i32 i32) (result i32)
            i32.const 1 memory.grow drop
            local.get 1 i32.eqz if unreachable end
            local.get 1)"#;
        let id = "private.test";
        let bytes = bundle_with(id, "1.0.0", code, |_| {});
        let item = install_with_grants(&host, &bytes, vec![]).await.unwrap();
        let diagnostics = |clear| host.diagnostics(id.into(), item.revision.clone(), clear);
        assert!(diagnostics(false).await.unwrap().records.is_empty());
        let run = |action: &str, input: &str| {
            host.run(
                id.into(),
                item.revision.clone(),
                action.into(),
                input.into(),
                "private.request".into(),
            )
        };
        let secret = "private.content https://private.example.invalid/a";
        assert_eq!(run("execute", secret).await.unwrap().output, secret);
        assert!(matches!(
            run("execute", "").await,
            Err(PluginError::Runtime(_))
        ));
        assert!(matches!(
            run("private.action", secret).await,
            Err(PluginError::Denied(_))
        ));
        let report = diagnostics(false).await.unwrap();
        assert!(report.compatible && report.issue.is_none());
        assert_eq!(report.catalog["platform"], Device::CURRENT.platform);
        assert_eq!(report.records.len(), 3);
        assert_eq!(report.records[0].outcome, Outcome::Denied);
        assert_eq!(report.records[0].peak_bytes, None);
        assert_eq!(report.records[1].outcome, Outcome::Runtime);
        assert_eq!(report.records[1].peak_bytes, Some(3 * 65536));
        assert_eq!(report.records[2].outcome, Outcome::Success);
        assert_eq!(report.records[2].peak_bytes, Some(2 * 65536));
        let raw = serde_json::to_string(&report).unwrap();
        assert!(!raw.contains("private.") && !raw.contains(&item.revision));
        let row = &serde_json::to_value(report).unwrap()["records"][2];
        assert_eq!(row.as_object().unwrap().len(), 5);
        assert_eq!(row["kind"], "手动操作");
        assert!(row["at"].as_i64().unwrap() > 0 && row["elapsedMs"].is_number());
        assert_eq!(row["peakBytes"], 131072);
        assert_eq!(row["outcome"], "成功");
        assert!(diagnostics(true).await.unwrap().records.is_empty());
        assert!(diagnostics(false).await.unwrap().records.is_empty());
        run("execute", secret).await.unwrap();
        let next = host
            .change(
                id.into(),
                item.revision.clone(),
                Change::Disable,
                vec![],
                "off".into(),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            diagnostics(true).await,
            Err(PluginError::Conflict)
        ));
        let read = || host.diagnostics(id.into(), next.revision.clone(), false);
        let off = read().await.unwrap();
        assert!(off.compatible && off.issue.is_some() && off.records.is_empty());
        let other_platform = if Device::CURRENT.platform == "android" {
            "windows"
        } else {
            "android"
        };
        host.registry
            .with_db(|db| {
                db.execute(
                    "UPDATE plugins SET manifest=json_set(manifest, '$.platforms', json_array(?2)) WHERE id=?1",
                    [id, other_platform],
                )?;
                Ok(())
            })
            .unwrap();
        let wrong_platform = read().await.unwrap();
        assert!(!wrong_platform.compatible);
        assert!(wrong_platform.issue.unwrap().contains("当前平台"));
        host.registry
            .with_db(|db| {
                db.execute(
                    "UPDATE plugins SET archive=X'00', manifest=json_set(manifest, '$.platforms', json_array(?2)) WHERE id=?1",
                    [id, Device::CURRENT.platform],
                )?;
                Ok(())
            })
            .unwrap();
        let corrupt = read().await.unwrap();
        assert!(!corrupt.compatible && corrupt.issue.unwrap().contains("安装记录"));
    }

    #[tokio::test]
    async fn automation_cancellation_uses_a_single_record_without_error_text() {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let bytes = bundle_with("events", "1.0.0", ECHO, |m| {
            m["api"] = json!("^2.6");
            m["permissions"]["required"] = json!(["automation:private"]);
            m["services"] = json!({"automations":[{"id":"private","name":"自动化","event":"connected","op":3}]});
        });
        let item = install_with_grants(&host, &bytes, vec!["automation:private".into()])
            .await
            .unwrap();
        let target = ExtensionTarget::from(&item);
        let invoke = |error| {
            host.invoke_extension_checked(
                &target,
                ExtensionCall::Automation("private"),
                json!({"event":"connected"}),
                ExtensionContext::default(),
                Some(Box::pin(async move { Err(error) })),
            )
        };
        assert!(matches!(
            invoke(PluginError::Cancelled).await,
            Err(PluginError::Cancelled)
        ));
        let secret = "synthetic-error-text";
        assert!(invoke(PluginError::Invalid(secret.into())).await.is_err());
        let report = host
            .diagnostics("events".into(), item.revision, false)
            .await
            .unwrap();
        assert_eq!(report.records.len(), 2);
        assert_eq!(report.records[0].kind.0, "自动化");
        assert_eq!(report.records[0].outcome, Outcome::Invalid);
        assert_eq!(report.records[1].outcome, Outcome::Cancelled);
        let raw = serde_json::to_string(&report.records).unwrap();
        assert!(!raw.contains("private") && !raw.contains(secret));
    }

    #[tokio::test]
    async fn model_stream_is_recorded_once_after_completion_or_drop() {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let bytes = bundle_with("adapter", "1.0.0", ECHO, |m| {
            m["api"] = json!("^2.1");
            m["permissions"]["required"] = json!([MODEL_PROVIDER]);
            m["modelProvider"] = json!({"endpoint":"https://test.example.invalid/private","auth":"none",
                "modelsOp":2,"requestOp":3,"eventOp":4});
        });
        let item = install_with_grants(&host, &bytes, vec![MODEL_PROVIDER.into()])
            .await
            .unwrap();
        let session = || host.start_model("adapter", Some(&item.revision));
        let mut first = session().await.unwrap();
        first.request("private-prompt").await.unwrap();
        for _ in 0..70 {
            first.event("private-event").await.unwrap();
        }
        first.complete(Outcome::Timeout);
        let mut second = session().await.unwrap();
        second.models().await.unwrap();
        second.complete(Outcome::Success);
        drop(session().await.unwrap());
        let report = host
            .diagnostics("adapter".into(), item.revision, false)
            .await
            .unwrap();
        assert_eq!(report.records.len(), 3);
        assert_eq!(report.records[2].outcome, Outcome::Timeout);
        assert_eq!(report.records[1].kind.0, "模型列表");
        assert_eq!(report.records[0].outcome, Outcome::Cancelled);
        assert!(!serde_json::to_string(&report.records)
            .unwrap()
            .contains("private"));
    }
}
