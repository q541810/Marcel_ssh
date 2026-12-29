//! 只对受支持的容器做有界探测，不把原文件或解码帧读进内存。
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};

use image::{ImageFormat, ImageReader};

use super::{invalid_media, PluginError, Result};

// 防止伪造数百万个空块让一次格式检查在手机上发起数百万次随机读。
const MAX_HEADER_PROBES: usize = 4096;
// Android 的无 Range 图片会经过 Rust、Java 和 WebView。三端都限制自动加载的编码大小和单帧
// RGBA 预算；大图保留原件可分享、另存。是否进预览目录在交付时记录，日后调预算不影响已存文件。
pub(super) const MAX_AUTO_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_PREVIEW_PIXELS: u64 = (64 * 1024 * 1024) / 4;

fn read_at<const N: usize>(file: &mut File, offset: u64) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    file.seek(SeekFrom::Start(offset))
        .and_then(|_| file.read_exact(&mut bytes))
        .map_err(|_| invalid_media())?;
    Ok(bytes)
}

// image 的 JPEG 解码器即使只取尺寸也会 read_to_end。直接跳过 EXIF、ICC 等长度已知的段，
// 找到帧头和第一个扫描段即可，不把整份文件读进内存。
fn jpeg_dimensions(file: &mut File, size: u64) -> Result<(u32, u32)> {
    let mut pos = 2;
    let mut dimensions = None;
    for _ in 0..MAX_HEADER_PROBES {
        let [prefix, marker, hi, lo] = read_at(file, pos)?;
        if prefix != 0xff {
            break;
        }
        if marker == 0xff {
            pos += 1;
            continue;
        }
        let len = u64::from(u16::from_be_bytes([hi, lo]));
        if len < 2 || pos + len + 2 >= size {
            break;
        }
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            let [_, h1, h2, w1, w2, components] = read_at(file, pos + 4)?;
            if components == 0 || len != 8 + u64::from(components) * 3 {
                break;
            }
            dimensions = Some((
                u32::from(u16::from_be_bytes([w1, w2])),
                u32::from(u16::from_be_bytes([h1, h2])),
            ));
        } else if marker == 0xda && len >= 8 && pos + len + 4 < size {
            return dimensions.ok_or_else(invalid_media);
        }
        pos += len + 2;
    }
    Err(invalid_media())
}

// 只读解码器的头部信息，不在手机上额外分配整张 RGBA 图。签名、尺寸和结束标记都要有效。
fn image_mime(
    file: &mut File,
    format: ImageFormat,
    size: u64,
    header: &[u8],
) -> Result<(&'static str, bool)> {
    let (mime, end): (_, &[u8]) = match format {
        ImageFormat::Png => ("image/png", b"\0\0\0\0IEND\xaeB\x60\x82"),
        ImageFormat::Jpeg => ("image/jpeg", b"\xff\xd9"),
        ImageFormat::Gif => ("image/gif", b";"),
        ImageFormat::WebP if riff_size(header) == Some(size) => ("image/webp", b""),
        _ => return Err(invalid_media()),
    };
    let mut trailer = [0; 12];
    let pos = size
        .checked_sub(end.len() as u64)
        .ok_or_else(invalid_media)?;
    file.seek(SeekFrom::Start(pos))
        .and_then(|_| file.read_exact(&mut trailer[..end.len()]))
        .and_then(|_| file.rewind())
        .map_err(|_| invalid_media())?;
    if &trailer[..end.len()] != end {
        return Err(invalid_media());
    }
    if size > MAX_AUTO_IMAGE_BYTES {
        return Ok((mime, false));
    }
    let (w, h) = if format == ImageFormat::Jpeg {
        jpeg_dimensions(file, size)?
    } else {
        let mut reader = ImageReader::with_format(BufReader::new(file), format);
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(MAX_AUTO_IMAGE_BYTES);
        reader.limits(limits);
        reader.into_dimensions().map_err(|_| invalid_media())?
    };
    if w == 0 || h == 0 {
        return Err(invalid_media());
    }
    Ok((mime, u64::from(w) * u64::from(h) <= MAX_PREVIEW_PIXELS))
}

