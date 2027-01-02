//! Read a remote file over SFTP, then keep only its normalized, static snapshot.
use std::io::Cursor;

use async_trait::async_trait;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt};

use super::{AgentTool, ToolContext, ToolOutput};
use crate::agent::risk::Disposition;
use crate::error::AppError;
use crate::util::{validate_sftp_remote_path, MAX_PREVIEW_IMAGE_BYTES};

#[path = "view_image_resize.rs"]
mod resize;

// 与 src/lib/imageAttach.ts 的用户附图保持一致。解码内存还要单独限制，
// 小体积的 PNG / GIF 也可能声明极大的画布，尤其不能在手机上直接分配。
const MAX_EDGE: u32 = 2048;
const MAX_SNAPSHOT_BYTES: usize = 5 * 1024 * 1024;
const DECODE_BUDGET: u64 = 128 * 1024 * 1024;
const TOO_LARGE: &str = "图片解码所需内存过大，请先缩小原图";
const INVALID: &str = "图片已损坏或无法解码";
const FORMATS: &str = "仅支持 PNG、JPEG、WebP 和 GIF 图片";

pub struct ViewImageTool;

#[async_trait]
impl AgentTool for ViewImageTool {
    fn name(&self) -> &str {
        "view_image"
    }

    fn task_directory_input(&self) -> Option<super::TaskDirectoryInput> {
        Some(super::TaskDirectoryInput::SftpFile)
    }

    fn description(&self) -> &str {
        "View a PNG, JPEG, WebP or GIF on the remote server via SFTP. A resized snapshot \
         (first frame for animations) is sent to the current model provider and kept with \
         the conversation. Takes an absolute remote path, not a URL."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "path": { "type": "string", "description": "Absolute remote image path" } },
            "required": ["path"],
            "additionalProperties": false
        })
    }

    fn disposition(&self) -> Disposition {
        Disposition::Allow
    }

    fn validate_arguments(&self, params: &Value) -> Result<(), String> {
        validate_sftp_remote_path(params["path"].as_str().unwrap_or_default())
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    async fn execute(&self, params: Value, ctx: &ToolContext) -> Result<ToolOutput, AppError> {
        let path = match validate_sftp_remote_path(params["path"].as_str().unwrap_or_default()) {
            Ok(path) => path,
            Err(e) => return Ok(ToolOutput::fail("查看图片失败", e.to_string())),
        };
        let Some(conversation) = ctx.conversation_id.as_deref() else {
            return Ok(ToolOutput::fail("查看图片失败", "找不到所属对话"));
        };
        let result = tokio::select! {
            biased;
            () = super::task_cancelled(ctx) => Err("查看图片已取消".into()),
            result = read_snapshot(ctx, &path) => result,
        };
        Ok(
            match result.and_then(|snapshot| snapshot.store(conversation, &path)) {
                Ok(output) => output,
                Err(reason) => ToolOutput::fail(format!("查看图片失败 {path}"), reason),
            },
        )
    }
}

async fn read_snapshot(ctx: &ToolContext, path: &str) -> Result<Snapshot, String> {
    let bytes = {
        let sftp = ctx
            .ssh
            .open_sftp(&ctx.session_id)
            .await
            .map_err(|e| format!("无法建立 SFTP 连接：{e}"))?;
        let meta = sftp
            .metadata(path)
            .await
            .map_err(|e| format!("无法获取图片信息：{e}"))?;
        if !meta.is_regular() {
            return Err("只能查看普通图片文件".into());
        }
        check_size(meta.len())?;
        let file = sftp
            .open_with_flags(path, russh_sftp::protocol::OpenFlags::READ)
            .await
            .map_err(|e| format!("无法打开图片：{e}"))?;
        read_image_bytes(file, meta.len()).await?
    };
    // 取消时即便阻塞任务仍在解码，也不会在后台留下图片文件。
    tokio::task::spawn_blocking(move || decode_snapshot(bytes))
        .await
        .map_err(|_| "处理图片失败".to_owned())?
}

async fn read_image_bytes(file: impl AsyncRead + Unpin, reported: u64) -> Result<Vec<u8>, String> {
    // russh-sftp 按缓冲剩余空间发 READ。空 Vec 的 read_to_end 从 32 字节开始，
    // 每次翻倍都多等一趟网络。先留至多一包，避免并发时按虚高的 stat 占满内存。
    const PACKET: usize = 256 * 1024;
    const LIMIT: usize = MAX_PREVIEW_IMAGE_BYTES as usize + 1;
    let hint = (reported.min(MAX_PREVIEW_IMAGE_BYTES) as usize + 1).max(32);
    let mut file = file.take(MAX_PREVIEW_IMAGE_BYTES + 1);
    let mut bytes = Vec::new();
    loop {
        let capacity = bytes.capacity();
        let spare = capacity - bytes.len();
        // stat 只作提示，多留一字节探测 EOF。文件增长时继续读到实际末尾或超限。
        if spare == 0 || (capacity < hint && spare < PACKET) {
            let target = if capacity < hint { hint } else { LIMIT };
            let next = (capacity * 2).max(PACKET).min(target);
            bytes
                .try_reserve_exact(next - bytes.len())
                .map_err(|e| format!("图片读取中断：{e}"))?;
        }
        let n = file
            .read_buf(&mut bytes)
            .await
            .map_err(|e| format!("图片读取中断：{e}"))?;
        if n == 0 {
            return Ok(bytes);
        }
        check_size(bytes.len() as u64)?;
    }
}

