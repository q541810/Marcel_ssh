//! 前台命令的可移交输出。模型只取前缀，实时输出仍整段送给界面。
//! 在决定转后台之前不写盘；确实转后台时才把暂存页顺序交给原有作业缓冲。

use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use flate2::read::ZlibDecoder;
use parking_lot::Mutex;
use tauri::AppHandle;

use super::job::{append_ring, compress_smaller, JobInstance, MAX_SPILL_BYTES};
use crate::util::{format_truncated, output_cut};

const PAGE_BYTES: usize = 64 * 1024;

enum Page {
    Plain(Arc<Vec<u8>>),
    Compressed(Box<[u8]>),
}

/// 页满后先保留原文再在锁外压缩，软超时可以直接移走尚未压完的原文。
struct PendingPage {
    index: usize,
    raw: Arc<Vec<u8>>,
}

/// prefix 直接作为前台返回值。超出预览的部分仅在转后台时需要，按字节分页，
/// 不单独解码页边界。end 是从进程开始算的绝对字节数，移交期间也不重置。
pub(super) struct Collected {
    limit: usize,
    prefix: String,
    end: usize,
    pages: Vec<Page>,
    partial: Vec<u8>,
    overflow: VecDeque<u8>,
}

impl Collected {
    fn new(limit: usize, end: usize) -> Self {
        Self {
            limit,
            prefix: String::new(),
            end,
            pages: Vec::new(),
            partial: Vec::new(),
            overflow: VecDeque::new(),
        }
    }

    fn push(&mut self, chunk: &str, ready: &mut Vec<PendingPage>) {
        let cut = if self.end == self.prefix.len() && self.end < self.limit {
            // 多字节字符跨界时，后续 chunk 不能再回来填前缀空隙。
            output_cut(chunk, self.limit - self.end)
        } else {
            0
        };
        self.prefix.push_str(&chunk[..cut]);
        let rest = &chunk.as_bytes()[cut..];
        let available = MAX_SPILL_BYTES.saturating_sub(self.end + cut);
        self.end += chunk.len();
        let (mut bytes, beyond_file) = rest.split_at(rest.len().min(available));
        while !bytes.is_empty() {
            let take = bytes.len().min(PAGE_BYTES - self.partial.len());
            self.partial.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.partial.len() == PAGE_BYTES {
                let raw = Arc::new(std::mem::take(&mut self.partial));
                ready.push(PendingPage {
                    index: self.pages.len(),
                    raw: raw.clone(),
                });
                self.pages.push(Page::Plain(raw));
            }
        }
        // 超过文件上限后仍发完整实时流，作业只会暴露滚动尾部与缺失计数。
        if !beyond_file.is_empty() {
            append_ring(&mut self.overflow, beyond_file);
        }
    }

    pub(super) fn result(self) -> String {
        if self.end == self.prefix.len() {
            self.prefix
        } else {
            format_truncated(&self.prefix, self.end)
        }
    }

    /// 在阻塞线程中逐页回放，工作内存与输出总长无关。移交后只剩前缀和总长。
    fn replay(&mut self, job: &mut JobInstance, temp_dir: &Path) {
        let mut writer = job.replay_writer(temp_dir);
        writer.append(self.prefix.as_bytes());
        let mut scratch = Vec::new();
        for page in self.pages.drain(..) {
            match page {
                Page::Plain(bytes) => writer.append(&bytes),
                Page::Compressed(bytes) => {
                    scratch.clear();
                    let decoded = ZlibDecoder::new(&bytes[..])
                        .take((PAGE_BYTES + 1) as u64)
                        .read_to_end(&mut scratch);
                    if matches!(decoded, Ok(PAGE_BYTES)) {
                        writer.append(&scratch);
                    } else {
                        log::warn!("command_exec: 前台输出暂存页损坏，回读将报告缺失");
                        writer.skip_unavailable(PAGE_BYTES);
                    }
                }
            }
        }
        writer.append(&self.partial);
        drop(writer);
        let gap = self.end - job.total_bytes_written - self.overflow.len();
        if gap > 0 {
            job.skip_unavailable(gap);
        }
        job.append_output(self.overflow.make_contiguous(), temp_dir);
    }
}

enum State {
    Foreground(Collected),
    Transferring(Collected),
    Job {
        instance: Arc<Mutex<JobInstance>>,
        temp_dir: PathBuf,
    },
}

pub(super) struct DetachSink {
    state: Mutex<State>,
    stream: Option<(AppHandle, String, String)>,
}

impl DetachSink {
    pub(super) fn new(limit: Option<usize>, stream: Option<(AppHandle, String, String)>) -> Self {
        Self {
            state: Mutex::new(State::Foreground(Collected::new(
                limit.unwrap_or(usize::MAX),
                0,
            ))),
            stream,
        }
    }

