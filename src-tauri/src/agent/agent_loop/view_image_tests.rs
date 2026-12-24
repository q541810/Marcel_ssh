//! 让生产 Agent 对着进程内 SSH/SFTP 读真实图片，核对随后发给模型的像素。
use super::*;
use russh_sftp::protocol::{Attrs, Data, FileAttributes, Handle, OpenFlags, StatusCode as Code};

const IMAGE: &str = "/srv/页面 首图.bin";

#[derive(Clone)]
struct ImageFile(Arc<Vec<u8>>, Arc<tokio::sync::Notify>);

impl russh_sftp::server::Handler for ImageFile {
    type Error = Code;
    fn unimplemented(&self) -> Code {
        Code::OpUnsupported
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Code> {
        if path == "/slow.png" {
            self.1.notify_one();
            return std::future::pending().await;
        }
        if path != IMAGE {
            return Err(Code::NoSuchFile);
        }
        Ok(Attrs {
            id,
            attrs: FileAttributes {
                size: Some(self.0.len() as u64),
                permissions: Some(0o100444),
                ..Default::default()
            },
        })
    }

    async fn open(
        &mut self,
        id: u32,
        path: String,
        flags: OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, Code> {
        if path != IMAGE || flags.bits() != OpenFlags::READ.bits() {
            return Err(Code::PermissionDenied);
        }
        Ok(Handle { id, handle: path })
    }

    async fn read(&mut self, id: u32, _: String, offset: u64, len: u32) -> Result<Data, Code> {
        let start = offset as usize;
        if start >= self.0.len() {
            return Err(Code::Eof);
        }
        let end = (start + len as usize).min(self.0.len());
        Ok(Data {
            id,
            data: self.0[start..end].to_vec(),
        })
    }
}

#[test]
fn scripted_production_loop_view_image_roundtrip() {
    let _lock = crate::image_store::test_lock();
    let Scenario { dir, app, runtime } = build_scenario();
    crate::image_store::init(dir.path());
    runtime.block_on(async {
        let model = ScriptedModel::start(vec![
            ModelStep {
                label: "discover image tool",
                check: Box::new(|req| {
                    let msgs = main_request_messages(req)?;
                    require(
                        req["tools"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|t| t["function"]["name"] == "view_image")
                            && msgs[0]["content"].as_str().unwrap().contains("view_image"),
                        "missing image capability",
                    )
                }),
                frames: tool_call_frames("photo", "view_image", &json!({"path": IMAGE})),
                error_status: None,
                abort_stream: false,
            },
            ModelStep {
                label: "inspect pixels",
                check: Box::new(|req| {
                    let msgs = main_request_messages(req)?;
                    let result = &msgs[msgs.len() - 2];
                    require(
                        result["role"] == "tool"
                            && result["tool_call_id"] == "photo"
                            && result["content"]
                                .as_str()
                                .is_some_and(|s| s.contains(IMAGE)),
                        "missing tool result",
                    )
                }),
                frames: text_frames("完成"),
                error_status: None,
                abort_stream: false,
            },
        ])
        .await;
        let exec = Arc::new(ScriptedExec::default());
        let state = isolated_state(dir.path(), &model.base_url, exec.clone());
        state
            .settings
            .mutate(|s| {
                s.llm_registry.models[0].vision = true;
                Ok(())
            })
            .await
            .unwrap();
        app.manage(state.clone());
        let mut png = std::io::Cursor::new(Vec::new());
        let pixels = image::RgbaImage::from_pixel(17, 9, image::Rgba([17, 88, 14, 220]));
        pixels.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let started = Arc::new(tokio::sync::Notify::new());
        let file = ImageFile(Arc::new(png.into_inner()), started.clone());
        state
            .ssh_manager
            .register_loopback_sftp_session(CARD_SESSION, move || file.clone(), Default::default())
            .await;
        let (events, listener) = capture_events(&app);
        let manager = AgentManager::new(state.clone());
        let db = &state.conversation_db;
        let id = db
            .create_conversation("scripted-connection", "view image")
            .unwrap()
            .id;
        let handle = manager
            .spawn(app.handle(), main_spec("image-probe", &id, "检查首页图片"))
            .await
            .unwrap();
        let answer = tokio::time::timeout(DEADLINE, handle.join()).await.unwrap();
        model.assert_no_errors();
        model.assert_consumed();
        assert_eq!(answer.as_deref(), Some("完成"));
        assert!(exec.commands.lock().is_empty());
        let rows = db.load_messages(&id).unwrap();
        assert_eq!(
            rows.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
            ["user", "assistant", "tool", "assistant"]
        );
        let paths: Vec<String> =
            serde_json::from_str(rows[2].image_paths_json.as_deref().unwrap()).unwrap();
        assert!(paths[0].starts_with(&format!("{id}/")));
        assert!(!rows[2]
            .tool_calls_json
            .as_ref()
            .unwrap()
            .contains(&paths[0]));
        assert!(events
            .lock()
            .iter()
            .any(|e| e["data"]["type"] == "toolResult"
                && e["data"]["imagePaths"][0] == paths[0]
                && e["data"]["metadata"]["width"] == 17));
        let data = crate::image_store::read_image_data_url(&paths[0]).unwrap();
        let bytes = crate::image_store::read_image_bytes(&paths[0]).unwrap();
        assert_eq!(
            image::load_from_memory(&bytes).unwrap().into_rgba8(),
            pixels
        );
        assert_eq!(
            model.requests()[1]["messages"][4]["content"][1]["image_url"]["url"],
            data
        );
        // 同一张快照重载后走 Responses；不再请求远端文件。
        let history = db
            .resolve_llm_history(&id, &snapshot_from_rows(&rows))
            .unwrap();
        let responses = |vision| {
            let config = crate::llm::provider::LlmConfig {
                vision,
                ..Default::default()
            };
            let (body, _) =
                crate::llm::responses::build_request_body(&config, &history, &[], None, false)
                    .unwrap();
            serde_json::from_slice::<Value>(&body).unwrap()
        };
        let body = responses(true);
        let out = body["input"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["type"] == "function_call_output")
            .unwrap();
        assert_eq!(out["call_id"], "photo");
        assert_eq!(out["output"][0]["type"], "input_text");
        assert_eq!(out["output"][1]["type"], "input_image");
        assert_eq!(out["output"][1]["image_url"], data);
        assert!(!responses(false).to_string().contains("data:image"));
        assert!(db
            .sync_pending_images()
            .unwrap()
            .iter()
            .any(|(row, p)| row == &rows[2].id && p == &paths));
        // 无文件、断线、阻塞中停止，都不产生可发给模型的图片。
        use crate::agent::tools::{view_image::ViewImageTool, AgentTool, ToolContext};
        let ctx = ToolContext::new(
            state.ssh_manager.clone(),
            CARD_SESSION,
            &id,
            app.handle().clone(),
        )
        .with_task_id("image-cancel");
        let missing = ViewImageTool
            .execute(json!({"path":"/gone.png"}), &ctx)
            .await
            .unwrap();
        assert!(!missing.success && missing.image_paths.is_none());
        let mut offline = ctx.clone();
        offline.session_id = "disconnected".into();
        let failed = ViewImageTool
            .execute(json!({"path":IMAGE}), &offline)
            .await
            .unwrap();
        assert!(!failed.success && failed.image_paths.is_none());
        let _registration = state.task_cancel.register("image-cancel");
        let stopped = tokio::time::timeout(DEADLINE, async {
            let (out, _) = tokio::join!(
                ViewImageTool.execute(json!({"path":"/slow.png"}), &ctx),
                async {
                    started.notified().await;
                    assert!(state.task_cancel.cancel("image-cancel"));
                },
            );
            out.unwrap()
        })
        .await
        .unwrap();
        assert!(
            !stopped.success && stopped.output.contains("取消") && stopped.image_paths.is_none()
        );
        db.delete_conversation(&id).unwrap();
        assert!(crate::image_store::read_image_bytes(&paths[0]).is_err());
        assert!(!responses(true).to_string().contains("data:image"));
        app.unlisten(listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    drop(app.unmanage::<AppState>());
    drop(app);
    dir.close().unwrap();
}
