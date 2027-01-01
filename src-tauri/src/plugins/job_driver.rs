//! 等待只保留取消票据、检查点和至多一条连接。每次真正交付前重新排队和
//! 核权；上次不确定是否已发出的消息不会进入数据库或重连队列。
use std::future::Future;

use crate::plugins::{dispatch::Dispatch, extensions::Authority, workflow::ManagedStream};
use zeroize::Zeroizing;

use super::*;

impl Worker {
    /// 桌面上一次等待可能跨过多个租约周期。续约时不能重建被等待的 Future，
    /// 尤其不能重开半读的网络帧或重复发送申请。手机不轮询写盘。
    async fn leased<T>(self: &Arc<Self>, task: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::pin!(task);
        loop {
            tokio::select! {
                biased;
                output = &mut task => return output,
                _ = tokio::time::sleep(HEARTBEAT), if !cfg!(mobile) => {
                    self.commit(|worker, db| {
                        db.execute("UPDATE plugin_jobs SET updated_at=?2 WHERE attempt=?1",
                            params![worker.attempt, now()])?;
                        Ok(())
                    }).await?;
                }
            }
        }
    }

    pub(super) async fn drive(self: &Arc<Self>, mut input: Value) -> Result<()> {
        let mut stream = None;
        if let Some((event, delay)) = self.resume_wait {
            self.listen(&mut input, event, delay, None, &mut stream)
                .await?;
        }
        loop {
            // 本段结束时先释放实例和全部预留名额，再处理检查点、定时器和连接。
            let output = self
                .leased(self.host.invoke_extension_checked(
                    &self.target,
                    ExtensionCall::Job(&self.job.id, &self.attempt),
                    input,
                    ExtensionContext::default(),
                    Some(Box::pin(self.before_guest())),
                ))
                .await?;
            let Step::Continue {
                value,
                progress,
                wait_for,
                delay,
                send,
            } = Step::parse(output.result)?
            else {
                self.commit(|worker, db| {
                    db.execute(
                        "UPDATE plugin_jobs SET status='completed',updated_at=?2,
                         progress=100,checkpoint=NULL,cost=0 WHERE attempt=?1",
                        params![worker.attempt, now()],
                    )?;
                    Ok(())
                })
                .await?;
                return Ok(());
            };
            if send.is_some() && !self.can_send {
                return Err(PluginError::Denied(
                    "只有托管的 WebSocket 服务可以发送消息".into(),
                ));
            }
            let raw = serde_json::to_string(&value).map_err(|_| workflow::bad_step())?;
            let extra = waiting::extra_capacity(&self.job, wait_for)?;
            if raw.len() + extra > self.capacity {
                return Err(PluginError::Limit("长任务检查点超过插件输入容量".into()));
            }
            // 用户输入或普通任务等待时释放整个 Worker。只有服务需要保留可取消的
            // 监听租约；记录的运行编号也保护已经排队的事件不被旧监听者交付。
            let park = self.job.service.is_some() && wait_for.is_some_and(|e| e != JobWait::Input);
            let pause = self
                .commit(move |worker, db| {
                    let cost = storage::ROW_COST + worker.job.id.len() + raw.len();
                    let paused_by_user = db.query_row(
                        "UPDATE plugin_jobs SET updated_at=?2,checkpoint=?3,cost=?4,
                     progress=COALESCE(?5,progress),
                     status=CASE status WHEN 'pausing' THEN 'paused' ELSE 'running' END
                     WHERE attempt=?1 RETURNING status='paused'",
                        params![worker.attempt, now(), raw, cost, progress],
                        |row| row.get::<_, bool>(0),
                    )?;
                    if wait_for.is_some() && !park && !paused_by_user {
                        db.execute(
                            "UPDATE plugin_jobs SET status='paused' WHERE attempt=?1",
                            [&worker.attempt],
                        )?;
                    }
                    waiting::save(
                        db,
                        &worker.host,
                        &worker.target.revision,
                        &worker.job.id,
                        wait_for,
                        !paused_by_user,
                        delay,
                    )?;
                    storage::check_quota(
                        db,
                        &worker.target.id,
                        &worker.digest,
                        &worker.target.revision,
                    )?;
                    Ok(paused_by_user || (wait_for.is_some() && !park))
                })
                .await?;
            if pause {
                return Ok(());
            }
            ACTIVE
                .lock()
                .get_mut(&self.attempt)
                .ok_or(PluginError::Cancelled)?
                .in_slice = false;
            input = self.job.input(value);
            if let Some(event) = wait_for {
                self.listen(&mut input, event, delay, send, &mut stream)
                    .await?;
            } else {
                stream = None;
                // 无等待的连续分段限制空转，避免有缺陷的插件刷盘。
                tokio::time::sleep(Duration::from_millis(if cfg!(mobile) { 250 } else { 100 }))
                    .await;
            }
        }
    }

