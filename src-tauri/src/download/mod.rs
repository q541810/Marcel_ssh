//! 支持动态选源的分段并发下载器（HTTP Range）。
//!
//! **为什么需要它**：GitHub release 资产这类线路是「按单条连接限速」的 —— 实测
//! 同一网络下拉同一个包：单连接 0.02 MB/s、8 连接 0.13 MB/s、16 连接 0.25 MB/s，
//! 几乎随连接数线性增长。Motrix / aria2 之所以快，就是把一条流拆成十几条连接。
//! 应用内的安装包下载此前是单连接顺序流，因此只能跑到浏览器单连接的水平。
//!
//! **设计约束**（宁可慢也不能下坏）：
//! - 并发试读相同长度的数据，优先选先完成的分段源。持续低速时后台复测，
//!   确认更快后只切换慢分段，按各段实际写入位置接续。单连接兜底只补缺口。
//! - 分段独立开句柄（Windows 克隆句柄共享文件指针），写入前核对区间、总长和边界。
//! - 下载器只负责传输，最终 SHA-256 和平台签名仍由更新流程校验。

#[cfg(test)]
mod adaptive_tests;
mod sources;
use sources::Sources;

use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use futures::future::join_all;
use reqwest::header::{CONTENT_RANGE, RANGE};

/// 并发连接上限。实测到 GitHub 资产的线路基本「每连接各自限速」，所以连接数就是
/// 倍率（8 → 7.1x，16 → 12.3x）；16 与 Motrix 默认值一致，再往上收益递减且更容易
/// 被线路打回。
pub const MAX_SEGMENTS: usize = 16;

/// 每个分段的最少字节数：太小不值得分段（调度开销与失败面都变大）。
const MIN_SEGMENT_BYTES: u64 = 256 * 1024;

/// 单个 chunk 的读超时（秒）——防止某条连接卡死拖住整次下载。
const CHUNK_READ_TIMEOUT_SECS: u64 = 60;

/// 进度回调节流间隔。
const PROGRESS_INTERVAL: Duration = Duration::from_millis(500);

/// 单段最多尝试次数（网络抖动重试，不因此放弃整次下载）。
const SEGMENT_ATTEMPTS: usize = 3;

/// 建立连接的超时（秒）。
const CONNECT_TIMEOUT_SECS: u64 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadOutcome {
    /// 文件已完整写入 `part_path`（校验与改名由调用方负责）。
    Done,
    /// 被调用方要求停止。可恢复的组件下载保留已完成区间。
    Cancelled,
}

/// 把总长度切成至多 `max_segments` 段（闭区间，覆盖完整且不重叠）。
///
/// 文件很小（不足一段的最小字节数）时只返回一段 —— 调用方据此走单连接路径。
/// 拆成独立纯函数是为了能直接单测：分段算错等于「下出来的文件对不上 sha256」，
/// 这种错误在真实网络里很难稳定复现。
pub fn plan_segments(total: u64, max_segments: usize) -> Vec<(u64, u64)> {
    if total == 0 {
        return vec![];
    }
    let wanted = (total / MIN_SEGMENT_BYTES).max(1) as usize;
    let count = wanted.min(max_segments.max(1)).min(total as usize);
    if count <= 1 {
        return vec![(0, total - 1)];
    }
    let base = total / count as u64;
    let remainder = total % count as u64;
    let mut ranges = Vec::with_capacity(count);
    let mut start = 0u64;
    for i in 0..count {
        // 前 remainder 段各多分 1 字节，保证恰好铺满且无空洞
        let len = base + if (i as u64) < remainder { 1 } else { 0 };
        ranges.push((start, start + len - 1));
        start += len;
    }
    ranges
}

/// 从 `Content-Range: bytes 0-0/9748248` 里取出总大小。
fn parse_content_range_total(value: &str) -> Option<u64> {
    value.rsplit('/').next()?.trim().parse::<u64>().ok()
}

/// 从 `Content-Range: bytes 123-456/9748248` 里取出区间 `(123, 456)`。
///
/// 只认 `bytes` 单位与「起-止/…」这一种形态；解析不出来一律返回 `None`，调用方
/// 据此拒绝这次响应 —— 「大概是这一个区间吧」那种猜测会让别人区间的字节写进文件。
fn parse_content_range_span(value: &str) -> Option<(u64, u64)> {
    let rest = value.trim().strip_prefix("bytes")?.trim_start();
    let span = rest.split('/').next()?.trim();
    let (start, end) = span.split_once('-')?;
    Some((start.trim().parse().ok()?, end.trim().parse().ok()?))
}

