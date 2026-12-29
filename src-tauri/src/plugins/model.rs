//! 一个模型请求一份独占的实例。它可以在请求转换和多条流式事件之间保留
//! 状态，但绝不进入手动操作的缓存，也不会交给另一次请求或重试。
use tokio::sync::watch;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::execution::{Slot, Target, Ticket};
use super::manager::{blocking, enabled};
use super::runtime::Guest;
use super::{ModelProvider, PluginError, PluginManager, Result, MAX_BUFFER_BYTES};

// 按字段顺序先销毁实例，再归还名额。等待网络时保留状态和内存预算，
// 不持有数据库锁、手动试运行的串行锁或阻塞线程。
struct Instance {
    guest: Guest,
    _slot: Slot,
}

pub(crate) struct ModelSession {
    revision: String,
    provider: ModelProvider,
    cancel: watch::Receiver<bool>,
    active: Option<(Ticket, Box<Instance>)>,
}

impl PluginManager {
    pub(crate) async fn start_model(
        &self,
        id: &str,
        expected_revision: Option<&str>,
    ) -> Result<ModelSession> {
        let id = id.to_owned();
        let expected = expected_revision.map(str::to_owned);
        let db = self.registry.clone();
        let execution = self.execution.clone();
        let (ticket, key, grants) = blocking(move || {
            let revision = match expected {
                Some(revision) => revision,
                None => {
                    db.current(&id)?
                        .ok_or_else(|| {
                            PluginError::Denied(
                                "本机未安装此模型插件，请先在「本机插件」中导入".into(),
                            )
                        })?
                        .revision
                }
            };
            let key = Target { id, revision };
            let ticket = execution.start(Uuid::new_v4().to_string(), Some(key.clone()))?;
            // 第一次读取和登记之间可能正好换包。排队前要确认仍是同一份，
            // 以后停用、换包、改授权都会通过这张票据唤醒等待者。
            let current = enabled(&db, &key)?;
            if current.manifest.model_provider.is_none() {
                return Err(PluginError::Denied("此插件未提供模型服务".into()));
            }
            Ok((ticket, key, current.grants))
        })
        .await?;

        // 不指定缓存目标，防止取走同一插件的手动试运行实例。
        let slot = ticket.wait(self.execution.reserve(None)).await?;
        let db = self.registry.clone();
        let cancelled = ticket.cancel_probe();
        let (instance, provider, revision) = ticket
            .wait(blocking(move || {
                if cancelled() {
                    return Err(PluginError::Cancelled);
                }
                let pkg = db.package(&key.id, &key.revision, false)?;
                // 仅采用校验过的包内声明，不能由渠道指定操作号、目标或权限。
                let guest = Guest::load(&pkg.wasm, &pkg.manifest, &grants, &cancelled)?;
                let provider = pkg.manifest.model_provider.ok_or(PluginError::Conflict)?;
                Ok((
                    Box::new(Instance { guest, _slot: slot }),
                    provider,
                    key.revision,
                ))
            }))
            .await?;
        ticket.check()?;
        Ok(ModelSession {
            revision,
            provider,
            cancel: ticket.receiver(),
            active: Some((ticket, instance)),
        })
    }
}

impl ModelSession {
    pub(crate) fn revision(&self) -> &str {
        &self.revision
    }

    pub(crate) fn provider(&self) -> &ModelProvider {
        &self.provider
    }

    pub(crate) fn cancel_receiver(&self) -> watch::Receiver<bool> {
        self.cancel.clone()
    }

    pub(crate) async fn models(&mut self) -> Result<String> {
        self.call(self.provider.models_op, "{}").await
    }

    pub(crate) async fn request(&mut self, input: &str) -> Result<String> {
        self.call(self.provider.request_op, input).await
    }

    pub(crate) async fn event(&mut self, input: &str) -> Result<String> {
        self.call(self.provider.event_op, input).await
    }

    async fn call(&mut self, op: u32, input: &str) -> Result<String> {
        // 异步端保留撤销凭据，阻塞端带走实例及其名额。中途取消、报错或
        // 直接丢弃这个 Future 都会关闭凭据，后台分段检查并释放实例。
        let (ticket, mut instance) = self.active.take().ok_or(PluginError::Cancelled)?;
        ticket.check()?;
        if input.len() > MAX_BUFFER_BYTES {
            return Err(PluginError::Limit("输入超过插件接口的最大缓冲区".into()));
        }
        let input = Zeroizing::new(input.to_owned());
        let cancelled = ticket.cancel_probe();
        let (instance, output) = ticket
            .wait(blocking(move || {
                let output = instance.guest.call(op, &input, &cancelled)?;
                Ok((instance, output))
            }))
            .await?;
        ticket.check()?;
        self.active = Some((ticket, instance));
        Ok(output)
    }
}
