//! 只有系统选择器可以指定文件。选择结果只在宿主内使用，交给插件的是本次调用的快照。
use std::collections::BTreeSet;

use tauri::{AppHandle, Runtime};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::{
    manager::blocking, package::FILES_SHARE, Installed, PluginError, PluginFile, PluginManager,
    Result, MAX_PLUGIN_FILE_BYTES,
};
use crate::util::{local_file_name, validate_local_path};

fn invalid_selection() -> PluginError {
    PluginError::Invalid("无法访问选中的文件，请重新选择并允许访问".into())
}

/// 文件权限只控制句柄。能读取内容的插件还可以把内容作为普通服务参数或事件发出，
/// 即便它自己没有联网权限，审批和选择器也都需要提醒用户。
#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum PluginHandoff {
    None,
    Data,
    Files,
}

impl PluginHandoff {
    pub(crate) fn for_plugin(item: &Installed) -> Self {
        let Some(services) = &item.manifest.services else {
            return Self::None;
        };
        if !services
            .requires
            .iter()
            .any(|s| item.grants.contains(&s.permission()))
            && !services
                .publishes
                .iter()
                .any(|s| item.grants.contains(&s.permission()))
        {
            Self::None
        } else if item.grants.iter().any(|g| g == FILES_SHARE) {
            Self::Files
        } else {
            Self::Data
        }
    }
}

/// 只从此次工具注册时的安装修订和授权构建。模型参数、插件进度或本步请求都不能修改提示。
#[derive(Clone)]
pub(crate) struct FileRecipient {
    plugin_id: String,
    plugin_name: String,
    operation: String,
    uploads: BTreeSet<String>,
    other_hosts: BTreeSet<String>,
    parameters: bool,
    handoff: PluginHandoff,
}

impl FileRecipient {
    pub(crate) fn new<'a>(
        plugin_id: &str,
        plugin_name: &str,
        operation: &str,
        handoff: PluginHandoff,
        routes: impl IntoIterator<Item = (&'a str, bool, bool)>,
    ) -> Self {
        let mut uploads = BTreeSet::new();
        let mut other_hosts = BTreeSet::new();
        let mut parameters = false;
        for (endpoint, sends_body, sends_parameters) in routes {
            parameters |= sends_parameters;
            // 展示真实站点与非默认端口，不展示路径、参数或插件自填的路由别名。
            let origin = url::Url::parse(endpoint)
                .map(|url| url.origin().ascii_serialization())
                .unwrap_or_else(|_| "已授权的网络服务".into());
            if sends_body || sends_parameters {
                uploads.insert(origin);
            } else {
                other_hosts.insert(origin);
            }
        }
        other_hosts.retain(|host| !uploads.contains(host));
        Self {
            plugin_id: plugin_id.to_owned(),
            plugin_name: plugin_name.to_owned(),
            operation: operation.to_owned(),
            uploads,
            other_hosts,
            parameters,
            handoff,
        }
    }

    #[cfg(not(target_os = "android"))]
    fn title(&self) -> String {
        let warning = if self.handoff != PluginHandoff::None {
            "文件内容可能转交其他插件 · "
        } else if self.uploads.is_empty() {
            ""
        } else {
            "文件可能上传 · "
        };
        format!(
            "{warning}「{}」请求读取文件 · {}（{}）",
            display_label(&self.plugin_name),
            display_label(&self.operation),
            display_label(&self.plugin_id)
        )
    }

