use super::*;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

const SEG: usize = MIN_SEGMENT_BYTES as usize;
const SIZE: usize = 3 * SEG;

#[derive(Clone, Copy)]
enum Mode {
    Normal,
    SlowSample,
    SlowTail,
    BrokenTail,
    Whole,
    WrongSize,
}

type Requests = Arc<Mutex<Vec<(usize, usize)>>>;

fn payload() -> Vec<u8> {
    (0..SIZE).map(|n| (n % 251) as u8).collect()
}

async fn server(mode: Mode) -> (String, Requests) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Requests::default();
    let seen = requests.clone();
    let mut bytes = payload();
    if matches!(mode, Mode::Whole) {
        // 整包补缺口时绝不能覆盖已经完成的第一段。
        bytes[..SEG].fill(0);
    }
    let data = Arc::new(bytes);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let data = data.clone();
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stream);
                let mut range = None;
                loop {
                    let mut line = String::new();
                    let Ok(n) = reader.read_line(&mut line).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((a, b)) = line
                        .trim()
                        .to_ascii_lowercase()
                        .strip_prefix("range: bytes=")
                        .and_then(|s| s.split_once('-'))
                    {
                        range = Some((a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()));
                    }
                }
                let mut socket = reader.into_inner();
                let (a, b) = range.unwrap_or((0, SIZE - 1));
                seen.lock().unwrap().push((a, b));
                if matches!(mode, Mode::Whole) {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {SIZE}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&data).await;
                    return;
                }
                if range.is_none() || (matches!(mode, Mode::BrokenTail) && a >= SEG) {
                    let _ = socket
                        .write_all(b"HTTP/1.1 500 Error\r\nContent-Length: 0\r\n\r\n")
                        .await;
                    return;
                }
                let len = b - a + 1;
                let total = SIZE + usize::from(matches!(mode, Mode::WrongSize));
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {len}\r\nContent-Range: bytes {a}-{b}/{total}\r\nConnection: close\r\n\r\n"
                );
                if socket.write_all(head.as_bytes()).await.is_err() {
                    return;
                }
                if matches!(mode, Mode::SlowSample) && len <= sources::SAMPLE as usize {
                    // 立即回响应头和第一个字节，随后才减速。
                    let _ = socket.write_all(&data[a..=a]).await;
                    tokio::time::sleep(Duration::from_millis(350)).await;
                    let _ = socket.write_all(&data[a + 1..=b]).await;
                } else if matches!(mode, Mode::SlowTail)
                    && a >= SEG
                    && len > sources::SAMPLE as usize
                {
                    // 一段持续滴流，另一段收到 8 KiB 之后完全停住。
                    for chunk in data[a..=b].chunks(8192) {
                        if socket.write_all(chunk).await.is_err() {
                            return;
                        }
                        let delay = if a >= 2 * SEG { 30 } else { 1 };
                        tokio::time::sleep(Duration::from_secs(delay)).await;
                    }
                } else {
                    let _ = socket.write_all(&data[a..=b]).await;
                }
            });
        }
    });
    (url, requests)
}

async fn run(urls: Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("test.part");
    let progress = Mutex::new(Vec::new());
    let record = |done, total| {
        assert_eq!(total, SIZE as u64);
        progress.lock().unwrap().push(done);
    };
    let job = SegmentedDownload {
        urls,
        part_path: part.clone(),
        expected_size: SIZE as u64,
        cancel: &|| false,
        progress: &record,
    };
    let result = tokio::time::timeout(Duration::from_secs(15), job.run())
        .await
        .expect("不能等到慢段 60 秒超时");
    assert_eq!(result.unwrap(), DownloadOutcome::Done);
    assert!(std::fs::read(part).unwrap() == payload());
    let seen = progress.into_inner().unwrap();
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
    assert_eq!(seen.last(), Some(&(SIZE as u64)));
}

#[tokio::test]
async fn races_real_bytes_not_headers_and_skips_wrong_size() {
    let (slow, slow_hits) = server(Mode::SlowSample).await;
    let (bad, bad_hits) = server(Mode::WrongSize).await;
    let (fast, fast_hits) = server(Mode::Normal).await;
    run(vec![slow, bad, fast]).await;
    assert_eq!(fast_hits.lock().unwrap().len(), 4);
    assert!(slow_hits.lock().unwrap().len() <= 1);
    assert!(bad_hits.lock().unwrap().len() <= 1);
}

#[tokio::test]
async fn slow_and_stalled_ranges_share_one_recheck_and_continue_from_written_offsets() {
    let (primary, hits) = server(Mode::SlowTail).await;
    let (backup, takeover) = server(Mode::SlowSample).await;
    run(vec![primary, backup]).await;
    assert_eq!(hits.lock().unwrap().len(), 4);
    let requests = takeover.lock().unwrap();
    let rest: Vec<_> = requests
        .iter()
        .copied()
        .filter(|&(a, b)| b - a + 1 > sources::SAMPLE as usize)
        .collect();
    assert_eq!(rest.len(), 2, "{requests:?}");
    assert!(rest.iter().any(|&(a, b)| a > SEG && b == 2 * SEG - 1));
    assert!(rest.contains(&(2 * SEG + 8192, SIZE - 1)));
    assert_eq!(
        requests
            .iter()
            .filter(|&&(a, b)| a > 0 && b - a + 1 == sources::SAMPLE as usize)
            .count(),
        1
    );
}

#[tokio::test]
async fn whole_fallback_preserves_finished_ranges() {
    let (broken, _) = server(Mode::BrokenTail).await;
    let (fallback, requests) = server(Mode::Whole).await;
    run(vec![broken, fallback]).await;
    assert!(requests.lock().unwrap().contains(&(0, SIZE - 1)));
}

#[tokio::test]
async fn pause_and_resume_only_requests_missing_ranges() {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("paused.part");
    let (primary, _) = server(Mode::SlowTail).await;
    let (backup, requests) = server(Mode::Normal).await;
    let map = part.with_extension("ranges");
    let cancel = || std::fs::metadata(&map).is_ok_and(|s| s.len() > 0);
    let mut job = SegmentedDownload {
        urls: vec![primary],
        part_path: part.clone(),
        expected_size: SIZE as u64,
        cancel: &cancel,
        progress: &|_, _| {},
    };
    assert_eq!(job.resume().await.unwrap(), DownloadOutcome::Cancelled);
    assert_eq!(
        std::fs::read_to_string(&map).unwrap().trim(),
        format!("0-{}", SEG - 1)
    );
    job.cancel = &|| false;
    job.urls = vec![backup];
    assert_eq!(job.resume().await.unwrap(), DownloadOutcome::Done);
    assert!(requests.lock().unwrap().iter().all(|&(a, _)| a >= SEG));
    assert!(!map.exists());
    assert!(std::fs::read(part).unwrap() == payload());
}