    pub(super) fn push(&self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        let mut ready = Vec::new();
        let foreground = {
            let mut state = self.state.lock();
            match &mut *state {
                State::Foreground(buf) | State::Transferring(buf) => {
                    buf.push(chunk, &mut ready);
                    matches!(*state, State::Foreground(_))
                }
                State::Job { instance, temp_dir } => {
                    instance.lock().append_output(chunk.as_bytes(), temp_dir);
                    return;
                }
            }
        };
        if let (true, Some((app, event_name, stream_id))) = (foreground, &self.stream) {
            super::executor::emit_output(app, event_name, stream_id, chunk);
        }
        for page in ready {
            // 原文已在队列中，压缩失败或不划算就直接沿用。中途移交过也不用等。
            let Some(bytes) = compress_smaller(&page.raw) else {
                continue;
            };
            let mut state = self.state.lock();
            let buf = match &mut *state {
                State::Foreground(buf) | State::Transferring(buf) => buf,
                State::Job { .. } => break,
            };
            if let Some(Page::Plain(raw)) = buf.pages.get(page.index) {
                if Arc::ptr_eq(raw, &page.raw) {
                    buf.pages[page.index] = Page::Compressed(bytes);
                }
            }
        }
    }

    /// 原子切断前台流。前台结束直接取 result，软超时后到达的新输出先排在旧页之后。
    pub(super) fn take_collected(&self) -> Collected {
        let mut state = self.state.lock();
        let State::Foreground(buf) = &*state else {
            unreachable!("前台输出只能交接一次")
        };
        let next = State::Transferring(Collected::new(0, buf.end));
        let State::Foreground(old) = std::mem::replace(&mut *state, next) else {
            unreachable!()
        };
        old
    }

