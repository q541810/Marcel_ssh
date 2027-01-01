//! 持续服务的连接只属于当前任务及其运行编号。任务管理器负责等待和重连；
//! 这里只响应单次读写，不持有插件实例、运行名额、待发消息或后台读任务。
use std::future::Future;
use std::sync::Arc;

use tokio::sync::watch;
use tokio::time::{sleep, timeout, Duration};

use super::{
    active, http, send_text, timed_out, Authority, Budget, Connection, PluginError, Result,
    StatusCode, StreamError, StreamResult, Transport, Workflow, IO_TIMEOUT,
};
use crate::plugins::manager::blocking;
use crate::plugins::registry::{active_services, Registry};
use crate::plugins::{Installed, ServiceRoute, ACCOUNT_USE, STORAGE_LOCAL};

#[cfg(test)]
#[path = "managed_tests.rs"]
mod tests;

// 任务驱动只对 Runtime 和 EOF 退避重连。连接前的本机错误不能冒充断线。
fn terminal(error: PluginError) -> PluginError {
    match error {
        PluginError::Runtime(reason) => PluginError::Invalid(reason),
        other => other,
    }
}

impl StreamError {
    fn managed(self) -> PluginError {
        match self {
            Self::Interrupted(error) => error,
            Self::Fatal(error) => terminal(error),
            Self::Rejected(status @ (StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) => {
                PluginError::Denied(http::status_message(status))
            }
            Self::Rejected(status) => PluginError::Invalid(http::status_message(status)),
        }
    }
}

/// 从同一修订的有效清单和本机授权取得，不接受插件提供的地址、头或参数。
#[derive(PartialEq, Eq)]
struct Binding {
    digest: String,
    account: Option<String>,
    route: ServiceRoute,
    capacity: usize,
}

impl Binding {
    fn resolve(item: &Installed, authority: &Authority, route: &str) -> Result<Self> {
        if !item.services_available()
            || item.manifest.id != authority.target.id
            || item.revision != authority.target.revision
        {
            return Err(PluginError::Conflict);
        }
        let attempt = authority
            .job_attempt
            .as_ref()
            .ok_or(PluginError::Conflict)?;
        let services = item
            .manifest
            .services
            .as_ref()
            .ok_or(PluginError::Conflict)?;
        let state = item.services.as_ref().ok_or(PluginError::Conflict)?;
        let granted = |name: &str| item.grants.iter().any(|grant| grant == name);
        // 路由形状由清单的 check_jobs 校验。光有网络权限不能把其他路由改为常驻连接。
        let allowed = services.jobs.iter().any(|job| {
            job.id == attempt.job_id && job.route() == Some(route) && granted(&job.permission())
        });
        if !allowed || !granted(STORAGE_LOCAL) {
            return Err(PluginError::Denied("当前任务未获准托管这条网络路由".into()));
        }
        let route = services
            .routes
            .iter()
            .find(|r| r.id == route && granted(&r.permission()))
            .ok_or_else(|| PluginError::Denied("后台服务未获准使用这条网络路由".into()))?;
        if route.use_account
            && (!granted(ACCOUNT_USE)
                || !state
                    .accounts
                    .iter()
                    .any(|a| Some(&a.id) == state.active_account.as_ref() && !a.needs_login))
        {
            return Err(PluginError::Denied(
                "后台服务需要有效的插件账号，请先选择账号或重新登录".into(),
            ));
        }
        Ok(Self {
            digest: item.digest.clone(),
            account: state.active_account.clone(),
            route: route.clone(),
            capacity: item.manifest.buffer_bytes as usize,
        })
    }
}

struct Access {
    authority: Authority,
    binding: Arc<Binding>,
    cancel: watch::Receiver<bool>,
}

impl Access {
    async fn verify(&self) -> Result<()> {
        active(&self.cancel)?;
        let authority = self.authority.clone();
        let binding = self.binding.clone();
        blocking(move || {
            authority.registry.with_db(|db| {
                let tx = db.transaction()?;
                authority.check(&tx)?;
                // 账号可能在另一条请求收到 401 后失效，不能仅比较插件修订。
                let target = &authority.target;
                let current = active_services(&tx, &target.id, &target.revision)?;
                if Binding::resolve(&current, &authority, &binding.route.id)? != *binding {
                    return Err(PluginError::Conflict);
                }
                tx.commit()?;
                Ok(())
            })
        })
        .await?;
        active(&self.cancel)
    }