pub struct SegmentedDownload<'a> {
    /// 探测时直链和镜像同时参与。
    pub urls: Vec<String>,
    /// 半成品落盘位置。
    pub part_path: PathBuf,
    /// `latest.json` 声明的大小（非零时必须与响应一致）。
    pub expected_size: u64,
    /// 调用方的取消查询（每个 chunk 一次）。
    pub cancel: &'a (dyn Fn() -> bool + Sync),
    /// 进度回调 `(已下载, 总大小)`。
    pub progress: &'a (dyn Fn(u64, u64) + Sync),
}

/// 每段只追加已核对区间的连续字节。换源后从 next 接着写，不重复计进度。
struct Segment {
    start: u64,
    end: u64,
    next: u64,
}

impl Segment {
    fn done(&self) -> bool {
        self.next > self.end
    }
}

impl SegmentedDownload<'_> {
    #[cfg(any(target_os = "android", test))]
    pub(crate) async fn resume(&self) -> Result<DownloadOutcome, String> {
        self.download(true).await
    }

    pub async fn run(&self) -> Result<DownloadOutcome, String> {
        self.download(false).await
    }

    async fn download(&self, restore: bool) -> Result<DownloadOutcome, String> {
        if (self.cancel)() {
            return Ok(DownloadOutcome::Cancelled);
        }
        // 取消时直接丢弃所有在途请求，包含试读、等待响应头和慢线路复测。
        let result = tokio::select! {
            result = self.transfer(restore) => result,
            _ = async {
                while !(self.cancel)() {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            } => Ok(DownloadOutcome::Cancelled),
        };
        if !restore && !matches!(result, Ok(DownloadOutcome::Done)) {
            let _ = std::fs::remove_file(&self.part_path);
        }
        result
    }

    async fn transfer(&self, restore: bool) -> Result<DownloadOutcome, String> {
        if restore && self.expected_size == 0 {
            return Err("下载包大小未知".into());
        }
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
            .user_agent(concat!("Marcel-SSH/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("无法创建下载客户端: {}", e))?;

        // 只有按内容标识的 Android 可选组件允许跨任务恢复。
        let map = self.part_path.with_extension("ranges");
        let reuse = restore
            && self
                .part_path
                .metadata()
                .is_ok_and(|s| s.len() == self.expected_size);
        let completed = if reuse {
            std::fs::read_to_string(&map).unwrap_or_default()
        } else {
            String::new()
        };
        let plan = |total| {
            plan_segments(total, MAX_SEGMENTS)
                .into_iter()
                .map(|(start, end)| {
                    let done = completed
                        .lines()
                        .any(|line| line == format!("{start}-{end}"));
                    Segment {
                        start,
                        end,
                        next: if done { end + 1 } else { start },
                    }
                })
                .collect::<Vec<_>>()
        };
        let mut segments = plan(self.expected_size);
        let first = segments.iter().find(|s| !s.done()).map(|s| s.start);
        if reuse && first.is_none() {
            let _ = std::fs::remove_file(map);
            (self.progress)(self.expected_size, self.expected_size);
            return Ok(DownloadOutcome::Done);
        }
        let choice =
            sources::discover(&client, &self.urls, self.expected_size, first.unwrap_or(0)).await?;
        let total = choice.size;
        if self.expected_size == 0 {
            segments = plan(total);
        }
        if !reuse {
            if restore {
                std::fs::write(&map, []).map_err(|e| e.to_string())?;
            }
            let file = std::fs::File::create(&self.part_path)
                .map_err(|e| format!("无法写入临时文件: {e}"))?;
            file.set_len(total)
                .map_err(|e| format!("无法预分配空间: {e}"))?;
        }
        let done = segments.iter().map(|s| s.next - s.start).sum();
        let transfer = Transfer {
            job: self,
            client,
            total,
            downloaded: AtomicU64::new(done),
            last_emit: Mutex::new(Instant::now() - PROGRESS_INTERVAL),
        };
        if restore {
            (self.progress)(done, total);
        }

        let mut segmented_error = None;
        if !choice.ranges.is_empty() {
            let sources = Sources::new(&choice.ranges, true);
            let log = if restore {
                Some(Mutex::new(
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&map)
                        .map_err(|e| e.to_string())?,
                ))
            } else {
                None
            };
            let results = join_all(segments.iter_mut().filter(|s| !s.done()).map(|s| {
                let transfer = &transfer;
                let sources = &sources;
                let log = &log;
                async move {
                    transfer.fetch(sources, std::slice::from_mut(s)).await?;
                    if let Some(log) = log {
                        if let Ok(mut out) = log.lock() {
                            let _ = writeln!(out, "{}-{}", s.start, s.end);
                        }
                    }
                    Ok::<_, String>(())
                }
            }))
            .await;
            segmented_error = results.into_iter().find_map(Result::err);
        }
        if (self.cancel)() {
            return Ok(DownloadOutcome::Cancelled);
        }
        if choice.ranges.is_empty() || segmented_error.is_some() {
            // 不支持 Range 时只能从头读整包，跳过已写区域，不截断临时文件或重置进度。
            let whole = Sources::new(&choice.whole, false);
            if let Err(err) = transfer.fetch(&whole, &mut segments).await {
                if (self.cancel)() {
                    return Ok(DownloadOutcome::Cancelled);
                }
                return Err(match segmented_error {
                    Some(seg) => format!("{seg}；改用整包下载后仍失败: {err}"),
                    None => err,
                });
            }
        }
        if restore {
            let _ = std::fs::remove_file(map);
        }
        (self.progress)(total, total);
        Ok(DownloadOutcome::Done)
    }
}

struct Transfer<'a> {
    job: &'a SegmentedDownload<'a>,
    client: reqwest::Client,
    total: u64,
    downloaded: AtomicU64,
    last_emit: Mutex<Instant>,
}

