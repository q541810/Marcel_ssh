//! 生产 Agent 回路的本机脚本验证。
//!
//! 真实的 AgentManager / LlmManager / SSE 解析 / dispatcher / SQLite 全部保留，
//! 只把模型 HTTP 对端与命令 transport 换成可检查请求的脚本。不启动 WebView、
//! 只连接进程内 SSH 回环，不读写真实配置或密钥链。一个测试只建一个无窗口的 Wry 宿主，
//! 避免桌面 event loop 在多个并发测试间争用全局状态。
//! 本模块由 Windows 测试配置挂载；历史投影本身的跨平台契约另有独立测试。
//! 运行：`cargo test --lib scripted_production_loop -- --nocapture`。

#[path = "view_image_tests.rs"]
mod view_image_tests;

#[path = "interjection_tests.rs"]
mod interjection_tests;

#[path = "cancellation_tests.rs"]
mod cancellation_tests;

#[path = "hand_back_tests.rs"]
mod hand_back_tests;

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use tauri::{AppHandle, Listener, Manager};
use tokio::sync::{mpsc, watch};

use crate::agent::conversation::{ConversationDb, HistorySnapshot};
use crate::agent::conversation_persister::PromptOrigin;
use crate::agent::interaction::{AgentInteractionManager, AGENT_INTERACTION_EVENT};
use crate::agent::manager::{stop_task_cascade, AgentManager, AgentRole, AgentSpec};
use crate::agent::task::{AgentMode, AgentStatus, AgentTask, PlanItemStatus};
use crate::command_exec::executor::{ExecExit, ExecOutcome, ExecTransport};
use crate::command_exec::{CancelReason, CommandExecutionManager, CommandTicket};
use crate::config::settings::{AppSettings, NotificationSettings};
use crate::data::{DataChangeBus, DataSourceId, JsonStore};
use crate::error::AppError;
use crate::llm::registry::{ChannelConfig, LlmRegistry, ModelEntry, NetPolicy};
use crate::ssh::connection::SshManager;
use crate::ssh::known_hosts::KnownHostsStore;
use crate::AppState;

const DEADLINE: Duration = Duration::from_secs(15);
const MODEL_ID: &str = "scripted-model-entry";
const MODEL_NAME: &str = "scripted-model";
const COMMAND: &str = "Write-Output harness-probe";
const OUTPUT: &str = "harness-probe\n";
const PROMPT: &str = "运行一次检查并报告结果";
const FINAL_TEXT: &str = "检查结果是 harness-probe。";
const RELOAD_PROMPT: &str = "复用上轮检查结果继续总结";
const RELOAD_TEXT: &str = "已复用上轮检查结果，没有再次执行命令。";
const REASONING: &str = "scripted reasoning retained with the tool call";

type RequestCheck = Box<dyn Fn(&Value) -> Result<(), String> + Send + Sync>;

struct ModelStep {
    label: &'static str,
    check: RequestCheck,
    frames: Vec<Value>,
    /// Some(status) = 不回帧，直接以该 HTTP 状态码拒绝请求（首包前的 Probing
    /// 阶段失败；是否重试由 NetPolicy 的 max_retries / retry_http_statuses 决定）。
    error_status: Option<u16>,
    /// 帧发完后让 SSE 流带错误终止（首包已到达的 Streaming 阶段断流）。
    /// 生产客户端对这一档**从不重试**（`LlmError::is_retryable`），本类场景
    /// 专门断言断流后的历史无残留。
    abort_stream: bool,
}

#[derive(Default)]
struct ModelScript {
    steps: VecDeque<ModelStep>,
    requests: Vec<Value>,
    errors: Vec<String>,
    /// 并发闸门：命中判据的请求要等到闸门凑齐人数才回应（等不齐记一条错误）。
    /// 用来证明「这几个请求是同时在路上的」—— 顺序发的话第一个会一直等不到第二个。
    concurrency_gate: Option<ConcurrencyGate>,
}

/// 并发闸门：（哪些请求要被卡住，凑齐几个才放行的屏障）。
type ConcurrencyGate = (fn(&Value) -> bool, Arc<tokio::sync::Barrier>);

struct ScriptedModel {
    base_url: String,
    script: Arc<Mutex<ModelScript>>,
    server: tokio::task::JoinHandle<()>,
}

impl ScriptedModel {
    async fn start(steps: Vec<ModelStep>) -> Self {
        let script = Arc::new(Mutex::new(ModelScript {
            steps: steps.into(),
            ..Default::default()
        }));
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind scripted model on loopback");
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let router = Router::new()
            .route("/v1/chat/completions", post(scripted_completion))
            .with_state(script.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, router)
                .await
                .expect("scripted model server");
        });
        Self {
            base_url,
            script,
            server,
        }
    }

    fn assert_no_errors(&self) {
        let script = self.script.lock();
        assert!(
            script.errors.is_empty(),
            "model request mismatch: {:?}",
            script.errors
        );
    }

    fn assert_consumed(&self) {
        self.assert_no_errors();
        let script = self.script.lock();
        assert!(
            script.steps.is_empty(),
            "{} scripted model responses were never requested",
            script.steps.len()
        );
    }

    /// 已收到的全部请求（供跨步比对「重试是否重发了同一段历史」）。
    fn requests(&self) -> Vec<Value> {
        self.script.lock().requests.clone()
    }
}

impl Drop for ScriptedModel {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn scripted_completion(
    State(script): State<Arc<Mutex<ModelScript>>>,
    Json(request): Json<Value>,
) -> Response {
    let (frames, error_status, abort_stream, gate) = {
        let mut script = script.lock();
        script.requests.push(request.clone());
        let Some(step) = script.steps.pop_front() else {
            script.errors.push("unexpected extra model request".into());
            return (StatusCode::BAD_REQUEST, "unexpected extra model request").into_response();
        };
        if let Err(error) = (step.check)(&request) {
            let error = format!("{}: {}", step.label, error);
            script.errors.push(error.clone());
            return (StatusCode::BAD_REQUEST, error).into_response();
        }
        let gate = script
            .concurrency_gate
            .as_ref()
            .filter(|(matches, _)| matches(&request))
            .map(|(_, barrier)| (step.label, barrier.clone()));
        (step.frames, step.error_status, step.abort_stream, gate)
    };
    if let Some((label, barrier)) = gate {
        if tokio::time::timeout(Duration::from_secs(3), barrier.wait())
            .await
            .is_err()
        {
            script.lock().errors.push(format!(
                "{label}: 3 秒内没等到同批的其它请求 —— 这些请求是一个接一个发的，不是并行"
            ));
        }
    }
    if let Some(status) = error_status {
        // Probing 阶段失败：请求根本没进流，客户端按 NetPolicy 决定是否重试。
        return (
            StatusCode::from_u16(status).expect("valid scripted status"),
            "scripted probing failure",
        )
            .into_response();
    }
    // SSE 条目统一用 io::Error 作错误侧：正常结尾是 [DONE]，abort_stream 时
    // **延迟一拍**再以错误条目终止 —— hyper 立即 RST 会连客户端内核缓冲里
    // 已收到但未读取的帧一起冲掉，延迟保证客户端先消费到前面的帧。
    let items: Vec<Result<Event, std::io::Error>> = frames
        .into_iter()
        .map(|frame| Ok(Event::default().data(frame.to_string())))
        .collect();
    use futures::StreamExt as _;
    let tail: futures::stream::BoxStream<'static, Result<Event, std::io::Error>> = if abort_stream {
        Box::pin(futures::stream::once(async {
            tokio::time::sleep(Duration::from_millis(120)).await;
            Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "scripted mid-stream abort",
            ))
        }))
    } else {
        Box::pin(futures::stream::once(async {
            Ok(Event::default().data("[DONE]"))
        }))
    };
    let events = futures::stream::iter(items).chain(tail);
    Sse::new(events).into_response()
}

fn require(condition: bool, message: &str) -> Result<(), String> {
    condition.then_some(()).ok_or_else(|| message.to_string())
}

fn request_messages(request: &Value) -> Result<&Vec<Value>, String> {
    require(request["model"] == MODEL_NAME, "wrong model")?;
    require(request["stream"] == true, "streaming was disabled")?;
    let messages = request["messages"].as_array().ok_or("missing messages")?;
    require(
        messages.first().is_some_and(|m| m["role"] == "system"),
        "production system prompt is missing",
    )?;
    require(
        request["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|t| t["function"]["name"] == "local_bash")),
        "production local tool registry is missing",
    )?;
    Ok(messages)
}

fn text_frames(text: &str) -> Vec<Value> {
    vec![
        json!({"choices": [{"index": 0, "delta": {"role": "assistant", "content": text}, "finish_reason": null}]}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
    ]
}

fn tool_frames(call_id: &str, command: &str) -> Vec<Value> {
    let arguments = json!({"command": command, "description": "检查脚本回路"}).to_string();
    // 在 JSON 字符边界拆成两片，让真实 SSE 解析器负责重新组装工具参数。
    let split = arguments.find(",").expect("two arguments");
    vec![
        json!({"choices": [{"index": 0, "delta": {"role": "assistant", "reasoning_content": REASONING, "tool_calls": [{
            "index": 0, "id": call_id, "type": "function",
            "function": {"name": "local_bash", "arguments": &arguments[..split]}
        }]}, "finish_reason": null}]}),
        json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
            "index": 0, "function": {"arguments": &arguments[split..]}
        }]}, "finish_reason": null}]}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
    ]
}

#[derive(Default)]
struct ScriptedExec {
    commands: Mutex<Vec<String>>,
    /// 命令 → 预置输出。未登记的命令一律拒绝 —— 沙盒的全部意义就是
    /// 「无论模型说什么，真实命令都不会跑」。
    canned: Mutex<HashMap<String, String>>,
}

impl ScriptedExec {
    fn with_output(self, command: &str, output: &str) -> Self {
        self.canned
            .lock()
            .insert(command.to_string(), output.to_string());
        self
    }
}

#[async_trait]
impl ExecTransport for ScriptedExec {
    async fn exec(
        &self,
        ticket: &CommandTicket,
        _app: Option<&AppHandle>,
        _cancel: Option<&watch::Receiver<CancelReason>>,
    ) -> Result<ExecOutcome, AppError> {
        self.commands.lock().push(ticket.command.clone());
        if ticket.session_id != "local" {
            return Err(AppError::Agent("unexpected scripted session".into()));
        }
        let output = self
            .canned
            .lock()
            .get(ticket.command.as_str())
            .cloned()
            .ok_or_else(|| AppError::Agent("unexpected scripted command".into()))?;
        Ok(ExecOutcome::Completed {
            output,
            exit: ExecExit {
                code: Some(0),
                signal: None,
            },
        })
    }
}

pub(crate) fn isolated_test_state(dir: &Path) -> AppState {
    isolated_state(dir, "http://127.0.0.1:1", Arc::new(ScriptedExec::default()))
}

/// 构造完整但隔离的宿主状态。不走 AppState::new：它会初始化全局图片/私钥目录，
/// 而测试只需要当前临时 SQLite 和可替换的执行器，不能污染其他测试或真实设置。
fn isolated_state(dir: &Path, model_url: &str, exec: Arc<ScriptedExec>) -> AppState {
    isolated_state_with(
        dir,
        model_url,
        exec,
        NetPolicy {
            max_retries: 0,
            first_byte_timeout_secs: 5,
            ..Default::default()
        },
    )
}

/// 同上，但网络策略可定制（重试场景需要 max_retries ≥ 1）。
fn isolated_state_with(
    dir: &Path,
    model_url: &str,
    exec: Arc<ScriptedExec>,
    net_policy: NetPolicy,
) -> AppState {
    let settings = AppSettings {
        llm_registry: LlmRegistry {
            channels: vec![ChannelConfig {
                id: "scripted-channel".into(),
                name: "scripted channel".into(),
                base_url: model_url.into(),
                api_key: "scripted-test-token".into(),
                enabled: true,
                ..Default::default()
            }],
            models: vec![ModelEntry {
                id: MODEL_ID.into(),
                channel_id: "scripted-channel".into(),
                model_name: MODEL_NAME.into(),
                ..Default::default()
            }],
            net_policy,
            ..Default::default()
        },
        notification_settings: NotificationSettings {
            agent_approval: false,
            agent_question: false,
            agent_task_done: false,
            agent_task_failed: false,
            notification_volume: 0,
        },
        ..Default::default()
    };
    // 两侧都使用 fake，即使目标侧接线出错也绝不会发起真实 SSH / 本机进程。
    let command_exec = CommandExecutionManager::with_transport_at(exec.clone(), dir.join("remote"));
    let local_command_exec = CommandExecutionManager::with_transport_at_prefixed(
        exec,
        dir.join("local"),
        CommandExecutionManager::LOCAL_JOB_ID_PREFIX,
    );
    let ssh_manager = SshManager::with_known_hosts(KnownHostsStore::in_memory());
    let connection_store = JsonStore::new(
        dir,
        crate::config::connections::ConnectionStore::new(),
        None,
    );
    let settings_store = JsonStore::new(dir, settings, None);
    let quick_command_store = JsonStore::new(
        dir,
        crate::config::quick_commands::QuickCommandStore::new(),
        None,
    );
    let skill_store = JsonStore::new(dir, crate::skills::store::SkillStore::new(), None);
    let mcp_store = JsonStore::new(dir, crate::mcp::store::McpServerStore::new(), None);
    let mcp_manager = Arc::new(crate::mcp::manager::McpManager::new());
    let data_changes = DataChangeBus::new();
    let conversation_db = Arc::new(
        ConversationDb::new(DataSourceId::Conversations.path(dir)).expect("temporary SQLite"),
    );
    // 跨设备同步 manager：测试里从不 `start`，只是 AppState 的必填字段。
    let sync = crate::sync::SyncManager::new(crate::sync::SyncWiring {
        config_dir: dir.to_path_buf(),
        stores: crate::sync::sources::SourceStores {
            settings: settings_store.clone(),
            connections: connection_store.clone(),
            quick_commands: quick_command_store.clone(),
            skills: skill_store.clone(),
            mcp_servers: mcp_store.clone(),
            known_hosts: KnownHostsStore::in_memory(),
            mcp_manager: mcp_manager.clone(),
        },
        ssh_manager: ssh_manager.clone(),
        data_changes: data_changes.clone(),
        load_failures: Vec::new(),
        secret_catalog: None,
        conv_handle: Arc::new(crate::agent::conversation::ConversationHandle::new(
            conversation_db.clone(),
        )),
        conv_db_name: crate::agent::conversation::CONV_DB_NAME,
        conv_estimate: {
            let db = conversation_db.clone();
            Arc::new(move || db.sync_estimate())
        },
        memory_store: Arc::new(crate::memory::MemoryStore::in_memory()),
        running_conversations: Arc::new(|_| false),
    });
    let state = AppState {
        ssh_manager,
        agent_tasks: Default::default(),
        plans: Default::default(),
        session_models: Default::default(),
        session_efforts: Default::default(),
        connection_store,
        settings: settings_store,
        quick_command_store,
        conversation_db,
        skill_store,
        mcp_store,
        data_changes,
        mcp_manager,
        config_dir: dir.to_path_buf(),
        agent_interaction: AgentInteractionManager::new(),
        task_cancel: Default::default(),
        upload_cancel: Default::default(),
        download_cancel: Default::default(),
        plugin_install_cancel: Default::default(),
        skill_import_cancel: Default::default(),
        conversation_activity: Default::default(),
        command_exec,
        local_command_exec,
        sysopen_watchers: Default::default(),
        sysopen_active_paths: Default::default(),
        settings_warning: Arc::new(RwLock::new(None)),
        plugin_registry: crate::plugins::registry::new_shared(),
        multi_host_targets: Default::default(),
        agent_transfer_mutex: Default::default(),
        agent_transfer_by_task: Default::default(),
        memory: Arc::new(crate::memory::MemoryManager::with_store(
            crate::memory::MemoryStore::in_memory(),
        )),
        sync,
    };
    crate::multi_host::install_task_drain_hook(&state);
    state
}

fn local_spec(task_id: &str, conversation_id: &str, prompt: &str, mode: AgentMode) -> AgentSpec {
    AgentSpec {
        task_id: task_id.into(),
        mode,
        role: AgentRole::LocalSub {
            parent_task_id: "scripted-parent".into(),
        },
        session_id: "local".into(),
        conversation_id: conversation_id.into(),
        prompt: Some(prompt.into()),
        history: Vec::new(),
        model_override: Some(MODEL_ID.into()),
        reasoning_effort: None,
        prompt_extra: Vec::new(),
        prompt_origin: PromptOrigin::User,
        user_input: None,
        approval_mode: None,
    }
}