    async fn listen(
        self: &Arc<Self>,
        input: &mut Value,
        event: JobWait,
        delay: Option<u32>,
        send: Option<Zeroizing<String>>,
        stream: &mut Option<ManagedStream>,
    ) -> Result<()> {
        if event != JobWait::Message {
            *stream = None;
        }
        let text = match event {
            JobWait::Timer => {
                let seconds = delay.ok_or(PluginError::Storage)?;
                self.leased(async {
                    tokio::time::sleep(Duration::from_secs(seconds.into())).await;
                    Ok(())
                })
                .await?;
                None
            }
            JobWait::Message => Some(
                self.leased(next_message(stream, send, || Box::pin(self.open_stream())))
                    .await?,
            ),
            // 自动化调度器消费登记时会原子轮换编号，重新读取检查点并撤销本票据。
            _ => {
                *input = Value::Null;
                return self.leased(std::future::pending::<Result<()>>()).await;
            }
        };
        input["wake"] = event.wake(text)?;
        if input.to_string().len()
            > self.capacity + self.job.input(Value::Null).to_string().len() - "null".len()
        {
            return Err(PluginError::Limit("服务消息及检查点超过插件缓冲区".into()));
        }
        // 交付前先持久撤销本次等待。从此处起发生进程中断只能由用户恢复，不能
        // 把最后一个检查点误判为尚未处理的定时器或消息。
        self.commit(|worker, db| {
            waiting::disarm(db, &worker.target.revision, &worker.job.id)?;
            db.execute(
                "UPDATE plugin_jobs SET updated_at=?2 WHERE attempt=?1",
                params![worker.attempt, now()],
            )?;
            Ok(())
        })
        .await
    }

    async fn open_stream(self: &Arc<Self>) -> Result<ManagedStream> {
        let route = self.job.route().ok_or_else(workflow::bad_step)?;
        let item = self
            .commit(|worker, db| {
                let item = active_services(db, &worker.target.id, &worker.target.revision)?;
                services::permit(db, &item, &worker.job)?;
                Ok(item)
            })
            .await?;
        // 只准备协作授权链，不占用任何实例名额；握手、读写及等待期间均复核。
        let (plan, _) = Dispatch::plan(&self.host, &item, &self.ticket, false).await?;
        if let Some(dispatch) = &plan {
            dispatch.watch_job_routes(&self.target)?;
        }
        let authority = Authority {
            registry: self.host.registry.clone(),
            target: self.target.clone(),
            kind: None,
            chain: plan.map(|dispatch| dispatch.chain.clone()),
            memory: None,
            job_attempt: Some(Arc::new(JobAttempt {
                job_id: self.job.id.clone(),
                attempt: self.attempt.clone(),
            })),
        };
        ManagedStream::open(
            self.host.registry.clone(),
            &item,
            route,
            authority,
            self.ticket.receiver(),
        )
        .await
    }
}

// 只抽出收发边界，让离线测试能准确模拟“已提交但未收到回执”和连接中断。
trait Channel {
    fn send_once(&mut self, text: &str) -> impl Future<Output = Result<()>> + Send;
    fn receive(&mut self) -> impl Future<Output = Result<Option<String>>> + Send;
}

impl Channel for ManagedStream {
    async fn send_once(&mut self, text: &str) -> Result<()> {
        self.send(text).await
    }
    async fn receive(&mut self) -> Result<Option<String>> {
        self.read().await
    }
}

async fn next_message<C: Channel, F: Future<Output = Result<C>>>(
    stream: &mut Option<C>,
    mut send: Option<Zeroizing<String>>,
    mut open: impl FnMut() -> F,
) -> Result<String> {
    let mut backoff = Duration::from_secs(1);
    loop {
        let response = async {
            if stream.is_none() {
                *stream = Some(open().await?);
            }
            let channel = stream.as_mut().ok_or(PluginError::Conflict)?;
            if let Some(text) = send.take() {
                channel.send_once(&text).await?;
            }
            channel.receive().await
        }
        .await;
        match response {
            Ok(Some(text)) => return Ok(text),
            // 只重试网络中断或 EOF。授权、存储、限额及格式错误交给用户处理。
            Ok(None) | Err(PluginError::Runtime(_)) => {
                *stream = None;
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(60));
            }
            Err(error) => return Err(error),
        }
    }
}

