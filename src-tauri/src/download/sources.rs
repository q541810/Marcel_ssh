//! 同样大小的试读先完成者优先。慢分段共用一次备选源测速，测速期间原连接继续下载。
use super::{parse_content_range_span, parse_content_range_total};
use futures::{stream::FuturesUnordered, StreamExt};
use reqwest::{
    header::{CONTENT_RANGE, RANGE},
    Client, StatusCode,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::{
    sync::Mutex,
    time::{sleep, sleep_until, Instant},
};

pub(super) const SAMPLE: u64 = 64 * 1024;
const PROBE_LIMIT: Duration = Duration::from_secs(15);
const WINDOW: Duration = Duration::from_secs(5);
const SLOW_BPS: u64 = 32 * 1024;
const RECHECK: Duration = Duration::from_secs(15);

pub(super) struct Selection {
    pub size: u64,
    pub ranges: Vec<String>,
    pub whole: Vec<String>,
}

struct Sample {
    ranged: bool,
    size: u64,
    bps: u64,
}

async fn sample(
    client: &Client,
    url: &str,
    expected: u64,
    start: u64,
    len: u64,
) -> Result<Sample, String> {
    let begin = Instant::now();
    let mut resp = client
        .get(url)
        .header(RANGE, format!("bytes={}-{}", start, start + len - 1))
        .timeout(PROBE_LIMIT)
        .send()
        .await
        .map_err(|e| format!("试读失败: {e}"))?;
    let ranged = resp.status() == StatusCode::PARTIAL_CONTENT;
    let size = if ranged {
        let header = resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let size = parse_content_range_total(header).unwrap_or(expected);
        if size <= start
            || parse_content_range_span(header) != Some((start, (start + len).min(size) - 1))
        {
            return Err("试读区间与请求不一致".into());
        }
        size
    } else if resp.status() == StatusCode::OK {
        resp.content_length().unwrap_or(expected)
    } else {
        return Err(format!("下载服务器返回 {}", resp.status()));
    };
    if size == 0 || (expected != 0 && size != expected) {
        return Err("下载包大小与清单不符".into());
    }
    let want = len.min(size);
    let mut count = 0;
    while count < want {
        let Some(chunk) = resp.chunk().await.map_err(|e| format!("试读失败: {e}"))? else {
            return Err("试读时下载被截断".into());
        };
        count += chunk.len() as u64;
    }
    let bps = (want as f64 / begin.elapsed().as_secs_f64().max(0.001)) as u64;
    Ok(Sample { ranged, size, bps })
}

/// 不等失联源。尚未返回的仍可接手慢段，真正写盘前一律复核区间与总长度。
pub(super) async fn discover(
    client: &Client,
    urls: &[String],
    expected: u64,
    start: u64,
) -> Result<Selection, String> {
    let len = if urls.len() == 1 {
        1
    } else if expected == 0 {
        SAMPLE
    } else {
        SAMPLE.min(expected - start)
    };
    let mut pending: FuturesUnordered<_> = urls
        .iter()
        .enumerate()
        .map(|(i, url)| async move { (i, sample(client, url, expected, start, len).await) })
        .collect();
    let mut seen = vec![false; urls.len()];
    let mut whole = Vec::new();
    let mut ranges = Vec::new();
    let mut size = expected;
    let mut last_err = "所有下载源均不可达".to_string();
    let mut deadline = Instant::now() + PROBE_LIMIT;
    while !pending.is_empty() {
        let (index, result) = tokio::select! {
            Some(next) = pending.next() => next,
            _ = sleep_until(deadline) => break,
        };
        seen[index] = true;
        match result {
            Ok(probe) => {
                size = probe.size;
                if probe.ranged {
                    ranges.push(urls[index].clone());
                    break;
                }
                // 优先等支持分段的源，但整包已可用时不为失联源多等 15 秒。
                whole.push(urls[index].clone());
                deadline = deadline.min(Instant::now() + Duration::from_secs(1));
            }
            Err(e) => last_err = e,
        }
    }
    if ranges.is_empty() && whole.is_empty() {
        return Err(last_err);
    }
    for (i, url) in urls.iter().enumerate() {
        if !ranges.is_empty() && !seen[i] && !ranges.contains(url) {
            ranges.push(url.clone());
        }
        if !whole.contains(url) {
            whole.push(url.clone());
        }
    }
    Ok(Selection {
        size,
        ranges,
        whole,
    })
}

struct Trial {
    at: Instant,
    best: Option<(usize, u64)>,
}

pub(super) struct Sources<'a> {
    pub urls: &'a [String],
    pub ranged: bool,
    trials: Vec<Mutex<Option<Trial>>>,
}

impl<'a> Sources<'a> {
    pub fn new(urls: &'a [String], ranged: bool) -> Self {
        Self {
            urls,
            ranged,
            trials: urls.iter().map(|_| Mutex::new(None)).collect(),
        }
    }

    async fn alternate(
        &self,
        client: &Client,
        current: usize,
        total: u64,
        span: (u64, u64),
    ) -> Option<(usize, u64)> {
        // 同一源的慢段只测一次，结果只在本次下载短时共享。
        let mut trial = self.trials[current].lock().await;
        if let Some(recent) = trial.as_ref().filter(|r| r.at.elapsed() < RECHECK) {
            return recent.best;
        }
        let (start, end) = span;
        let len = SAMPLE.min(end - start + 1);
        let mut pending: FuturesUnordered<_> = self
            .urls
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != current)
            .map(|(i, url)| async move { (i, sample(client, url, total, start, len).await) })
            .collect();
        let mut best = None;
        while let Some((i, result)) = pending.next().await {
            if let Ok(probe) = result {
                if !self.ranged || probe.ranged {
                    best = Some((i, probe.bps));
                    break;
                }
            }
        }
        *trial = Some(Trial {
            at: Instant::now(),
            best,
        });
        best
    }

    /// 与实际请求同时运行，连响应头都不回的连接也能触发切换。原线路恢复时保留它。
    pub async fn faster(
        &self,
        client: &Client,
        current: usize,
        total: u64,
        range: Option<(u64, u64)>,
        received: &AtomicU64,
        attempts: &[usize],
    ) -> usize {
        let mut peak = 0;
        loop {
            let before = received.load(Ordering::Relaxed);
            let begin = Instant::now();
            sleep(WINDOW).await;
            let rate = || {
                ((received.load(Ordering::Relaxed) - before) as f64 / begin.elapsed().as_secs_f64())
                    as u64
            };
            let speed = rate();
            peak = peak.max(speed);
            if speed >= SLOW_BPS.max(peak / 4) {
                continue;
            }
            // 试读也避开已完成的分段。整包兜底只能从头开始传。
            let span = range
                .map(|(start, end)| (start + received.load(Ordering::Relaxed), end))
                .unwrap_or((0, total - 1));
            if let Some((next, bps)) = self.alternate(client, current, total, span).await {
                let now = rate();
                if attempts[next] < super::SEGMENT_ATTEMPTS
                    && now < SLOW_BPS.max(peak / 4)
                    && bps > now + now / 2
                {
                    return next;
                }
            }
        }
    }
}