#[test]
fn scripted_production_loop_roundtrip_reload_and_approval_cancel() {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scratch");
    std::fs::create_dir_all(&scratch).expect("scratch directory");
    let dir = tempfile::Builder::new()
        .prefix("agent-scripted-")
        .tempdir_in(scratch)
        .expect("isolated scenario directory");
    let app = tauri::Builder::default()
        .any_thread()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .expect("windowless Tauri host");
    assert!(
        app.webview_windows().is_empty(),
        "the scenario must never create a WebView"
    );
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let model = ScriptedModel::start(vec![
            ModelStep {
                label: "initial user request",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| m["role"] == "user" && m["content"] == PROMPT),
                        "missing user prompt",
                    )
                }),
                frames: tool_frames("scripted-call", COMMAND),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "tool result feedback",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages.iter().any(|m| {
                            m["role"] == "assistant" && m["tool_calls"][0]["id"] == "scripted-call"
                        }),
                        "assistant tool call was lost",
                    )?;
                    require(
                        messages.last().is_some_and(|m| {
                            m["role"] == "tool"
                                && m["tool_call_id"] == "scripted-call"
                                && m["content"] == OUTPUT
                        }),
                        "tool output did not reach the next model request",
                    )
                }),
                frames: text_frames(FINAL_TEXT),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "reloaded conversation request",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .iter()
                            .map(|m| m["role"].as_str().unwrap_or_default())
                            .collect::<Vec<_>>()
                            == vec!["system", "user", "assistant", "tool", "assistant", "user"],
                        "reloaded history changed role order or duplicated a message",
                    )?;
                    require(
                        messages[1]["content"] == PROMPT,
                        "previous user prompt was lost",
                    )?;
                    require(
                        messages[2]["tool_calls"][0]["id"] == "scripted-call"
                            && messages[2]["reasoning_content"] == REASONING,
                        "reloaded assistant lost its tool call or reasoning",
                    )?;
                    require(
                        messages[3]["tool_call_id"] == "scripted-call"
                            && messages[3]["content"] == OUTPUT,
                        "reloaded tool result was lost or changed",
                    )?;
                    require(
                        messages[4]["content"] == FINAL_TEXT,
                        "previous final answer was lost",
                    )?;
                    require(
                        messages[5]["content"] == RELOAD_PROMPT,
                        "new prompt is not at the history tail",
                    )
                }),
                frames: text_frames(RELOAD_TEXT),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "approval cancellation request",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| m["content"] == "在审批时停止"),
                        "missing cancellation scenario prompt",
                    )
                }),
                frames: tool_frames("cancelled-call", "Write-Output must-not-run"),
                error_status: None,
                abort_stream: false,
            },
        ])
        .await;
        let exec = Arc::new(ScriptedExec::default().with_output(COMMAND, OUTPUT));
        let state = isolated_state(dir.path(), &model.base_url, exec.clone());
        app.manage(state.clone());
        let parent = state
            .conversation_db
            .create_conversation("scripted-connection", "parent")
            .unwrap();
        state.agent_tasks.write().insert(
            "scripted-parent".into(),
            AgentTask {
                id: "scripted-parent".into(),
                session_id: "fixture-parent".into(),
                conversation_id: parent.id.clone(),
                prompt: "parent fixture".into(),
                mode: AgentMode::Agent,
                status: AgentStatus::Executing,
                has_plan: false,
                created_at: chrono::Utc::now(),
                parent_task_id: None,
                model_id: Some(MODEL_ID.into()),
                turn_anchor_id: None,
                parent_history_upto: None,
                failure: None,
                handed_back: false,
                interjection: Default::default(),
            },
        );
        let events: Arc<Mutex<Vec<Value>>> = Arc::default();
        let captured = events.clone();
        // 本测试架靠 plugin://events 镜像捕获事件总线，等同一个插件订阅者：
        // 登记 1 让 `emit_event` 保持镜像开启（生产里由前端 eventFanout 上报）。
        crate::set_plugin_event_subscribers(1);
        let event_listener = app.listen("plugin://events", move |event| {
            captured
                .lock()
                .push(serde_json::from_str(event.payload()).expect("event JSON"));
        });
        let manager = AgentManager::new(state.clone());
        let conversation = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "roundtrip", &parent.id)
            .unwrap();
        let handle = manager
            .spawn(
                app.handle(),
                local_spec(
                    "scripted-roundtrip",
                    &conversation.id,
                    PROMPT,
                    AgentMode::Auto,
                ),
            )
            .await
            .unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("roundtrip completed within deadline");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(FINAL_TEXT));
        assert_eq!(*exec.commands.lock(), vec![COMMAND]);
        assert_eq!(
            state.agent_tasks.read()["scripted-roundtrip"].status,
            AgentStatus::Completed
        );
        assert_eq!(
            state.agent_tasks.read()["scripted-roundtrip"]
                .prompt
                .capacity(),
            0
        );
        let rows = state
            .conversation_db
            .load_messages(&conversation.id)
            .unwrap();
        assert_eq!(
            rows.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
            vec!["user", "assistant", "tool", "assistant"]
        );
        assert_eq!(rows[0].turn_state.as_deref(), Some("completed"));
        assert_eq!(rows[0].content, PROMPT);
        assert_eq!(rows[2].content, OUTPUT);
        assert!(events.lock().iter().any(|event| event["event"]
            == "agent://stream/scripted-roundtrip"
            && event["data"]["type"] == "done"));

        // 用新连接重新读取真实 SQLite；不借用内存里的 loop messages，也不在测试
        // 中重写一份转换逻辑。stored 引用按前端重载的同一契约交给生产 projector。
        let reopened = ConversationDb::new(dir.path().join("conversations.db")).unwrap();
        let reloaded_rows = reopened.load_messages(&conversation.id).unwrap();
        let snapshot: HistorySnapshot = serde_json::from_value(json!({
            "entries": reloaded_rows.iter().map(|row| json!({
                "kind": "stored", "id": row.id, "reasoningContent": row.reasoning_content,
            })).collect::<Vec<_>>()
        }))
        .unwrap();
        let mut spec = local_spec(
            "scripted-reload",
            &conversation.id,
            RELOAD_PROMPT,
            AgentMode::Auto,
        );
        spec.history = reopened
            .resolve_llm_history(&conversation.id, &snapshot)
            .unwrap();
        drop(reopened);
        let handle = manager.spawn(app.handle(), spec).await.unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("reloaded turn completed");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(RELOAD_TEXT));
        assert_eq!(
            *exec.commands.lock(),
            vec![COMMAND],
            "restoring history must not execute old calls again"
        );
        let rows = state
            .conversation_db
            .load_messages(&conversation.id)
            .unwrap();
        assert_eq!(
            rows.len(),
            6,
            "reload adds only the new user/assistant turn"
        );
        assert_eq!(rows[0].turn_state.as_deref(), Some("completed"));
        assert_eq!(rows[4].turn_state.as_deref(), Some("completed"));

        // 等队列确实接住审批后再停止：验证当前已支持的取消路径，不借这次迁移
        // 改写「模型审批尚未返回」这一独立的生命周期策略。
        let (approval_tx, mut approval_rx) = mpsc::unbounded_channel::<Value>();
        let approval_listener = app.listen(AGENT_INTERACTION_EVENT, move |event| {
            let _ = approval_tx.send(serde_json::from_str(event.payload()).expect("approval JSON"));
        });
        let cancelled = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "cancel", &parent.id)
            .unwrap();
        let handle = manager
            .spawn(
                app.handle(),
                local_spec(
                    "scripted-cancel",
                    &cancelled.id,
                    "在审批时停止",
                    AgentMode::Agent,
                ),
            )
            .await
            .unwrap();
        let approval = tokio::time::timeout(DEADLINE, approval_rx.recv())
            .await
            .expect("approval arrived")
            .expect("approval channel");
        assert_eq!(approval["taskId"], "scripted-cancel");
        assert_eq!(approval["approval"]["toolCallId"], "cancelled-call");
        stop_task_cascade(app.handle(), &state, "scripted-cancel").await;
        assert!(tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("cancelled loop returned")
            .is_none());
        assert_eq!(
            *exec.commands.lock(),
            vec![COMMAND],
            "an unapproved command must never reach the transport"
        );
        assert_eq!(
            state.agent_tasks.read()["scripted-cancel"].status,
            AgentStatus::Cancelled
        );
        assert_eq!(
            state.agent_tasks.read()["scripted-cancel"]
                .prompt
                .capacity(),
            0
        );
        let rows = state.conversation_db.load_messages(&cancelled.id).unwrap();
        assert_eq!(rows[0].turn_state.as_deref(), Some("cancelled"));
        assert_eq!(rows[0].content, "在审批时停止");
        assert!(events
            .lock()
            .iter()
            .any(|event| event["event"] == "agent://stream/scripted-cancel"
                && event["data"]["type"] == "cancelled"));
        assert!(!events
            .lock()
            .iter()
            .any(|event| event["event"] == "agent://stream/scripted-cancel"
                && event["data"]["type"] == "done"));
        model.assert_consumed();
        app.unlisten(approval_listener);
        app.unlisten(event_listener);
    });
    // 三个 AgentTaskHandle 已 join、两个 listener 已 unlisten，block_on 内所有
    // AppState 借用/克隆已离开作用域；关闭 runtime 还会收掉 finalize_task 派生的
    // 清理任务和脚本模型 server，确保卸载时没有任何后台任务再借用托管状态。
    drop(runtime);
    // Tauri 2.10.3 的内置 PathResolver 持有 AppHandle，形成 managed state →
    // PathResolver → AppHandle → managed state 的强引用环。Exit/cleanup_before_exit
    // 不清 managed state，单纯 drop(app) 因而不能释放这里的 SQLite 文件句柄。
    // unmanage 的弃用原因是可能让既有 State 引用悬空；上面已结束全部借用和任务，
    // 且此后只销毁宿主、不再调用任何 Tauri API，因此仅在此测试卸载语句局部允许。
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}

// ═══════════════════════ 后续场景的共享小基建 ═══════════════════════
//
// 拆卸顺序与上面既有测试完全一致，逐字保留（不许重排，见既有测试尾部注释）：
// join 全部 handle、注销 listener → drop(runtime) → unmanage → drop(app) →
// dir.close()。构造器只负责「建」，拆卸留在每个测试结尾逐行显式写出。

struct Scenario {
    dir: tempfile::TempDir,
    app: tauri::App<tauri::Wry>,
    runtime: tokio::runtime::Runtime,
}

fn build_scenario() -> Scenario {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scratch");
    std::fs::create_dir_all(&scratch).expect("scratch directory");
    let dir = tempfile::Builder::new()
        .prefix("agent-scripted-")
        .tempdir_in(scratch)
        .expect("isolated scenario directory");
    let app = tauri::Builder::default()
        .any_thread()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .expect("windowless Tauri host");
    assert!(
        app.webview_windows().is_empty(),
        "the scenario must never create a WebView"
    );
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    Scenario { dir, app, runtime }
}

fn capture_events(app: &tauri::App<tauri::Wry>) -> (Arc<Mutex<Vec<Value>>>, tauri::EventId) {
    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let captured = events.clone();
    // 同 spawn 路径：测试架就是 plugin://events 的订阅者，登记 1 保持镜像开启。
    crate::set_plugin_event_subscribers(1);
    let listener = app.listen("plugin://events", move |event| {
        captured
            .lock()
            .push(serde_json::from_str(event.payload()).expect("event JSON"));
    });
    (events, listener)
}

/// 与前端重载同一契约的快照：只冻结顺序、原始字段与落库引用（含旧行为里的
/// reasoning 显式覆盖），投影交给生产 `resolve_llm_history`。
fn snapshot_from_rows(rows: &[crate::agent::conversation::StoredMessage]) -> HistorySnapshot {
    serde_json::from_value(json!({
        "entries": rows.iter().map(|row| json!({
            "kind": "stored", "id": row.id, "reasoningContent": row.reasoning_content,
        })).collect::<Vec<_>>()
    }))
    .expect("history snapshot from stored rows")
}

/// 通用单工具调用帧（一次 delta 携带完整参数）。
fn tool_call_frames(call_id: &str, tool_name: &str, arguments: &Value) -> Vec<Value> {
    let arguments = arguments.to_string();
    vec![
        json!({"choices": [{"index": 0, "delta": {"role": "assistant", "tool_calls": [
            {"index": 0, "id": call_id, "type": "function",
             "function": {"name": tool_name, "arguments": arguments}}
        ]}, "finish_reason": null}]}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
    ]
}

/// 一轮两个工具调用（分片下标 0/1，真实解析器按 index 重组）。
fn two_tool_frames(id_a: &str, cmd_a: &str, id_b: &str, cmd_b: &str) -> Vec<Value> {
    let args_a = json!({"command": cmd_a, "description": "多工具批次 A"}).to_string();
    let args_b = json!({"command": cmd_b, "description": "多工具批次 B"}).to_string();
    vec![
        json!({"choices": [{"index": 0, "delta": {"role": "assistant", "tool_calls": [
            {"index": 0, "id": id_a, "type": "function",
             "function": {"name": "local_bash", "arguments": args_a}},
            {"index": 1, "id": id_b, "type": "function",
             "function": {"name": "local_bash", "arguments": args_b}}
        ]}, "finish_reason": null}]}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
    ]
}

/// 摘要响应：先写一段 `<analysis>` 草稿（验证剥离），再写压缩指令要求的
/// 八段结构（缺一段都会被 `sanitize_summary` 拒绝）。
fn summary_frames() -> Vec<Value> {
    let mut text = String::from(
        "<analysis>\n- 草稿只进模型的思考，绝不能进卡片 SCRIPTED-ANALYSIS-ONLY\n</analysis>\n\n",
    );
    for section in [
        "## Primary Request and Intent",
        "## Key Technical Concepts",
        "## Files and Code",
        "## Errors and Fixes",
        "## Pending Jobs",
        "## Current Work",
        "## Next Step",
        "## Critical Context",
    ] {
        text.push_str(&format!("{section}\n- SCRIPTED-SUMMARY-MARKER\n\n"));
    }
    text_frames(&text)
}

/// 哑火响应：只有思考内容、无正文、无工具调用（`is_effectively_empty_response`
/// 判空后由 LlmManager 消费同一重试预算自动重试）。
fn reasoning_only_frames() -> Vec<Value> {
    vec![
        json!({"choices": [{"index": 0, "delta": {"role": "assistant", "reasoning_content": "silent scripted reasoning"}, "finish_reason": null}]}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
    ]
}

fn parent_task_fixture(task_id: &str, conversation_id: &str) -> AgentTask {
    AgentTask {
        id: task_id.into(),
        session_id: "fixture-parent".into(),
        conversation_id: conversation_id.into(),
        prompt: "parent fixture".into(),
        mode: AgentMode::Agent,
        status: AgentStatus::Executing,
        has_plan: false,
        created_at: chrono::Utc::now(),
        parent_task_id: None,
        model_id: Some(MODEL_ID.into()),
        turn_anchor_id: None,
        parent_history_upto: None,
        failure: None,
        handed_back: false,
        interjection: Default::default(),
    }
}

#[test]
fn scripted_start_task_reuses_attachment_prompt_once_and_persists_original() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let body = "编译🙂\r\n".repeat(1024) + "EOF";
        let prompt = format!("看看\n\n===== 文件名: build.log =====\n{body}");
        let expected = prompt.clone();
        let model = ScriptedModel::start(vec![ModelStep {
            label: "shared attachment prompt",
            check: Box::new(move |request| {
                let messages = main_request_messages(request)?;
                let mut users = messages.iter().filter(|m| m["role"] == "user");
                require(
                    users
                        .next()
                        .is_some_and(|m| is_stamped_prompt(m, &expected))
                        && users.next().is_none(),
                    "附件正文必须完整且只出现一次",
                )
            }),
            frames: text_frames("读完了"),
            error_status: None,
            abort_stream: false,
        }])
        .await;
        let state = isolated_state(
            dir.path(),
            &model.base_url,
            Arc::new(ScriptedExec::default()),
        );
        app.manage(state.clone());
        state
            .ssh_manager
            .register_loopback_session(CARD_SESSION)
            .await;
        let id = state
            .conversation_db
            .create_conversation("scripted-connection", "附件")
            .unwrap()
            .id;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let listener = app.listen("agent://stream/shared-prompt", move |event| {
            let payload: Value = serde_json::from_str(event.payload()).unwrap();
            if matches!(
                payload["type"].as_str(),
                Some("done" | "error" | "cancelled")
            ) {
                let _ = tx.send(payload["type"].clone());
            }
        });
        let input = json!({"version":1, "text":"看看", "textAttachments":[
            {"id":"a", "name":"build.log","content":body}
        ]});
        let snapshot = serde_json::from_value(json!({"entries":[
            {"kind":"transient","message":{"role":"user","content":prompt}},
            {"kind":"transient","message":{"role":"assistant","content":"","isLoading":true}}
        ]}))
        .unwrap();
        crate::commands::agent_lifecycle::agent_start_task(
            app.handle().clone(),
            app.state::<AppState>(),
            CARD_SESSION.into(),
            None,
            AgentMode::Auto,
            snapshot,
            id.clone(),
            Some("shared-prompt".into()),
            Some(MODEL_ID.into()),
            None,
            Some(input.clone()),
        )
        .await
        .unwrap();
        let finished = tokio::time::timeout(DEADLINE, rx.recv())
            .await
            .unwrap()
            .unwrap();
        model.assert_consumed();
        assert_eq!(finished, "done");
        let rows = state.conversation_db.load_messages(&id).unwrap();
        assert_eq!(rows[0].content, prompt);
        assert_eq!(rows[0].turn_state.as_deref(), Some("completed"));
        assert_eq!(
            serde_json::from_str::<Value>(rows[0].user_input_json.as_deref().unwrap()).unwrap(),
            input,
        );
        app.unlisten(listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    drop(app.unmanage::<AppState>());
    drop(app);
    dir.close().unwrap();
}

/// 把组装卡在真实的插件注册表读锁上，精确覆盖任务尚未入表的窗口，不靠 sleep。
#[test]
fn scripted_production_loop_reserves_before_start_and_releases_before_terminal_event() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let model = ScriptedModel::start(Vec::new()).await;
        let state = isolated_state(
            dir.path(),
            &model.base_url,
            Arc::new(ScriptedExec::default()),
        );
        app.manage(state.clone());
        state
            .ssh_manager
            .register_loopback_session(CARD_SESSION)
            .await;
        let id = state
            .conversation_db
            .create_conversation("scripted-connection", "busy")
            .unwrap()
            .id;
        let start = |task_id: &str| {
            crate::commands::agent_lifecycle::agent_start_task(
                app.handle().clone(),
                app.state::<AppState>(),
                CARD_SESSION.into(),
                Some(PROMPT.into()),
                AgentMode::Auto,
                snapshot_from_rows(&[]),
                id.clone(),
                Some(task_id.into()),
                None,
                None,
                None,
            )
        };
        let block = state.plugin_registry.write().await;
        {
            let mut abandoned = Box::pin(start("abandoned"));
            assert!(futures::poll!(&mut abandoned).is_pending());
            assert!(state.conversation_activity.is_busy(&id));
        }
        assert!(
            !state.conversation_activity.is_busy(&id),
            "组装 future 被丢弃也要释放"
        );

        let mut starting = Box::pin(start("stop-before-register"));
        assert!(futures::poll!(&mut starting).is_pending());
        assert!(state.agent_tasks.read().is_empty());
        assert!(matches!(
            start("duplicate").await,
            Err(AppError::ConversationBusy(_))
        ));
        let compact = crate::commands::agent_compact::agent_compact_conversation(
            app.handle().clone(),
            app.state::<AppState>(),
            id.clone(),
            "parallel-compact".into(),
            snapshot_from_rows(&[]),
        )
        .await;
        assert!(matches!(compact, Err(AppError::ConversationBusy(_))));
        let fallback = crate::commands::agent_conversation::agent_save_user_message(
            app.state::<AppState>(),
            id.clone(),
            "未发送的输入".into(),
            chrono::Utc::now().to_rfc3339(),
            None,
            None,
        )
        .await;
        assert!(matches!(fallback, Err(AppError::ConversationBusy(_))));
        assert!(state.conversation_db.load_messages(&id).unwrap().is_empty());
        assert!(state.conversation_activity.try_turn("unrelated").is_ok());

        // 在终态事件回调本身读库并尝试下一次占用，不能等 join 之后才检查。
        let probe = state.clone();
        let conv = id.clone();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let listener = app.listen("agent://stream/stop-before-register", move |event| {
            let payload: Value = serde_json::from_str(event.payload()).unwrap();
            if payload["type"] != "cancelled" {
                return;
            }
            let rows = probe.conversation_db.load_messages(&conv).unwrap();
            let next = probe.conversation_activity.try_compact(&conv).is_ok();
            let _ = tx.send((rows[0].turn_state.clone(), next));
        });
        stop_task_cascade(app.handle(), &state, "stop-before-register").await;
        assert!(state.conversation_activity.is_busy(&id));
        drop(block);
        starting.await.unwrap();
        let (anchor, next) = tokio::time::timeout(DEADLINE, rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(anchor.as_deref(), Some("cancelled"));
        assert!(next, "收到停止终态时可以直接开始下一次操作");
        assert!(model.requests().is_empty());
        app.unlisten(listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    drop(app.unmanage::<AppState>());
    drop(app);
    dir.close().unwrap();
}

#[test]
fn scripted_production_loop_stop_covers_subagent_registering_after_parent_cancel() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let model = ScriptedModel::start(Vec::new()).await;
        let exec = Arc::new(ScriptedExec::default());
        let state = isolated_state(dir.path(), &model.base_url, exec.clone());
        app.manage(state.clone());
        let parent = state
            .conversation_db
            .create_conversation("scripted-connection", "parent")
            .unwrap();
        state.agent_tasks.write().insert(
            "scripted-parent".into(),
            parent_task_fixture("scripted-parent", &parent.id),
        );
        let child = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "late child", &parent.id)
            .unwrap();
        let (events, listener) = capture_events(&app);

        // 子工具已准备好派发，但尚未进入 spawn 的登记步骤；此刻停止只能在表里找到父任务。
        let spec = local_spec("late-child", &child.id, "不应开始执行", AgentMode::Auto);
        stop_task_cascade(app.handle(), &state, "scripted-parent").await;
        let handle = AgentManager::new(state.clone())
            .spawn(app.handle(), spec)
            .await
            .unwrap();
        assert!(tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("late child must stop")
            .is_none());

        assert_eq!(
            state.agent_tasks.read()["late-child"].status,
            AgentStatus::Cancelled,
            "停止父任务之后才登记的子任务也必须被取消"
        );
        assert!(model.requests().is_empty(), "已停止的任务不得再请求模型");
        assert!(exec.commands.lock().is_empty());
        let rows = state.conversation_db.load_messages(&child.id).unwrap();
        assert_eq!(rows[0].turn_state.as_deref(), Some("cancelled"));
        assert!(events.lock().iter().any(|event| {
            event["event"] == "agent://stream/late-child" && event["data"]["type"] == "cancelled"
        }));
        model.assert_consumed();
        app.unlisten(listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}

/// 断言流事件里出现过 `type`（按通道过滤）。
fn events_contain(events: &[Value], channel: &str, event_type: &str) -> bool {
    events
        .iter()
        .any(|event| event["event"] == channel && event["data"]["type"] == event_type)
}

/// 从**子 agent 那一层**点停止，要停掉整棵树。
///
/// 真实触发：子 agent 的审批弹窗里那个「拒绝并停止任务」传的是发起审批的任务 id
/// （子 agent 自己的）。以前级联只往下走，于是子 agent 停了、主 agent 拿到
/// 「已取消」的结果后照常继续这一轮，甚至立刻再派一个续派——用户看到的就是
/// 「点了停止，它还在调子 agent」。
#[test]
fn scripted_stop_from_a_subagent_cancels_the_whole_tree() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let model = ScriptedModel::start(Vec::new()).await;
        let exec = Arc::new(ScriptedExec::default());
        let state = isolated_state(dir.path(), &model.base_url, exec);
        app.manage(state.clone());
        let parent = state
            .conversation_db
            .create_conversation("scripted-connection", "tree root")
            .unwrap();
        let child_conv = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "tree child", &parent.id)
            .unwrap();

        {
            let mut tasks = state.agent_tasks.write();
            tasks.insert(
                "tree-root".into(),
                parent_task_fixture("tree-root", &parent.id),
            );
            for (id, conv) in [
                ("tree-child-1", &child_conv.id),
                ("tree-child-2", &child_conv.id),
            ] {
                let mut child = parent_task_fixture(id, conv);
                child.parent_task_id = Some("tree-root".into());
                tasks.insert(id.into(), child);
            }
        }

        // 用户点的是子 agent（审批弹窗 / 任务中心里看到的那个任务）
        stop_task_cascade(app.handle(), &state, "tree-child-1").await;

        let tasks = state.agent_tasks.read();
        for id in ["tree-root", "tree-child-1", "tree-child-2"] {
            assert_eq!(
                tasks[id].status,
                AgentStatus::Cancelled,
                "{id} 必须跟着一起停：只停下层会让主 agent 继续这一轮"
            );
        }
        drop(tasks);

        model.assert_consumed();
    });
    drop(runtime);
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}