fn riff_size(header: &[u8]) -> Option<u64> {
    let size = u32::from_le_bytes(header.strip_prefix(b"RIFF")?.get(..4)?.try_into().ok()?);
    Some(u64::from(size) + 8)
}

fn wav(file: &mut File, size: u64) -> Result<bool> {
    let mut pos = 12;
    let mut fmt = false;
    for _ in 0..MAX_HEADER_PROBES {
        if pos + 8 > size {
            break;
        }
        let head = read_at::<8>(file, pos)?;
        let len = u64::from(u32::from_le_bytes(head[4..].try_into().unwrap()));
        pos += 8;
        if pos + len > size {
            return Ok(false);
        }
        if &head[..4] == b"fmt " && len >= 16 {
            let data = read_at::<16>(file, pos)?;
            fmt = data[..2] != [0; 2] && data[2..4] != [0; 2] && data[4..8] != [0; 4];
        } else if &head[..4] == b"data" && len > 0 && fmt {
            return Ok(true);
        }
        pos += len + len % 2;
    }
    Ok(false)
}

fn mp3(file: &mut File, size: u64, header: &[u8]) -> Result<bool> {
    let mut offset = 0;
    if header.starts_with(b"ID3") {
        if header.len() < 10 || header[6..10].iter().any(|&v| v > 127) {
            return Ok(false);
        }
        offset = 10
            + header[6..10]
                .iter()
                .fold(0u64, |n, &v| (n << 7) | u64::from(v));
    }
    // ID3 标签本身不是音频。检查 MPEG Layer III 帧长度及下一帧同步字，兼容可变码率。
    for _ in 0..2 {
        if offset + 4 > size {
            return Ok(false);
        }
        let [a, b, c, _] = read_at(file, offset)?;
        let version = (b >> 3) & 3;
        let rate = [44100u64, 48000, 32000, 0][usize::from((c >> 2) & 3)];
        if a != 0xff || b & 0xe6 != 0xe2 || version == 1 || rate == 0 || matches!(c >> 4, 0 | 15) {
            return Ok(false);
        }
        let kbps = if version == 3 {
            [
                0u64, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
            ]
        } else {
            [
                0u64, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160,
            ]
        }[usize::from(c >> 4)];
        let scale = if version == 0 { 288_000 } else { 144_000 };
        offset += scale * kbps / rate + u64::from((c >> 1) & 1);
        if offset >= size {
            return Ok(offset == size);
        }
    }
    Ok(true)
}

fn ogg(file: &mut File, size: u64, head: &[u8]) -> Result<bool> {
    let segments = usize::from(head[26]);
    let start = 27 + segments;
    let Some(lacing) = head.get(27..start) else {
        return Ok(false);
    };
    let page_size = start as u64 + lacing.iter().map(|&b| u64::from(b)).sum::<u64>();
    if segments == 0 || page_size + 27 > size || &read_at::<5>(file, page_size)? != b"OggS\0" {
        return Ok(false);
    }
    let packet = &head[start..];
    Ok(
        (packet.starts_with(b"OpusHead") && lacing[0] >= 19 && packet[9] != 0)
            || (packet.starts_with(b"\x01vorbis") && lacing[0] >= 30 && packet[11] != 0),
    )
}

fn mp4(file: &mut File, size: u64) -> Result<bool> {
    let (mut pos, mut movie, mut data) = (0, false, false);
    for _ in 0..MAX_HEADER_PROBES {
        if pos + 8 > size {
            break;
        }
        let head = read_at::<8>(file, pos)?;
        let (len, header) = match u32::from_be_bytes(head[..4].try_into().unwrap()) {
            0 => (size - pos, 8),
            1 => (u64::from_be_bytes(read_at(file, pos + 8)?), 16),
            n => (u64::from(n), 8),
        };
        if len < header || len > size - pos || (pos == 0 && len < header + 8) {
            return Ok(false);
        }
        if &head[4..] == b"moov" && len >= header + 108 {
            let child = read_at::<8>(file, pos + header)?;
            let child_len = u64::from(u32::from_be_bytes(child[..4].try_into().unwrap()));
            movie |= &child[4..] == b"mvhd" && (108..=len - header).contains(&child_len);
        }
        data |= &head[4..] == b"mdat" && len > header;
        pos += len;
    }
    Ok(pos == size && movie && data)
}