fn check_size(size: u64) -> Result<(), String> {
    if size > MAX_PREVIEW_IMAGE_BYTES {
        Err(format!(
            "图片超过 {} MB，请先缩小原图",
            MAX_PREVIEW_IMAGE_BYTES / (1024 * 1024)
        ))
    } else {
        Ok(())
    }
}

struct Snapshot {
    width: u32,
    height: u32,
    bytes: usize,
    format: ImageFormat,
    webp: Vec<u8>,
    snapshot_width: u32,
    snapshot_height: u32,
}

impl Snapshot {
    fn store(self, conversation: &str, path: &str) -> Result<ToolOutput, String> {
        // 调用 id 来自模型，不用它拼本机文件名。
        let rel = crate::image_store::save_image_bytes(
            conversation,
            &crate::image_store::new_message_id(),
            0,
            &self.webp,
        )
        .map_err(|_| "无法保存图片快照，请检查可用存储空间".to_owned())?;
        let mut output = ToolOutput::ok(
            format!("查看图片 {path}"),
            format!(
                "{path} ({:?}, {} × {}, {} bytes). Snapshot: {} × {}{}.",
                self.format,
                self.width,
                self.height,
                self.bytes,
                self.snapshot_width,
                self.snapshot_height,
                if self.format == ImageFormat::Gif {
                    ", first frame"
                } else {
                    ""
                }
            ),
        )
        .with_metadata(json!({
            "path": path, "bytes": self.bytes, "width": self.width, "height": self.height,
            "format": format!("{:?}", self.format),
            "snapshotWidth": self.snapshot_width, "snapshotHeight": self.snapshot_height,
        }));
        output.image_paths = Some(vec![rel]);
        Ok(output)
    }
}

fn decode_error(e: image::ImageError) -> String {
    match e {
        image::ImageError::Limits(_) => TOO_LARGE,
        _ => INVALID,
    }
    .into()
}