/// 停止只收「还在跑」的任务：已完成的兄弟与用 `hand_back` 交回的子任务保持原状。
///
/// 级联从根走整棵树（见上一条），但「停止」的语义是停掉所有还在消耗算力的东西。
/// 把已 Completed 的记录改写成 Cancelled 既改写了历史，又和前端分叉——交回的子任务
/// 在前端是非 busy 的「已交回」、仍可续派，它不该被这次停止改写。
#[test]
fn scripted_stop_keeps_terminal_tasks_untouched() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let model = ScriptedModel::start(Vec::new()).await;
        let exec = Arc::new(ScriptedExec::default());
        let state = isolated_state(dir.path(), &model.base_url, exec);
        app.manage(state.clone());
        let parent = state
            .conversation_db
            .create_conversation("scripted-connection", "tree root")
            .unwrap();
        let child_conv = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "tree child", &parent.id)
            .unwrap();

        {
            let mut tasks = state.agent_tasks.write();
            tasks.insert(
                "tree-root".into(),
                parent_task_fixture("tree-root", &parent.id),
            );
            for (id, status) in [
                ("tree-running", AgentStatus::Executing),
                ("tree-done", AgentStatus::Completed),
                // 用 hand_back 交回的子任务：后端记录是 Completed（回合状态才是
                // awaiting_parent），停止不该把它改写成 Cancelled。
                ("tree-paused", AgentStatus::Completed),
            ] {
                let mut child = parent_task_fixture(id, &child_conv.id);
                child.parent_task_id = Some("tree-root".into());
                child.status = status;
                tasks.insert(id.into(), child);
            }
        }

        // 用户点的是还在跑的那个子 agent
        stop_task_cascade(app.handle(), &state, "tree-running").await;

        let tasks = state.agent_tasks.read();
        assert_eq!(tasks["tree-root"].status, AgentStatus::Cancelled);
        assert_eq!(tasks["tree-running"].status, AgentStatus::Cancelled);
        assert_eq!(
            tasks["tree-done"].status,
            AgentStatus::Completed,
            "已完成的兄弟不能被级联改写成已取消（历史不能改写）"
        );
        assert_eq!(
            tasks["tree-paused"].status,
            AgentStatus::Completed,
            "停在提问上的子任务保持原状：它在前端是非 busy 的「提问中」，仍可续派"
        );
        drop(tasks);

        model.assert_consumed();
    });
    drop(runtime);
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}

// ═══════════════════════════ 场景 1：真实压缩链路 ═══════════════════════════
//
// 正常工具往返 → 手动压缩（真实 agent_compact_conversation 命令 + 真实摘要调用
// + 真实 persist_compaction 落库）→ 压缩后重开一轮。验收：
// 压缩卡只有一张且在队尾；归档边界（load_active_messages / 投影同一条规则）
// 一致；续跑请求里不出现归档原文；分析块不落库；压缩事件实时转发。

const COMPACT_FILLER: &str =
    "部署脚本会先检查端口占用，再写入配置文件，最后重启服务并等待健康检查通过。";
const FILLER_MARKER: &str = "SCRIPTED-FILLER-MARKER";
const SUMMARY_MARKER: &str = "SCRIPTED-SUMMARY-MARKER";
const ANALYSIS_MARKER: &str = "SCRIPTED-ANALYSIS-ONLY";
const CONTINUE_PROMPT: &str = "压缩后的上下文里现在有什么？直接回答。";
const CONTINUE_TEXT: &str = "上下文只剩检查点摘要与本轮新消息。";

fn compact_long_prompt() -> String {
    // ~5700 字符（chars/4 ≈ 1400 tokens）：远超 MIN_COMPACTABLE_TOKENS(512)，
    // 也让「摘要必须比原文短」的 shrink 校验稳过。
    format!(
        "【{FILLER_MARKER}】{}\n读完后执行检查并汇报。",
        COMPACT_FILLER.repeat(150)
    )
}

#[test]
fn scripted_production_loop_manual_compaction_roundtrip() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let long_prompt = compact_long_prompt();
        let model = ScriptedModel::start(vec![
            ModelStep {
                label: "compaction round initial request",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages.last().is_some_and(|m| {
                            m["role"] == "user" && m["content"].as_str().is_some_and(|c| {
                                c.contains(FILLER_MARKER) && c.contains("执行检查并汇报")
                            })
                        }),
                        "the long user prompt must reach the first request",
                    )
                }),
                frames: tool_frames("compact-call", COMMAND),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "compaction round feedback",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .iter()
                            .map(|m| m["role"].as_str().unwrap_or_default())
                            .collect::<Vec<_>>()
                            == vec!["system", "user", "assistant", "tool"],
                        "first round history shape drifted",
                    )?;
                    require(
                        messages[3]["tool_call_id"] == "compact-call"
                            && messages[3]["content"] == OUTPUT,
                        "tool output did not reach the next model request",
                    )
                }),
                frames: text_frames(FINAL_TEXT),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "summarizer request",
                check: Box::new(|request| {
                    require(request["model"] == MODEL_NAME, "wrong model")?;
                    require(request["stream"] == true, "summary must stream")?;
                    let messages = request["messages"].as_array().ok_or("missing messages")?;
                    require(
                        messages.iter().all(|m| m["role"] != "system"),
                        "摘要请求不得携带会话 system 提示",
                    )?;
                    require(
                        messages.len() == 5,
                        &format!("被压区间 4 条 + 一条摘要指令，实际 {}", messages.len()),
                    )?;
                    require(
                        messages[0]["content"]
                            .as_str()
                            .is_some_and(|c| c.contains(FILLER_MARKER)),
                        "被压区间必须包含待归档原文",
                    )?;
                    require(
                        messages.last().is_some_and(|m| {
                            m["role"] == "user"
                                && m["content"]
                                    .as_str()
                                    .is_some_and(|c| c.starts_with("STOP"))
                        }),
                        "摘要指令必须作为最后一条 user 消息",
                    )?;
                    require(
                        request["tools"]
                            .as_array()
                            .is_some_and(|tools| !tools.is_empty()),
                        "摘要请求必须携带真实的工具 schema（压缩命令按 Main 角色镜像下一次常规请求的 tools 段）",
                    )
                }),
                frames: summary_frames(),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "post-compaction continuation",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .iter()
                            .map(|m| m["role"].as_str().unwrap_or_default())
                            .collect::<Vec<_>>()
                            == vec!["system", "user", "user"],
                        "续跑请求 = system + 压缩卡（user 形态）+ 新指令",
                    )?;
                    let card_text = messages[1]["content"].as_str().unwrap_or_default();
                    require(
                        card_text.contains("automatically generated checkpoint")
                            && card_text.contains("<compacted-summary>")
                            && card_text.contains(SUMMARY_MARKER),
                        "压缩卡必须带 checkpoint 前言、framing 标签与摘要正文",
                    )?;
                    for leaked in [
                        FILLER_MARKER,
                        "执行检查并汇报",
                        PROMPT,
                        COMMAND,
                        OUTPUT,
                        FINAL_TEXT,
                    ] {
                        require(
                            !messages.iter().any(|m| {
                                m["content"].as_str().is_some_and(|c| c.contains(leaked))
                            }),
                            "归档原文泄漏进续跑请求：{leaked}",
                        )?;
                    }
                    require(
                        messages[2]["content"] == CONTINUE_PROMPT,
                        "new prompt is not at the history tail",
                    )
                }),
                frames: text_frames(CONTINUE_TEXT),
                error_status: None,
                abort_stream: false,
            },
        ])
        .await;
        let exec = Arc::new(ScriptedExec::default().with_output(COMMAND, OUTPUT));
        let state = isolated_state(dir.path(), &model.base_url, exec.clone());
        app.manage(state.clone());
        let parent = state
            .conversation_db
            .create_conversation("scripted-connection", "parent")
            .unwrap();
        state
            .agent_tasks
            .write()
            .insert("scripted-parent".into(), parent_task_fixture("scripted-parent", &parent.id));
        let (events, event_listener) = capture_events(&app);
        let manager = AgentManager::new(state.clone());
        let conversation = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "compaction", &parent.id)
            .unwrap();

        // ── 回合 1：正常工具往返，产生可压缩的历史 ──
        let handle = manager
            .spawn(
                app.handle(),
                local_spec(
                    "scripted-compact-rt",
                    &conversation.id,
                    &long_prompt,
                    AgentMode::Auto,
                ),
            )
            .await
            .unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("roundtrip completed within deadline");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(FINAL_TEXT));
        assert_eq!(*exec.commands.lock(), vec![COMMAND]);
        let rows = state
            .conversation_db
            .load_messages(&conversation.id)
            .unwrap();
        assert_eq!(
            rows.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
            vec!["user", "assistant", "tool", "assistant"]
        );

        // ── 手动压缩：真实的命令入口 + 真实的摘要调用 + 真实的结构化落库 ──
        let compact = crate::commands::agent_compact::agent_compact_conversation(
            app.handle().clone(),
            app.state::<AppState>(),
            conversation.id.clone(),
            "scripted-compact-cmd".into(),
            snapshot_from_rows(&rows),
        )
        .await
        .expect("manual compaction command");
        model.assert_no_errors();
        assert!(compact.compacted);
        assert_eq!(compact.shadowed_messages, 4);
        assert!(
            compact
                .summary
                .as_deref()
                .is_some_and(|s| s.contains(SUMMARY_MARKER))
        );
        assert!(
            compact.tail_db_id.is_none(),
            "手动压缩 = 队尾语义：tail_db_id 恒为 None"
        );

        let rows = state
            .conversation_db
            .load_messages(&conversation.id)
            .unwrap();
        assert_eq!(rows.len(), 5, "原文全保留 + 一张卡");
        let cards: Vec<_> = rows.iter().filter(|m| m.role == "system").collect();
        assert_eq!(cards.len(), 1, "压缩卡必须只有一张");
        assert!(
            cards[0]
                .content
                .starts_with(crate::agent::conversation_persister::COMPACTION_CARD_PREFIX)
        );
        assert!(cards[0].content.contains(SUMMARY_MARKER));
        assert!(
            !cards[0].content.contains(ANALYSIS_MARKER),
            "分析块是模型的思考草稿，不得落库"
        );
        assert_eq!(
            cards[0].id, rows[4].id,
            "手动压缩的卡片就是最后一行（队尾语义）"
        );

        // 归档边界一致性：活跃段只剩卡片本身（load_active_messages 与
        // `read_history` 的 boundary_card 是同一条定位 SQL 的两份等价实现）。
        let active = state
            .conversation_db
            .load_active_messages(&conversation.id)
            .unwrap();
        assert_eq!(active.messages.len(), 1);
        assert_eq!(active.messages[0].id, cards[0].id);
        assert!(active.has_earlier);

        // ── 续跑：新快照经生产投影，归档原文不得出现 ──
        let reopened = ConversationDb::new(dir.path().join("conversations.db")).unwrap();
        let reloaded_rows = reopened.load_messages(&conversation.id).unwrap();
        let mut spec = local_spec(
            "scripted-compact-cont",
            &conversation.id,
            CONTINUE_PROMPT,
            AgentMode::Auto,
        );
        spec.history = reopened
            .resolve_llm_history(&conversation.id, &snapshot_from_rows(&reloaded_rows))
            .unwrap();
        drop(reopened);
        let handle = manager.spawn(app.handle(), spec).await.unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("continuation completed");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(CONTINUE_TEXT));
        assert_eq!(
            *exec.commands.lock(),
            vec![COMMAND],
            "续跑不得重跑压缩前的命令"
        );
        let rows = state
            .conversation_db
            .load_messages(&conversation.id)
            .unwrap();
        assert_eq!(rows.len(), 7, "卡片 + 新回合两行");
        assert_eq!(
            rows.iter().filter(|m| m.role == "system").count(),
            1,
            "续跑不得再压出第二张卡"
        );
        assert_eq!(rows[5].turn_state.as_deref(), Some("completed"));

        // 压缩事件实时转发到了命令的 stream 通道（前端据此显示进行中卡片）
        {
            let events = events.lock();
            assert!(events_contain(
                &events,
                "agent://stream/scripted-compact-cmd",
                "compactionStart"
            ));
            assert!(events_contain(
                &events,
                "agent://stream/scripted-compact-cmd",
                "compactionDone"
            ));
        }
        model.assert_consumed();
        app.unlisten(event_listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}

// ═════════════════ 场景 1.5：压力压缩的真实锚点触发 ═════════════════
//
// chars/4 估算对中文（0.25 token/字 vs 真实 ≥0.7）与随消息发送的图片系统性
// 低估——单靠估算判压力，中文长会话会在面板已显示 100% 时压缩永远沉默
// （2026-10 droidspaces 262K/256K 未触发的事故）。本场景把修复钉成端到端：
// 窗口 20K（阈值 16K），本地估算全程低于阈值，只有轮 1 usage 帧报的真实
// prompt_tokens（18K）能把压力推过线。若锚点链路断（usage 没记账、触发点
// 没看锚点），轮 2 会照常发 feedback 请求，scripted 顺序对不上直接爆红。

const PRESSURE_WINDOW: u64 = 20_000;
const PRESSURE_ANCHOR_PROMPT_TOKENS: u64 = 18_000;
const PRESSURE_FINAL_TEXT: &str = "压力压缩后回合正常收尾。";
/// 两个工具回合各 ~1.6K token 的输出：保留尾部（retain = 20K×0.16 = 3.2K）
/// 靠它们在吃掉长 user 之前吃饱，区间 [user] 才非空；全量估算同时必须压在
/// 阈值（16K）之下，锚点触发才成立。
const PRESSURE_OUTPUT: &str = "deployment log line with structured fields. ";

fn pressure_output() -> String {
    PRESSURE_OUTPUT.repeat(320)
}

fn tool_frames_with_usage(call_id: &str, command: &str, prompt_tokens: u64) -> Vec<Value> {
    let mut frames = tool_frames(call_id, command);
    let last = frames
        .last_mut()
        .expect("tool frames end with a final chunk");
    last["usage"] = json!({
        "prompt_tokens": prompt_tokens,
        "completion_tokens": 50,
        "total_tokens": prompt_tokens + 50,
    });
    frames
}

#[test]
fn scripted_production_loop_pressure_compaction_via_real_anchor() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        // 比 compact_long_prompt 短一档：压力场景的保留尾部（retain = 窗口×0.16）
        // 必须在吃掉这条 user 之前就吃饱，早期回合才能成为可压区间；同时全量
        // 估算（system + tools + 历史 ≈ 15K）必须低于阈值（20K×0.8 = 16K）——
        // 只有锚点能把压力推过线，判据才成立。
        let long_prompt = format!(
            "【{FILLER_MARKER}】{}\n读完后执行检查并汇报。",
            COMPACT_FILLER.repeat(100)
        );
        let model = ScriptedModel::start(vec![
            ModelStep {
                label: "pressure round initial request",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages.last().is_some_and(|m| {
                            m["role"] == "user"
                                && m["content"]
                                    .as_str()
                                    .is_some_and(|c| c.contains(FILLER_MARKER))
                        }),
                        "the long user prompt must reach the first request",
                    )
                }),
                frames: tool_frames_with_usage(
                    "anchor-call",
                    COMMAND,
                    PRESSURE_ANCHOR_PROMPT_TOKENS,
                ),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "pressure round feedback (second tool round)",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .iter()
                            .map(|m| m["role"].as_str().unwrap_or_default())
                            .collect::<Vec<_>>()
                            == vec!["system", "user", "assistant", "tool"],
                        "first round history shape drifted",
                    )?;
                    require(
                        messages[3]["tool_call_id"] == "anchor-call"
                            && messages[3]["content"]
                                .as_str()
                                .is_some_and(|c| c.starts_with(PRESSURE_OUTPUT)),
                        "tool output did not reach the next model request",
                    )
                }),
                // 第二个工具回合：给保留尾部留出内容，早期长文档回合才能成为
                // 可压区间（单回合历史会被 retain 整段留下、区间选择为空）。
                frames: tool_frames("anchor-call-2", COMMAND),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "summarizer request (anchor crossed the threshold)",
                check: Box::new(|request| {
                    let messages = request["messages"].as_array().ok_or("missing messages")?;
                    let dump = messages
                        .iter()
                        .map(|m| {
                            format!(
                                "{}:{:?}",
                                m["role"].as_str().unwrap_or_default(),
                                m["content"]
                                    .as_str()
                                    .map(|c| c.chars().take(50).collect::<String>())
                            )
                        })
                        .collect::<Vec<_>>();
                    require(
                        messages.iter().all(|m| m["role"] != "system"),
                        &format!("摘要请求不得携带会话 system 提示，messages={dump:?}"),
                    )?;
                    require(
                        messages.last().is_some_and(|m| {
                            m["role"] == "user"
                                && m["content"].as_str().is_some_and(|c| c.starts_with("STOP"))
                        }),
                        "摘要指令必须作为最后一条 user 消息",
                    )?;
                    require(
                        messages.iter().any(|m| {
                            m["content"]
                                .as_str()
                                .is_some_and(|c| c.contains(FILLER_MARKER))
                        }),
                        "被压区间必须包含待归档原文",
                    )
                }),
                frames: summary_frames(),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "post-compaction request",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages.iter().any(|m| {
                            m["content"].as_str().is_some_and(|c| {
                                c.contains("<compacted-summary>") && c.contains(SUMMARY_MARKER)
                            })
                        }),
                        "压缩卡必须随压缩后的请求下发",
                    )?;
                    require(
                        !messages.iter().any(|m| {
                            m["content"]
                                .as_str()
                                .is_some_and(|c| c.contains(FILLER_MARKER))
                        }),
                        "归档原文不得泄漏进压缩后的请求",
                    )
                }),
                frames: text_frames(PRESSURE_FINAL_TEXT),
                error_status: None,
                abort_stream: false,
            },
        ])
        .await;
        let exec = Arc::new(ScriptedExec::default().with_output(COMMAND, &pressure_output()));
        let state = isolated_state(dir.path(), &model.base_url, exec.clone());
        app.manage(state.clone());
        // 压力窗口只在任务启动时读一次：spawn 前把测试窗口写进设置。
        state
            .settings
            .mutate(|settings| {
                settings.agent_mode_settings.context_window = PRESSURE_WINDOW;
                Ok(())
            })
            .await
            .unwrap();
        let parent = state
            .conversation_db
            .create_conversation("scripted-connection", "parent")
            .unwrap();
        state.agent_tasks.write().insert(
            "scripted-parent".into(),
            parent_task_fixture("scripted-parent", &parent.id),
        );
        let (events, event_listener) = capture_events(&app);
        let manager = AgentManager::new(state.clone());
        let conversation = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "pressure", &parent.id)
            .unwrap();

        let handle = manager
            .spawn(
                app.handle(),
                local_spec(
                    "scripted-pressure",
                    &conversation.id,
                    &long_prompt,
                    AgentMode::Auto,
                ),
            )
            .await
            .unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("roundtrip completed within deadline");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(PRESSURE_FINAL_TEXT));

        // 锚点落库：轮 1 usage 帧的 prompt_tokens 计入累计——重启后任务启动
        // 的兜底锚点就从这里读（conversation_usage → last_context 过滤 estimated）。
        let usage = state
            .conversation_db
            .conversation_usage(&conversation.id)
            .unwrap();
        assert_eq!(usage.prompt_tokens, PRESSURE_ANCHOR_PROMPT_TOKENS);

        // 压缩发生了且以 pressure 名义：卡落库、活跃段不再有归档原文。
        let rows = state
            .conversation_db
            .load_messages(&conversation.id)
            .unwrap();
        let cards: Vec<_> = rows.iter().filter(|m| m.role == "system").collect();
        assert_eq!(cards.len(), 1, "压力压缩必须产出恰好一张压缩卡");
        assert!(cards[0].content.contains(SUMMARY_MARKER));
        let active = state
            .conversation_db
            .load_active_messages(&conversation.id)
            .unwrap();
        assert!(
            !active
                .messages
                .iter()
                .any(|m| m.content.contains(FILLER_MARKER)),
            "归档原文必须退出活跃段"
        );

        // 压缩事件实时转发，trigger 名标注 pressure（前端进行中卡片据此区分文案）。
        {
            let events = events.lock();
            let stream = "agent://stream/scripted-pressure";
            assert!(
                events.iter().any(|event| {
                    event["event"] == stream
                        && event["data"]["type"] == "compactionStart"
                        && event["data"]["trigger"] == "pressure"
                }),
                "compactionStart(trigger=pressure) 必须实时转发"
            );
            assert!(events_contain(&events, stream, "compactionDone"));
        }
        model.assert_consumed();
        app.unlisten(event_listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}