pub(super) enum Step {
    Done,
    Continue {
        value: Value,
        progress: Option<u8>,
        wait_for: Option<JobWait>,
        delay: Option<u32>,
        send: Option<Zeroizing<String>>,
    },
}

impl Step {
    pub(super) fn parse(result: Value) -> Result<Self> {
        let Value::Object(mut body) = result else {
            return Err(workflow::bad_step());
        };
        if body.len() == 1 && body.get("done") == Some(&Value::Bool(true)) {
            return Ok(Self::Done);
        }
        let value = body
            .remove("checkpoint")
            .filter(Value::is_object)
            .ok_or_else(workflow::bad_step)?;
        let progress = body
            .remove("progress")
            .map(|v| {
                v.as_u64()
                    .filter(|p| *p <= 100)
                    .map(|p| p as u8)
                    .ok_or_else(workflow::bad_step)
            })
            .transpose()?;
        let wait_for = body
            .remove("waitFor")
            .map(|v| JobWait::parse(v).ok_or_else(workflow::bad_step))
            .transpose()?;
        let delay = if wait_for == Some(JobWait::Timer) {
            Some(
                body.remove("delaySeconds")
                    .and_then(|v| v.as_u64())
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|n| *n > 0)
                    .ok_or_else(workflow::bad_step)?,
            )
        } else {
            None
        };
        let send = if wait_for == Some(JobWait::Message) {
            body.remove("send")
                .map(|v| match v {
                    Value::String(text) => Ok(Zeroizing::new(text)),
                    _ => Err(workflow::bad_step()),
                })
                .transpose()?
        } else {
            None
        };
        if !body.is_empty() {
            return Err(workflow::bad_step());
        }
        Ok(Self::Continue {
            value,
            progress,
            wait_for,
            delay,
            send,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestChannel<'a> {
        opens: usize,
        sends: &'a AtomicUsize,
    }

    impl Channel for TestChannel<'_> {
        async fn send_once(&mut self, text: &str) -> Result<()> {
            assert_eq!(text, "only once");
            self.sends.fetch_add(1, Ordering::SeqCst);
            Err(PluginError::Runtime("丢失回执".into()))
        }
        async fn receive(&mut self) -> Result<Option<String>> {
            match self.opens {
                1 => Ok(None),
                2 => Err(PluginError::Runtime("连接中断".into())),
                3 => Ok(Some("下一条".into())),
                _ => panic!("unexpected read"),
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn reconnect_backs_off_without_replaying_uncertain_writes() {
        let opens = AtomicUsize::new(0);
        let sends = AtomicUsize::new(0);
        let start = tokio::time::Instant::now();
        let mut stream = None;
        let text = next_message(
            &mut stream,
            Some(Zeroizing::new("only once".into())),
            || async {
                Ok(TestChannel {
                    opens: opens.fetch_add(1, Ordering::SeqCst),
                    sends: &sends,
                })
            },
        )
        .await
        .unwrap();
        assert_eq!(text, "下一条");
        assert_eq!(sends.load(Ordering::SeqCst), 1);
        assert_eq!(opens.load(Ordering::SeqCst), 4);
        assert!(start.elapsed() >= Duration::from_secs(7));
        assert!(stream.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn revocation_during_backoff_prevents_a_second_handshake() {
        let execution = Execution::with_slots(2);
        let ticket = execution.start("test:listen".into(), None).unwrap();
        let mut stream: Option<TestChannel<'_>> = None;
        let opens = AtomicUsize::new(0);
        let task = ticket.wait(next_message(&mut stream, None, || {
            opens.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Err(PluginError::Runtime("已断开".into())))
        }));
        let cancel = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(execution.cancel("test:listen"));
        };
        let (result, ()) = tokio::join!(task, cancel);
        assert!(matches!(result, Err(PluginError::Cancelled)));
        assert_eq!(opens.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn denied_or_cancelled_connections_do_not_retry() {
        for error in [
            PluginError::Cancelled,
            PluginError::Denied("未授权".into()),
            PluginError::Conflict,
        ] {
            let mut stream: Option<TestChannel<'_>> = None;
            let start = tokio::time::Instant::now();
            let mut error = Some(error);
            let result = next_message(&mut stream, None, || {
                std::future::ready(Err(error.take().expect("must not reconnect")))
            })
            .await;
            assert!(result.is_err());
            assert!(start.elapsed().is_zero());
            assert!(error.is_none());
        }
    }
}