    /// 移交期间不持有流锁做解压或写盘，也不把未初始化的作业暴露给查询方。
    pub(super) fn transfer(
        &self,
        mut collected: Collected,
        mut job: JobInstance,
        temp_dir: &Path,
    ) -> (Arc<Mutex<JobInstance>>, String) {
        collected.replay(&mut job, temp_dir);
        let result = collected.result();
        loop {
            let mut state = self.state.lock();
            let State::Transferring(pending) = &mut *state else {
                unreachable!("只允许移交一次")
            };
            let next = Collected::new(0, pending.end);
            let mut batch = std::mem::replace(pending, next);
            if batch.pages.is_empty() {
                // 只剩至多一页原文和固定内存尾巴时，像普通后台写一样持实例锁接管，
                // 无需等输出静默。后来的 chunk 一定排在这一页之后。
                let instance = Arc::new(Mutex::new(job));
                let mut writer = instance.lock();
                *state = State::Job {
                    instance: instance.clone(),
                    temp_dir: temp_dir.to_owned(),
                };
                drop(state);
                batch.replay(&mut writer, temp_dir);
                drop(writer);
                return (instance, result);
            }
            drop(state);
            batch.replay(&mut job, temp_dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_exec::job::MAX_RING_BUFFER_BYTES;
    use crate::util::truncate_output;

    fn job() -> JobInstance {
        JobInstance::new(
            "job_1".into(),
            1,
            "s".into(),
            None,
            None,
            None,
            "test",
            tokio::sync::watch::channel(0).0,
        )
    }

    #[test]
    fn preview_matches_original_truncation_even_across_multibyte_boundaries() {
        let chunks = ["abc", "中文🙂\n", "x", "结束"];
        for limit in 0..=chunks.concat().len() + 1 {
            let sink = DetachSink::new(Some(limit), None);
            for chunk in chunks {
                sink.push(chunk);
            }
            assert_eq!(
                sink.take_collected().result(),
                truncate_output(chunks.concat(), limit),
                "limit={limit}"
            );
        }
    }

    #[test]
    fn sealed_pages_shrink_repetitive_output_but_unlimited_callers_get_the_full_string() {
        let text = "日志🙂\n".repeat(100_000);
        let sink = DetachSink::new(Some(8_000), None);
        sink.push(&text);
        let captured = sink.take_collected();
        assert!(captured.partial.len() < PAGE_BYTES);
        assert!(!captured.pages.is_empty());
        for page in &captured.pages {
            assert!(matches!(page, Page::Compressed(bytes) if bytes.len() < PAGE_BYTES / 10));
        }
        assert_eq!(captured.result(), truncate_output(text.clone(), 8_000));
        let full = DetachSink::new(None, None);
        full.push(&text);
        assert_eq!(full.take_collected().result(), text);
    }

    #[test]
    fn handoff_can_take_plain_pages_without_waiting_for_compression() {
        let dir = tempfile::tempdir().unwrap();
        let mut captured = Collected::new(0, 0);
        let mut pending = Vec::new();
        let text = "中".repeat(PAGE_BYTES / 3 + 1);
        captured.push(&text, &mut pending);
        assert_eq!(pending.len(), 1);
        let mut instance = job();
        captured.replay(&mut instance, dir.path());
        assert_eq!(
            std::fs::read(instance.spill_path().unwrap()).unwrap(),
            text.as_bytes()
        );
    }

    #[test]
    fn handoff_replays_pages_then_pending_then_live_output_once_and_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let sink = DetachSink::new(Some(8_000), None);
        let prefix = "a".repeat(7_999);
        let before = "🙂任务\n".repeat(30_000);
        let pending = "转后台期间\n".repeat(15_000);
        sink.push(&prefix);
        sink.push(&before);
        let captured = sink.take_collected();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        sink.push(&pending);
        let (instance, preview) = sink.transfer(captured, job(), dir.path());
        assert_eq!(preview, truncate_output(format!("{prefix}{before}"), 8_000));
        sink.push("结束\n");
        let all = format!("{prefix}{before}{pending}结束\n");
        let instance = instance.lock();
        assert_eq!(instance.info.total_output_bytes, all.len());
        assert_eq!(
            std::fs::read(instance.spill_path().unwrap()).unwrap(),
            all.as_bytes()
        );
        let mut offset = 0;
        while offset < all.len() {
            let read = instance.output_snapshot(offset, 7_919).read();
            assert!(!read.invalid_utf8 && !read.lossy);
            assert!(read.next_offset > offset);
            assert_eq!(read.text, all[offset..read.next_offset]);
            offset = read.next_offset;
        }
    }

    #[test]
    fn handoff_does_not_recreate_an_unlinked_log_or_close_the_gap() {
        let dir = tempfile::tempdir().unwrap();
        let mut instance = job();
        let mut writer = instance.replay_writer(dir.path());
        writer.append(&vec![b'a'; MAX_RING_BUFFER_BYTES]);
        let path = std::fs::read_dir(dir.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        std::fs::remove_file(&path).unwrap();
        writer.append("移交前".as_bytes());
        drop(writer);
        assert_eq!(instance.spill_bytes(), 0);
        instance.append_output("移交后".as_bytes(), dir.path());
        assert!(!path.exists());
        let tail = instance.output_snapshot(MAX_RING_BUFFER_BYTES, 128).read();
        assert_eq!(tail.text, "移交前移交后");
        assert!(!tail.lossy);
        let missing = instance.output_snapshot(0, 128).read();
        assert_eq!(missing.skipped_bytes, "移交前移交后".len());
    }

    #[test]
    fn handoff_keeps_the_gap_when_a_page_is_damaged() {
        let dir = tempfile::tempdir().unwrap();
        let mut captured = Collected::new(0, 0);
        let mut pending = Vec::new();
        captured.push(&"x".repeat(PAGE_BYTES * 3 + 10), &mut pending);
        captured.pages[1] = Page::Compressed(Box::from(&b"bad"[..]));
        let mut instance = job();
        captured.replay(&mut instance, dir.path());
        assert_eq!(instance.spill_bytes(), PAGE_BYTES);
        assert_eq!(
            std::fs::metadata(instance.spill_path().unwrap())
                .unwrap()
                .len(),
            PAGE_BYTES as u64
        );
        let tail = instance.output_snapshot(PAGE_BYTES, 50).read();
        assert_eq!(tail.skipped_bytes, PAGE_BYTES);
        assert_eq!(tail.text_start_offset, PAGE_BYTES * 2);
        assert_eq!(tail.text, "x".repeat(50));
    }

    #[test]
    fn handoff_preserves_file_budget_gap_and_latest_ring() {
        let dir = tempfile::tempdir().unwrap();
        // 模拟已压满的文件前缀，避免每次测试都编码 64 MiB。
        let start = MAX_SPILL_BYTES - 2;
        let path = dir.path().join("test.log");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(start as u64)
            .unwrap();
        let instance = JobInstance::restore(job().info, Some(path), start, None);
        let sink = DetachSink::new(Some(0), None);
        *sink.state.lock() = State::Foreground(Collected::new(0, start));
        sink.push("ab");
        sink.push(&"x".repeat(MAX_RING_BUFFER_BYTES + 100));
        let captured = sink.take_collected();
        sink.push("during");
        let (instance, _) = sink.transfer(captured, instance, dir.path());
        sink.push("after");
        let instance = instance.lock();
        assert_eq!(instance.spill_bytes(), MAX_SPILL_BYTES);
        let output = instance.output_snapshot(MAX_SPILL_BYTES, 128).read();
        assert!(output.lossy);
        assert_eq!(output.skipped_bytes, 111);
        let end = MAX_SPILL_BYTES + MAX_RING_BUFFER_BYTES + 111;
        let last = instance.output_snapshot(end - 11, 128).read();
        assert_eq!(last.text, "duringafter");
        assert_eq!(last.next_offset, end);
    }
}