// ═══════════════════════════ 场景 2：流式失败与重试 ═══════════════════════════
//
// 三条互不相同的失败路径，验收全部落在「历史拼装不脏」上：
// a. Probing 阶段 HTTP 500 → LlmManager 按预算重试，重试请求与首发逐字节相同；
// b. Streaming 阶段断流（首包已到）→ 生产语义**从不重试**：任务失败、半截正文
//    已到达前端事件流但库里没有任何 assistant/tool 行；重开一轮的历史无重复
//    assistant、无孤儿 tool 结果；
// c. 哑火（只有思考无正文）→ 消费同一重试预算，重试请求同历史；哑火尝试的
//    思考内容不得落库。

const RETRY_PROMPT: &str = "先拒绝一次再重试的场景";
const RETRY_FINAL: &str = "重试后已正常完成。";
const DISCONNECT_PROMPT: &str = "在断流场景中回答";
const DISCONNECT_PARTIAL: &str = "断流前的半截文本";
const RECOVERY_PROMPT: &str = "断流后重开一轮总结";
const RECOVERY_TEXT: &str = "断流后已重开并正常回答。";
const SILENCE_PROMPT: &str = "先哑火再重试的场景";
const SILENCE_FINAL: &str = "哑火重试后给出正文。";

fn retry_net_policy() -> NetPolicy {
    NetPolicy {
        max_retries: 1,
        retry_delay_secs: 0.01,
        retry_http_statuses: "500-599".into(),
        first_byte_timeout_secs: 5,
        ..Default::default()
    }
}

#[test]
fn scripted_production_loop_stream_failures_keep_history_clean() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let model = ScriptedModel::start(vec![
            // ── a. Probing 阶段 500 → 重试 ──
            ModelStep {
                label: "probing failure (HTTP 500)",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| m["role"] == "user" && m["content"] == RETRY_PROMPT),
                        "missing retry scenario prompt",
                    )
                }),
                frames: vec![],
                error_status: Some(500),
                abort_stream: false,
            },
            ModelStep {
                label: "probing retry succeeds",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| m["role"] == "user" && m["content"] == RETRY_PROMPT),
                        "retry request lost the prompt",
                    )
                }),
                frames: tool_frames("retry-call", COMMAND),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "retry round feedback",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages.last().is_some_and(|m| {
                            m["role"] == "tool"
                                && m["tool_call_id"] == "retry-call"
                                && m["content"] == OUTPUT
                        }),
                        "tool output missing after retried tool call",
                    )
                }),
                frames: text_frames(RETRY_FINAL),
                error_status: None,
                abort_stream: false,
            },
            // ── b. Streaming 阶段断流：传输层断线会重试，重试预算耗尽后才失败 ──
            ModelStep {
                label: "partial stream then abort",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages.last().is_some_and(|m| m["content"] == DISCONNECT_PROMPT),
                        "missing disconnect scenario prompt",
                    )
                }),
                frames: vec![
                    json!({"choices": [{"index": 0, "delta": {"role": "assistant", "content": DISCONNECT_PARTIAL}, "finish_reason": null}]}),
                    json!({"choices": [{"index": 0, "delta": {}, "finish_reason": null}]}),
                ],
                error_status: None,
                abort_stream: true,
            },
            ModelStep {
                label: "partial stream then abort again (retry exhausted)",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages.last().is_some_and(|m| m["content"] == DISCONNECT_PROMPT)
                            && messages.iter().all(|m| m["role"] != "assistant"),
                        "断线重试必须原样重发历史，不得夹带上一次的半截 assistant",
                    )
                }),
                frames: vec![
                    json!({"choices": [{"index": 0, "delta": {"role": "assistant", "content": DISCONNECT_PARTIAL}, "finish_reason": null}]}),
                    json!({"choices": [{"index": 0, "delta": {}, "finish_reason": null}]}),
                ],
                error_status: None,
                abort_stream: true,
            },
            ModelStep {
                label: "reload after disconnect",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .iter()
                            .map(|m| m["role"].as_str().unwrap_or_default())
                            .collect::<Vec<_>>()
                            == vec!["system", "user", "user"],
                        "重载后的历史不得出现重复 assistant 行或孤儿 tool 结果",
                    )?;
                    require(
                        messages[1]["content"] == DISCONNECT_PROMPT
                            && messages[2]["content"] == RECOVERY_PROMPT,
                        "断流前后的两条用户消息必须原样保留",
                    )
                }),
                frames: text_frames(RECOVERY_TEXT),
                error_status: None,
                abort_stream: false,
            },
            // ── c. 哑火（仅思考无正文）→ 重试 ──
            ModelStep {
                label: "silent attempt",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| m["role"] == "user" && m["content"] == SILENCE_PROMPT),
                        "missing silence scenario prompt",
                    )
                }),
                frames: reasoning_only_frames(),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "silence retry succeeds",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| m["role"] == "user" && m["content"] == SILENCE_PROMPT),
                        "silence retry lost the prompt",
                    )
                }),
                frames: text_frames(SILENCE_FINAL),
                error_status: None,
                abort_stream: false,
            },
        ])
        .await;
        let exec = Arc::new(ScriptedExec::default().with_output(COMMAND, OUTPUT));
        let state = isolated_state_with(
            dir.path(),
            &model.base_url,
            exec.clone(),
            retry_net_policy(),
        );
        app.manage(state.clone());
        let parent = state
            .conversation_db
            .create_conversation("scripted-connection", "parent")
            .unwrap();
        state
            .agent_tasks
            .write()
            .insert("scripted-parent".into(), parent_task_fixture("scripted-parent", &parent.id));
        let (events, event_listener) = capture_events(&app);
        let manager = AgentManager::new(state.clone());

        // ── a. Probing 500 → 重试原样重发同一段历史 ──
        let conv_retry = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "retry-probing", &parent.id)
            .unwrap();
        let first_idx = model.requests().len();
        let handle = manager
            .spawn(
                app.handle(),
                local_spec("scripted-retry", &conv_retry.id, RETRY_PROMPT, AgentMode::Auto),
            )
            .await
            .unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("retry round completed");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(RETRY_FINAL));
        assert_eq!(*exec.commands.lock(), vec![COMMAND]);
        let requests = model.requests();
        assert_eq!(
            requests[first_idx]["messages"], requests[first_idx + 1]["messages"],
            "重试必须原样重发同一段历史（不得重复 assistant、不得夹带半截内容）"
        );
        {
            let events = events.lock();
            let retrying: Vec<&Value> = events
                .iter()
                .filter(|e| {
                    e["event"] == "agent://stream/scripted-retry"
                        && e["data"]["type"] == "retrying"
                })
                .collect();
            assert_eq!(retrying.len(), 1, "Probing 500 恰好触发一次重试事件");
            assert_eq!(retrying[0]["data"]["attempt"], 1);
            assert_eq!(retrying[0]["data"]["maxAttempts"], 2);
        }
        let rows = state.conversation_db.load_messages(&conv_retry.id).unwrap();
        assert_eq!(
            rows.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
            vec!["user", "assistant", "tool", "assistant"],
            "重试成功后库里只有一条 assistant 工具组，没有重复行"
        );
        assert_eq!(rows[0].turn_state.as_deref(), Some("completed"));

        // ── b. 断流：任务失败、无持久化残留、重开历史干净 ──
        let conv_abort = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "disconnect", &parent.id)
            .unwrap();
        let handle = manager
            .spawn(
                app.handle(),
                local_spec(
                    "scripted-disconnect",
                    &conv_abort.id,
                    DISCONNECT_PROMPT,
                    AgentMode::Auto,
                ),
            )
            .await
            .unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("failed loop must still return");
        assert_eq!(result, None, "Streaming 阶段的失败不产出最终文本");
        assert_eq!(
            state.agent_tasks.read()["scripted-disconnect"].status,
            AgentStatus::Failed
        );
        assert_eq!(
            state.agent_tasks.read()["scripted-disconnect"]
                .prompt
                .capacity(),
            0
        );
        assert!(
            state.agent_tasks.read()["scripted-disconnect"]
                .failure
                .as_deref()
                .is_some_and(|reason| !reason.trim().is_empty()),
            "失败必须把具体原因记在任务上，子 agent 工具才能把它交回主 agent"
        );
        {
            let rows = state.conversation_db.load_messages(&conv_abort.id).unwrap();
            assert_eq!(
                rows.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
                vec!["user"],
                "断流后库里只有用户锚点行：半截 assistant 与孤儿 tool 结果一律不落库"
            );
            assert_eq!(rows[0].content, DISCONNECT_PROMPT);
            assert_eq!(
                rows[0].turn_state.as_deref(),
                Some("failed"),
                "锚点行必须留下「未正常收尾」的持久证据"
            );
        }
        {
            let events = events.lock();
            let stream_events: Vec<&Value> = events
                .iter()
                .filter(|e| e["event"] == "agent://stream/scripted-disconnect")
                .collect();
            assert!(
                stream_events.iter().any(|e| {
                    e["data"]["type"] == "textDelta" && e["data"]["text"] == DISCONNECT_PARTIAL
                }),
                "断流前的半截正文已经实时到达前端事件流"
            );
            assert_eq!(
                stream_events.iter().filter(|e| e["data"]["type"] == "error").count(),
                1,
                "断流重试耗尽后只能发一次终态事件"
            );
            let retrying: Vec<&&Value> = stream_events
                .iter()
                .filter(|e| e["data"]["type"] == "retrying")
                .collect();
            assert_eq!(retrying.len(), 1, "断流先重试一次（预算 1 次），耗尽后才失败");
            assert_eq!(
                retrying[0]["data"]["discardPartial"], true,
                "流中途重试必须通知前端撤掉已上屏的半截内容"
            );
            assert!(!events_contain(
                &events,
                "agent://stream/scripted-disconnect",
                "done"
            ));
        }
        // 重开一轮：库里的历史 = [user]，投影后无重复 assistant、无孤儿 tool
        let reopened = ConversationDb::new(dir.path().join("conversations.db")).unwrap();
        let reloaded_rows = reopened.load_messages(&conv_abort.id).unwrap();
        let mut spec = local_spec(
            "scripted-recover",
            &conv_abort.id,
            RECOVERY_PROMPT,
            AgentMode::Auto,
        );
        spec.history = reopened
            .resolve_llm_history(&conv_abort.id, &snapshot_from_rows(&reloaded_rows))
            .unwrap();
        drop(reopened);
        let handle = manager.spawn(app.handle(), spec).await.unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("recovery round completed");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(RECOVERY_TEXT));
        let rows = state.conversation_db.load_messages(&conv_abort.id).unwrap();
        assert_eq!(
            rows.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
            vec!["user", "user", "assistant"]
        );
        assert_eq!(rows[0].turn_state.as_deref(), Some("failed"));
        assert_eq!(rows[1].turn_state.as_deref(), Some("completed"));

        // ── c. 哑火：思考不算正文，自动重试且思考不落库 ──
        let conv_silence = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "silence", &parent.id)
            .unwrap();
        let silence_idx = model.requests().len();
        let handle = manager
            .spawn(
                app.handle(),
                local_spec(
                    "scripted-silence",
                    &conv_silence.id,
                    SILENCE_PROMPT,
                    AgentMode::Auto,
                ),
            )
            .await
            .unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("silence round completed");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(SILENCE_FINAL));
        let requests = model.requests();
        assert_eq!(
            requests[silence_idx]["messages"], requests[silence_idx + 1]["messages"],
            "哑火重试必须重发同一段历史"
        );
        assert!(events_contain(
            &events.lock(),
            "agent://stream/scripted-silence",
            "retrying"
        ));
        let rows = state.conversation_db.load_messages(&conv_silence.id).unwrap();
        assert_eq!(
            rows.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
            vec!["user", "assistant"],
            "哑火尝试的思考内容不得落库"
        );
        assert_eq!(rows[1].content, SILENCE_FINAL);

        model.assert_consumed();
        app.unlisten(event_listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}

// ═══════════════════════════ 场景 3：持久化失败降级 ═══════════════════════════
//
// 写失败注入 = messages 表上的 INSERT 触发器 RAISE(ABORT)（立即失败，不依赖
// busy 等待）。验收：
// a. 回合照常跑完：任务 Completed、事件流完整（toolResult / done）、
//    库里零新增行、旧历史连回合状态原样保留（不清空、不写半截行）；
// b. 读失败（另一连接把 messages 表改名藏起来；WAL 下写锁不挡读，锁不住）：真实压缩命令以结构化
//    AppError::Agent（「读取会话历史失败」前缀）返回，库不动、不落卡；
// c. 解除注入后可恢复：照常落库、行序与回合状态正确。

const PERSIST_PROMPT: &str = "持久化降级场景的一轮";
const PERSIST_FINAL: &str = "写库失败时任务仍然完成。";
const RECOVER_PROMPT: &str = "恢复后继续补一轮";
const RECOVER_FINAL: &str = "锁释放后写入恢复。";