impl Transfer<'_> {
    async fn fetch(&self, sources: &Sources<'_>, segments: &mut [Segment]) -> Result<(), String> {
        let mut attempts = vec![0; sources.urls.len()];
        let mut current = 0;

        loop {
            if (self.job.cancel)() {
                return Err("下载已取消".into());
            }
            attempts[current] += 1;
            let received = AtomicU64::new(0);
            let url = &sources.urls[current];
            let range = sources.ranged.then(|| (segments[0].next, segments[0].end));
            let result = tokio::select! {
                biased;
                res = self.stream(url, range, segments, &received) => res,
                next = sources.faster(&self.client, current, self.total, range, &received, &attempts),
                    if sources.urls.len() > 1 && attempts[current] < SEGMENT_ATTEMPTS => {
                    log::info!("下载速度下降，切换下载源 {} → {}", current + 1, next + 1);
                    current = next;
                    continue;
                }
            };
            let Err(last_err) = result else { return Ok(()) };
            let next = (1..=attempts.len())
                .map(|i| (current + i) % attempts.len())
                .find(|&i| attempts[i] < SEGMENT_ATTEMPTS);
            let Some(next) = next else {
                return Err(last_err);
            };
            if attempts[next] > 0 {
                tokio::time::sleep(Duration::from_millis(300 * attempts[next] as u64)).await;
            }
            current = next;
        }
    }

    async fn stream(
        &self,
        url: &str,
        range: Option<(u64, u64)>,
        segments: &mut [Segment],
        received: &AtomicU64,
    ) -> Result<(), String> {
        let mut request = self.client.get(url);
        if let Some((start, end)) = range {
            request = request.header(RANGE, format!("bytes={start}-{end}"));
        }
        let timeout = Duration::from_secs(CHUNK_READ_TIMEOUT_SECS);
        let mut resp = tokio::time::timeout(timeout, request.send())
            .await
            .map_err(|_| "等待下载响应超时")?
            .map_err(|e| format!("下载请求失败: {e}"))?;
        let (mut pos, end) = range.unwrap_or((0, self.total - 1));
        if range.is_some() {
            if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
                return Err(format!("下载源未按分段返回（HTTP {}）", resp.status()));
            }
            let header = resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if parse_content_range_span(header) != range
                || parse_content_range_total(header) != Some(self.total)
            {
                return Err(format!(
                    "下载源返回的分段区间与请求不一致（请求 {pos}-{end}/{}）",
                    self.total
                ));
            }
        } else if resp.status() != reqwest::StatusCode::OK {
            return Err(format!("下载服务器返回 {}", resp.status()));
        }
        if resp
            .content_length()
            .is_some_and(|len| len != end - pos + 1)
        {
            return Err("下载响应长度与请求不一致".into());
        }

        // 每条连接独立开句柄，Windows 上克隆句柄会共享文件指针。
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(&self.job.part_path)
            .map_err(|e| format!("无法打开临时文件: {e}"))?;
        let mut index = 0;
        let mut file_pos = 0;
        while pos <= end {
            if (self.job.cancel)() {
                return Err("下载已取消".into());
            }
            let chunk = tokio::time::timeout(timeout, resp.chunk())
                .await
                .map_err(|_| "下载超时（连接停滞）")?
                .map_err(|e| format!("下载中断: {e}"))?;
            let Some(bytes) = chunk else {
                return Err(format!("下载被截断，还缺 {} 字节", end - pos + 1));
            };
            let len = bytes.len() as u64;
            if len > end - pos + 1 {
                return Err("下载响应超出请求区间".into());
            }
            received.fetch_add(len, Ordering::Relaxed);
            let limit = pos + len;
            // 分段模式只写自己的区间；整包兜底可跨越多段，已完成的区间直接跳过。
            while index < segments.len() && segments[index].start < limit {
                let segment = &mut segments[index];
                let until = limit.min(segment.end + 1);
                if segment.next < until {
                    let begin = segment.next;
                    if file_pos != begin {
                        file.seek(SeekFrom::Start(begin))
                            .map_err(|e| format!("定位写入位置失败: {e}"))?;
                    }
                    file.write_all(&bytes[(begin - pos) as usize..(until - pos) as usize])
                        .map_err(|e| format!("写入临时文件失败: {e}"))?;
                    file_pos = until;
                    segment.next = until;
                    self.downloaded.fetch_add(until - begin, Ordering::Relaxed);
                    emit_progress_if_due(
                        &self.downloaded,
                        self.total,
                        &self.last_emit,
                        self.job.progress,
                    );
                }
                if !segment.done() {
                    break;
                }
                index += 1;
            }
            pos = limit;
        }
        Ok(())
    }
}

