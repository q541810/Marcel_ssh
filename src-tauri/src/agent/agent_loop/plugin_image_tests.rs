//! 生图必须先选提供方，图像由宿主交给用户，模型与重建的历史只接收工具正文。
use super::*;
use crate::plugins::{ExtensionTarget, ProviderKind};
use base64::{engine::general_purpose::STANDARD, Engine};

const PROVIDER: &str = "scripted.images";
const KIND: ProviderKind = ProviderKind::ImageGeneration;
const TASK: &str = "plugin-image";
const NAME: &str = "generate_image";
const TEXT: &str = "生成的图片已交给用户。";
const PROGRESS: &str = "正在绘制";
const FILE: &str = "test-output.png";

fn image_arguments() -> Value {
    json!({"prompt":"蓝色像素","size":"2x2"})
}

fn image_wat(base64: &str) -> String {
    let progress = json!({"progress":{"message":PROGRESS,"percent":40}}).to_string();
    let create =
        json!({"file":{"op":"create","name":FILE,"mime":"image/png","base64":base64}}).to_string();
    let head = format!(r#"{{"result":{{"text":"{TEXT}","files":[""#);
    let tail = r#""]}}"#;
    // 最后一步从宿主的文件描述符取回 id，不能预先知道宿主选择的临时文件名或路径。
    format!(
        r#"(data (i32.const 8192) {progress:?})
        (data (i32.const 8704) {create:?})
        (data (i32.const 12288) {head:?})
        (data (i32.const 12544) {tail:?})
        (global $step (mut i32) (i32.const 0))
        (func (export "run") (param $op i32) (param $len i32) (result i32)
            (local $start i32) (local $n i32)
            local.get $op i32.const 21 i32.ne if unreachable end
            global.get $step i32.eqz if
                i32.const 1 global.set $step
                i32.const 0 i32.const 8192 i32.const {p} memory.copy i32.const {p} return
            end
            global.get $step i32.const 1 i32.eq if
                i32.const 2 global.set $step
                i32.const 0 i32.const 8704 i32.const {c} memory.copy i32.const {c} return
            end
            ;; 找到 "id":"，读到下一个引号为止，不依赖字段顺序和 id 长度。
            block $found loop $scan
                local.get $start i32.const 6 i32.add local.get $len i32.ge_u if unreachable end
                local.get $start i32.load i32.const 0x22646922 i32.eq br_if $found
                local.get $start i32.const 1 i32.add local.set $start br $scan
            end end
            local.get $start i32.const 6 i32.add local.set $start
            block $done loop $read
                local.get $start local.get $n i32.add local.get $len i32.ge_u if unreachable end
                local.get $start local.get $n i32.add i32.load8_u i32.const 34 i32.eq br_if $done
                local.get $n i32.const 1 i32.add local.set $n br $read
            end end
            i32.const {h} local.get $start local.get $n memory.copy
            i32.const 0 i32.const 12288 i32.const {h} memory.copy
            local.get $n i32.const {h} i32.add i32.const 12544 i32.const {t} memory.copy
            local.get $n i32.const {total} i32.add)"#,
        p = progress.len(),
        c = create.len(),
        h = head.len(),
        t = tail.len(),
        total = head.len() + tail.len(),
    )
}

fn step(label: &'static str, visible: bool, frames: Vec<Value>) -> ModelStep {
    ModelStep {
        label,
        frames,
        error_status: None,
        abort_stream: false,
        check: Box::new(move |request| {
            main_request_messages(request)?;
            let tools = request["tools"].as_array().unwrap();
            require(
                tools.iter().any(|t| t["function"]["name"] == NAME) == visible,
                "生图工具应随服务选择生效",
            )
        }),
    }
}

#[test]
fn scripted_production_loop_plugin_images() {
    with_plugins(
        vec![
            step("installed only", false, text_frames(FINAL_TEXT)),
            step(
                "selected",
                true,
                tool_call_frames(TASK, NAME, &image_arguments()),
            ),
            step("tool feedback", true, text_frames(FINAL_TEXT)),
            step("unselected", false, text_frames(FINAL_TEXT)),
        ],
        exercise_image,
    )
}

async fn exercise_image(
    app: &App,
    state: &AppState,
    plugins: &PluginManager,
    model: &ScriptedModel,
) {
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(2, 2, image::Rgba([12, 50, 200, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let bytes = png.into_inner();
    let base64 = STANDARD.encode(&bytes);
    let grants = ["provider:imageGeneration", "files.write"];
    let bundle = test_plugin_bundle(PROVIDER, "1.0.0", &image_wat(&base64), |m| {
        m["api"] = json!("^2.3");
        m["actions"] = json!([]);
        m["permissions"] = json!({"required":grants,"optional":[]});
        m["services"] = json!({"providers":[{"kind":"imageGeneration","op":21}]});
    });
    let item = install(plugins, bundle, &grants).await;
    let db = &state.conversation_db;
    let manager = AgentManager::new(state.clone());
    let run_unbound = async |id: &str| {
        let chat = db.create_conversation("scripted-connection", id).unwrap();
        let task = manager
            .spawn(app.handle(), main_spec(id, &chat.id, PROMPT))
            .await
            .unwrap();
        let result = timeout(DEADLINE, task.join()).await.unwrap();
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(FINAL_TEXT));
    };
    run_unbound("plugin-image-unselected").await;

    let bindings = plugins
        .select_provider(KIND, String::new(), Some(ExtensionTarget::from(&item)))
        .await
        .unwrap();
    let selected = bindings.iter().find(|b| b.kind == KIND).unwrap();
    let events = crate::record_test_events(app.handle());
    let (listener, mut approvals) = capture_approvals(app);
    let chat = db.create_conversation("scripted-connection", TASK).unwrap();
    let mut spec = main_spec(TASK, &chat.id, PROMPT);
    spec.mode = AgentMode::Agent;
    let mut task = Box::pin(manager.spawn(app.handle(), spec).await.unwrap().join());
    let approval = while_running(&mut task, &mut approvals, model, "生图审批").await;
    assert_eq!(approval["approval"]["toolName"], NAME);
    assert_eq!(approval["approval"]["arguments"], image_arguments());
    let meta = &approval["approval"]["metadata"];
    assert_eq!(meta["pluginId"], PROVIDER);
    assert_eq!(meta["toolId"], "imageGeneration");
    assert_eq!(meta["filesRead"], false);
    assert_eq!(meta["filesWrite"], true);
    approve(app, TASK).await;
    let answer = timeout(DEADLINE, task).await.unwrap();
    app.unlisten(listener);
    model.assert_no_errors();
    assert_eq!(answer.as_deref(), Some(FINAL_TEXT));
    let rows = db.load_messages(&chat.id).unwrap();
    let row = rows.iter().find(|m| m.role == "tool").unwrap();
    let result: Value = serde_json::from_str(row.tool_calls_json.as_deref().unwrap()).unwrap();
    assert_eq!(result["success"], true, "{}", row.content);
    let metadata = &result["metadata"];
    assert_eq!(metadata["kind"], "pluginArtifacts");
    let files = metadata["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    let file = &files[0];
    assert_eq!(file["name"], FILE);
    assert_eq!(file["mime"], "image/png");
    assert_eq!(file["kind"], "image");
    assert!(file.get("path").is_none());
    let id = file["id"].as_str().unwrap();
    let (_, path) = plugins.artifact(id).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(events.lock().iter().any(|e| {
        let data = &e["data"];
        data["type"] == "toolOutput"
            && data["toolCallId"] == TASK
            && data["chunk"]
                .as_str()
                .is_some_and(|v| v.contains("40%") && v.contains(PROGRESS))
    }));
    assert!(events.lock().iter().any(|e| {
        let data = &e["data"];
        data["type"] == "toolResult"
            && data["toolCallId"] == TASK
            && &data["metadata"] == metadata
            && data["imagePaths"].is_null()
    }));

    // 只有界面能取得卡片标识。模型收到的反馈与重建的历史不能携带二进制、路径或标识。
    assert!(row.image_paths_json.is_none());
    let requests = model.requests();
    let feedback = tool_content(main_request_messages(&requests[2]).unwrap(), TASK).unwrap();
    assert!(feedback.contains(TEXT));
    let history = db
        .resolve_llm_history(&chat.id, &snapshot_from_rows(&rows))
        .unwrap();
    assert!(history.iter().all(|message| message.image_paths.is_none()));
    for secret in [id, FILE, base64.as_str(), path.to_str().unwrap()] {
        assert!(!requests[2].to_string().contains(secret));
        assert!(history
            .iter()
            .all(|message| !message.content.contains(secret)));
    }

    plugins
        .select_provider(KIND, selected.selection.clone(), None)
        .await
        .unwrap();
    run_unbound("plugin-image-off").await;
    assert!(plugins.artifact(id).is_ok(), "切换服务后仍能访问已交付文件");
    plugins.remove_artifact(id).unwrap();
    assert!(plugins.artifact(id).is_err());
}