#[test]
fn scripted_production_loop_persistence_failure_degrades_safely() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let model = ScriptedModel::start(vec![
            ModelStep {
                label: "baseline initial",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| m["role"] == "user" && m["content"] == PROMPT),
                        "missing baseline prompt",
                    )
                }),
                frames: tool_frames("persist-call", COMMAND),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "baseline feedback",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages.last().is_some_and(|m| {
                            m["role"] == "tool"
                                && m["tool_call_id"] == "persist-call"
                                && m["content"] == OUTPUT
                        }),
                        "baseline tool result missing",
                    )
                }),
                frames: text_frames(FINAL_TEXT),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "degraded turn initial",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .iter()
                            .map(|m| m["role"].as_str().unwrap_or_default())
                            .collect::<Vec<_>>()
                            == vec!["system", "user", "assistant", "tool", "assistant", "user"],
                        "降级回合的历史 = 回合 1 全量 + 新指令",
                    )?;
                    require(
                        messages.last().is_some_and(|m| m["content"] == PERSIST_PROMPT),
                        "missing degraded prompt",
                    )
                }),
                frames: tool_frames("degraded-call", COMMAND),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "degraded turn feedback",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages.last().is_some_and(|m| {
                            m["role"] == "tool"
                                && m["tool_call_id"] == "degraded-call"
                                && m["content"] == OUTPUT
                        }),
                        "degraded tool result missing",
                    )
                }),
                frames: text_frames(PERSIST_FINAL),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "recovery turn initial",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .iter()
                            .map(|m| m["role"].as_str().unwrap_or_default())
                            .collect::<Vec<_>>()
                            == vec!["system", "user", "assistant", "tool", "assistant", "user"],
                        "恢复回合的历史必须只含已落库的回合 1 + 新指令（降级回合未写入的内容不得 phantom 复现）",
                    )?;
                    require(
                        messages.last().is_some_and(|m| m["content"] == RECOVER_PROMPT),
                        "missing recovery prompt",
                    )
                }),
                frames: tool_frames("recover-call", COMMAND),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "recovery turn feedback",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages.last().is_some_and(|m| {
                            m["role"] == "tool"
                                && m["tool_call_id"] == "recover-call"
                                && m["content"] == OUTPUT
                        }),
                        "recovery tool result missing",
                    )
                }),
                frames: text_frames(RECOVER_FINAL),
                error_status: None,
                abort_stream: false,
            },
        ])
        .await;
        let exec = Arc::new(ScriptedExec::default().with_output(COMMAND, OUTPUT));
        let state = isolated_state(dir.path(), &model.base_url, exec.clone());
        app.manage(state.clone());
        let parent = state
            .conversation_db
            .create_conversation("scripted-connection", "parent")
            .unwrap();
        state
            .agent_tasks
            .write()
            .insert("scripted-parent".into(), parent_task_fixture("scripted-parent", &parent.id));
        let (events, event_listener) = capture_events(&app);
        let manager = AgentManager::new(state.clone());
        let conversation = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "persistence", &parent.id)
            .unwrap();

        // ── 基线：正常回合，产生 4 行历史 ──
        let handle = manager
            .spawn(
                app.handle(),
                local_spec(
                    "scripted-persist-base",
                    &conversation.id,
                    PROMPT,
                    AgentMode::Auto,
                ),
            )
            .await
            .unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("baseline round completed");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(FINAL_TEXT));
        let rows = state
            .conversation_db
            .load_messages(&conversation.id)
            .unwrap();
        assert_eq!(rows.len(), 4);

        // ── 注入写失败：messages 表的 INSERT 一律 RAISE(ABORT)（读路径不受影响）──
        let injector = rusqlite::Connection::open(dir.path().join("conversations.db")).unwrap();
        injector
            .execute_batch(
                "CREATE TRIGGER scripted_fail_message_insert BEFORE INSERT ON messages
                 BEGIN SELECT RAISE(ABORT, 'injected message write failure'); END;",
            )
            .unwrap();

        // ── a. 降级回合：照常跑完，库里零新增 ──
        let mut spec = local_spec(
            "scripted-persist-degraded",
            &conversation.id,
            PERSIST_PROMPT,
            AgentMode::Auto,
        );
        spec.history = state
            .conversation_db
            .resolve_llm_history(&conversation.id, &snapshot_from_rows(&rows))
            .unwrap();
        let handle = manager.spawn(app.handle(), spec).await.unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("degraded round completed");
        model.assert_no_errors();
        assert_eq!(
            result.as_deref(),
            Some(PERSIST_FINAL),
            "消息写入失败不阻断任务"
        );
        assert_eq!(
            state.agent_tasks.read()["scripted-persist-degraded"].status,
            AgentStatus::Completed
        );
        assert!(events_contain(
            &events.lock(),
            "agent://stream/scripted-persist-degraded",
            "toolResult"
        ));
        assert!(events_contain(
            &events.lock(),
            "agent://stream/scripted-persist-degraded",
            "done"
        ));
        let rows_after = state
            .conversation_db
            .load_messages(&conversation.id)
            .unwrap();
        assert_eq!(
            rows_after.len(),
            4,
            "降级回合不得在库里留下任何新行或半截行"
        );
        assert_eq!(
            rows_after.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(),
            rows.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(),
            "旧历史原样保留"
        );
        assert_eq!(
            rows_after[0].turn_state.as_deref(),
            Some("completed"),
            "回合 2 没有锚点，不得动回合 1 的收尾状态"
        );
        let resolved_after = state
            .conversation_db
            .resolve_llm_history(&conversation.id, &snapshot_from_rows(&rows_after))
            .unwrap();
        assert_eq!(
            resolved_after.len(),
            4,
            "写失败后的重投影仍是完整旧历史（历史不丢）"
        );

        injector
            .execute_batch("DROP TRIGGER scripted_fail_message_insert;")
            .unwrap();
        drop(injector);

        // ── b. 读失败：压缩命令以结构化 AppError 返回，库不动 ──
        // 会话库跑在 WAL 下，写锁不挡读者，所以不能再靠 `BEGIN EXCLUSIVE` 制造读失败。
        // 改成另一连接把 messages 表改名藏起来：应用连接的下一次读取立刻
        // "no such table"（与 a 一样不依赖 busy 等待）。快照先取，藏表只罩住命令
        // 执行本身，命令一返回就改回去。
        let snapshot = snapshot_from_rows(
            &state.conversation_db.load_messages(&conversation.id).unwrap(),
        );
        let hider = rusqlite::Connection::open(dir.path().join("conversations.db")).unwrap();
        hider
            .execute_batch("ALTER TABLE messages RENAME TO messages_hidden;")
            .unwrap();
        let compact_error = crate::commands::agent_compact::agent_compact_conversation(
            app.handle().clone(),
            app.state::<AppState>(),
            conversation.id.clone(),
            "scripted-compact-fail".into(),
            snapshot,
        )
        .await;
        hider
            .execute_batch("ALTER TABLE messages_hidden RENAME TO messages;")
            .unwrap();
        drop(hider);
        let Err(compact_error) = compact_error else {
            panic!("expected the compaction command to fail while the messages table is unreadable");
        };
        match compact_error {
            AppError::Agent(message) => assert!(
                message.starts_with("读取会话历史失败"),
                "结构化错误必须说明是读取历史失败：{message}"
            ),
            other => panic!("expected structured AppError::Agent, got: {other:?}"),
        }
        let rows_locked = state
            .conversation_db
            .load_messages(&conversation.id)
            .unwrap();
        assert_eq!(rows_locked.len(), 4, "失败的压缩不得动库");
        assert!(
            !rows_locked.iter().any(|m| m.role == "system"),
            "不得落下任何压缩卡"
        );

        // ── c. 解除后可恢复 ──
        let mut spec = local_spec(
            "scripted-persist-recover",
            &conversation.id,
            RECOVER_PROMPT,
            AgentMode::Auto,
        );
        spec.history = state
            .conversation_db
            .resolve_llm_history(&conversation.id, &snapshot_from_rows(&rows_locked))
            .unwrap();
        let handle = manager.spawn(app.handle(), spec).await.unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("recovery round completed");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(RECOVER_FINAL));
        let rows = state
            .conversation_db
            .load_messages(&conversation.id)
            .unwrap();
        assert_eq!(
            rows.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
            vec![
                "user", "assistant", "tool", "assistant", "user", "assistant", "tool", "assistant"
            ],
            "恢复回合照常跑完整工具组（降级回合留下的缺口不 phantom 复现）"
        );
        assert_eq!(rows[4].content, RECOVER_PROMPT);
        assert_eq!(rows[7].content, RECOVER_FINAL);
        assert_eq!(rows[4].turn_state.as_deref(), Some("completed"));

        model.assert_consumed();
        app.unlisten(event_listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}

// ═══════════════════════════ 场景 4：审批的其它既有路径 ═══════════════════════════
//
// Agent 模式（逐条人审）。两条路径：
// a. 批准 → 命令真实到达 transport、结果回灌、回合完成；
// b. 一轮两个调用：批准第一个、**带理由**拒绝第二个 —— 被拒的命令不得到达
//    transport，拒绝理由原文转达给模型；两个调用保留在同一条 assistant 行上。
// （「模型审批尚未返回时的取消」是已知独立竞态，修它会改行为，仍不在本场景。）

const COMMAND_A: &str = "Write-Output approved-path";
const OUTPUT_A: &str = "approved-path\n";
const COMMAND_B: &str = "Write-Output denied-path";
const APPROVAL_PROMPT: &str = "审批通过后继续执行的场景";
const APPROVAL_FINAL: &str = "审批后已执行并汇总。";
const MIXED_PROMPT: &str = "一轮里两个调用：一个批一个拒";
const MIXED_FINAL: &str = "混合审批轮已完成。";
const REJECT_REASON: &str = "第二条现在不要跑";

#[test]
fn scripted_production_loop_approval_paths() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let model = ScriptedModel::start(vec![
            ModelStep {
                label: "approve initial",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages.last().is_some_and(|m| {
                            m["role"] == "user" && m["content"] == APPROVAL_PROMPT
                        }),
                        "missing approval scenario prompt",
                    )
                }),
                frames: tool_frames("approved-call", COMMAND_A),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "approve feedback",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages.last().is_some_and(|m| {
                            m["role"] == "tool"
                                && m["tool_call_id"] == "approved-call"
                                && m["content"] == OUTPUT_A
                        }),
                        "approved command output must reach the model",
                    )
                }),
                frames: text_frames(APPROVAL_FINAL),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "mixed initial",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| m["role"] == "user" && m["content"] == MIXED_PROMPT),
                        "missing mixed scenario prompt",
                    )
                }),
                frames: two_tool_frames("mixed-a", COMMAND_A, "mixed-b", COMMAND_B),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "mixed feedback",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .iter()
                            .map(|m| m["role"].as_str().unwrap_or_default())
                            .collect::<Vec<_>>()
                            == vec!["system", "user", "assistant", "tool", "tool"],
                        "一轮两个调用 = 一条 assistant + 两条 tool",
                    )?;
                    let calls = messages[2]["tool_calls"]
                        .as_array()
                        .ok_or("missing calls")?;
                    require(
                        calls.len() == 2
                            && calls[0]["id"] == "mixed-a"
                            && calls[1]["id"] == "mixed-b",
                        "两个调用必须保留在同一条 assistant 上且顺序不变",
                    )?;
                    require(
                        messages[3]["tool_call_id"] == "mixed-a"
                            && messages[3]["content"] == OUTPUT_A,
                        "approved result missing",
                    )?;
                    let rejection = messages[4]["content"].as_str().unwrap_or_default();
                    require(
                        messages[4]["tool_call_id"] == "mixed-b"
                            && rejection.contains("用户拒绝了这次调用")
                            && rejection.contains(REJECT_REASON),
                        "拒绝理由必须原样转达给模型",
                    )
                }),
                frames: text_frames(MIXED_FINAL),
                error_status: None,
                abort_stream: false,
            },
        ])
        .await;
        let exec = Arc::new(
            ScriptedExec::default()
                .with_output(COMMAND_A, OUTPUT_A)
                .with_output(COMMAND, OUTPUT),
        );
        let state = isolated_state(dir.path(), &model.base_url, exec.clone());
        app.manage(state.clone());
        let parent = state
            .conversation_db
            .create_conversation("scripted-connection", "parent")
            .unwrap();
        state.agent_tasks.write().insert(
            "scripted-parent".into(),
            parent_task_fixture("scripted-parent", &parent.id),
        );
        let (events, event_listener) = capture_events(&app);
        let (interaction_tx, mut interaction_rx) = mpsc::unbounded_channel::<Value>();
        let interaction_listener = app.listen(AGENT_INTERACTION_EVENT, move |event| {
            let _ = interaction_tx
                .send(serde_json::from_str(event.payload()).expect("interaction JSON"));
        });
        let manager = AgentManager::new(state.clone());

        // ── a. 批准 → 继续执行 ──
        let conv_approve = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "approve", &parent.id)
            .unwrap();
        let handle = manager
            .spawn(
                app.handle(),
                local_spec(
                    "scripted-approve",
                    &conv_approve.id,
                    APPROVAL_PROMPT,
                    AgentMode::Agent,
                ),
            )
            .await
            .unwrap();
        let approval = tokio::time::timeout(DEADLINE, interaction_rx.recv())
            .await
            .expect("approval arrived")
            .expect("approval channel");
        assert_eq!(approval["taskId"], "scripted-approve");
        assert_eq!(approval["kind"], "approval");
        assert_eq!(approval["approval"]["toolCallId"], "approved-call");
        assert_eq!(approval["approval"]["toolName"], "local_bash");
        assert_eq!(approval["approval"]["arguments"]["command"], COMMAND_A);
        crate::commands::agent_lifecycle::agent_approve_operation(
            app.handle().clone(),
            app.state::<AppState>(),
            "scripted-approve".into(),
            "approved-call".into(),
        )
        .await
        .unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("approved round completed");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(APPROVAL_FINAL));
        assert_eq!(*exec.commands.lock(), vec![COMMAND_A]);
        let rows = state
            .conversation_db
            .load_messages(&conv_approve.id)
            .unwrap();
        assert_eq!(
            rows.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
            vec!["user", "assistant", "tool", "assistant"]
        );
        assert_eq!(rows[2].content, OUTPUT_A);
        assert_eq!(rows[0].turn_state.as_deref(), Some("completed"));

        // ── b. 一轮两调用：批一个、带理由拒一个 ──
        let conv_mixed = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "mixed", &parent.id)
            .unwrap();
        let handle = manager
            .spawn(
                app.handle(),
                local_spec(
                    "scripted-mixed",
                    &conv_mixed.id,
                    MIXED_PROMPT,
                    AgentMode::Agent,
                ),
            )
            .await
            .unwrap();
        let first = tokio::time::timeout(DEADLINE, interaction_rx.recv())
            .await
            .expect("first approval arrived")
            .expect("first approval channel");
        assert_eq!(first["approval"]["toolCallId"], "mixed-a");
        crate::commands::agent_lifecycle::agent_approve_operation(
            app.handle().clone(),
            app.state::<AppState>(),
            "scripted-mixed".into(),
            "mixed-a".into(),
        )
        .await
        .unwrap();
        let second = tokio::time::timeout(DEADLINE, interaction_rx.recv())
            .await
            .expect("second approval arrived")
            .expect("second approval channel");
        assert_eq!(second["approval"]["toolCallId"], "mixed-b");
        crate::commands::agent_lifecycle::agent_reject_operation(
            app.handle().clone(),
            app.state::<AppState>(),
            "scripted-mixed".into(),
            "mixed-b".into(),
            Some(REJECT_REASON.into()),
        )
        .await
        .unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("mixed round completed");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(MIXED_FINAL));
        let commands = exec.commands.lock();
        assert_eq!(
            commands.iter().filter(|c| **c == COMMAND_A).count(),
            2,
            "两次批准的调用都真实执行"
        );
        assert!(
            !commands.iter().any(|c| c == COMMAND_B),
            "被拒的命令绝不到达 transport"
        );
        drop(commands);
        let rows = state.conversation_db.load_messages(&conv_mixed.id).unwrap();
        assert_eq!(
            rows.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
            vec!["user", "assistant", "tool", "tool", "assistant"]
        );
        let calls: Vec<Value> = serde_json::from_str(rows[1].tool_calls_json.as_deref().unwrap())
            .expect("assistant tool calls json");
        assert_eq!(
            calls
                .iter()
                .map(|c| c["id"].as_str().unwrap_or_default())
                .collect::<Vec<_>>(),
            vec!["mixed-a", "mixed-b"],
            "并行调用保留在同一条 assistant 行（跨 task 重建历史靠它）"
        );
        let result_a: Value =
            serde_json::from_str(rows[2].tool_calls_json.as_deref().unwrap()).unwrap();
        assert_eq!(result_a["success"], true);
        assert_eq!(result_a["blocked"], false);
        let result_b: Value =
            serde_json::from_str(rows[3].tool_calls_json.as_deref().unwrap()).unwrap();
        assert_eq!(result_b["success"], false);
        assert_eq!(result_b["blocked"], true);
        assert!(rows[3].content.contains(REJECT_REASON));
        assert_eq!(rows[0].turn_state.as_deref(), Some("completed"));
        // 两条路径都要以自然结束收场（前端按 done 事件落「已完成」）
        assert!(events_contain(
            &events.lock(),
            "agent://stream/scripted-approve",
            "done"
        ));
        assert!(events_contain(
            &events.lock(),
            "agent://stream/scripted-mixed",
            "done"
        ));

        model.assert_consumed();
        app.unlisten(interaction_listener);
        app.unlisten(event_listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}

// ═══════════════════════════ 场景 5：多工具批次 ═══════════════════════════
//
// 一轮多个 tool call（Auto，无人审）。验收：结果按原始调用顺序回灌；
// 库里两个调用保留在同一条 assistant 行上；重载后投影重建的工具组
// 顺序不变、在下一个 user 之前闭合（无孤儿 tool 结果）。

const SEQ_CMD_A: &str = "Write-Output batch-first";
const SEQ_OUT_A: &str = "batch-first\n";
const SEQ_CMD_B: &str = "Write-Output batch-second";
const SEQ_OUT_B: &str = "batch-second\n";
const BATCH_PROMPT: &str = "一轮里跑两个顺序命令";
const BATCH_FINAL: &str = "两个结果都已收到。";
const BATCH_RELOAD_PROMPT: &str = "按批次结果继续总结";
const BATCH_RELOAD_TEXT: &str = "已按批次顺序复核。";

#[test]
fn scripted_production_loop_multi_tool_round_and_reload_closure() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let model = ScriptedModel::start(vec![
            ModelStep {
                label: "batch initial",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| m["role"] == "user" && m["content"] == BATCH_PROMPT),
                        "missing batch scenario prompt",
                    )
                }),
                frames: two_tool_frames("batch-a", SEQ_CMD_A, "batch-b", SEQ_CMD_B),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "batch feedback",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .iter()
                            .map(|m| m["role"].as_str().unwrap_or_default())
                            .collect::<Vec<_>>()
                            == vec!["system", "user", "assistant", "tool", "tool"],
                        "两个工具结果必须按序回灌",
                    )?;
                    require(
                        messages[3]["tool_call_id"] == "batch-a"
                            && messages[3]["content"] == SEQ_OUT_A,
                        "first result missing or out of order",
                    )?;
                    require(
                        messages[4]["tool_call_id"] == "batch-b"
                            && messages[4]["content"] == SEQ_OUT_B,
                        "second result missing or out of order",
                    )
                }),
                frames: text_frames(BATCH_FINAL),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "batch reload",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .iter()
                            .map(|m| m["role"].as_str().unwrap_or_default())
                            .collect::<Vec<_>>()
                            == vec![
                                "system",
                                "user",
                                "assistant",
                                "tool",
                                "tool",
                                "assistant",
                                "user",
                            ],
                        "重载后的历史必须在新 user 之前闭合工具组",
                    )?;
                    let calls = messages[2]["tool_calls"]
                        .as_array()
                        .ok_or("missing calls")?;
                    require(
                        calls.len() == 2
                            && calls[0]["id"] == "batch-a"
                            && calls[1]["id"] == "batch-b",
                        "投影必须把两个调用重建在同一条 assistant 上且保序",
                    )?;
                    require(
                        messages[3]["tool_call_id"] == "batch-a"
                            && messages[3]["content"] == SEQ_OUT_A,
                        "reloaded first result drifted",
                    )?;
                    require(
                        messages[4]["tool_call_id"] == "batch-b"
                            && messages[4]["content"] == SEQ_OUT_B,
                        "reloaded second result drifted",
                    )?;
                    require(
                        messages[5]["content"] == BATCH_FINAL,
                        "previous final answer was lost",
                    )?;
                    require(
                        messages[6]["content"] == BATCH_RELOAD_PROMPT,
                        "new prompt is not at the history tail",
                    )
                }),
                frames: text_frames(BATCH_RELOAD_TEXT),
                error_status: None,
                abort_stream: false,
            },
        ])
        .await;
        let exec = Arc::new(
            ScriptedExec::default()
                .with_output(SEQ_CMD_A, SEQ_OUT_A)
                .with_output(SEQ_CMD_B, SEQ_OUT_B),
        );
        let state = isolated_state(dir.path(), &model.base_url, exec.clone());
        app.manage(state.clone());
        let parent = state
            .conversation_db
            .create_conversation("scripted-connection", "parent")
            .unwrap();
        state.agent_tasks.write().insert(
            "scripted-parent".into(),
            parent_task_fixture("scripted-parent", &parent.id),
        );
        let (events, event_listener) = capture_events(&app);
        let manager = AgentManager::new(state.clone());
        let conversation = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "batch", &parent.id)
            .unwrap();

        let handle = manager
            .spawn(
                app.handle(),
                local_spec(
                    "scripted-batch",
                    &conversation.id,
                    BATCH_PROMPT,
                    AgentMode::Auto,
                ),
            )
            .await
            .unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("batch round completed");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(BATCH_FINAL));
        assert_eq!(
            *exec.commands.lock(),
            vec![SEQ_CMD_A, SEQ_CMD_B],
            "顺序执行且按调用顺序到达 transport"
        );
        let rows = state
            .conversation_db
            .load_messages(&conversation.id)
            .unwrap();
        assert_eq!(
            rows.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
            vec!["user", "assistant", "tool", "tool", "assistant"]
        );
        let calls: Vec<Value> = serde_json::from_str(rows[1].tool_calls_json.as_deref().unwrap())
            .expect("assistant tool calls json");
        assert_eq!(
            calls
                .iter()
                .map(|c| c["id"].as_str().unwrap_or_default())
                .collect::<Vec<_>>(),
            vec!["batch-a", "batch-b"]
        );
        assert_eq!(rows[0].turn_state.as_deref(), Some("completed"));

        // 重载：投影重建的工具组必须闭合且保序
        let reopened = ConversationDb::new(dir.path().join("conversations.db")).unwrap();
        let reloaded_rows = reopened.load_messages(&conversation.id).unwrap();
        let mut spec = local_spec(
            "scripted-batch-reload",
            &conversation.id,
            BATCH_RELOAD_PROMPT,
            AgentMode::Auto,
        );
        spec.history = reopened
            .resolve_llm_history(&conversation.id, &snapshot_from_rows(&reloaded_rows))
            .unwrap();
        drop(reopened);
        let handle = manager.spawn(app.handle(), spec).await.unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("batch reload completed");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(BATCH_RELOAD_TEXT));
        assert_eq!(
            *exec.commands.lock(),
            vec![SEQ_CMD_A, SEQ_CMD_B],
            "重载不得重放旧调用"
        );
        let rows = state
            .conversation_db
            .load_messages(&conversation.id)
            .unwrap();
        assert_eq!(rows.len(), 7);
        assert!(events_contain(
            &events.lock(),
            "agent://stream/scripted-batch",
            "done"
        ));

        model.assert_consumed();
        app.unlisten(event_listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}

