//! 工具正文独立于卡片、授权共享的文字和本次工作文件。宿主另发标识，私有路径不进入会话。
use serde_json::{json, Value};
use tauri::Manager;

use super::{card, image, ExtensionTarget, ToolOutput, PREFIX};
use crate::plugins::{ExtensionOutput, PluginArtifact, PluginError, PluginManager, Result};

const ARTIFACTS: &str = "pluginArtifacts";

fn remove(host: PluginManager, files: Vec<PluginArtifact>) {
    for file in files {
        if host.remove_artifact(&file.id).is_err() {
            log::warn!("未能回收一个未交付的插件附件");
        }
    }
}

async fn rollback(host: PluginManager, files: Vec<PluginArtifact>) {
    let _ = tokio::task::spawn_blocking(move || remove(host, files)).await;
}

/// spawn_blocking 开始后丢弃 future 也不会停下文件移动。结果无人接收时回收整批文件。
pub(crate) struct PendingPublication {
    host: PluginManager,
    files: Vec<PluginArtifact>,
}

impl PendingPublication {
    pub(crate) fn finish(mut self) -> Vec<PluginArtifact> {
        std::mem::take(&mut self.files)
    }
}

impl Drop for PendingPublication {
    fn drop(&mut self) {
        if !self.files.is_empty() {
            let host = self.host.clone();
            let files = std::mem::take(&mut self.files);
            tauri::async_runtime::spawn_blocking(move || remove(host, files));
        }
    }
}

pub(super) async fn deliver(
    host: &PluginManager,
    mut response: ExtensionOutput,
    summary: &str,
    origin: Option<(&ExtensionTarget, &str)>,
    verify_target: impl std::future::Future<Output = Result<()>>,
) -> Result<ToolOutput> {
    let metadata = card::extract(&mut response.result, origin, !response.files.is_empty())?;
    let (text, publication) = prepare(host, response, verify_target).await?;
    let output = ToolOutput::ok(summary, text);
    if publication.files.is_empty() {
        return Ok(match metadata {
            Some(meta) => output.with_metadata(meta),
            None => output,
        });
    }
    let mut metadata = metadata.unwrap_or_else(|| json!({}));
    metadata["kind"] = json!(ARTIFACTS);
    metadata["files"] = json!(publication.finish());
    Ok(output.with_metadata(metadata))
}

/// 插件主动调用生图时仅交付宿主确认过的图片，绝不把提供方的原文、附件句柄
/// 或本机路径转发给调用方。外层核对发起方权限后才能 finish，取消会自动回收。
pub(crate) async fn prepare_images(
    host: &PluginManager,
    response: ExtensionOutput,
    verify_target: impl std::future::Future<Output = Result<()>>,
) -> Result<PendingPublication> {
    if response.files.is_empty() {
        return Err(PluginError::Runtime(
            "生图服务没有返回图片，未自动重试".into(),
        ));
    }
    let (_, publication) = prepare(host, response, verify_target).await?;
    if publication.files.iter().any(|file| file.kind != "image") {
        return Err(PluginError::Invalid("生图服务只能交付可预览的图片".into()));
    }
    Ok(publication)
}

async fn prepare(
    host: &PluginManager,
    response: ExtensionOutput,
    verify_target: impl std::future::Future<Output = Result<()>>,
) -> Result<(String, PendingPublication)> {
    let ExtensionOutput {
        result,
        files,
        receipt,
    } = response;
    let Value::Object(mut fields) = result else {
        return Err(invalid_result());
    };
    let text = match fields.remove("text") {
        Some(Value::String(text)) if !text.trim().is_empty() => text,
        Some(Value::String(_)) | None if !files.is_empty() => {
            format!("已向用户交付 {} 个文件。", files.len())
        }
        _ => return Err(invalid_result()),
    };
    if !fields.is_empty() {
        return Err(invalid_result());
    }
    let host = host.clone();
    if files.is_empty() {
        verify_target.await?;
        return Ok((
            text,
            PendingPublication {
                host,
                files: Vec::new(),
            },
        ));
    }
    let mut publication = tokio::task::spawn_blocking(move || -> Result<PendingPublication> {
        let files = host.publish_artifacts(files)?;
        Ok(PendingPublication { host, files })
    })
    .await
    .map_err(|_| PluginError::Storage)??;
    // 大文件归档时 WASM 实例已经释放。除工具自身外，任何实际参与的服务和
    // 事件接收方在此期间换包、撤权或切换绑定，都不能把旧结果交给会话。
    let verified = async {
        verify_target.await?;
        if let Some(receipt) = receipt {
            receipt.verify().await?;
        }
        Ok(())
    }
    .await;
    if let Err(error) = verified {
        rollback(
            publication.host.clone(),
            std::mem::take(&mut publication.files),
        )
        .await;
        return Err(error);
    }
    Ok((text, publication))
}