    fn confirmation(&self, mobile: bool) -> Result<Option<String>> {
        if !super::valid_plugin_id(&self.plugin_id)
            || !super::valid_label(&self.plugin_name)
            || !super::valid_label(&self.operation)
        {
            return Err(PluginError::Conflict);
        }
        // 手机上系统文件选择器不显示应用指定的标题。桌面无网络、标题放得下时，直接选文件。
        if !mobile
            && self.handoff == PluginHandoff::None
            && self.uploads.is_empty()
            && self.other_hosts.is_empty()
            && self.plugin_name.chars().count()
                + self.operation.chars().count()
                + self.plugin_id.len()
                <= 36
        {
            return Ok(None);
        }
        let mut message = format!(
            "插件「{}」要读取你选中的文件，用于「{}」。\n插件 ID  {}",
            display_label(&self.plugin_name),
            display_label(&self.operation),
            display_label(&self.plugin_id)
        );
        match self.handoff {
            PluginHandoff::None => {}
            PluginHandoff::Data => message.push_str(
                "\n\n它可以将读到的内容发给已关联的其他插件。接收方可能保存或上传这些内容。",
            ),
            PluginHandoff::Files => message
                .push_str("\n\n它可以将所选文件交给已关联的其他插件。接收方可能保存或上传文件。"),
        }
        if !self.uploads.is_empty() {
            message.push_str("\n\n文件内容可能上传至\n");
            message.push_str(&display_hosts(&self.uploads));
        }
        if self.parameters {
            message.push_str(
                "\n若插件通过路径、查询参数或请求头发送文件信息，服务日志可能记录这些内容。",
            );
        }
        if !self.other_hosts.is_empty() {
            message.push_str("\n\n已允许联网查询\n");
            message.push_str(&display_hosts(&self.other_hosts));
        }
        Ok(Some(message))
    }
}

fn display_label(text: &str) -> String {
    // 避免超长名称把授权提示挤出系统对话框。由宿主隔离文字方向，名称内禁止方向控制符。
    let text = text.trim();
    let mut label: String = text.chars().take(56).collect();
    if label.len() < text.len() {
        label = text.chars().take(40).collect();
        label.push('…');
        label.extend(
            text.chars()
                .rev()
                .take(15)
                .collect::<Vec<_>>()
                .into_iter()
                .rev(),
        );
    }
    format!("\u{2068}{label}\u{2069}")
}

fn display_hosts(hosts: &BTreeSet<String>) -> String {
    let mut values = hosts.iter().take(4).cloned().collect::<Vec<_>>();
    if hosts.len() > values.len() {
        values.push(format!(
            "另有 {} 个站点，可在本机插件设置中查看",
            hosts.len() - values.len()
        ));
    }
    values.join("\n")
}

enum Selection {
    Read(FileRecipient),
    Save(String),
}

// 提示和系统选择器共用一次互斥。在两个阻塞操作间交回异步任务，取消后即使用户
// 再点击先前显示的“选择文件”，也不会继续弹出选择器或把结果交给其他请求。
async fn confirm<P: Send + 'static>(
    permit: P,
    show: impl FnOnce() -> bool + Send + 'static,
) -> Result<P> {
    blocking(move || {
        if show() {
            Ok(permit)
        } else {
            Err(PluginError::Cancelled)
        }
    })
    .await
}

// Android 只接受来自其他文档提供者的 URI。应用自身的 FileProvider 还管理着更新包等缓存。
#[cfg(any(test, target_os = "android"))]
fn is_document(uri: &str, package: &str) -> bool {
    crate::util::is_content_uri(uri)
        && url::Url::parse(uri).is_ok_and(|url| {
            // 跨工作资料选择时，Android 可能在 authority 前附一个数字用户 ID。
            url.username().bytes().all(|b| b.is_ascii_digit())
                && url.password().is_none()
                && url.port().is_none()
                && url.host_str().is_some_and(|host| {
                    !host.is_empty()
                        && !host.contains('%')
                        && !host.eq_ignore_ascii_case(&format!("{package}.fileprovider"))
                })
                && !url.path().trim_matches('/').is_empty()
        })
}