// ═══════════════════════ 场景 5b：建议卡片放完即收尾 ═══════════════════════
//
// 主 agent 一轮里「结论 + 只调 suggest_next」→ 卡片执行完就结束本轮，**不再请求
// 模型**（再请求一次模型几乎必然补一句废话挂在卡片下面）。参数不合规的卡片照常
// 回到模型让它改正。脚本里只排了该排的请求，多发一次就会被 `assert_consumed` /
// 「没有脚本步骤」的报错抓到。

const CARD_PROMPT: &str = "看一下服务状态";
const CARD_CONCLUSION: &str = "服务一切正常 SCRIPTED-CARD-CONCLUSION。";
const CARD_RETRY_PROMPT: &str = "再看一次";
const CARD_RETRY_FINAL: &str = "改好了参数再放一次卡片。";

fn conclusion_with_card_frames(call_id: &str, text: &str, arguments: &Value) -> Vec<Value> {
    vec![
        json!({"choices": [{"index": 0, "delta": {"role": "assistant", "content": text}, "finish_reason": null}]}),
        json!({"choices": [{"index": 0, "delta": {"tool_calls": [
            {"index": 0, "id": call_id, "type": "function",
             "function": {"name": "suggest_next", "arguments": arguments.to_string()}}
        ]}, "finish_reason": null}]}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
    ]
}

const CARD_SESSION: &str = "card-session";

/// 主任务要有一条在册的 SSH 会话（`register_loopback_session`），否则开局即收场。
fn main_spec(task_id: &str, conversation_id: &str, prompt: &str) -> AgentSpec {
    AgentSpec {
        role: AgentRole::Main,
        session_id: CARD_SESSION.into(),
        ..local_spec(task_id, conversation_id, prompt, AgentMode::Auto)
    }
}

/// 请求里的用户消息 = 发送时间标记（`[日期 星期 时:分 时区]`）+ 换行 + 原文。
fn is_stamped_prompt(message: &Value, prompt: &str) -> bool {
    message["role"] == "user"
        && message["content"]
            .as_str()
            .is_some_and(|c| c.starts_with('[') && c.ends_with(&format!("\n{prompt}")))
}

/// 主 agent 的请求只校验模型与流式（主 agent 的工具集里没有 `local_bash`）。
fn main_request_messages(request: &Value) -> Result<&Vec<Value>, String> {
    require(request["model"] == MODEL_NAME, "wrong model")?;
    let messages = request["messages"].as_array().ok_or("missing messages")?;
    require(
        request["tools"].as_array().is_some_and(|tools| {
            tools
                .iter()
                .any(|t| t["function"]["name"] == "suggest_next")
        }),
        "主 agent 的工具集里应有 suggest_next",
    )?;
    Ok(messages)
}

fn plan_request_messages(request: &Value) -> Result<&Vec<Value>, String> {
    let messages = main_request_messages(request)?;
    require(
        request["tools"].as_array().is_some_and(|tools| {
            ["create_plan", "edit_plan", "update_plan_item"]
                .iter()
                .all(|name| tools.iter().any(|tool| tool["function"]["name"] == *name))
        }),
        "主 agent 的工具集里应有计划工具",
    )?;
    Ok(messages)
}

fn tool_content<'a>(messages: &'a [Value], call_id: &str) -> Result<&'a str, String> {
    messages
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == call_id)
        .and_then(|message| message["content"].as_str())
        .ok_or_else(|| format!("missing tool result for {call_id}"))
}

const PLAN_PROMPT: &str = "完成两步检查并给出总结";
const PLAN_FINAL: &str = "两步检查均已完成，这是最终总结。";
const PLAN_COMPLETION_HINT: &str = "哪怕你上面已经完成了任务的回答";

#[tokio::test]
async fn scripted_plan_compaction_omits_only_restored_snapshot_and_keeps_boundary() {
    use crate::agent::context::{compact_if_needed, CompactionTrigger};
    use crate::llm::manager::LlmManager;
    use crate::llm::provider::{LlmConfig, LlmMessage, LlmRole, ToolCall};

    let model = ScriptedModel::start(vec![ModelStep {
        label: "summary after completing a restored plan",
        check: Box::new(|request| {
            let messages = request["messages"].as_array().ok_or("missing messages")?;
            require(
                !messages.iter().any(|m| m["role"] == "system"),
                "摘要不能带恢复时的旧计划指令",
            )?;
            require(
                messages[0]["content"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("当前计划: 用户说明")),
                "同前缀的用户原文必须保留",
            )?;
            require(
                tool_content(messages, "done")?.contains("计划已收尾"),
                "计划工具结果必须保留",
            )
        }),
        frames: summary_frames(),
        error_status: None,
        abort_stream: false,
    }])
    .await;
    let manager = LlmManager::new(LlmConfig {
        base_url: Some(model.base_url.clone()),
        model: MODEL_NAME.into(),
        api_key: "scripted-test-token".into(),
        max_retries: 0,
        first_byte_timeout_secs: 5,
        ..Default::default()
    })
    .unwrap();
    let mut user = LlmMessage::user(format!("当前计划: 用户说明\n{}", compact_long_prompt()));
    user.db_id = Some("user".into());
    let mut call = LlmMessage::assistant("");
    call.tool_calls = Some(vec![ToolCall {
        id: "done".into(),
        name: "update_plan_item".into(),
        arguments: json!({"item_id":"1", "status":"completed"}),
    }]);
    let mut messages = vec![
        LlmMessage::system("规则"),
        user,
        LlmMessage::system("当前计划:\n[○] 1. 检查服务\n请先完成当前步骤。"),
        call,
        LlmMessage {
            role: LlmRole::Tool,
            tool_call_id: Some("done".into()),
            db_id: Some("tail".into()),
            ..LlmMessage::assistant("步骤 1 已完成\n\n计划已收尾（1/1 步已结束）。")
        },
        LlmMessage::user("下一条指令"),
    ];
    let (_tx, mut rx) = watch::channel(false);
    let run = compact_if_needed(
        &mut messages,
        &manager,
        None,
        &crate::agent::context::meter::ToolSchema::default(),
        PRESSURE_WINDOW,
        None,
        CompactionTrigger::ContextOverflow,
        &mut rx,
        &|_| {},
    )
    .await;
    model.assert_consumed();
    assert_eq!(run.outcome.unwrap().tail_db_id.as_deref(), Some("tail"));
    assert_eq!(messages.len(), 3);
    assert!(messages[1].content.contains(SUMMARY_MARKER));
    assert_eq!(messages[2].content, "下一条指令");
}

#[test]
fn scripted_production_loop_content_only_plan_finishes_on_first_update() {
    const PROMPT: &str = "用计划跟踪进度，写一句关于春天的短文。";
    const ARTICLE: &str = "雨刚停，燕子就把春天衔进了屋檐。";
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let create = json!({"items": [{"title": "写短文"}]});
        let complete = json!({"item_id": "1", "status": "completed"});
        let model = ScriptedModel::start(vec![
            ModelStep {
                label: "track writing progress",
                check: Box::new(|request| {
                    let messages = plan_request_messages(request)?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| is_stamped_prompt(m, PROMPT)),
                        "missing writing prompt",
                    )
                }),
                frames: tool_call_frames("create", "create_plan", &create),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "finish writing",
                check: Box::new(|request| {
                    let messages = plan_request_messages(request)?;
                    require(
                        tool_content(messages, "create")?.starts_with("计划已创建"),
                        "missing writing plan",
                    )
                }),
                frames: tool_call_frames("finish", "update_plan_item", &complete),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "deliver article without a review round",
                check: Box::new(|request| {
                    let content = tool_content(plan_request_messages(request)?, "finish")?;
                    require(
                        content.starts_with("步骤 1 已完成")
                            && content.contains(PLAN_COMPLETION_HINT),
                        "没有验收标准的计划应直接完成并提醒交付",
                    )
                }),
                frames: text_frames(ARTICLE),
                error_status: None,
                abort_stream: false,
            },
        ])
        .await;
        let state = isolated_state(
            dir.path(),
            &model.base_url,
            Arc::new(ScriptedExec::default()),
        );
        app.manage(state.clone());
        state
            .ssh_manager
            .register_loopback_session(CARD_SESSION)
            .await;
        let conversation = state
            .conversation_db
            .create_conversation("scripted-connection", "plan")
            .unwrap();
        let handle = AgentManager::new(state.clone())
            .spawn(
                app.handle(),
                main_spec("scripted-writing", &conversation.id, PROMPT),
            )
            .await
            .unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("plan round completed");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(ARTICLE));
        let plans = state.plans.read();
        let plan = &plans["scripted-writing"];
        assert_eq!(plan.items[0].status, PlanItemStatus::Completed);
        assert!(!plan.reflection_reminded);
        model.assert_consumed();
    });
    drop(runtime);
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}

/// 真正走过建计划、执行、落库、失败、同会话再启动。不能用克隆的内存消息冒充重载。
#[test]
fn scripted_production_loop_plan_rebuild_only_supplies_missing_context() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let step = |label, frames| ModelStep {
            label,
            check: Box::new(|_| Ok(())),
            frames,
            error_status: None,
            abort_stream: false,
        };
        let model = ScriptedModel::start(vec![
            step(
                "create",
                tool_call_frames(
                    "create",
                    "create_plan",
                    &json!({
                        "items": [{"title":"检查"}, {"title":"验证"}],
                    }),
                ),
            ),
            step(
                "update",
                tool_call_frames(
                    "update",
                    "update_plan_item",
                    &json!({
                        "item_id":"1", "status":"completed"
                    }),
                ),
            ),
            step(
                "missing step",
                tool_call_frames(
                    "missing",
                    "update_plan_item",
                    &json!({"item_id": "3", "status": "completed"}),
                ),
            ),
            ModelStep {
                error_status: Some(400),
                ..step("interrupt", vec![])
            },
            ModelStep {
                check: Box::new(|request| {
                    let messages = plan_request_messages(request)?;
                    require(
                        tool_content(messages, "create")?.contains("验证"),
                        "计划缺失",
                    )?;
                    require(
                        tool_content(messages, "update")?.contains("1/2"),
                        "进度缺失",
                    )?;
                    require(
                        tool_content(messages, "missing")?.contains("不存在"),
                        "失败记录应保留，但不能改变实际进度",
                    )?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| is_stamped_prompt(m, RELOAD_PROMPT)),
                        "已有完整计划和进度时，再次发送不应插入临时 system",
                    )
                }),
                ..step(
                    "resume",
                    tool_call_frames(
                        "finish",
                        "update_plan_item",
                        &json!({
                            "item_id":"2","status":"completed"
                        }),
                    ),
                )
            },
            step("done", text_frames(PLAN_FINAL)),
        ])
        .await;
        let state = isolated_state(
            dir.path(),
            &model.base_url,
            Arc::new(ScriptedExec::default()),
        );
        app.manage(state.clone());
        state
            .ssh_manager
            .register_loopback_session(CARD_SESSION)
            .await;
        let (events, listener) = capture_events(&app);
        let manager = AgentManager::new(state.clone());
        let db = &state.conversation_db;
        let conv = db
            .create_conversation("scripted-connection", "plan")
            .unwrap();
        let task = "scripted-plan-interrupted";
        let first = manager
            .spawn(app.handle(), main_spec(task, &conv.id, PLAN_PROMPT))
            .await
            .unwrap();
        let _ = tokio::time::timeout(DEADLINE, first.join()).await.unwrap();
        model.assert_no_errors();
        let rows = db.load_messages(&conv.id).unwrap();
        let assistant = rows.iter().find(|row| row.role == "assistant").unwrap();
        assert!(
            events.lock().iter().any(|ev| {
                let data = &ev["data"];
                data["type"] == "messageSaved"
                    && data["dbId"] == assistant.id
                    && data["toolCallId"] == "create"
            }),
            "纯工具轮必须能关联到已存助手行"
        );
        app.unlisten(listener);
        let mut next = main_spec("scripted-plan-continue", &conv.id, RELOAD_PROMPT);
        next.history = db
            .resolve_llm_history(&conv.id, &snapshot_from_rows(&rows))
            .unwrap();
        // 压缩截掉计划或缺了一次进度时必须保留当前快照。
        for missing in ["create", "update"] {
            let mut partial = next.history.clone();
            partial.retain(|m| m.tool_call_id.as_deref() != Some(missing));
            super::phases::restore_plan_context(&state, task, &mut partial);
            let snapshot = partial.last().unwrap();
            assert!(crate::agent::plan_handler::is_plan_context_message(
                snapshot
            ));
            assert!(snapshot.content.contains("[✓] 1. 检查"));
        }
        let resumed = manager.spawn(app.handle(), next).await.unwrap();
        let result = tokio::time::timeout(DEADLINE, resumed.join())
            .await
            .unwrap();
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(PLAN_FINAL));
        model.assert_consumed();
    });
    drop(runtime);
    #[allow(deprecated)]
    drop(app.unmanage::<AppState>().unwrap());
    drop(app);
    dir.close().unwrap();
}

#[test]
fn scripted_production_loop_plan_completion_reminds_final_summary() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let create_plan = json!({
            "items": [{"title": "第一步"}, {"title": "取消此步"}, {"title": "第三步"}],
            "acceptance_criteria": ["旧目标", "保留目标"]
        });
        let edit_plan = json!({"ops": [{"action":"remove", "item_id":"2"}, {
            "action": "set_acceptance_criteria",
            "acceptance_criteria": ["新目标", "保留目标"]
        }]});
        let events: Arc<Mutex<Vec<Value>>> = Arc::default();
        let captured = events.clone();
        let listener = app.listen("agent://plan/scripted-plan", move |event| {
            captured
                .lock()
                .push(serde_json::from_str(event.payload()).unwrap());
        });
        let (stream_events, stream_listener) = capture_events(&app);
        let complete_first = json!({"item_id": "1", "status": "completed"});
        let deleted = json!({"item_id": "2", "status": "completed"});
        let complete_last = json!({"item_id": "3", "status": "completed"});
        let model = ScriptedModel::start(vec![
            ModelStep {
                label: "create plan",
                check: Box::new(|request| {
                    let messages = plan_request_messages(request)?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| is_stamped_prompt(m, PLAN_PROMPT)),
                        "missing plan prompt",
                    )
                }),
                frames: tool_call_frames("plan-create", "create_plan", &create_plan),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "plan created",
                check: Box::new(|request| {
                    let messages = plan_request_messages(request)?;
                    require(
                        tool_content(messages, "plan-create")?.starts_with("计划已创建"),
                        "create_plan result missing",
                    )?;
                    require(
                        tool_content(messages, "plan-create")?.contains("旧目标"),
                        "创建计划后缺少验收标准",
                    )
                }),
                frames: tool_call_frames("plan-edit", "edit_plan", &edit_plan),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "revised plan",
                check: Box::new(|request| {
                    let messages = plan_request_messages(request)?;
                    let current = tool_content(messages, "plan-edit")?;
                    require(
                        tool_content(messages, "plan-create")?.contains("旧目标"),
                        "旧计划不能从历史移除",
                    )?;
                    require(
                        current.contains("新目标")
                            && current.contains("保留目标")
                            && !current.contains("旧目标"),
                        "新标准应替换旧标准",
                    )
                }),
                frames: tool_call_frames("plan-deleted", "update_plan_item", &deleted),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "deleted plan item rejected",
                check: Box::new(|request| {
                    let content = tool_content(plan_request_messages(request)?, "plan-deleted")?;
                    require(
                        content.contains("步骤 2 不存在")
                            && content.contains("有效编号：1、3")
                            && !content.contains("已完成"),
                        "删除后仍报告成功，或没有给出可用编号",
                    )
                }),
                frames: tool_call_frames("plan-update-1", "update_plan_item", &complete_first),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "complete first item",
                check: Box::new(|request| {
                    let messages = plan_request_messages(request)?;
                    let content = tool_content(messages, "plan-update-1")?;
                    require(
                        content.starts_with("步骤 1 已完成") && content.contains("1/2 步已结束"),
                        "缺少步骤或进度",
                    )?;
                    require(
                        !messages.iter().any(|m| {
                            m["role"] == "system"
                                && m["content"]
                                    .as_str()
                                    .is_some_and(|s| s.starts_with("当前计划:"))
                        }),
                        "工具更新后不应重复注入计划",
                    )?;
                    require(
                        !content.contains(PLAN_COMPLETION_HINT),
                        "非最后一步不应催最终总结",
                    )
                }),
                frames: tool_call_frames("plan-update-2", "update_plan_item", &complete_last),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "last item reflection interception",
                check: Box::new(|request| {
                    let messages = plan_request_messages(request)?;
                    let content = tool_content(messages, "plan-update-2")?;
                    require(
                        content.contains("操作已被系统拦截")
                            && content.contains("原始请求和后续补充")
                            && content.contains("证据失效"),
                        "最后一步的第一次完成应触发反思拦截",
                    )?;
                    require(
                        !content.contains(PLAN_COMPLETION_HINT),
                        "被回滚的完成操作不应催最终总结",
                    )
                }),
                frames: tool_call_frames("plan-update-2-retry", "update_plan_item", &complete_last),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "accepted plan completion",
                check: Box::new(|request| {
                    let messages = plan_request_messages(request)?;
                    let content = tool_content(messages, "plan-update-2-retry")?;
                    require(
                        content.starts_with("步骤 3 已完成\n\n"),
                        "完成提醒不能覆盖原工具返回",
                    )?;
                    require(
                        content.contains(PLAN_COMPLETION_HINT),
                        "最后一步成功后应提醒重新总结",
                    )?;
                    require(
                        content.contains("因为上面的消息都会被折叠，用户看不到"),
                        "提醒必须说明折叠原因",
                    )
                }),
                frames: text_frames(PLAN_FINAL),
                error_status: None,
                abort_stream: false,
            },
        ])
        .await;
        let state = isolated_state(
            dir.path(),
            &model.base_url,
            Arc::new(ScriptedExec::default()),
        );
        app.manage(state.clone());
        state
            .ssh_manager
            .register_loopback_session(CARD_SESSION)
            .await;
        let conversation = state
            .conversation_db
            .create_conversation("scripted-connection", "plan")
            .unwrap();
        let handle = AgentManager::new(state.clone())
            .spawn(
                app.handle(),
                main_spec("scripted-plan", &conversation.id, PLAN_PROMPT),
            )
            .await
            .unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("plan round completed");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(PLAN_FINAL));
        app.unlisten(listener);
        app.unlisten(stream_listener);
        let snapshots = events.lock().clone();
        assert_eq!(snapshots[0]["type"], "plan-created");
        assert_eq!(
            snapshots[0]["acceptanceCriteria"],
            json!(["旧目标", "保留目标"])
        );
        assert_eq!(snapshots[1]["type"], "plan-edited");
        assert_eq!(snapshots.last().unwrap()["type"], "plan-completed");
        for snapshot in &snapshots[1..] {
            assert_eq!(
                snapshot["acceptanceCriteria"],
                json!(["新目标", "保留目标"])
            );
        }
        let saved = state
            .conversation_db
            .load_latest_plan_by_conversation(&conversation.id)
            .unwrap()
            .unwrap();
        let restored: crate::agent::task::AgentTaskPlan = serde_json::from_str(&saved).unwrap();
        assert_eq!(restored.acceptance_criteria, ["新目标", "保留目标"]);
        assert!(state.plans.read()["scripted-plan"]
            .items
            .iter()
            .all(|item| item.status == PlanItemStatus::Completed));
        let rows = state
            .conversation_db
            .load_messages(&conversation.id)
            .unwrap();
        let stream = stream_events.lock();
        for (id, success) in [("plan-deleted", false), ("plan-update-2", true)] {
            let event = stream
                .iter()
                .map(|event| &event["data"])
                .find(|event| event["type"] == "toolResult" && event["toolCallId"] == id)
                .unwrap();
            let (row, result) = rows
                .iter()
                .filter(|row| row.role == "tool")
                .map(|row| {
                    let result: Value =
                        serde_json::from_str(row.tool_calls_json.as_deref().unwrap()).unwrap();
                    (row, result)
                })
                .find(|(_, result)| result["id"] == id)
                .unwrap();
            assert_eq!(event["success"], success);
            assert_eq!(result["success"], success);
            assert_eq!(event["result"], row.content);
            assert_eq!(event["summary"], result["summary"]);
            assert_ne!(event["metadata"]["plan_item_updated"], true);
            assert_ne!(result["metadata"]["plan_item_updated"], true);
        }
        assert!(rows.iter().any(|row| {
            row.role.as_str() == "tool"
                && row.content.starts_with("步骤 3 已完成\n\n")
                && row.content.contains(PLAN_COMPLETION_HINT)
        }));
        model.assert_consumed();
    });
    drop(runtime);
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}

