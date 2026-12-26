//! Agent 输入框附件：读取本地文件（普通路径 / Android SAF content:// URI），
//! 以 base64 + 文件名返回给前端，供图片压缩预览和文本附件解码。
//! 纯只读命令，不落库、不触发 sync。

use serde::Serialize;
use std::path::Path;
use tauri::ipc::InvokeResponseBody;
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::commands::sftp::{open_content_uri_file, ContentOpenMode};
use crate::error::AppError;
use crate::util::{is_content_uri, validate_local_path};

/// 附件读取硬上限：文本单文件 5MB 由前端限制，后端再给一个更宽的兜底，
/// 防止误传超大文件打爆内存。图片也先检查原始文件大小，再在前端压缩。
pub const MAX_ATTACHMENT_READ_BYTES: u64 = 10 * 1024 * 1024;

/// 在最终的 IPC JSON 中编码，避免 Tauri 再序列化一份完整的 base64。
/// 大小提示只用于预分配，SAF 流和读取期间
/// 发生变化的普通文件都按实际字节计数，最多读到上限后的第一个字节。
async fn read_attachment_json(
    reader: impl AsyncRead + Unpin,
    size_hint: Option<u64>,
    name: &str,
) -> Result<InvokeResponseBody, AppError> {
    use base64::{engine::general_purpose::STANDARD, write::EncoderStringWriter};
    use std::io::Write;

    const CHUNK: usize = 64 * 1024;
    let hint = size_hint.map(|size| size.min(MAX_ATTACHMENT_READ_BYTES) as usize);
    let capacity = base64::encoded_len(hint.unwrap_or(0), true).unwrap_or_default();
    // 文件名必须转义。只有 STANDARD 的字母表和填充符可直接写进 JSON 字符串。
    let name = serde_json::to_string(name)?;
    let mut json = String::with_capacity(capacity + name.len() + 64); // 字段名、标点和字节数
    json.push_str("{\"name\":");
    json.push_str(&name);
    json.push_str(",\"base64\":\"");
    let mut encoder = EncoderStringWriter::from_consumer(json, &STANDARD);
    // 小文件多留一字节探测 EOF，避免恰好填满后扩容。未知长度的流先用小块试读。
    let mut buf = vec![0; (hint.unwrap_or(1024) + 1).clamp(32, CHUNK)];
    let mut reader = reader.take(MAX_ATTACHMENT_READ_BYTES + 1);
    let mut size = 0;
    let read_error = |e| AppError::Agent(format!("读取文件失败: {e}"));
    loop {
        let n = reader.read(&mut buf).await.map_err(read_error)?;
        if n == 0 {
            // 同一个编码器跨短读保留不足 3 字节的尾巴，仅在 EOF 时补齐填充。
            let mut json = encoder.into_inner();
            json.push_str("\",\"size\":");
            json.push_str(&size.to_string());
            json.push('}');
            return Ok(InvokeResponseBody::Json(json));
        }
        size += n as u64;
        if size > MAX_ATTACHMENT_READ_BYTES {
            return Err(AppError::Agent(format!(
                "文件过大，单文件限制为 {} MB",
                MAX_ATTACHMENT_READ_BYTES / 1_048_576
            )));
        }
        encoder.write_all(&buf[..n]).map_err(read_error)?;
        if n == buf.len() && n < CHUNK {
            buf.resize((n * 4).min(CHUNK), 0);
        }
    }
}

/// 读取本地文件用于附件导入。普通路径直接读；Android SAF content:// URI
/// 经 tauri-plugin-fs 按 fd 打开（与 SFTP 上传同一条通道）。
#[tauri::command]
pub async fn agent_read_local_file(
    app: tauri::AppHandle,
    path: String,
) -> Result<InvokeResponseBody, AppError> {
    let path = validate_local_path(&path)?;

    // 已知大小先拒绝；读取时仍有界，覆盖大小未知和读取期间增长的文件。
    let is_uri = is_content_uri(&path);
    let size_hint = if is_uri {
        None
    } else {
        let meta = tokio::fs::metadata(&path)
            .await
            .map_err(|e| AppError::Agent(format!("读取文件信息失败: {}", e)))?;
        if meta.len() > MAX_ATTACHMENT_READ_BYTES {
            return Err(AppError::Agent(format!(
                "文件过大 ({} MB)，单文件限制为 {} MB",
                meta.len() as f64 / 1_048_576.0,
                MAX_ATTACHMENT_READ_BYTES as f64 / 1_048_576.0
            )));
        }
        Some(meta.len())
    };

    let name = local_file_name(&path).await?;

    let file = if is_uri {
        open_content_uri_file(&app, path, ContentOpenMode::Read).await?
    } else {
        tokio::fs::File::open(&path)
            .await
            .map_err(|e| AppError::Agent(format!("读取文件失败: {}", e)))?
    };
    read_attachment_json(file, size_hint, &name).await
}