// EBML 的长度字段由首个 1 的位置决定字节数。全 1 代表录制中尚未写回的长度。
fn ebml_size(file: &mut File, offset: u64) -> Result<(u64, Option<u64>)> {
    let buf = read_at::<8>(file, offset)?;
    let bytes = buf[0].leading_zeros() + 1;
    if bytes > 8 {
        return Err(invalid_media());
    }
    let mask = (1u64 << (7 * bytes)) - 1;
    let size = (u64::from_be_bytes(buf) >> (64 - 8 * bytes)) & mask;
    Ok((offset + u64::from(bytes), (size != mask).then_some(size)))
}

fn webm(file: &mut File, size: u64, head: &[u8]) -> Result<bool> {
    let (start, Some(len)) = ebml_size(file, 4)? else {
        return Ok(false);
    };
    let segment = start + len;
    if segment > head.len() as u64
        || !head[start as usize..segment as usize]
            .windows(7)
            .any(|s| s == b"\x42\x82\x84webm")
        || read_at::<4>(file, segment)? != *b"\x18\x53\x80\x67"
    {
        return Ok(false);
    }
    let (mut pos, length) = ebml_size(file, segment + 4)?;
    let end = length.map(|len| pos + len).unwrap_or(size);
    if end > size {
        return Ok(false);
    }
    let (mut info, mut tracks) = (false, false);
    for _ in 0..MAX_HEADER_PROBES {
        if pos + 5 > end {
            break;
        }
        let tag = read_at::<4>(file, pos)?;
        let width = tag[0].leading_zeros() + 1;
        if width > 4 {
            break;
        }
        let (start, len) = ebml_size(file, pos + u64::from(width))?;
        pos = len.map(|length| start + length).unwrap_or(end);
        if pos > end || start > pos {
            break;
        }
        match &tag {
            b"\x15\x49\xa9\x66" if pos > start => info = true,
            b"\x16\x54\xae\x6b" if pos > start => tracks = true,
            b"\x1f\x43\xb6\x75" => return Ok(info && tracks && pos > start),
            _ => {}
        }
    }
    Ok(false)
}

pub(super) fn detect(file: &mut File, size: u64) -> Result<Option<(&'static str, bool)>> {
    let mut buffer = [0; 512];
    let head = &mut buffer[..size.min(512) as usize];
    file.rewind()
        .and_then(|_| file.read_exact(head))
        .map_err(|_| PluginError::Storage)?;
    if let Ok(fmt @ (ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif)) =
        image::guess_format(head)
    {
        return image_mime(file, fmt, size, head).map(Some);
    }
    if head.len() < 12 {
        return Ok(None);
    }
    if &head[8..12] == b"WAVE" && riff_size(head) == Some(size) && wav(file, size)? {
        return Ok(Some(("audio/wav", true)));
    }
    if head.starts_with(b"OggS\0\x02") && head.len() > 27 && ogg(file, size, head)? {
        return Ok(Some(("audio/ogg", true)));
    }
    if (head.starts_with(b"ID3") || head[0] == 0xff) && mp3(file, size, head)? {
        return Ok(Some(("audio/mpeg", true)));
    }
    if &head[4..8] == b"ftyp" {
        let mime = match &head[8..12] {
            b"M4A " => "audio/mp4",
            b"isom" | b"iso2" | b"iso4" | b"iso5" | b"iso6" | b"mp41" | b"mp42" | b"avc1"
            | b"M4V " => "video/mp4",
            _ => return Ok(None),
        };
        if mp4(file, size)? {
            return Ok(Some((mime, true)));
        }
    }
    if head.starts_with(b"\x1a\x45\xdf\xa3") && webm(file, size, head)? {
        return Ok(Some(("video/webm", true)));
    }
    Ok(None)
}