#[test]
fn scripted_production_loop_suggest_card_ends_turn_without_extra_request() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let good_card = json!({"question": "要我继续盯着吗？", "options": ["好的", "不用了"]});
        let bad_card = json!({"question": "要我继续盯着吗？", "options": ["只有一个"]});
        let model = ScriptedModel::start(vec![
            ModelStep {
                label: "conclusion with card",
                check: Box::new(|request| {
                    let messages = main_request_messages(request)?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| is_stamped_prompt(m, CARD_PROMPT)),
                        "missing card prompt (with time tag)",
                    )
                }),
                frames: conclusion_with_card_frames("card-1", CARD_CONCLUSION, &good_card),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "invalid card",
                check: Box::new(|request| {
                    let messages = main_request_messages(request)?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| is_stamped_prompt(m, CARD_RETRY_PROMPT)),
                        "missing retry prompt",
                    )
                }),
                frames: conclusion_with_card_frames("card-2", "先放一张", &bad_card),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "invalid card feedback",
                check: Box::new(|request| {
                    let messages = main_request_messages(request)?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| m["role"] == "tool" && m["tool_call_id"] == "card-2"),
                        "不合规的卡片必须把报错交回模型",
                    )
                }),
                frames: text_frames(CARD_RETRY_FINAL),
                error_status: None,
                abort_stream: false,
            },
        ])
        .await;
        let state = isolated_state(
            dir.path(),
            &model.base_url,
            Arc::new(ScriptedExec::default()),
        );
        app.manage(state.clone());
        state
            .ssh_manager
            .register_loopback_session(CARD_SESSION)
            .await;
        let (events, event_listener) = capture_events(&app);
        let manager = AgentManager::new(state.clone());
        let conversation = state
            .conversation_db
            .create_conversation("scripted-connection", "card")
            .unwrap();

        // 1) 合规卡片：只发一次请求，结论就是返回值，回合正常完成
        let handle = manager
            .spawn(
                app.handle(),
                main_spec("scripted-card", &conversation.id, CARD_PROMPT),
            )
            .await
            .unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("card round completed");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(CARD_CONCLUSION));
        assert_eq!(model.requests().len(), 1, "卡片放完后不得再请求模型");
        let rows = state
            .conversation_db
            .load_messages(&conversation.id)
            .unwrap();
        assert_eq!(
            rows.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
            vec!["user", "assistant", "tool"],
            "卡片之后不应再有一条 assistant"
        );
        assert_eq!(rows[1].content, CARD_CONCLUSION);
        assert_eq!(rows[0].turn_state.as_deref(), Some("completed"));
        assert!(events_contain(
            &events.lock(),
            "agent://stream/scripted-card",
            "done"
        ));

        // 2) 不合规卡片：报错交回模型，模型再说一句才结束
        let reloaded = state
            .conversation_db
            .load_messages(&conversation.id)
            .unwrap();
        let mut spec = main_spec("scripted-card-retry", &conversation.id, CARD_RETRY_PROMPT);
        spec.history = state
            .conversation_db
            .resolve_llm_history(&conversation.id, &snapshot_from_rows(&reloaded))
            .unwrap();
        let handle = manager.spawn(app.handle(), spec).await.unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("invalid card round completed");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(CARD_RETRY_FINAL));

        model.assert_consumed();
        app.unlisten(event_listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}

// ═══════════════════════════ 场景 6：子代理回读窗口 ═══════════════════════════
//
// spawn 冻结 `parent_history_upto`（派发那一刻父会话最后一条已落库消息）→
// **冻结之后**父会话压缩 → 子代理经真实 dispatcher 调 `read_history(scope=parent)`。
// 验收：窗口下界在读取时现取（最新卡），归档原文不漏进子代理；窗口内恰好
// 是「卡片 + 卡后活跃消息」，上界仍是冻结的那条。（压缩链路本身由场景 1
// 覆盖，这里直接 `commit_compaction` 造出归档边界。）

const ARCHIVED_USER: &str = "父会话早期指令 SCRIPTED-ARCHIVED-USER-MARKER";
const ARCHIVED_TOOL: &str = "早期命令输出 SCRIPTED-ARCHIVED-TOOL-MARKER";
const ACTIVE_USER: &str = "父会话后续指令 SCRIPTED-ACTIVE-USER-MARKER";
const ACTIVE_ASSISTANT: &str = "父会话的结论 SCRIPTED-ACTIVE-ASSISTANT-MARKER";
const CARD_TOPIC: &str = "早期检查与部署的背景 SCRIPTED-CARD-TOPIC";
const SUB_PROMPT: &str = "读主 agent 派发你时的上下文并复述最近的用户指令与结论";
const SUB_FINAL: &str = "已按窗口读取父会话上下文。";

#[test]
fn scripted_production_loop_subagent_parent_window_excludes_archived() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        // 先用独立连接种子父会话：模型脚本（read_history 的锚点参数）依赖
        // 冻结行的 id。state 里的 ConversationDb 打开同一个文件，行照常可见。
        let seed_db = ConversationDb::new(dir.path().join("conversations.db")).unwrap();
        let parent_conv = seed_db
            .create_conversation("scripted-connection", "subagent-parent")
            .unwrap();

        // 种子父会话 5 行。created_at 由 save_message 取 Utc::now()，紧凑循环里
        // 可能同值，而归档边界按 (created_at, rowid) 定位 —— 逐行 sleep 保证单调。
        let seed = |db: &ConversationDb,
                    role: &str,
                    content: &str,
                    tool_calls_json: Option<String>|
         -> crate::agent::conversation::StoredMessage {
            std::thread::sleep(Duration::from_millis(3));
            db.save_message(
                &parent_conv.id,
                role,
                content,
                "2026-01-01T00:00:00Z",
                tool_calls_json.as_deref(),
                None,
            )
            .expect("seed parent row")
        };
        let _m1 = seed(&seed_db, "user", ARCHIVED_USER, None);
        let _m2 = seed(
            &seed_db,
            "assistant",
            "执行早期检查",
            Some(r#"[{"id":"seed-call","name":"local_bash","arguments":{}}]"#.into()),
        );
        let m3 = seed(
            &seed_db,
            "tool",
            ARCHIVED_TOOL,
            Some(
                r#"{"id":"seed-call","name":"local_bash","summary":"早期检查","success":true,"blocked":false}"#
                    .into(),
            ),
        );
        let _m4 = seed(&seed_db, "user", ACTIVE_USER, None);
        let m5 = seed(&seed_db, "assistant", ACTIVE_ASSISTANT, None);
        drop(seed_db);

        let model = ScriptedModel::start(vec![
            ModelStep {
                label: "subagent reads parent context",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| m["role"] == "user" && m["content"] == SUB_PROMPT),
                        "missing subagent prompt",
                    )?;
                    require(
                        request["tools"].as_array().is_some_and(|tools| {
                            tools.iter().any(|t| t["function"]["name"] == "read_history")
                        }),
                        "子代理必须拿到 read_history（状态门控对子代理恒开）",
                    )
                }),
                frames: tool_call_frames(
                    "sub-read",
                    "read_history",
                    &json!({
                        "action": "read",
                        "scope": "parent",
                        "anchor_id": m5.id.clone(),
                        "before": 10,
                        "after": 0
                    }),
                ),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "subagent concludes from the window",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .iter()
                            .map(|m| m["role"].as_str().unwrap_or_default())
                            .collect::<Vec<_>>()
                            == vec!["system", "user", "assistant", "tool"],
                        "子代理回合的请求形态漂移",
                    )?;
                    let read_output = messages[3]["content"].as_str().unwrap_or_default();
                    require(
                        read_output.contains("主 agent 的上下文")
                            && read_output.contains("历史原文 3 条"),
                        "窗口内必须恰好是卡片 + 卡后两条活跃消息：{read_output}",
                    )?;
                    for expected in [CARD_TOPIC, ACTIVE_USER, ACTIVE_ASSISTANT] {
                        require(
                            read_output.contains(expected),
                            "窗口内缺少活跃内容：{expected}",
                        )?;
                    }
                    for leaked in [ARCHIVED_USER, ARCHIVED_TOOL, "执行早期检查"] {
                        require(
                            !read_output.contains(leaked),
                            "归档原文漏进子代理回读：{leaked}",
                        )?;
                    }
                    Ok(())
                }),
                frames: text_frames(SUB_FINAL),
                error_status: None,
                abort_stream: false,
            },
        ])
        .await;
        let exec = Arc::new(ScriptedExec::default());
        let state = isolated_state(dir.path(), &model.base_url, exec.clone());
        app.manage(state.clone());
        // 父任务记录：spawn 冻结上界靠它找到父会话
        state
            .agent_tasks
            .write()
            .insert("scripted-parent".into(), parent_task_fixture("scripted-parent", &parent_conv.id));
        let manager = AgentManager::new(state.clone());
        let (events, event_listener) = capture_events(&app);

        // ── 派发：上界在此刻冻结 ──
        let child_conv = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "subagent-window", &parent_conv.id)
            .unwrap();
        let handle = manager
            .spawn(
                app.handle(),
                local_spec(
                    "scripted-sub-window",
                    &child_conv.id,
                    SUB_PROMPT,
                    AgentMode::Auto,
                ),
            )
            .await
            .unwrap();
        assert_eq!(
            state.agent_tasks.read()["scripted-sub-window"]
                .parent_history_upto
                .as_deref(),
            Some(m5.id.as_str()),
            "上界必须冻结在派发那一刻父会话最后一条已落库消息"
        );

        // ── 冻结之后父会话压缩：m1..m3 归档，卡片贴在 m3 之后 ──
        state
            .conversation_db
            .commit_compaction(
                &parent_conv.id,
                &[],
                &format!(
                    "{}已整理 3 条历史消息（约 100 tokens）\n\n{}",
                    crate::agent::conversation_persister::COMPACTION_CARD_PREFIX,
                    CARD_TOPIC
                ),
                &m3.created_at.to_rfc3339(),
                &m3.timestamp,
            )
            .expect("seed parent compaction card");
        let parent_rows = state
            .conversation_db
            .load_messages(&parent_conv.id)
            .unwrap();
        assert_eq!(parent_rows.len(), 6, "5 行原文 + 1 张卡");
        assert_eq!(
            parent_rows[3].role, "system",
            "卡片必须落在 m3（归档段末行）之后、活跃段之前"
        );

        // ── 子代理跑完：真实 dispatcher 执行 read_history，结果回灌 ──
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("subagent round completed");
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(SUB_FINAL));
        assert!(
            exec.commands.lock().is_empty(),
            "本场景不执行任何命令"
        );
        let child_rows = state.conversation_db.load_messages(&child_conv.id).unwrap();
        assert_eq!(
            child_rows.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
            vec!["user", "assistant", "tool", "assistant"]
        );
        assert!(events_contain(
            &events.lock(),
            "agent://stream/scripted-sub-window",
            "done"
        ));

        model.assert_consumed();
        app.unlisten(event_listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}

/// 真实计时：一个永远不应答的 MCP 服务器，不能拖住主任务的启动，也不能连带
/// 卡住插件注册表的写者。
///
/// 全程真实：真实 `AgentManager::spawn`、真实 `McpClient`（reqwest）对着一个
/// 接受连接却从不回话的本机 TCP 端口、真实 SQLite；模型端是脚本。
/// 因为要等真实的 30 秒 MCP 请求超时，耗时约 40 秒，默认 `#[ignore]`。
/// 运行：`cargo test --lib hanging_mcp_server -- --ignored --nocapture`。
#[test]
#[ignore = "real wall-clock (~40s): waits out the real 30s MCP request timeout"]
fn hanging_mcp_server_does_not_delay_task_start() {
    use crate::mcp::store::{McpServerConfig, McpServerInput};
    use std::time::Instant;

    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scratch");
    std::fs::create_dir_all(&scratch).expect("scratch directory");
    let dir = tempfile::Builder::new()
        .prefix("agent-mcp-hang-")
        .tempdir_in(scratch)
        .expect("isolated scenario directory");
    let app = tauri::Builder::default()
        .any_thread()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .expect("windowless Tauri host");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        // 挂死的 MCP 服务器：接受连接，但既不读也不写，连接一直攥在手里。
        let hang_listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let mcp_url = format!("http://{}/mcp", hang_listener.local_addr().unwrap());
        let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = connections.clone();
        let hang = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = hang_listener.accept().await {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                held.push(stream);
            }
        });

        // 脚本模型：只记录每次请求到达的时刻，回一句话。
        let arrivals: Arc<Mutex<Vec<Instant>>> = Arc::default();
        let step = |label: &'static str| {
            let arrivals = arrivals.clone();
            ModelStep {
                label,
                check: Box::new(move |_| {
                    arrivals.lock().push(Instant::now());
                    Ok(())
                }),
                frames: text_frames("好的。"),
                error_status: None,
                abort_stream: false,
            }
        };
        let model = ScriptedModel::start(vec![step("first task"), step("second task")]).await;
        let exec = Arc::new(ScriptedExec::default());
        let state = isolated_state(dir.path(), &model.base_url, exec);
        app.manage(state.clone());
        let server = McpServerConfig::new(McpServerInput {
            name: "hang".into(),
            url: mcp_url,
            headers: HashMap::new(),
            enabled: true,
            trusted: false,
        })
        .expect("valid MCP server config");
        state
            .mcp_store
            .mutate(|store| {
                store.add(server);
                Ok(())
            })
            .await
            .unwrap();
        // 主任务要有一条在册的 SSH 会话，否则会按"出生即孤儿"当场收场。
        state
            .ssh_manager
            .register_loopback_session("fixture-session")
            .await;

        let manager = AgentManager::new(state.clone());
        let main_spec = |task_id: &str, conversation_id: &str| AgentSpec {
            task_id: task_id.into(),
            mode: AgentMode::Auto,
            role: AgentRole::Main,
            session_id: "fixture-session".into(),
            conversation_id: conversation_id.into(),
            prompt: Some("你好".into()),
            history: Vec::new(),
            model_override: Some(MODEL_ID.into()),
            reasoning_effort: None,
            prompt_extra: Vec::new(),
            prompt_origin: PromptOrigin::User,
            user_input: None,
            approval_mode: None,
        };

        // ── 第一个任务：这台服务器从没被发现过，最多等约定的 3 秒 ──
        let conv1 = state
            .conversation_db
            .create_conversation("scripted-connection", "first")
            .unwrap();
        let t0 = Instant::now();
        // 同时探测插件注册表：任务启动期间，安装 / 启停这类写者能不能拿到锁。
        let probe = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let asked = Instant::now();
            let got = tokio::time::timeout(Duration::from_secs(45), state.plugin_registry.write())
                .await
                .is_ok();
            (got, asked.elapsed())
        };
        let (spawned, (lock_got, lock_wait)) = tokio::join!(
            manager.spawn(app.handle(), main_spec("hang-first", &conv1.id)),
            probe
        );
        let handle = spawned.expect("spawn");
        let spawn_returned = t0.elapsed();
        let result = tokio::time::timeout(Duration::from_secs(60), handle.join())
            .await
            .expect("first task finishes");
        let first_request = arrivals.lock().first().map(|t| t.duration_since(t0));
        println!("【第一个任务·从没发现过的挂死服务器】");
        println!("  spawn 返回耗时        : {:?}", spawn_returned);
        println!("  模型收到第一次请求    : {:?}", first_request);
        println!(
            "  插件注册表写锁等待    : {:?}（拿到={}）",
            lock_wait, lock_got
        );
        println!("  任务结果              : {:?}", result);
        println!(
            "  MCP 服务器收到的连接数: {}",
            connections.load(std::sync::atomic::Ordering::SeqCst)
        );

        // 等真实的 30 秒 MCP 请求超时过去，失败原因写进缓存。
        tokio::time::sleep(Duration::from_secs(32).saturating_sub(t0.elapsed())).await;

        // ── 第二个任务：已知这台刚失败过，一秒都不该等 ──
        let conv2 = state
            .conversation_db
            .create_conversation("scripted-connection", "second")
            .unwrap();
        let t1 = Instant::now();
        let handle = manager
            .spawn(app.handle(), main_spec("hang-second", &conv2.id))
            .await
            .expect("spawn");
        let spawn2_returned = t1.elapsed();
        let result2 = tokio::time::timeout(Duration::from_secs(60), handle.join())
            .await
            .expect("second task finishes");
        let second_request = arrivals.lock().get(1).map(|t| t.duration_since(t1));
        println!("【第二个任务·服务器已记为失败】");
        println!("  spawn 返回耗时        : {:?}", spawn2_returned);
        println!("  模型收到第一次请求    : {:?}", second_request);
        println!("  任务结果              : {:?}", result2);
        println!(
            "  MCP 服务器收到的连接数: {}（后台重试一次）",
            connections.load(std::sync::atomic::Ordering::SeqCst)
        );

        assert!(
            spawn_returned < Duration::from_secs(8),
            "挂死的 MCP 服务器把任务启动拖住了 {:?}",
            spawn_returned
        );
        assert!(
            lock_got && lock_wait < Duration::from_secs(1),
            "任务启动期间插件注册表写锁被占了 {:?}",
            lock_wait
        );
        assert!(
            spawn2_returned < Duration::from_secs(1),
            "已知失败的服务器仍拖慢了启动: {:?}",
            spawn2_returned
        );
        assert_eq!(result.as_deref(), Some("好的。"));
        assert_eq!(result2.as_deref(), Some("好的。"));
        model.assert_consumed();
        hang.abort();
    });
    drop(runtime);
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}