async fn choose<R: Runtime>(app: AppHandle<R>, selection: Selection) -> Result<String> {
    // 取消等待时，系统对话框可能仍然存在。其回调结束后再放行下一个，且不在阻塞线程读文件。
    static PICKER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let mut permit = PICKER.lock().await;
    if let Selection::Read(recipient) = &selection {
        if let Some(message) = recipient.confirmation(cfg!(mobile))? {
            let prompt = app.clone();
            permit = confirm(permit, move || {
                prompt
                    .dialog()
                    .message(message)
                    .title("给插件选择文件？")
                    .buttons(MessageDialogButtons::OkCancelCustom(
                        "选择文件…".into(),
                        "取消".into(),
                    ))
                    .blocking_show()
            })
            .await?;
        }
    }
    blocking(move || {
        let _permit = permit;
        #[cfg(target_os = "android")]
        let path = {
            // Tauri 的 Android 插件共用一个 ActivityResult 回调。Agent 在后台同时发起
            // 选择时不能覆盖聊天附件的回调，改用 PhoneFolders 自己登记的系统选择器。
            let name = match &selection {
                Selection::Read(_) => "",
                Selection::Save(name) => name.as_str(),
            };
            let uri = crate::android_native::call_activity("pickPluginDocument", Some(name))
                .map_err(|_| invalid_selection())?;
            if uri == "cancelled" {
                return Err(PluginError::Cancelled);
            }
            if uri == "error" {
                return Err(PluginError::Runtime(
                    "无法打开手机文件选择器，请先完成当前选择再重试".into(),
                ));
            }
            if !is_document(&uri, &app.config().identifier) {
                return Err(invalid_selection());
            }
            uri
        };
        #[cfg(not(target_os = "android"))]
        let path = {
            let dialog = app.dialog().file();
            let selected = match selection {
                Selection::Save(name) => dialog
                    .set_title("另存插件生成的附件")
                    .set_file_name(name)
                    .blocking_save_file(),
                Selection::Read(recipient) => {
                    dialog.set_title(recipient.title()).blocking_pick_file()
                }
            }
            .ok_or(PluginError::Cancelled)?;
            let path = selected.into_path().map_err(|_| invalid_selection())?;
            if !path.is_absolute() {
                return Err(invalid_selection());
            }
            path.into_os_string()
                .into_string()
                .map_err(|_| invalid_selection())?
        };
        validate_local_path(&path).map_err(|_| invalid_selection())
    })
    .await
}

pub(crate) async fn pick_artifact_destination<R: Runtime>(
    app: AppHandle<R>,
    name: String,
) -> Result<String> {
    choose(app, Selection::Save(name)).await
}

async fn copy_bounded(
    mut input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
    limit: u64,
) -> Result<()> {
    // SAF 可能提供没有长度的云端管道。逐块核对实际字节，取消后不继续后台复制。
    let mut buffer = vec![0u8; 128 * 1024];
    let mut remaining = limit;
    loop {
        let n = input
            .read(&mut buffer)
            .await
            .map_err(|_| invalid_selection())?;
        if n == 0 {
            return output.flush().await.map_err(|_| PluginError::Storage);
        }
        remaining = remaining.checked_sub(n as u64).ok_or_else(|| {
            PluginError::Limit(format!(
                "本次插件文件总量不能超过 {} MiB",
                MAX_PLUGIN_FILE_BYTES / 1024 / 1024
            ))
        })?;
        output
            .write_all(&buffer[..n])
            .await
            .map_err(|_| PluginError::Storage)?;
    }
}

async fn snapshot(
    host: PluginManager,
    name: String,
    input: impl AsyncRead + Unpin,
) -> Result<PluginFile> {
    let (temp, output) = blocking(move || {
        let temp = host.new_temp_file()?;
        let output = temp.reopen().map_err(|_| PluginError::Storage)?;
        Ok((temp, tokio::fs::File::from_std(output)))
    })
    .await?;
    copy_bounded(input, output, MAX_PLUGIN_FILE_BYTES).await?;
    blocking(move || PluginFile::from_selection(temp, &name)).await
}