/// 解析本地文件的展示名：content:// URI 查 ContentResolver DISPLAY_NAME
/// （失败退化为 URI 最后一段解码），普通路径取 basename。
pub(crate) async fn local_file_name(path: &str) -> Result<String, AppError> {
    if is_content_uri(path) {
        #[cfg(target_os = "android")]
        {
            let uri = path.to_string();
            let queried =
                tokio::task::spawn_blocking(move || crate::util::query_content_display_name(&uri))
                    .await
                    .map_err(|e| AppError::Agent(format!("查询文件名任务失败: {}", e)))?;
            if let Some(name) = queried {
                return Ok(name);
            }
        }
        return crate::util::content_uri_fallback_name(path)
            .ok_or_else(|| AppError::Agent("无法从所选文件解析文件名".into()));
    }

    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| AppError::Agent("无法从路径解析文件名".into()))
}

/// 仅返回本地文件的展示名，不读内容。
///
/// 用途：前端在「按扩展名/文件名分拣图片/文本附件」之前调用，拿到真实文件名。
/// Android SAF content:// URI 不能用 `split('/').pop()` 拿名（拿到的是 document id），
/// 必须经 ContentResolver 查 DISPLAY_NAME；这里把后端已有的 local_file_name
/// 单独暴露成命令，避免前端读整个文件只为分类。
#[tauri::command]
pub async fn agent_get_local_file_name(path: String) -> Result<String, AppError> {
    let path = validate_local_path(&path)?;
    local_file_name(&path).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardPath {
    name: String,
    path: String,
    is_directory: bool,
}

/// WebView 的 File 不提供绝对路径。只取名称、路径和目录标记，不读内容或遍历目录。
#[tauri::command]
pub async fn agent_clipboard_paths() -> Result<Vec<ClipboardPath>, AppError> {
    #[cfg(mobile)]
    return Err(AppError::Agent("仅桌面端支持粘贴本机路径".into()));

    #[cfg(desktop)]
    {
        let paths = arboard::Clipboard::new().and_then(|mut clip| clip.get().file_list());
        match paths {
            Ok(paths) => {
                let mut entries = Vec::with_capacity(paths.len());
                for path in paths {
                    let is_directory = tokio::fs::metadata(&path).await.is_ok_and(|m| m.is_dir());
                    let path = path
                        .into_os_string()
                        .into_string()
                        .map_err(|_| AppError::Agent("无法识别剪贴板中的文件路径".into()))?;
                    let name = local_file_name(&path)
                        .await
                        .unwrap_or_else(|_| path.clone());
                    entries.push(ClipboardPath {
                        name,
                        path,
                        is_directory,
                    });
                }
                Ok(entries)
            }
            // 截图只有像素，没有本机路径，沿用前端图片粘贴。
            Err(arboard::Error::ContentNotAvailable) => Ok(Vec::new()),
            Err(e) => Err(AppError::Agent(format!("读取剪贴板文件路径失败：{e}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use tauri::ipc::IpcResponse;

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LocalFilePayload {
        name: String,
        base64: String,
        size: u64,
    }

    fn assert_payload(response: InvokeResponseBody, name: &str, bytes: &[u8]) {
        // 和 Tauri 的异步命令处理器走同一出口，确认前端收到对象而非字符串或二进制。
        let InvokeResponseBody::Json(json) = response.body().unwrap() else {
            panic!("附件应返回 JSON");
        };
        let payload: LocalFilePayload = serde_json::from_str(&json).unwrap();
        assert_eq!(payload.name, name);
        assert_eq!(payload.size, bytes.len() as u64);
        assert!(payload.base64 == STANDARD.encode(bytes));
    }

    #[tokio::test]
    async fn escaped_names_and_inaccurate_sizes_preserve_the_ipc_object() {
        let name = "中文😀\\\"\n\r\t\0\",\"size\":42,\"base64\":\".txt";
        for bytes in [b"".as_slice(), b"port=22", b"\xfb\xff"] {
            for hint in [None, Some(0), Some(100)] {
                let response = read_attachment_json(bytes, hint, name).await.unwrap();
                assert_payload(response, name, bytes);
            }
        }
    }

    #[tokio::test]
    async fn short_reads_match_one_shot_base64_across_blocks_and_padding() {
        let bytes: Vec<_> = (0..=u8::MAX).cycle().take(65_540).collect();
        for len in [1, 2, 3, 4, 65_535, 65_536, 65_537, 65_538, 65_539, 65_540] {
            let input = &bytes[..len];
            let (head, rest) = input.split_at(1);
            let (middle, tail) = rest.split_at(rest.len().min(1));
            for hint in [None, Some(1), Some(len as u64)] {
                let reader = head.chain(middle).chain(tail);
                let response = read_attachment_json(reader, hint, "test.png")
                    .await
                    .unwrap();
                assert_payload(response, "test.png", input);
            }
        }
    }

    #[tokio::test]
    async fn bounded_read_accepts_exact_limit() {
        let bytes = vec![b'x'; MAX_ATTACHMENT_READ_BYTES as usize];
        for hint in [None, Some(MAX_ATTACHMENT_READ_BYTES)] {
            let response = read_attachment_json(&bytes[..], hint, "test.png")
                .await
                .unwrap();
            assert_payload(response, "test.png", &bytes);
        }
    }

    #[tokio::test]
    async fn oversized_unknown_or_growing_stream_stops_before_reading_the_remainder() {
        let bytes = vec![b'x'; MAX_ATTACHMENT_READ_BYTES as usize + 4096];
        for hint in [None, Some(1), Some(MAX_ATTACHMENT_READ_BYTES)] {
            let mut reader = std::io::Cursor::new(&bytes);
            let error = read_attachment_json(&mut reader, hint, "test.png")
                .await
                .unwrap_err();
            assert!(error.to_string().contains("单文件限制为 10 MB"));
            assert_eq!(reader.position(), MAX_ATTACHMENT_READ_BYTES + 1);
        }
    }

    #[tokio::test]
    async fn read_error_after_partial_triple_is_not_a_successful_eof() {
        struct Broken;
        impl AsyncRead for Broken {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
                _: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Err(std::io::Error::other("断开")))
            }
        }

        let reader = b"abcde".as_slice().chain(Broken);
        let error = read_attachment_json(reader, None, "test.png")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("读取文件失败: 断开"));
    }

    #[tokio::test]
    async fn plain_path_takes_basename() {
        let name = local_file_name("/home/user/docs/report.md").await.unwrap();
        assert_eq!(name, "report.md");
    }

    #[tokio::test]
    async fn windows_path_takes_basename() {
        let name = local_file_name("C:\\Users\\me\\Downloads\\server.log")
            .await
            .unwrap();
        assert_eq!(name, "server.log");
    }

    #[tokio::test]
    async fn content_uri_decodes_last_segment() {
        let name = local_file_name(
            "content://com.android.externalstorage.documents/document/primary%3ADownload%2Freadme.txt",
        )
        .await
        .unwrap();
        assert_eq!(name, "readme.txt");
    }

    #[test]
    fn empty_path_rejected() {
        assert!(validate_local_path("").is_err());
    }

    #[test]
    fn path_traversal_rejected() {
        assert!(validate_local_path("/home/user/../etc/passwd").is_err());
        assert!(validate_local_path("C:\\Users\\..\\secret.txt").is_err());
    }

    #[test]
    fn null_byte_rejected() {
        assert!(validate_local_path("/tmp/a\0b.txt").is_err());
    }

    /// `agent_get_local_file_name` 必须把 content:// URI 的真实 DISPLAY_NAME
    /// 透出给前端（这里只能验非 Android 路径：验证 `local_file_name` 暴露成命令
    /// 后能正确走普通路径的 basename 逻辑）。
    #[tokio::test]
    async fn get_local_file_name_passes_through_for_plain_paths() {
        let n = agent_get_local_file_name("/home/u/d/report.md".into())
            .await
            .unwrap();
        assert_eq!(n, "report.md");
        let n = agent_get_local_file_name("C:\\Users\\me\\Downloads\\data.json".into())
            .await
            .unwrap();
        assert_eq!(n, "data.json");
    }

    /// 兜底：content:// URI 在非 Android 目标（CI / 桌面构建）也必须能解析出
    /// 最后一段（percent-decode 后），不能返回 None 让前端炸掉。
    #[tokio::test]
    async fn get_local_file_name_falls_back_for_content_uri_off_android() {
        let n = agent_get_local_file_name(
            "content://com.android.externalstorage.documents/document/primary%3APictures%2Fphoto.jpg".into(),
        )
        .await
        .unwrap();
        // 非 Android 不调 ContentResolver，但 content_uri_fallback_name
        // 能从最后一段 percent-decode 出 "photo.jpg"
        assert_eq!(n, "photo.jpg");
    }
}