/// 子 agent 用 `hand_back` 把情况交回主 agent → 主 agent 用普通续派接着干。
/// 全程真实（AgentManager / agent loop / dispatcher / SQLite），只有模型是脚本。
///
/// 钉住：① 交回走的就是「执行完成」那条链路——loop 的返回值就是交回的内容，task
/// 终态 Completed；② 两处小差异：任务记下 `handed_back`、回合锚点写
/// `awaiting_parent`，前端收到的是 `awaitingParent`（带调用 id 与交回内容）而不是
/// `done`；③ `hand_back` 这次调用不落库：对话里是「user → assistant（交回的内容）」，
/// 历史看起来就像模型直接写下了这段汇报；④ 续派就是普通续派：主 agent 的指令是
/// 新的 user 消息，请求形态是「user → assistant → user」，交回那一轮的锚点原样保留。
#[test]
fn scripted_production_loop_subagent_hands_back_and_resumes_as_an_ordinary_follow_up() {
    const PROMPT: &str = "排查服务并报告";
    const REPORT: &str = "缺 sudo 密码，没法看日志。需要你告诉我用哪个账号。";
    const FOLLOW_UP: &str = "用 deploy 账号，继续。";
    const FINAL: &str = "已看完日志，是磁盘满了。";
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let model = ScriptedModel::start(vec![
            ModelStep {
                label: "subagent hands the task back",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| m["role"] == "user" && m["content"] == PROMPT),
                        "missing subagent prompt",
                    )?;
                    let tools = request["tools"].as_array().ok_or("missing tools")?;
                    require(
                        tools.iter().any(|t| t["function"]["name"] == "hand_back"),
                        "子 agent 必须拿到 hand_back",
                    )?;
                    require(
                        !tools.iter().any(|t| t["function"]["name"] == "ask_user"),
                        "子 agent 不该有 ask_user",
                    )?;
                    require(
                        !tools.iter().any(|t| t["function"]["name"] == "ask_parent"),
                        "旧的提问工具不该再出现",
                    )
                }),
                frames: tool_call_frames("hb-1", "hand_back", &json!({ "report": REPORT })),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "subagent resumes with an ordinary follow-up",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    let roles = messages
                        .iter()
                        .map(|m| m["role"].as_str().unwrap_or_default())
                        .collect::<Vec<_>>();
                    require(
                        roles == vec!["system", "user", "assistant", "user"],
                        "续派请求的形态漂移：{roles:?}",
                    )?;
                    require(
                        messages[2]["content"] == REPORT,
                        "上一轮的最终回复就是交回的内容",
                    )?;
                    require(
                        messages[2].get("tool_calls").is_none(),
                        "交回用的那次调用不进历史",
                    )?;
                    require(
                        messages[3]["content"] == FOLLOW_UP,
                        "主 agent 的指令是新的 user 消息",
                    )
                }),
                frames: text_frames(FINAL),
                error_status: None,
                abort_stream: false,
            },
        ])
        .await;
        let exec = Arc::new(ScriptedExec::default());
        let state = isolated_state(dir.path(), &model.base_url, exec.clone());
        app.manage(state.clone());
        let manager = AgentManager::new(state.clone());
        let (events, event_listener) = capture_events(&app);

        let parent = state
            .conversation_db
            .create_conversation("scripted-connection", "hand-back-main")
            .unwrap();
        let child = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "hand-back-sub", &parent.id)
            .unwrap();

        // ── 第一段：交回 ──
        let handle = manager
            .spawn(
                app.handle(),
                local_spec("hand-sub-1", &child.id, PROMPT, AgentMode::Auto),
            )
            .await
            .unwrap();
        let first = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("hand-back round completed");
        assert_eq!(
            first.as_deref(),
            Some(REPORT),
            "交回的内容就是 loop 的最终回复"
        );
        let task = state.agent_tasks.read()["hand-sub-1"].clone();
        assert_eq!(task.status, AgentStatus::Completed, "交回不是失败");
        assert!(task.handed_back, "任务要记下这次是交回");
        assert!(
            !state.conversation_activity.is_busy(&child.id),
            "等待续派不占用子会话"
        );
        let hand_back_event = events
            .lock()
            .iter()
            .find(|event| {
                event["event"] == "agent://stream/hand-sub-1"
                    && event["data"]["type"] == "awaitingParent"
            })
            .cloned()
            .expect("前端要收到 awaitingParent");
        assert_eq!(hand_back_event["data"]["toolCallId"], "hb-1");
        assert_eq!(hand_back_event["data"]["report"], REPORT);
        assert!(
            !events_contain(&events.lock(), "agent://stream/hand-sub-1", "done"),
            "交回以 awaitingParent 收尾，不发 done"
        );
        let rows = state.conversation_db.load_messages(&child.id).unwrap();
        assert_eq!(
            rows.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
            vec!["user", "assistant"],
            "交回的调用不落库，交回的内容就是最终回复"
        );
        assert_eq!(rows[1].content, REPORT);
        assert!(rows[1].tool_calls_json.is_none());
        assert_eq!(rows[0].turn_state.as_deref(), Some("awaiting_parent"));

        // ── 第二段：普通续派（同 subagent 工具的 continue 路径所做的事）──
        let history = state
            .conversation_db
            .load_llm_history_for_resume(&child.id)
            .unwrap();
        let mut spec = local_spec("hand-sub-2", &child.id, FOLLOW_UP, AgentMode::Auto);
        spec.history = history;
        let handle = manager.spawn(app.handle(), spec).await.unwrap();
        let second = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("resume round completed");
        model.assert_no_errors();
        assert_eq!(second.as_deref(), Some(FINAL));
        let task = state.agent_tasks.read()["hand-sub-2"].clone();
        assert!(!task.handed_back, "续派那一轮正常完成，不是交回");
        let rows = state.conversation_db.load_messages(&child.id).unwrap();
        assert_eq!(
            rows.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
            vec!["user", "assistant", "user", "assistant"],
            "续派新建一条 user 消息"
        );
        assert_eq!(
            rows[0].turn_state.as_deref(),
            Some("awaiting_parent"),
            "交回那一轮的锚点原样保留"
        );
        assert_eq!(
            rows[2].turn_state.as_deref(),
            Some("completed"),
            "续派是新的回合"
        );
        assert!(
            rows.iter()
                .any(|m| m.content.contains("deploy 账号") && m.role == "user"),
            "主 agent 的续派指令落成 user 消息"
        );

        model.assert_consumed();
        app.unlisten(event_listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}

/// 同一轮里既有别的工具调用、又有 `hand_back`：其它调用照常执行并落结果，
/// 然后这一轮以交回的内容收尾（不多请求一轮模型）。
///
/// 钉住：① 那次别的调用有结果行；② `hand_back` 自己不落库——落库的 assistant 只带
/// 其它调用，交回的内容是另起的一条纯文本 assistant；③ 任务记下 `handed_back`、
/// 回合锚点写 `awaiting_parent`，loop 的返回值就是交回的内容。
#[test]
fn scripted_production_loop_hand_back_ends_the_round_after_sibling_calls_run() {
    const PROMPT: &str = "看看服务为什么起不来";
    const REPORT: &str = "没有正在跑的后台作业，服务起不来。需要你确认部署方式。";
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let other_args = json!({}).to_string();
        let hand_back_args = json!({ "report": REPORT }).to_string();
        let model = ScriptedModel::start(vec![ModelStep {
            label: "subagent checks the job list and hands the task back in one round",
            check: Box::new(|request| {
                let messages = request_messages(request)?;
                require(
                    messages
                        .last()
                        .is_some_and(|m| m["role"] == "user" && m["content"] == PROMPT),
                    "missing subagent prompt",
                )
            }),
            frames: vec![
                json!({"choices": [{"index": 0, "delta": {"role": "assistant", "tool_calls": [
                    {"index": 0, "id": "other-1", "type": "function",
                     "function": {"name": "job_list", "arguments": other_args}},
                    {"index": 1, "id": "hb-1", "type": "function",
                     "function": {"name": "hand_back", "arguments": hand_back_args}}
                ]}, "finish_reason": null}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
            ],
            error_status: None,
            abort_stream: false,
        }])
        .await;
        let exec = Arc::new(ScriptedExec::default());
        let state = isolated_state(dir.path(), &model.base_url, exec.clone());
        app.manage(state.clone());
        let manager = AgentManager::new(state.clone());
        let (events, event_listener) = capture_events(&app);

        let parent = state
            .conversation_db
            .create_conversation("scripted-connection", "hand-back-with-sibling-main")
            .unwrap();
        let child = state
            .conversation_db
            .create_sub_conversation(
                "scripted-connection",
                "hand-back-with-sibling-sub",
                &parent.id,
            )
            .unwrap();

        let handle = manager
            .spawn(
                app.handle(),
                local_spec("hand-sibling-1", &child.id, PROMPT, AgentMode::Auto),
            )
            .await
            .unwrap();
        let first = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("hand-back round completed");
        model.assert_no_errors();
        assert_eq!(first.as_deref(), Some(REPORT));
        model.assert_consumed();

        let task = state.agent_tasks.read()["hand-sibling-1"].clone();
        assert_eq!(task.status, AgentStatus::Completed);
        assert!(task.handed_back);
        let events = events.lock();
        let hand_back_event = events
            .iter()
            .find(|event| {
                event["event"] == "agent://stream/hand-sibling-1"
                    && event["data"]["type"] == "awaitingParent"
            })
            .cloned()
            .expect("前端要收到 awaitingParent");
        assert_eq!(hand_back_event["data"]["toolCallId"], "hb-1");
        drop(events);

        let rows = state.conversation_db.load_messages(&child.id).unwrap();
        let roles = rows.iter().map(|m| m.role.as_str()).collect::<Vec<_>>();
        assert_eq!(
            roles,
            vec!["user", "assistant", "tool", "assistant"],
            "别的调用（带结果的 assistant → tool）照常落库，交回的内容另起一条纯文本 assistant"
        );
        let calls = rows[1].tool_calls_json.as_deref().unwrap_or_default();
        assert!(calls.contains("\"other-1\""), "落库的调用里要有 job_list");
        assert!(!calls.contains("hb-1"), "hand_back 自己不落库");
        assert!(
            rows[2]
                .tool_calls_json
                .as_deref()
                .is_some_and(|json| json.contains("\"other-1\"")),
            "job_list 的结果要落库"
        );
        assert_eq!(rows[3].content, REPORT);
        assert!(rows[3].tool_calls_json.is_none());
        assert_eq!(rows[0].turn_state.as_deref(), Some("awaiting_parent"));

        app.unlisten(event_listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}

// ═══════════════════════ 场景：同一轮多条命令的模型审批并行 ═══════════════════════
//
// 开启「执行前模型审批」，一轮里两条命令。审批模型的请求被并发闸门卡住：两个
// 审批请求都到了才一起回应 —— 旧的「审 1 → 跑 1 → 审 2 → 跑 2」里第一个审批会
// 一直等不到第二个，闸门超时记错。验收：两条审批同时在路上、命令仍按调用顺序
// 执行、结果按序回灌。

const EFFORT_PROMPT: &str = "按指定的思考强度跑一轮";
const EFFORT_FINAL: &str = "档位已按声明发出。";

/// 子agent 的思考强度：**只有档位真的发进了请求体**才算做到。
///
/// 覆盖三件事：
/// 1. spec 带了 `reasoning_effort`、落地模型声明了该档位 → 请求体顶层确实有
///    `reasoning_effort`（不是塞在 extra_body 里没合并进去，也不是被悄悄丢弃）；
/// 2. spec 没带 → 请求体里根本没有这个键（「不填就不发」是可观测事实）；
/// 3. 带了但模型没声明 → 不注入（`apply_reasoning_effort` 的既有语义），
///    这条路径不能因为新增子agent 入口而漏判。
///
/// 判据读的是**模型服务端实际收到的 JSON**，不是我们内部的 config —— 前者才是
/// 用户关心的那件事。
#[test]
fn scripted_production_loop_subagent_reasoning_effort_reaches_the_request_body() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let model = ScriptedModel::start(vec![
            ModelStep {
                label: "effort declared and applied",
                check: Box::new(|request| {
                    require(
                        request["reasoning_effort"] == "high",
                        "声明的档位没有出现在请求体顶层",
                    )
                }),
                frames: text_frames(EFFORT_FINAL),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "effort omitted sends nothing",
                check: Box::new(|request| {
                    require(
                        request.get("reasoning_effort").is_none(),
                        "没请求档位时不该出现 reasoning_effort",
                    )
                }),
                frames: text_frames(EFFORT_FINAL),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "effort undeclared is not injected",
                check: Box::new(|request| {
                    require(
                        request.get("reasoning_effort").is_none(),
                        "模型没声明的档位不得注入",
                    )
                }),
                frames: text_frames(EFFORT_FINAL),
                error_status: None,
                abort_stream: false,
            },
        ])
        .await;
        let exec = Arc::new(ScriptedExec::default());
        let state = isolated_state(dir.path(), &model.base_url, exec);
        app.manage(state.clone());
        let parent = state
            .conversation_db
            .create_conversation("scripted-connection", "effort-parent")
            .unwrap();
        state.agent_tasks.write().insert(
            "scripted-parent".into(),
            parent_task_fixture("scripted-parent", &parent.id),
        );
        let manager = AgentManager::new(state.clone());

        // 给落地模型声明 low/high —— 与设置页给模型填档位等价。
        state
            .settings
            .mutate(|settings| {
                if let Some(m) = settings.llm_registry.models.iter_mut().find(|m| m.id == MODEL_ID) {
                    m.reasoning_efforts = vec!["low".into(), "high".into()];
                }
                Ok(())
            })
            .await
            .expect("declare reasoning efforts");

        // 三发都用这一份 spec 工厂；`app` / `state` 不跨 await 持有，
        // 由每个 future 自建自己的 manager，避免闭包借用冲突。
        let app_handle = app.handle().clone();
        let state_for_run = state.clone();
        let run = move |task_id: &'static str, conversation_id: String, effort: Option<&str>| {
            let mut spec = local_spec(task_id, &conversation_id, EFFORT_PROMPT, AgentMode::Auto);
            spec.reasoning_effort = effort.map(String::from);
            let manager = AgentManager::new(state_for_run.clone());
            let app_handle = app_handle.clone();
            async move {
                let handle = manager.spawn(&app_handle, spec).await.unwrap();
                tokio::time::timeout(DEADLINE, handle.join())
                    .await
                    .expect("effort round completed")
            }
        };

        // a. 声明过的高档位：必须真的发出去。
        let conv_a = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "effort-high", &parent.id)
            .unwrap();
        let result = run("scripted-effort-a", conv_a.id, Some("high")).await;
        assert_eq!(result.as_deref(), Some(EFFORT_FINAL));

        // b. 不填：请求体里一个键都不多。
        let conv_b = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "effort-none", &parent.id)
            .unwrap();
        let result = run("scripted-effort-b", conv_b.id, None).await;
        assert_eq!(result.as_deref(), Some(EFFORT_FINAL));

        // c. 填了模型没声明的档位：不注入（原样回落模型默认）。
        let conv_c = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "effort-undeclared", &parent.id)
            .unwrap();
        let result = run("scripted-effort-c", conv_c.id, Some("ultra")).await;
        assert_eq!(result.as_deref(), Some(EFFORT_FINAL));

        model.assert_consumed();
        assert_eq!(model.requests().len(), 3);

        #[allow(deprecated)]
        let managed_state = app.unmanage::<AppState>().expect("unmanage isolated AppState");
        drop(managed_state);
        drop(app);
    });
    dir.close().expect("remove the isolated scenario directory");
}

const PAR_CMD_A: &str = "Write-Output approve-first";
const PAR_OUT_A: &str = "approve-first\n";
const PAR_CMD_B: &str = "Write-Output approve-second";
const PAR_OUT_B: &str = "approve-second\n";
const PAR_PROMPT: &str = "开着模型审批，一轮里跑两条命令";
const PAR_FINAL: &str = "两条命令都审过并跑完了。";

/// 命令审批请求（`ModelApprover` 发的）：不带工具，user 消息里带「待审批命令」。
fn is_approval_request(request: &Value) -> bool {
    let no_tools = request["tools"]
        .as_array()
        .map_or(true, |tools| tools.is_empty());
    let asks_approval = request["messages"].as_array().is_some_and(|messages| {
        messages.iter().any(|m| {
            m["role"] == "user"
                && m["content"]
                    .as_str()
                    .is_some_and(|c| c.contains("待审批命令"))
        })
    });
    no_tools && asks_approval
}

fn approval_step(label: &'static str) -> ModelStep {
    ModelStep {
        label,
        check: Box::new(|request| {
            require(is_approval_request(request), "不是命令审批请求")?;
            let text = request.to_string();
            require(
                text.contains(PAR_CMD_A) || text.contains(PAR_CMD_B),
                "审批请求里没有本轮的命令",
            )
        }),
        frames: text_frames(r#"{"decision":"approve","reasons":[]}"#),
        error_status: None,
        abort_stream: false,
    }
}

#[test]
fn scripted_production_loop_model_approvals_run_in_parallel() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let model = ScriptedModel::start(vec![
            ModelStep {
                label: "parallel initial",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .last()
                            .is_some_and(|m| m["role"] == "user" && m["content"] == PAR_PROMPT),
                        "missing parallel scenario prompt",
                    )
                }),
                frames: two_tool_frames("par-a", PAR_CMD_A, "par-b", PAR_CMD_B),
                error_status: None,
                abort_stream: false,
            },
            approval_step("approval #1"),
            approval_step("approval #2"),
            ModelStep {
                label: "parallel feedback",
                check: Box::new(|request| {
                    let messages = request_messages(request)?;
                    require(
                        messages
                            .iter()
                            .map(|m| m["role"].as_str().unwrap_or_default())
                            .collect::<Vec<_>>()
                            == vec!["system", "user", "assistant", "tool", "tool"],
                        "两个工具结果必须按序回灌",
                    )?;
                    require(
                        messages[3]["tool_call_id"] == "par-a"
                            && messages[3]["content"] == PAR_OUT_A,
                        "first result missing or out of order",
                    )?;
                    require(
                        messages[4]["tool_call_id"] == "par-b"
                            && messages[4]["content"] == PAR_OUT_B,
                        "second result missing or out of order",
                    )
                }),
                frames: text_frames(PAR_FINAL),
                error_status: None,
                abort_stream: false,
            },
        ])
        .await;
        model.script.lock().concurrency_gate =
            Some((is_approval_request, Arc::new(tokio::sync::Barrier::new(2))));

        let exec = Arc::new(
            ScriptedExec::default()
                .with_output(PAR_CMD_A, PAR_OUT_A)
                .with_output(PAR_CMD_B, PAR_OUT_B),
        );
        let state = isolated_state(dir.path(), &model.base_url, exec.clone());
        state
            .settings
            .mutate_transient(|s| {
                s.agent_mode_settings.enable_model_command_approval = true;
                s.agent_mode_settings.command_approval_engine =
                    crate::config::settings::CommandApprovalEngine::Model;
            })
            .await;
        app.manage(state.clone());
        let parent = state
            .conversation_db
            .create_conversation("scripted-connection", "parent")
            .unwrap();
        state.agent_tasks.write().insert(
            "scripted-parent".into(),
            parent_task_fixture("scripted-parent", &parent.id),
        );
        let (events, event_listener) = capture_events(&app);
        let manager = AgentManager::new(state.clone());
        let conversation = state
            .conversation_db
            .create_sub_conversation("scripted-connection", "parallel", &parent.id)
            .unwrap();

        let handle = manager
            .spawn(
                app.handle(),
                local_spec(
                    "scripted-parallel",
                    &conversation.id,
                    PAR_PROMPT,
                    AgentMode::Auto,
                ),
            )
            .await
            .unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join())
            .await
            .expect("parallel approval round completed");
        model.assert_consumed();
        assert_eq!(result.as_deref(), Some(PAR_FINAL));
        assert_eq!(
            *exec.commands.lock(),
            vec![PAR_CMD_A, PAR_CMD_B],
            "审批并行，但命令仍按调用顺序到达 transport"
        );

        // 两条命令的「审批中」都要在第一条命令出结果之前亮起（同时在审）。
        let channel = "agent://stream/scripted-parallel";
        let stream: Vec<Value> = events
            .lock()
            .iter()
            .filter(|e| e["event"] == channel)
            .map(|e| e["data"].clone())
            .collect();
        let position = |kind: &str, id: &str| {
            stream
                .iter()
                .position(|d| d["type"] == kind && d["toolCallId"] == id)
                .unwrap_or_else(|| panic!("缺少 {kind} 事件（{id}）"))
        };
        let first_result = position("toolResult", "par-a");
        assert!(position("modelApprovalStart", "par-a") < first_result);
        assert!(
            position("modelApprovalStart", "par-b") < first_result,
            "第二条命令的审批必须在第一条执行完之前就已发出"
        );
        for id in ["par-a", "par-b"] {
            let done = stream
                .iter()
                .find(|d| d["type"] == "modelApprovalDone" && d["toolCallId"] == id)
                .unwrap_or_else(|| panic!("缺少 modelApprovalDone（{id}）"));
            assert_eq!(done["decision"], "approve");
            // 每个调用只审一次：预取的结论被执行段取用，没有再现判一遍。
            assert_eq!(
                stream
                    .iter()
                    .filter(|d| d["type"] == "modelApprovalStart" && d["toolCallId"] == id)
                    .count(),
                1,
                "{id} 被审了不止一次"
            );
        }

        app.unlisten(event_listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    let managed_state = app
        .unmanage::<AppState>()
        .expect("unmanage isolated AppState");
    drop(managed_state);
    drop(app);
    dir.close().expect("remove the isolated scenario directory");
}