fn invalid_result() -> PluginError {
    PluginError::Invalid("插件工具应返回文字或文件，请检查是否包含不支持的字段".into())
}

fn take_artifacts(tool_name: &str, metadata: &mut Option<Value>) -> Option<Vec<PluginArtifact>> {
    if !(tool_name.starts_with(PREFIX) || tool_name == image::NAME)
        || !metadata.as_ref().is_some_and(|m| m["kind"] == ARTIFACTS)
    {
        return None;
    }
    let mut data = metadata.take()?;
    serde_json::from_value(data["files"].take()).ok()
}

/// 发布成功到 Agent 记入结果之间用户仍能中断。只接受本模块刚生成的工具结果，
/// 不从历史、模型参数或其他外部工具的 metadata 寻找要删除的文件。
/// 返回 true 时，调用方也应撤回「已交付」的文字。
pub(crate) async fn discard_cancelled_artifacts(
    tool_name: &str,
    metadata: &mut Option<Value>,
    app: &tauri::AppHandle,
) -> bool {
    if tool_name.starts_with(PREFIX)
        && metadata.as_ref().is_some_and(|m| {
            m["kind"] != ARTIFACTS && (m.get("card").is_some() || m.get("publicText").is_some())
        })
    {
        *metadata = None;
        return false;
    }
    let Some(files) = take_artifacts(tool_name, metadata) else {
        return false;
    };
    if let Some(host) = app.try_state::<PluginManager>() {
        rollback(host.inner().clone(), files).await;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{ExtensionCall, PluginFile};
    use std::io::Write;

    fn work_file(host: &PluginManager) -> PluginFile {
        let mut file = host.new_temp_file().unwrap();
        file.write_all(b"plugin output").unwrap();
        PluginFile::finish(file, "report.txt", "text/plain").unwrap()
    }

    #[tokio::test]
    async fn only_verified_artifacts_are_delivered_and_eligible_for_cleanup() {
        let tmp = tempfile::tempdir().unwrap();
        let host = PluginManager::new(tmp.path());
        let file = work_file(&host);
        let handle = file.id.clone();
        let result = deliver(
            &host,
            ExtensionOutput {
                result: json!({}),
                files: vec![file],
                receipt: None,
            },
            "插件",
            None,
            std::future::ready(Ok(())),
        )
        .await
        .unwrap();
        assert_eq!(result.output, "已向用户交付 1 个文件。");
        assert!(result.image_paths.is_none());
        let mut metadata = result.metadata;
        let meta = metadata.as_ref().unwrap();
        assert_eq!(meta["kind"], ARTIFACTS);
        let id = meta["files"][0]["id"].as_str().unwrap().to_owned();
        assert_ne!(handle, id);
        let (artifact, path) = host.artifact(&id).unwrap();
        assert_eq!(*meta, json!({"kind":ARTIFACTS,"files":[artifact]}));
        assert_eq!(std::fs::read(&path).unwrap(), b"plugin output");
        assert!(take_artifacts("mcp__plugin__fake", &mut metadata).is_none());
        assert!(metadata.is_some());
        let mut copy = metadata.clone();
        assert_eq!(
            take_artifacts(image::NAME, &mut copy).unwrap(),
            vec![artifact.clone()]
        );
        let files =
            take_artifacts("plugin__example__print__0123456789abcdef", &mut metadata).unwrap();
        assert_eq!(files, vec![artifact]);
        assert!(metadata.is_none());
        remove(host.clone(), files);
        assert!(!path.exists());
        assert!(host.artifact(&id).is_err());
    }

    #[tokio::test]
    async fn cards_coexist_with_artifacts_and_never_include_a_work_handle() {
        let tmp = tempfile::tempdir().unwrap();
        let host = PluginManager::new(tmp.path());
        let target = ExtensionTarget {
            id: "example".into(),
            revision: "active".into(),
            selection: None,
        };
        let file = work_file(&host);
        let handle = file.id.clone();
        let result = deliver(
            &host,
            ExtensionOutput {
                result: json!({"card":{"type":"report","title":"报告","text":"已生成报告"}}),
                files: vec![file],
                receipt: None,
            },
            "查询",
            Some((&target, "lookup")),
            std::future::ready(Ok(())),
        )
        .await
        .unwrap();
        let mut metadata = result.metadata;
        let meta = metadata.as_ref().unwrap();
        assert_eq!(meta["kind"], ARTIFACTS);
        assert_eq!(meta["card"]["text"], "已生成报告");
        assert!(!meta.to_string().contains(&handle));
        let files =
            take_artifacts("plugin__example__lookup__0123456789abcdef", &mut metadata).unwrap();
        assert_eq!(files.len(), 1);
        assert!(metadata.is_none());
        remove(host, files);
    }

    #[tokio::test]
    async fn a_stale_revision_cannot_finish_delivering_files() {
        let tmp = tempfile::tempdir().unwrap();
        let host = PluginManager::new(tmp.path());
        let target = ExtensionTarget {
            id: "example.removed".into(),
            revision: "expired".into(),
            selection: None,
        };
        let file = work_file(&host);
        let work_path = file.path().to_owned();
        let result = deliver(
            &host,
            ExtensionOutput {
                result: json!({"text":"ok"}),
                files: vec![file],
                receipt: None,
            },
            "插件",
            None,
            host.verify_extension_target(&target, ExtensionCall::Tool("lookup")),
        )
        .await;
        assert!(matches!(result, Err(PluginError::Conflict)));
        assert!(!work_path.exists());
    }

    #[tokio::test]
    async fn publication_rechecks_the_entire_file_pipeline_before_delivery() {
        use crate::plugins::{Change, ExchangeChange, ExchangeKind};
        #[derive(Clone, Copy)]
        enum DuringArchive {
            Unchanged,
            Switch,
            Disable,
            Unsubscribe,
        }

        for change in [
            DuringArchive::Unchanged,
            DuringArchive::Switch,
            DuringArchive::Disable,
            DuringArchive::Unsubscribe,
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let host = PluginManager::new(tmp.path());
            let (target, output) = host.test_exchange_attachment().await;
            assert!(output.receipt.is_some());
            let mut published = None;
            // 交付函数在归档后才轮询此 future。此时变更依赖可以确定性复现竞态，
            // 不用依赖特定文件大小、磁盘速度或定时器。
            let verify_tool = async {
                let files = host.list_artifacts().unwrap();
                assert_eq!(files.len(), 1);
                published = Some(host.artifact(&files[0].id).unwrap());
                let rows = host.exchange_bindings().await.unwrap();
                let service = rows
                    .iter()
                    .find(|r| r.kind == ExchangeKind::Capability)
                    .unwrap();
                match change {
                    DuringArchive::Unchanged => {}
                    DuringArchive::Disable => {
                        host.change(
                            service.plugin_id.clone().unwrap(),
                            service.revision.clone().unwrap(),
                            Change::Disable,
                            vec![],
                            uuid::Uuid::new_v4().to_string(),
                        )
                        .await
                        .unwrap();
                    }
                    DuringArchive::Switch | DuringArchive::Unsubscribe => {
                        let (row, next) = if matches!(change, DuringArchive::Switch) {
                            let next = service
                                .candidates
                                .iter()
                                .find(|c| {
                                    c.problem.is_none()
                                        && Some(&c.plugin_id) != service.plugin_id.as_ref()
                                })
                                .unwrap();
                            (service, Some(next))
                        } else {
                            (
                                rows.iter().find(|r| r.kind == ExchangeKind::Event).unwrap(),
                                None,
                            )
                        };
                        host.select_exchange(ExchangeChange {
                            consumer_id: row.consumer_id.clone(),
                            consumer_revision: row.consumer_revision.clone(),
                            kind: row.kind,
                            id: row.id.clone(),
                            selection: row.selection.clone(),
                            plugin_id: next.map(|c| c.plugin_id.clone()),
                            revision: next.map(|c| c.revision.clone()),
                        })
                        .await
                        .unwrap();
                    }
                }
                // 工具本身没有变化，单独核验它会放过旧附件。
                host.verify_extension_target(&target, ExtensionCall::Tool("edit"))
                    .await
                    .unwrap();
                Ok(())
            };
            let result = deliver(&host, output, "插件", None, verify_tool).await;
            let (artifact, path) = published.unwrap();
            if matches!(change, DuringArchive::Unchanged) {
                let metadata = result.unwrap().metadata.unwrap();
                assert_eq!(metadata["files"][0]["id"], artifact.id);
                assert_eq!(std::fs::read(path).unwrap(), b"ok");
            } else {
                assert!(matches!(result, Err(PluginError::Conflict)));
                assert!(host.list_artifacts().unwrap().is_empty());
                assert!(!path.exists());
            }
        }
    }

    #[tokio::test]
    async fn abandoned_publication_does_not_leave_permanent_copies() {
        let tmp = tempfile::tempdir().unwrap();
        let host = PluginManager::new(tmp.path());
        let files = host.publish_artifacts(vec![work_file(&host)]).unwrap();
        let id = files[0].id.clone();
        let (_, path) = host.artifact(&id).unwrap();
        drop(PendingPublication {
            host: host.clone(),
            files,
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while path.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(host.artifact(&id).is_err());
    }
}
