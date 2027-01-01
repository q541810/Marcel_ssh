//! 一次网页服务确认只对应当时的密钥版本。计数器属于当前进程，只记已写入的固定槽位，
//! 不读密钥、不从密钥计算摘要，也不把计数写进配置或同步。
use super::{write_guard, AppError, HashMap, LazyLock, SecretSlot};
use tokio::sync::watch;

type Revisions = HashMap<SecretSlot, u64>;
static VERSIONS: LazyLock<watch::Sender<Revisions>> =
    LazyLock::new(|| watch::channel(Revisions::new()).0);

pub(super) fn changed(slot: &SecretSlot) {
    advance(&VERSIONS, slot);
}

fn advance(versions: &watch::Sender<Revisions>, slot: &SecretSlot) {
    if matches!(
        slot,
        SecretSlot::WebSearchApiKey
            | SecretSlot::TavilySearchApiKey
            | SecretSlot::DeepseekToolsApiKey
            | SecretSlot::KeenableSearchApiKey
            | SecretSlot::CustomSearchApiKey
            | SecretSlot::TavilyFetchApiKey
            | SecretSlot::CustomFetchApiKey
    ) {
        versions.send_modify(|map| *map.entry(slot.clone()).or_default() += 1);
    }
}

#[derive(Clone)]
pub(crate) struct WebCredentials {
    updates: watch::Receiver<Revisions>,
    watched: Vec<(SecretSlot, u64)>,
}

impl WebCredentials {
    pub(crate) fn capture(slots: Vec<SecretSlot>) -> Self {
        Self::snapshot(VERSIONS.subscribe(), slots)
    }

    fn snapshot(updates: watch::Receiver<Revisions>, slots: Vec<SecretSlot>) -> Self {
        let current = updates.borrow();
        let watched = slots
            .into_iter()
            .map(|slot| {
                let version = current.get(&slot).copied().unwrap_or_default();
                (slot, version)
            })
            .collect();
        drop(current);
        Self { updates, watched }
    }

    pub(crate) fn stamp(&self) -> Vec<u64> {
        self.watched.iter().map(|(_, version)| *version).collect()
    }

    fn stale(&self, current: &Revisions) -> bool {
        self.watched
            .iter()
            .any(|(slot, version)| current.get(slot).copied().unwrap_or_default() != *version)
    }

    pub(crate) fn verify(&self) -> Result<(), AppError> {
        if self.stale(&self.updates.borrow()) {
            return Err(AppError::Config("服务密钥已更新，请重新确认".into()));
        }
        Ok(())
    }

    /// 在同一个临界区内复核版本并按原服务的规则取值。只在阻塞线程内调用。
    pub(crate) fn read<T>(
        &self,
        load: impl FnOnce() -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        let _guard = write_guard();
        self.verify()?;
        load()
    }

    pub(crate) async fn invalidated(&self) {
        if self.watched.is_empty() {
            return std::future::pending().await;
        }
        let mut changes = self.updates.clone();
        let _ = changes.wait_for(|map| self.stale(map)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn plugin_service_web_rechecks_reads_and_cancels_only_affected_services() {
        // 独立通道模拟写入和同步清除，不读写系统或全局测试密钥链。
        let (updates, receiver) = watch::channel(Revisions::new());
        let slots = vec![
            SecretSlot::TavilyFetchApiKey,
            SecretSlot::TavilySearchApiKey,
        ];
        let first = WebCredentials::snapshot(receiver.clone(), slots.clone());
        advance(&updates, &SecretSlot::CustomFetchApiKey);
        assert_eq!(first.read(|| Ok(1)).unwrap(), 1);
        let second = first.clone();
        let waiting = tokio::spawn(async move { second.invalidated().await });
        advance(&updates, &SecretSlot::TavilySearchApiKey);
        tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .unwrap()
            .unwrap();
        assert!(first.read::<()>(|| panic!("不应再读取新密钥")).is_err());
        assert!(first.verify().is_err());
        let current = WebCredentials::snapshot(receiver, slots);
        assert_ne!(first.stamp(), current.stamp());
        assert!(current.verify().is_ok());
        advance(&updates, &SecretSlot::TavilyFetchApiKey);
        assert!(current.verify().is_err());
    }
}
