//! 缩略图、撤回和模型请求都按消息里的同步引用补图，不重读 SSH 原文件。

use std::collections::HashSet;
use tokio::sync::watch;

use crate::agent::conversation::ConversationDb;
use crate::error::AppError;
use crate::llm::provider::{LlmConfig, LlmMessage};
use crate::AppState;

/// 缩略图、撤回和续聊可能同时请求一张图。按路径等待，不阻塞其它图片，也不长期保存路径。
fn image_fetch_lock(path: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    use std::collections::HashMap;
    use std::sync::{Arc, LazyLock, Weak};

    type Locks = HashMap<String, Weak<tokio::sync::Mutex<()>>>;
    static LOCKS: LazyLock<parking_lot::Mutex<Locks>> = LazyLock::new(Default::default);
    let mut locks = LOCKS.lock();
    if let Some(lock) = locks.get(path).and_then(Weak::upgrade) {
        return lock;
    }
    locks.retain(|_, lock| lock.strong_count() > 0);
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    locks.insert(path.to_owned(), Arc::downgrade(&lock));
    lock
}

pub(crate) async fn ensure_synced_image<Fut>(
    state: &AppState,
    relative_path: &str,
    fetch: impl FnOnce(String, String) -> Fut,
) -> Result<(), AppError>
where
    Fut: std::future::Future<Output = Result<Option<Vec<u8>>, AppError>>,
{
    ensure_image(
        relative_path,
        || state.conversation_db.sync_blob_ref_for(relative_path),
        fetch,
    )
    .await
}

async fn ensure_image<Fut>(
    relative_path: &str,
    lookup: impl Fn() -> Result<Option<(String, String)>, AppError>,
    fetch: impl FnOnce(String, String) -> Fut,
) -> Result<(), AppError>
where
    Fut: std::future::Future<Output = Result<Option<Vec<u8>>, AppError>>,
{
    let lock = image_fetch_lock(relative_path);
    let _guard = lock.lock().await;
    let path = crate::image_store::absolute_path(relative_path).map_err(AppError::Agent)?;
    if path.is_file() && std::fs::File::open(path).is_ok() {
        return Ok(());
    }
    let Some(reference) = lookup()? else {
        return Err(AppError::Agent(
            "这张图片在本地找不到了（可能已被删除）。".into(),
        ));
    };
    let Some(bytes) = fetch(reference.0.clone(), reference.1.clone()).await? else {
        return Err(AppError::Agent(
            "图片在另一台设备上，暂时取不到（那台设备可能已关闭同步或删掉了它）。".into(),
        ));
    };
    // 网络等待期间对话可能已被撤回或删除。
    if lookup()?.as_ref() != Some(&reference) {
        return Err(AppError::Agent("图片已删除或已更改".into()));
    }
    crate::image_store::save_bytes_from_sync(relative_path, &bytes)
        .map_err(|e| AppError::Agent(format!("保存同步来的图片失败: {e}")))
}

/// 仅在首次真正向模型发送该段历史时补图。下一轮插件若选回先前隐藏的消息，
/// 只补新出现的图片；不重试已超时的图片，也不用反复扫描没有隐藏图的会话。
#[derive(Default)]
pub(super) struct HistoryImages {
    pending: Option<HashSet<String>>,
}

impl HistoryImages {
    pub(super) fn select<'a>(
        &mut self,
        visible: &'a [LlmMessage],
        omitted: &[LlmMessage],
    ) -> Vec<&'a LlmMessage> {
        if self.pending.as_ref().is_some_and(HashSet::is_empty) {
            return Vec::new();
        }
        fn image_id(m: &LlmMessage) -> Option<&str> {
            (m.can_attach_images() && !m.image_paths.as_ref()?.is_empty())
                .then_some(m.db_id.as_deref()?)
        }
        let selected = visible
            .iter()
            .filter(|m| {
                image_id(m)
                    .is_some_and(|id| self.pending.as_mut().is_none_or(|left| left.remove(id)))
            })
            .collect();
        self.pending.get_or_insert_with(|| {
            omitted
                .iter()
                .filter_map(image_id)
                .map(str::to_owned)
                .collect()
        });
        selected
    }
}