    /// 空闲监听没有总时限。中途复核不能重新创建网络 future，否则会丢掉半行或重发。
    async fn guard<T>(&self, operation: impl Future<Output = StreamResult<T>>) -> Result<T> {
        let mut stop = self.cancel.clone();
        let run = async {
            self.verify().await?;
            tokio::pin!(operation);
            let output = loop {
                tokio::select! {
                    biased;
                    _ = sleep(Duration::from_secs(1)) => self.verify().await?,
                    result = &mut operation => break result?,
                }
            };
            self.verify().await?;
            Ok::<_, StreamError>(output)
        };
        tokio::select! {
            biased;
            _ = stop.wait_for(|cancelled| *cancelled) => Err(PluginError::Cancelled),
            result = run => result.map_err(StreamError::managed),
        }
    }
}

pub(in crate::plugins) struct ManagedStream {
    access: Access,
    connection: Option<Box<Connection>>,
}

impl ManagedStream {
    pub(in crate::plugins) async fn open(
        registry: Arc<Registry>,
        item: &Installed,
        route: &str,
        authority: Authority,
        cancel: watch::Receiver<bool>,
    ) -> Result<Self> {
        active(&cancel)?;
        if !Arc::ptr_eq(&registry, &authority.registry) {
            return Err(PluginError::Conflict);
        }
        let access = Access {
            binding: Arc::new(Binding::resolve(item, &authority, route)?),
            authority,
            cancel,
        };
        // 从持久等待恢复时可能尚未加载插件实例。只在每次新建连接前核对整包；
        // package 自行取库锁，不能放入每秒复核的事务，也不能等到读取凭据之后。
        let current = item.clone();
        let workflow = blocking(move || {
            let pkg = registry.package(&current.manifest.id, &current.revision, false)?;
            if pkg.manifest != current.manifest || pkg.digest != current.digest {
                return Err(PluginError::Conflict);
            }
            Workflow::new(registry, &current)
        })
        .await
        .map_err(terminal)?;
        let opening = super::open(
            &workflow,
            http::Http::fixed(route),
            &access.cancel,
            access.verify(),
        );
        let (connection, _) = access.guard(opening).await?;
        Ok(Self {
            access,
            connection: Some(connection),
        })
    }

    /// HTTP 只交付一行（保留原换行），WebSocket 只交付一个文本消息。暂停读取
    /// 即对传输层施加背压。取消、失败或调用方丢弃 future 都不能复用残缺的连接。
    pub(in crate::plugins) async fn read(&mut self) -> Result<Option<String>> {
        let mut connection = self.connection.take().ok_or(PluginError::Conflict)?;
        let mut budget = Budget {
            one_line: true,
            ..Budget::default()
        };
        let message = self
            .access
            .guard(connection.read(&mut budget, self.access.binding.capacity))
            .await?;
        let Some(mut text) = message else {
            return Ok(None);
        };
        self.connection = Some(connection);
        Ok(Some(std::mem::take(&mut *text)))
    }

    /// 只在同一条 WebSocket 上尝试一次。写到一半中断时无法判断对端是否已收到。
    pub(in crate::plugins) async fn send(&mut self, text: &str) -> Result<()> {
        let mut connection = self.connection.take().ok_or(PluginError::Conflict)?;
        let Transport::Socket { socket } = &mut connection.transport else {
            return Err(PluginError::Denied(
                "后台服务只能通过 WebSocket 发送文字".into(),
            ));
        };
        if text.len() > self.access.binding.capacity {
            return Err(super::too_long());
        }
        self.access
            .guard(async {
                timeout(IO_TIMEOUT, send_text(socket, text.to_owned()))
                    .await
                    .map_err(|_| StreamError::Interrupted(timed_out()))?
            })
            .await?;
        self.connection = Some(connection);
        Ok(())
    }
}