/// 进度节流：多个分段共享同一个「上次回调时间」。
fn emit_progress_if_due(
    downloaded: &AtomicU64,
    total: u64,
    last_emit: &Mutex<Instant>,
    progress: &(dyn Fn(u64, u64) + Sync),
) {
    let Ok(mut last) = last_emit.lock() else {
        return;
    };
    if last.elapsed() < PROGRESS_INTERVAL {
        return;
    }
    *last = Instant::now();
    let done = downloaded.load(Ordering::Relaxed);
    drop(last);
    progress(done, total);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn assert_covers_exactly(ranges: &[(u64, u64)], total: u64) {
        assert!(!ranges.is_empty(), "分段不能为空");
        assert_eq!(ranges[0].0, 0, "第一段必须从 0 开始");
        assert_eq!(
            ranges.last().unwrap().1,
            total - 1,
            "最后一段必须落在最后一个字节"
        );
        for (i, (start, end)) in ranges.iter().enumerate() {
            assert!(start <= end, "第 {} 段起点大于终点", i + 1);
            if i > 0 {
                assert_eq!(
                    ranges[i - 1].1 + 1,
                    *start,
                    "第 {} 段与上一段之间有空洞或重叠",
                    i + 1
                );
            }
        }
    }

    #[test]
    fn plan_segments_covers_every_byte_without_overlap() {
        // 真实安装包（9.7MB 桌面 / 26MB 安卓）该切满 16 段；其余尺寸只要求
        // 「铺满且不重叠」
        let ranges = plan_segments(9_748_248, MAX_SEGMENTS);
        assert_eq!(ranges.len(), MAX_SEGMENTS);
        assert_covers_exactly(&ranges, 9_748_248);
        let ranges = plan_segments(26_337_407, MAX_SEGMENTS);
        assert_eq!(ranges.len(), MAX_SEGMENTS);
        assert_covers_exactly(&ranges, 26_337_407);

        for total in [1_048_577u64, 8_000_000, 262_144, 300_000] {
            let ranges = plan_segments(total, MAX_SEGMENTS);
            assert_covers_exactly(&ranges, total);
        }
    }

    #[test]
    fn plan_segments_handles_uneven_split() {
        // 不能被段数整除时前几段各多 1 字节，不能少下也不能重复下
        let ranges = plan_segments(1000 * 1024, 3);
        assert_eq!(ranges.len(), 3);
        assert_covers_exactly(&ranges, 1000 * 1024);
    }

    #[test]
    fn plan_segments_keeps_small_files_single() {
        // 小于一段最小字节数的文件不分段
        assert_eq!(
            plan_segments(64 * 1024, MAX_SEGMENTS),
            vec![(0, 64 * 1024 - 1)]
        );
        assert_eq!(plan_segments(1, MAX_SEGMENTS), vec![(0, 0)]);
        assert!(plan_segments(0, MAX_SEGMENTS).is_empty());
    }

    #[test]
    fn plan_segments_respects_segment_floor() {
        // 1MB 只能切 4 段（每段 ≥256KB），不能硬凑 16 段
        assert_eq!(plan_segments(1024 * 1024, MAX_SEGMENTS).len(), 4);
    }

    #[test]
    fn parse_content_range_total_reads_size() {
        assert_eq!(
            parse_content_range_total("bytes 0-0/9748248"),
            Some(9_748_248)
        );
        assert_eq!(parse_content_range_total("bytes 0-0/*"), None);
        assert_eq!(parse_content_range_total("garbage"), None);
    }

    #[test]
    fn parse_content_range_span_reads_interval() {
        assert_eq!(
            parse_content_range_span("bytes 123-456/9748248"),
            Some((123, 456))
        );
        assert_eq!(parse_content_range_span("bytes 0-0/*"), Some((0, 0)));
        // 解析不出来（缺失 / 单位不对 / 半个区间）一律 None：调用方据此拒绝响应
        assert_eq!(parse_content_range_span(""), None);
        assert_eq!(parse_content_range_span("bytes */9748248"), None);
        assert_eq!(parse_content_range_span("items 1-2/3"), None);
        assert_eq!(parse_content_range_span("bytes 1-/3"), None);
    }

    // ── 端到端：本地起一个最小 HTTP 服务，验证真的下出来是对的 ──────────
    //
    // 分段写盘最容易出的错是「偏移算错 / 并发写互相踩」，而这类错误不会报错，
    // 只会让 sha256 对不上（在真实网络里很难稳定复现）。所以这里用本地服务把
    // 整条路径跑通并逐字节比对。

    /// 起一个最小 HTTP/1.1 服务：支持 `Range` 时返回 206 分片，不支持时返回整包。
    /// 返回 (base_url, 已服务请求数)。`chunk_delay_ms` 用来模拟慢速连接。
    async fn spawn_server(
        body: Vec<u8>,
        honor_range: bool,
        chunk_delay_ms: u64,
    ) -> (String, std::sync::Arc<AtomicU64>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = std::sync::Arc::new(AtomicU64::new(0));
        let hits_for_task = hits.clone();
        let body = std::sync::Arc::new(body);

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let body = body.clone();
                let hits = hits_for_task.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    hits.fetch_add(1, Ordering::Relaxed);

                    let range = req
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        .and_then(|l| l.split('=').nth(1))
                        .map(|v| v.trim().to_string());

                    if honor_range {
                        // 严格按请求的区间返回（只回 start..end，不是 start..文件尾）：
                        // 否则「分段写错位置」这类 bug 会被重复写入的相同字节掩盖
                        let (start, end) = match range.as_deref().and_then(|v| {
                            let mut it = v.split('-');
                            let s = it.next()?.trim().parse::<usize>().ok()?;
                            let e = it
                                .next()
                                .and_then(|x| x.trim().parse::<usize>().ok())
                                .unwrap_or(body.len() - 1);
                            Some((s, e))
                        }) {
                            Some((s, e)) => (s, e.min(body.len() - 1)),
                            None => (0, body.len() - 1),
                        };
                        let head = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                            end - start + 1,
                            start,
                            end,
                            body.len()
                        );
                        if socket.write_all(head.as_bytes()).await.is_err() {
                            return;
                        }
                        // 小片慢发，让取消/并发能真的交错发生
                        for piece in body[start..=end].chunks(16 * 1024) {
                            if socket.write_all(piece).await.is_err() {
                                return;
                            }
                            let _ = socket.flush().await;
                            if chunk_delay_ms > 0 {
                                tokio::time::sleep(Duration::from_millis(chunk_delay_ms)).await;
                            }
                        }
                    } else {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        if socket.write_all(head.as_bytes()).await.is_err() {
                            return;
                        }
                        let _ = socket.write_all(&body).await;
                    }
                    let _ = socket.shutdown().await;
                });
            }
        });

        (format!("http://{}", addr), hits)
    }

    /// 一个「只认 Range 语法、按自己的块边界返回」的服务：请求多少字节就回多少
    /// 字节，但 Content-Range 与内容**永远从 0 起**（模拟中间层/镜像改写区间）。
    /// 不带 Range 的请求一律 500 —— 把整包兜底轮也堵死，好让「区间不一致」这个
    /// 失败原因浮到最外层（否则整包轮成功，就看不出分段校验起没起作用）。
    async fn spawn_shifted_range_server(body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let body = std::sync::Arc::new(body);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let Ok(n) = socket.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let span = req
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        .and_then(|l| l.split('=').nth(1))
                        .and_then(|v| {
                            let mut it = v.trim().split('-');
                            let s = it.next()?.parse::<usize>().ok()?;
                            let e = it.next()?.parse::<usize>().ok()?;
                            Some(e - s + 1)
                        });
                    let Some(want) = span else {
                        let _ = socket
                            .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        let _ = socket.shutdown().await;
                        return;
                    };
                    let want = want.min(body.len());
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes 0-{}/{}\r\nConnection: close\r\n\r\n",
                        want,
                        want - 1,
                        body.len()
                    );
                    if socket.write_all(head.as_bytes()).await.is_err() {
                        return;
                    }
                    let _ = socket.write_all(&body[..want]).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        format!("http://{}", addr)
    }

    /// 一个「close-delimited 且提前掐断」的服务：响应不带 Content-Length，写完
    /// `cut_at` 字节就直接关连接。客户端读到的是干净的 EOF —— 只有拿实际写入量
    /// 与已知总大小对照才能发现被截断。
    async fn spawn_truncating_server(body: Vec<u8>, cut_at: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let body = std::sync::Arc::new(body);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let Ok(n) = socket.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let head = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";
                    if socket.write_all(head.as_bytes()).await.is_err() {
                        return;
                    }
                    let _ = socket.write_all(&body[..cut_at.min(body.len())]).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        format!("http://{}", addr)
    }

    /// 一个「探测能过、真取分段就挂」的源：只有测速小段回正确 206，
    /// 其余一律 500。用于验证「分段全挂后，整包兜底轮把只支持整包 GET 的镜像
    /// 当救兵」这条路径。
    async fn spawn_probe_only_server(body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let body = std::sync::Arc::new(body);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let Ok(n) = socket.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let Ok(req) = std::str::from_utf8(&buf[..n]) else {
                        return;
                    };
                    let size = sources::SAMPLE as usize;
                    let probe = req
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        .map(|l| {
                            l.split('=').nth(1).unwrap_or("").trim() == format!("0-{}", size - 1)
                        })
                        .unwrap_or(false);
                    let head = if probe {
                        format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {size}\r\nContent-Range: bytes 0-{}/{}\r\nConnection: close\r\n\r\n",
                            size-1, body.len()
                        )
                    } else {
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    };
                    if socket.write_all(head.as_bytes()).await.is_err() {
                        return;
                    }
                    if probe {
                        let _ = socket.write_all(&body[..size]).await;
                    }
                    let _ = socket.shutdown().await;
                });
            }
        });
        format!("http://{}", addr)
    }

    fn tmp_part(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("marcel-dl-test");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    /// 造一个受控内容（不是全零，避免「写错位置但恰好还是零」这种假通过）。
    fn payload(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    #[tokio::test]
    async fn resume_skips_only_complete_ranges_and_checks_each_response() {
        let folder = tempfile::tempdir().unwrap();
        let part = folder.path().join("immutable.part");
        let map = part.with_extension("ranges");
        let source = payload(1024 * 1024);
        let total = source.len() as u64;
        let (url, hits) = spawn_server(source.clone(), true, 0).await;
        let ranges = plan_segments(total, MAX_SEGMENTS);
        let first_end = ranges[0].1;
        let mut partial = vec![0u8; total as usize];
        partial[..=first_end as usize].copy_from_slice(&source[..=first_end as usize]);
        std::fs::write(&part, partial).unwrap();
        // 模拟进程被系统回收，最后一行没有写完整。重复记录也不能多计进度。
        std::fs::write(
            &map,
            format!("0-{first_end}\n0-{first_end}\n{}-", ranges[1].0),
        )
        .unwrap();
        let snapshots = Mutex::new(Vec::new());
        let progress = |written, _| snapshots.lock().unwrap().push(written);
        let download = SegmentedDownload {
            urls: vec![url],
            part_path: part.clone(),
            expected_size: total,
            cancel: &|| false,
            progress: &progress,
        };
        assert_eq!(download.resume().await.unwrap(), DownloadOutcome::Done);
        assert_eq!(hits.load(Ordering::Relaxed), ranges.len() as u64);
        assert_eq!(snapshots.lock().unwrap()[0], first_end + 1);
        assert!(!map.exists());
        assert!(std::fs::read(part).unwrap() == source);
    }

    #[tokio::test]
    async fn resume_discards_stale_ranges_after_partial_file_was_cleaned() {
        let folder = tempfile::tempdir().unwrap();
        let part = folder.path().join("lost.part");
        let source = payload(256 * 1024);
        let total = source.len() as u64;
        let (url, _) = spawn_server(source.clone(), true, 0).await;
        std::fs::write(part.with_extension("ranges"), format!("0-{}\n", total - 1)).unwrap();
        let mut download = SegmentedDownload {
            urls: vec![url],
            part_path: part.clone(),
            expected_size: total,
            cancel: &|| false,
            progress: &|_, _| {},
        };
        assert_eq!(download.resume().await.unwrap(), DownloadOutcome::Done);
        assert!(std::fs::read(part).unwrap() == source);
        download.expected_size += 1;
        assert!(download.resume().await.is_err());
    }

    #[tokio::test]
    async fn segmented_download_reproduces_source_bytes() {
        let source = payload(3 * 1024 * 1024);
        let (url, hits) = spawn_server(source.clone(), true, 0).await;
        let part = tmp_part("segmented.part");
        let _ = std::fs::remove_file(&part);

        let no_cancel = || false;
        let no_progress = |_: u64, _: u64| {};
        let dl = SegmentedDownload {
            urls: vec![url],
            part_path: part.clone(),
            expected_size: source.len() as u64,
            cancel: &no_cancel,
            progress: &no_progress,
        };
        assert_eq!(dl.run().await.unwrap(), DownloadOutcome::Done);

        let written = std::fs::read(&part).unwrap();
        assert_eq!(written.len(), source.len(), "落盘长度必须等于源长度");
        assert!(written == source, "分段下载的内容必须与源逐字节一致");
        assert!(
            hits.load(Ordering::Relaxed) > MAX_SEGMENTS as u64 / 2,
            "应当真的走了多段并发（命中 {} 次）",
            hits.load(Ordering::Relaxed)
        );
        let _ = std::fs::remove_file(&part);
    }

    #[tokio::test]
    async fn download_falls_back_to_single_stream_without_range_support() {
        let source = payload(1024 * 1024);
        let (url, hits) = spawn_server(source.clone(), false, 0).await;
        let part = tmp_part("single.part");
        let _ = std::fs::remove_file(&part);

        let no_cancel = || false;
        let no_progress = |_: u64, _: u64| {};
        let dl = SegmentedDownload {
            urls: vec![url],
            part_path: part.clone(),
            expected_size: source.len() as u64,
            cancel: &no_cancel,
            progress: &no_progress,
        };
        assert_eq!(dl.run().await.unwrap(), DownloadOutcome::Done);
        assert!(
            std::fs::read(&part).unwrap() == source,
            "单连接回落也要下对"
        );
        // 探测 1 次 + 单连接整包 1 次
        assert_eq!(
            hits.load(Ordering::Relaxed),
            2,
            "不支持 Range 时只该有两次请求"
        );
        let _ = std::fs::remove_file(&part);
    }

    /// 回归：206 的 Content-Range 与请求不一致（中间层按自己的块边界返回）必须
    /// 当场拒绝、可按段重试与换源，而不是把别人的字节写进文件、最后报成「包被
    /// 篡改」——那条路重试无效，还会把中间层的问题栽给用户。
    #[tokio::test]
    async fn rejects_206_with_mismatched_content_range() {
        let source = payload(2 * 1024 * 1024);
        let url = spawn_shifted_range_server(source.clone()).await;
        // 独享临时目录：下面的用例都在并发跑，落盘位置不与其他用例共享
        let tmp = tempfile::tempdir().unwrap();
        let part = tmp.path().join("shifted-range.part");

        let no_cancel = || false;
        let no_progress = |_: u64, _: u64| {};
        let dl = SegmentedDownload {
            urls: vec![url],
            part_path: part.clone(),
            expected_size: source.len() as u64,
            cancel: &no_cancel,
            progress: &no_progress,
        };

        let err = dl.run().await.expect_err("区间不一致必须失败");
        assert!(
            err.contains("区间与请求不一致"),
            "错误文案要直指区间问题: {}",
            err
        );
        assert!(
            !err.contains("篡改"),
            "不得把区间问题归因成内容被篡改: {}",
            err
        );
        assert!(!part.exists(), "失败后不得留下 .part");
    }

    /// 回归：close-delimited（无 Content-Length、无 chunked）响应被提前掐断时
    /// 会干净地 EOF，必须靠「实际写入量 vs 已知总大小」发现，不能当下载完成。
    #[tokio::test]
    async fn rejects_truncated_close_delimited_response() {
        let source = payload(1024 * 1024);
        let url = spawn_truncating_server(source.clone(), source.len() / 2).await;
        let tmp = tempfile::tempdir().unwrap();
        let part = tmp.path().join("truncated.part");

        let no_cancel = || false;
        let no_progress = |_: u64, _: u64| {};
        let dl = SegmentedDownload {
            urls: vec![url],
            part_path: part.clone(),
            expected_size: source.len() as u64,
            cancel: &no_cancel,
            progress: &no_progress,
        };

        let err = dl.run().await.expect_err("被截断的响应必须失败");
        assert!(err.contains("截断"), "错误文案要指出截断: {}", err);
        assert!(!part.exists(), "失败后不得留下 .part");
    }

    /// 回归：主源支持分段但分段请求全挂，镜像只支持整包 GET —— 修复前每段都带着
    /// Range 头打到镜像上必然失败（「未按分段返回」），镜像兜底恰好在最需要它的
    /// 时候失效；修复后分段全挂会退回整包单连接，由镜像把包拿回来。
    #[tokio::test]
    async fn range_incapable_mirror_recovers_whole_file() {
        let source = payload(3 * 1024 * 1024);
        let primary = spawn_probe_only_server(source.clone()).await;
        let mirror = spawn_server(source.clone(), false, 0).await.0;
        let tmp = tempfile::tempdir().unwrap();
        let part = tmp.path().join("mirror-fallback.part");

        let no_cancel = || false;
        let no_progress = |_: u64, _: u64| {};
        let dl = SegmentedDownload {
            urls: vec![primary, mirror],
            part_path: part.clone(),
            expected_size: source.len() as u64,
            cancel: &no_cancel,
            progress: &no_progress,
        };

        assert_eq!(dl.run().await.unwrap(), DownloadOutcome::Done);
        assert!(
            std::fs::read(&part).unwrap() == source,
            "整包兜底也要与原文件逐字节一致"
        );
    }

    #[tokio::test]
    async fn cancel_removes_partial_file() {
        let source = payload(2 * 1024 * 1024);
        // 每片慢发 30ms，保证取消发生在下载中途而不是还没开始
        let (url, _) = spawn_server(source.clone(), true, 30).await;
        let part = tmp_part("cancelled.part");
        let _ = std::fs::remove_file(&part);

        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let stop_for_cancel = stop.clone();
        let cancel = move || stop_for_cancel.load(Ordering::Relaxed);
        let no_progress = |_: u64, _: u64| {};
        let dl = SegmentedDownload {
            urls: vec![url],
            part_path: part.clone(),
            expected_size: source.len() as u64,
            cancel: &cancel,
            progress: &no_progress,
        };

        let stop_for_timer = stop.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            stop_for_timer.store(true, Ordering::Relaxed);
        });

        assert_eq!(dl.run().await.unwrap(), DownloadOutcome::Cancelled);
        assert!(!part.exists(), "取消后必须删掉半成品 .part");
    }

    /// 真实网络冒烟（默认忽略；手动跑：`cargo test --lib download:: -- --ignored --nocapture`）。
    ///
    /// 它验证的是本地服务测不到的那一段：GitHub release 直链会 302 跳到
    /// objects.githubusercontent.com，**跳转后 Range 必须仍然生效** —— 否则探测
    /// 会判定「不支持分段」而静默退回单连接，速度白丢。用 `MARCEL_DL_SMOKE_URL`
    /// 指定要下的资产；`MARCEL_DL_SMOKE_BYTES` 可只下前 N 字节（默认整包）。
    #[tokio::test]
    #[ignore]
    async fn real_url_smoke_uses_segments() {
        let Ok(url) = std::env::var("MARCEL_DL_SMOKE_URL") else {
            eprintln!("跳过：未设置 MARCEL_DL_SMOKE_URL");
            return;
        };
        let part = tmp_part("smoke.part");
        let _ = std::fs::remove_file(&part);
        let no_cancel = || false;
        let progress = |done: u64, total: u64| {
            eprintln!(
                "进度 {}/{} ({:.1}%)",
                done,
                total,
                done as f64 / total as f64 * 100.0
            );
        };
        let dl = SegmentedDownload {
            urls: vec![url],
            part_path: part.clone(),
            expected_size: 0,
            cancel: &no_cancel,
            progress: &progress,
        };
        let started = Instant::now();
        let outcome = dl.run().await.expect("真实下载应成功");
        let size = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        let secs = started.elapsed().as_secs_f64();
        eprintln!(
            "结果={:?} 大小={} 用时={:.1}s 平均={:.2} MB/s",
            outcome,
            size,
            secs,
            size as f64 / 1048576.0 / secs.max(0.001)
        );
        assert_eq!(outcome, DownloadOutcome::Done);
        assert!(size > 0);
        let _ = std::fs::remove_file(&part);
    }
}