fn decode_snapshot(bytes: Vec<u8>) -> Result<Snapshot, String> {
    let format = image::guess_format(&bytes).map_err(|_| FORMATS)?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP
    ) {
        return Err(FORMATS.into());
    }
    // 原文件随解码器一起释放，旋转、缩放和编码不再持有它。
    let source_len = bytes.len();
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_alloc = Some(DECODE_BUDGET);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().map_err(decode_error)?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 {
        return Err(INVALID.into());
    }
    if u64::from(w) * u64::from(h) > DECODE_BUDGET / 4 {
        return Err(TOO_LARGE.into());
    }
    limits
        .reserve(decoder.total_bytes())
        .map_err(decode_error)?;
    decoder.set_limits(limits).map_err(decode_error)?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(decode_error)?;
    img.apply_orientation(orientation);
    let (width, height) = (img.width(), img.height());
    if width.max(height) > MAX_EDGE {
        img = resize::fit(&img, MAX_EDGE);
    }
    // 使用纯 Rust WebP 编码保留透明通道和小字，重新编码也会去掉 EXIF 等元数据。
    // 无损编码无法调质量，超过附件预算时继续等比缩小。
    loop {
        let mut webp = Cursor::new(Vec::new());
        img.write_to(&mut webp, ImageFormat::WebP)
            .map_err(|_| "无法编码图片快照")?;
        if webp.get_ref().len() <= MAX_SNAPSHOT_BYTES {
            return Ok(Snapshot {
                width,
                height,
                bytes: source_len,
                format,
                webp: webp.into_inner(),
                snapshot_width: img.width(),
                snapshot_height: img.height(),
            });
        }
        drop(webp);
        let edge = img.width().max(img.height()) * 3 / 4;
        img = resize::fit(&img, edge);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{codecs::gif::GifEncoder, Frame, Rgba, RgbaImage};

    #[tokio::test]
    async fn view_image_reads_full_packets_and_probes_eof_without_doubling() {
        use std::{
            pin::Pin,
            task::{Context, Poll},
        };
        use tokio::io::ReadBuf;

        struct Remote<'a> {
            data: &'a [u8],
            reads: usize,
        }
        impl AsyncRead for Remote<'_> {
            fn poll_read(
                mut self: Pin<&mut Self>,
                _: &mut Context<'_>,
                buf: &mut ReadBuf<'_>,
            ) -> Poll<std::io::Result<()>> {
                self.reads += 1;
                let n = buf.remaining().min(256 * 1024).min(self.data.len());
                buf.put_slice(&self.data[..n]);
                self.data = &self.data[n..];
                Poll::Ready(Ok(()))
            }
        }
        for len in [64_000, 5 * 1024 * 1024] {
            let data = vec![42; len];
            let mut file = Remote {
                data: &data,
                reads: 0,
            };
            let actual = read_image_bytes(&mut file, len as u64).await.unwrap();
            assert!(actual == data);
            assert_eq!(file.reads, len.div_ceil(256 * 1024) + 1);
            assert_eq!(actual.capacity(), len + 1);
        }
    }

    #[tokio::test]
    async fn view_image_handles_short_reads_and_stale_size_hints() {
        let source: Vec<u8> = (0..=255).cycle().take(512 * 1024 + 5).collect();
        let (first, rest) = source.split_at(7);
        for hint in [0, 7, 512 * 1024, MAX_PREVIEW_IMAGE_BYTES] {
            let actual = read_image_bytes(first.chain(rest), hint).await.unwrap();
            assert!(actual == source);
            assert!(actual.capacity() <= 2 * source.len());
        }
        let empty = read_image_bytes(tokio::io::empty(), MAX_PREVIEW_IMAGE_BYTES)
            .await
            .unwrap();
        assert!(empty.is_empty());
        assert!(empty.capacity() <= 256 * 1024);
    }

    #[test]
    fn view_image_decodes_by_content_and_bounds_output() {
        for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::WebP] {
            let mut data = Cursor::new(Vec::new());
            DynamicImage::new_rgb8(4096, 24)
                .write_to(&mut data, format)
                .unwrap();
            let result = decode_snapshot(data.into_inner()).unwrap();
            assert_eq!(result.format, format);
            assert_eq!((result.width, result.height), (4096, 24));
            assert_eq!((result.snapshot_width, result.snapshot_height), (2048, 12));
            assert_eq!(
                image::guess_format(&result.webp).unwrap(),
                ImageFormat::WebP
            );
            assert!(result.webp.len() <= MAX_SNAPSHOT_BYTES);
        }
    }

    #[test]
    fn view_image_preserves_snapshot_bytes_for_transparent_png_and_rotated_jpeg() {
        use image::{codecs::jpeg::JpegEncoder, imageops::FilterType, ImageEncoder};

        let source = RgbaImage::from_fn(2111, 39, |x, y| {
            Rgba([x as u8, (x ^ y) as u8, y as u8, (x * y) as u8])
        });
        let mut png = Cursor::new(Vec::new());
        source.write_to(&mut png, ImageFormat::Png).unwrap();
        let mut jpeg = Vec::new();
        let mut encoder = JpegEncoder::new(&mut jpeg);
        // TIFF 小端，唯一字段为 Orientation = 6，顺时针转 90 度。
        encoder
            .set_exif_metadata(vec![
                73, 73, 42, 0, 8, 0, 0, 0, 1, 0, 18, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
            ])
            .unwrap();
        encoder
            .encode_image(&DynamicImage::ImageRgba8(source).into_rgb8())
            .unwrap();
        for (bytes, rotate) in [(png.into_inner(), false), (jpeg, true)] {
            let original = image::load_from_memory(&bytes).unwrap();
            let oriented = if rotate {
                original.rotate90()
            } else {
                original
            };
            let mut expected = Cursor::new(Vec::new());
            oriented
                .resize(MAX_EDGE, MAX_EDGE, FilterType::Triangle)
                .write_to(&mut expected, ImageFormat::WebP)
                .unwrap();
            let source_len = bytes.len();
            let snapshot = decode_snapshot(bytes).unwrap();
            assert_eq!(snapshot.bytes, source_len);
            assert_eq!(snapshot.width, oriented.width());
            assert_eq!(snapshot.height, oriented.height());
            assert!(snapshot.webp == expected.into_inner());
        }
    }

    #[test]
    fn view_image_gif_uses_only_first_frame() {
        let mut data = Vec::new();
        let frame = |r| RgbaImage::from_pixel(4, 4, Rgba([r, 0, 0, 255]));
        GifEncoder::new(&mut data)
            .encode_frames([Frame::new(frame(255)), Frame::new(frame(0))])
            .unwrap();
        let result = decode_snapshot(data).unwrap();
        assert_eq!(
            image::load_from_memory(&result.webp).unwrap().into_rgba8(),
            frame(255)
        );
    }

    #[test]
    fn view_image_rejects_broken_oversized_or_disguised_files() {
        for path in ["", "a.png", "https://example.test/1.png", "/foo/../bar.png"] {
            assert!(ViewImageTool
                .validate_arguments(&json!({"path": path}))
                .is_err());
        }
        assert!(check_size(MAX_PREVIEW_IMAGE_BYTES).is_ok());
        assert!(check_size(MAX_PREVIEW_IMAGE_BYTES + 1).is_err());
        assert!(decode_snapshot(b"<svg>not a png</svg>".to_vec()).is_err());
        assert!(decode_snapshot(b"GIF89a".to_vec()).is_err());
        // GIF 头声称有 65535 × 65535 画布。不能为它分配像素内存。
        let data = b"GIF89a\xff\xff\xff\xff\x00\x00\x00\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00";
        assert!(decode_snapshot(data.to_vec()).is_err());
    }
}