/// 返回 false 表示任务已停止。取图失败只降级该图片，仍由协议公共层标注缺图与原序号。
pub(super) async fn prepare_history_images<'a>(
    state: &AppState,
    conversation: &str,
    messages: impl IntoIterator<Item = &'a LlmMessage, IntoIter: DoubleEndedIterator>,
    config: &LlmConfig,
    cancel: &mut watch::Receiver<bool>,
) -> bool {
    if *cancel.borrow() {
        return false;
    }
    if !config.vision {
        return true;
    }
    let status = state.sync.status();
    if !status.enabled || !status.tiers.conversation {
        return true;
    }
    prepare_with(
        &state.conversation_db,
        conversation,
        messages,
        config.first_byte_timeout(),
        cancel,
        |device, blob| state.sync.fetch_blob(device, blob),
    )
    .await
}

async fn prepare_with<'a, Fut>(
    db: &ConversationDb,
    conversation: &str,
    messages: impl IntoIterator<Item = &'a LlmMessage, IntoIter: DoubleEndedIterator>,
    budget: std::time::Duration,
    cancel: &mut watch::Receiver<bool>,
    fetch: impl Fn(String, String) -> Fut,
) -> bool
where
    Fut: std::future::Future<Output = Result<Option<Vec<u8>>, AppError>>,
{
    // 同步服务串行取图。近期上下文优先，合用一个网络等待预算，不给每张缺图重新计时。
    let prepare = async {
        let mut seen = HashSet::new();
        for message in messages.into_iter().rev().filter(|m| m.can_attach_images()) {
            let (Some(id), Some(paths)) = (&message.db_id, &message.image_paths) else {
                continue;
            };
            for path in paths {
                if !path
                    .split_once('/')
                    .is_some_and(|(owner, _)| owner == conversation)
                    || !seen.insert(path)
                {
                    continue;
                }
                let _ =
                    ensure_image(path, || db.sync_image_for_message(Some(id), path), &fetch).await;
            }
        }
    };
    // 只消费本次等待的副本。外层压缩和正式模型请求仍需收到同一条停止信号。
    let mut wait = cancel.clone();
    tokio::select! {
        biased;
        _ = wait.wait_for(|stopped| *stopped) => false,
        _ = tokio::time::timeout(budget, prepare) => !*cancel.borrow(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_store;
    use crate::llm::stream_common::{build_request_content, RequestContent};
    use std::time::Duration;

    #[test]
    fn only_fetch_projected_history_images_once_when_a_later_round_restores_them() {
        let image = |id: &str| {
            let mut m = LlmMessage::user("image");
            m.db_id = Some(id.to_owned());
            m.image_paths = Some(vec![format!("conversation/{id}.png")]);
            m
        };
        let old = [image("one"), image("two")];
        let new = [image("current")];
        let mut images = HistoryImages::default();
        let mut selected = |visible: &[LlmMessage], omitted: &[LlmMessage]| {
            images
                .select(visible, omitted)
                .iter()
                .map(|m| m.db_id.clone().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(selected(&new, &old), ["current"]);
        assert!(selected(&new, &old).is_empty());
        assert_eq!(selected(&old[1..], &old[..1]), ["two"]);
        assert_eq!(selected(&old, &[]), ["one"]);
        assert!(selected(&old, &[]).is_empty());
    }

    #[test]
    fn synced_history_images_keep_positions_on_failure_and_retry_only_missing_files() {
        let _lock = image_store::test_lock();
        let dir = tempfile::tempdir().unwrap();
        image_store::init(dir.path());
        let db = ConversationDb::in_memory().unwrap();
        let id = db.create_conversation("conn", "补图").unwrap().id;
        let add = |name: &str| {
            let row = db
                .save_message(&id, "user", name, "2026-01-01T00:00:00Z", None, None)
                .unwrap();
            let refs: Vec<_> = (0..2)
                .map(|i| {
                    serde_json::json!({
                        "rel": image_store::relative_path(&id, name, i),
                        "device": "peer", "blob": format!("{name}-{i}"),
                    })
                })
                .collect();
            db.sync_set_images(&row.id, &serde_json::to_string(&refs).unwrap())
                .unwrap();
            row
        };
        let archived = add("archived");
        db.commit_compaction(
            &id,
            &[],
            &format!(
                "{}\n旧图摘要",
                crate::agent::conversation_persister::COMPACTION_CARD_PREFIX
            ),
            &archived.created_at.to_rfc3339(),
            &archived.timestamp,
        )
        .unwrap();
        let row = add("latest");
        let mut messages = db.load_llm_history_for_resume(&id).unwrap();
        let user = messages.last().unwrap().clone();
        let paths = user.image_paths.as_ref().unwrap();
        messages.push(user.clone());
        let (stop, mut cancel) = watch::channel(false);
        let budget = Duration::from_secs(30);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        runtime.block_on(async {
            let calls = std::cell::RefCell::new(Vec::new());
            assert!(prepare_with(&db, &id, &messages, budget, &mut cancel, |_, blob| {
                calls.borrow_mut().push(blob.clone());
                async move {
                    match blob.as_str() {
                        "latest-0" => Err(AppError::Other("离线".into())),
                        "latest-1" => Ok(Some(b"second".to_vec())),
                        _ => panic!("归档消息不应下载"),
                    }
                }
            }).await);
            assert_eq!(*calls.borrow(), ["latest-0", "latest-1"]);
            let RequestContent::Parts(parts) = build_request_content(&user, true) else {
                panic!("第二张仍可用");
            };
            let text = parts[0].text.as_deref().unwrap();
            assert!(text.contains("图片 1：快照缺失"));
            assert!(text.contains("图片 2：对应下方第 1 张图"));
            assert_eq!(parts.len(), 2);
            assert_eq!(image_store::read_image_bytes(&paths[1]).unwrap(), b"second");
            // 取图超过整批等待时间只降级，模型和缩略图仍可以重试。
            let start = tokio::time::Instant::now();
            assert!(prepare_with(&db, &id, &messages, budget, &mut cancel, |_, _| std::future::pending()).await);
            assert!((budget..budget + Duration::from_secs(1)).contains(&start.elapsed()));
            assert!(prepare_with(&db, &id, &messages, budget, &mut cancel, |_, blob| async move {
                assert_eq!(blob, "latest-0");
                Ok(Some(b"first".to_vec()))
            }).await);
            assert_eq!(image_store::read_image_bytes(&paths[0]).unwrap(), b"first");
            image_store::delete_image(&paths[0]).unwrap();
            // 下载途中换了同步引用，旧内容不能落到新路径。
            assert!(prepare_with(&db, &id, &messages, budget, &mut cancel, |_, _| async {
                let changed = serde_json::json!([{"rel": paths[0], "device": "other", "blob": "changed"}]);
                db.sync_set_images(&row.id, &changed.to_string()).unwrap();
                Ok(Some(b"stale".to_vec()))
            }).await);
            assert!(image_store::read_image_bytes(&paths[0]).is_err());
            let start = tokio::time::Instant::now();
            assert!(!prepare_with(&db, &id, &messages, budget, &mut cancel, |_, _| {
                stop.send(true).unwrap();
                std::future::pending()
            }).await);
            assert_eq!(start.elapsed(), Duration::ZERO);
            assert!(cancel.has_changed().unwrap(), "外层仍能响应取消");
            assert!(image_store::read_image_bytes(&paths[0]).is_err());
        });
        db.delete_conversation(&id).unwrap();
    }
}