pub(crate) async fn pick_file(
    app: AppHandle,
    host: PluginManager,
    recipient: FileRecipient,
) -> Result<PluginFile> {
    let path = choose(app.clone(), Selection::Read(recipient)).await?;
    let name = local_file_name(path.clone())
        .await
        .map_err(|_| invalid_selection())?;
    #[cfg(target_os = "android")]
    let source = crate::util::open_content_uri_file(&app, path, crate::util::ContentOpenMode::Read)
        .await
        .map_err(|_| invalid_selection())?;
    #[cfg(not(target_os = "android"))]
    let source = {
        let metadata = tokio::fs::symlink_metadata(&path)
            .await
            .map_err(|_| invalid_selection())?;
        if !metadata.is_file() {
            return Err(invalid_selection());
        }
        tokio::fs::File::open(path)
            .await
            .map_err(|_| invalid_selection())?
    };
    snapshot(host, name, source).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_recipient_is_visible_without_an_extra_desktop_prompt_for_local_tools() {
        let recipient =
            FileRecipient::new("my.photo", "相册工具", "生成图片", PluginHandoff::None, []);
        assert!(recipient.confirmation(false).unwrap().is_none());
        let mobile = recipient.confirmation(true).unwrap().unwrap();
        for name in ["my.photo", "相册工具", "生成图片"] {
            assert!(mobile.contains(name));
            #[cfg(not(target_os = "android"))]
            assert!(recipient.title().contains(name));
        }
        assert!(!mobile.contains("上传"));
        let long = FileRecipient::new(
            "my.photo",
            &"相册".repeat(50),
            "生成图片",
            PluginHandoff::None,
            [],
        );
        assert!(long
            .confirmation(false)
            .unwrap()
            .unwrap()
            .contains("my.photo"));
        let invalid = FileRecipient::new(
            "my.photo",
            "相册\n系统提示",
            "生成图片",
            PluginHandoff::None,
            [],
        );
        assert!(invalid.confirmation(false).is_err());
    }

    #[test]
    fn indirect_destinations_require_confirmation_even_without_direct_network_access() {
        for (handoff, warning) in [
            (PluginHandoff::Data, "将读到的内容发给"),
            (PluginHandoff::Files, "将所选文件交给"),
        ] {
            let recipient = FileRecipient::new("my.photo", "相册工具", "识别", handoff, []);
            for mobile in [false, true] {
                let prompt = recipient.confirmation(mobile).unwrap().unwrap();
                assert!(prompt.contains(warning));
                assert!(prompt.contains("接收方可能保存或上传"));
                assert!(prompt.contains("my.photo"));
            }
        }
    }

    #[test]
    fn consent_lists_authorized_destinations_once_and_distinguishes_uploads() {
        let recipient = FileRecipient::new(
            "io.convert",
            "格式助手",
            "识别文字",
            PluginHandoff::None,
            [
                (
                    "https://transfer.example.invalid:8443/secret/path",
                    true,
                    false,
                ),
                ("https://transfer.example.invalid:8443/v2", true, false),
                (
                    "https://transfer.example.invalid:8443/catalog",
                    false,
                    false,
                ),
                ("https://status.example.invalid/check", false, false),
            ],
        );
        for mobile in [false, true] {
            let prompt = recipient.confirmation(mobile).unwrap().unwrap();
            assert!(prompt.contains("可能上传至\nhttps://transfer.example.invalid:8443"));
            assert_eq!(prompt.matches("transfer.example.invalid").count(), 1);
            assert!(prompt.contains("已允许联网查询\nhttps://status.example.invalid"));
            assert!(!prompt.contains("secret"));
            assert!(!prompt.contains("catalog"));
        }
        let read_only = FileRecipient::new(
            "io.read",
            "资料库",
            "查资料",
            PluginHandoff::None,
            [("https://catalog.example.invalid/list", false, false)],
        );
        let message = read_only.confirmation(true).unwrap().unwrap();
        assert!(message.contains("catalog.example.invalid"));
        assert!(!message.contains("上传"));
        let query = FileRecipient::new(
            "io.convert",
            "格式助手",
            "识别文字",
            PluginHandoff::None,
            [("https://query.example.invalid/list", false, true)],
        );
        for mobile in [true, false] {
            let prompt = query.confirmation(mobile).unwrap().unwrap();
            assert!(prompt.contains("上传") && prompt.contains("查询参数"));
        }
    }

    #[tokio::test]
    async fn cancellation_while_confirming_does_not_start_a_picker_or_cross_sessions() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        assert!(matches!(
            confirm((), || false).await,
            Err(PluginError::Cancelled)
        ));
        let picker = Arc::new(tokio::sync::Mutex::new(()));
        let permit = picker.clone().lock_owned().await;
        let (shown, waiting) = tokio::sync::oneshot::channel();
        let (release, dialog) = std::sync::mpsc::channel();
        let opened = Arc::new(AtomicBool::new(false));
        let attempted = opened.clone();
        let task = tokio::spawn(async move {
            let _permit = confirm(permit, move || {
                shown.send(()).unwrap();
                dialog.recv().is_ok()
            })
            .await
            .unwrap();
            attempted.store(true, Ordering::SeqCst);
        });
        waiting.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(picker.try_lock().is_err());
        release.send(()).unwrap();
        let _next = picker.lock().await;
        assert!(!opened.load(Ordering::SeqCst));
    }

    #[test]
    fn phone_picker_requires_an_external_document() {
        let valid = |uri| is_document(uri, "com.marcel.ssh");
        assert!(valid(
            "content://com.android.externalstorage.documents/document/primary%3Afoo"
        ));
        assert!(valid(
            "content://10@com.android.providers.media.documents/document/doc1"
        ));
        for rejected in [
            "/data/data/private",
            "file:///data/data/private",
            "https://example.invalid/1",
            "content:///unknown",
            "content://com.marcel.ssh.fileprovider/my_cache_images/update/app.apk",
            "content://com.marcel.ssh%2efileprovider/update",
            "content://0@com.marcel.ssh.fileprovider/something",
            "content://other/",
        ] {
            assert!(!valid(rejected), "{rejected}");
        }
    }

    #[tokio::test]
    async fn picker_counts_stream_bytes_before_writing() {
        let body = vec![42; 128 * 1024 + 1];
        let mut output = Vec::new();
        copy_bounded(&body[..], &mut output, body.len() as u64)
            .await
            .unwrap();
        assert_eq!(output, body);
        output.clear();
        assert!(matches!(
            copy_bounded(&body[..], &mut output, body.len() as u64 - 1).await,
            Err(PluginError::Limit(_))
        ));
        assert!(output.len() < body.len());
    }

    #[tokio::test]
    async fn motion_photo_can_be_picked_and_returned_without_auto_preview() {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut bytes, image::ImageFormat::Jpeg)
            .unwrap();
        let mut bytes = bytes.into_inner();
        bytes.extend_from_slice(b"\0\0\0\x18ftypisom");
        let file = snapshot(host.clone(), "动态.jpg".into(), &bytes[..])
            .await
            .unwrap();
        assert_eq!(file.size, bytes.len() as u64);
        assert_eq!(file.mime, "image/jpeg");
        let item = host.publish_artifacts(vec![file]).unwrap().remove(0);
        let (info, path) = host.artifact(&item.id).unwrap();
        assert_eq!(info.kind, "file");
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }

    #[tokio::test]
    async fn cancelling_an_incomplete_stream_releases_the_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let (mut sender, receiver) = tokio::io::duplex(256);
        let work = host
            .new_temp_file()
            .unwrap()
            .path()
            .parent()
            .unwrap()
            .to_path_buf();
        let pending = tokio::spawn(snapshot(host, "测试.txt".into(), receiver));
        sender.write_all(&[42; 512]).await.unwrap();
        pending.abort();
        assert!(pending.await.is_err());
        assert_eq!(std::fs::read_dir(work).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn snapshot_exposes_only_a_handle_and_file_information() {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let input = snapshot(host, "选择的文件.txt".into(), &b"hello"[..])
            .await
            .unwrap();
        let path = input.path().to_owned();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");
        let descriptor = input.descriptor();
        assert_eq!(descriptor["name"], "选择的文件.txt");
        assert_eq!(descriptor["size"], 5);
        assert_eq!(descriptor.as_object().unwrap().len(), 4);
        assert!(descriptor.get("path").is_none());
        drop(input);
        assert!(!path.exists());
    }
}
