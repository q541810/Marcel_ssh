//! 增量的临时文件可以同时写。旧客户端按最大的可见序号推进游标，正式文件只能逐个发布。

use std::collections::VecDeque;

use futures::future::join_all;

use super::*;

impl Inner {
    /// 普通 put 和增量暂存共用同一条写入路径。返回值只指向已确认关闭的隐藏文件。
    pub(super) async fn stage_file(
        &self,
        session: &Session,
        sftp: &SftpSession,
        target: &str,
        bytes: &[u8],
    ) -> Result<String, Fail> {
        let tmp = sidecar(target, "sync")?;
        let flags = OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE;
        let (permit, mut file) = match session.open_file(sftp, &tmp, flags).await {
            Ok(f) => f,
            Err(e) if is_no_such_file(&e) => {
                // 同批首写可能都遇到缺目录。只让一个请求建目录，其余复用已确认的父目录。
                let parent = target.rsplit_once('/').map(|(p, _)| p).unwrap_or("/");
                {
                    let _creating = session.files.write().await;
                    self.ensure_dirs(session, parent).await?;
                }
                session
                    .open_file(sftp, &tmp, flags)
                    .await
                    .map_err(|e| sftp_fail(e, "写入文件"))?
            }
            Err(e) => return Err(sftp_fail(e, "写入文件")),
        };
        // 即便写入失败也要等关闭确认，才能重用文件名、回收句柄名额。
        let written = file.write_all(bytes).await;
        let closed = file.shutdown().await;
        drop(file);
        drop(permit);
        if let Err(e) = written.and(closed) {
            let _ = sftp.remove_file(&tmp).await;
            return Err(io_fail(e, "写入文件"));
        }
        Ok(tmp)
    }

    async fn stage_window(
        &self,
        session: Arc<Session>,
        files: &[(String, Vec<u8>)],
    ) -> Result<StagedWindow, Fail> {
        let sftp = self.body_channel(&session).await?;
        // join_all 保持传入顺序，且任意一段失败也不会丢弃已发出 OPEN 的其它写入。
        let mut writes = Vec::with_capacity(files.len());
        for (rel, bytes) in files {
            let target = join_abs(&session.root, rel);
            let session = &session;
            let sftp = &sftp;
            writes.push(async move {
                let tmp = self.stage_file(session, sftp, &target, bytes).await?;
                Ok::<_, Fail>((tmp, target))
            });
        }
        let results = join_all(writes).await;
        let mut window = StagedWindow {
            sftp,
            session,
            pending: VecDeque::new(),
        };
        let mut failure = None;
        for result in results {
            match result {
                Ok(file) => window.pending.push_back(file),
                Err(e) => {
                    failure.get_or_insert(e);
                }
            }
        }
        if let Some(e) = failure {
            window.discard().await;
            return Err(e);
        }
        Ok(window)
    }
}

struct StagedWindow {
    sftp: Arc<SftpSession>,
    session: Arc<Session>,
    /// 每次只在收到改名成功的回执之后移除队首。
    pending: VecDeque<(String, String)>,
}

impl StagedWindow {
    async fn discard(&mut self) {
        let _ = join_all(
            self.pending
                .iter()
                .map(|(tmp, _)| self.sftp.remove_file(tmp)),
        )
        .await;
        self.pending.clear();
    }
}

impl Drop for StagedWindow {
    fn drop(&mut self) {
        // 等待暂存或提交的调用方被取消时，尽力收走剩余临时文件。绝不删除正式路径。
        if !self.pending.is_empty() {
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                let sftp = self.sftp.clone();
                let pending = std::mem::take(&mut self.pending);
                runtime.spawn(async move {
                    for (tmp, _) in pending {
                        let _ = sftp.remove_file(tmp).await;
                    }
                });
            }
        }
    }
}

impl SftpStorage {
    pub(super) async fn publish_segments(
        &self,
        mut files: Vec<(String, Vec<u8>)>,
        before_publish: &mut (dyn FnMut() -> Result<(), AppError> + Send),
    ) -> Result<(), AppError> {
        if let [(path, bytes)] = files.as_slice() {
            before_publish()?;
            self.put(path, bytes).await?;
            return Ok(());
        }
        for (path, _) in &mut files {
            *path = rel_segments(path)?.join("/");
            if path.is_empty() {
                return Err(StorageError::Other("同步路径不能为空".into()).into());
            }
        }
        // 暂存阶段还没有任何文件对读端可见，连接失效可照常重试。单独的任务保证
        // 调用方被取消时，已经发出的写入也能等到 CLOSE，且任务本身不能发布文件。
        let _flight = InFlight::new(&self.inner);
        let inner = self.inner.clone();
        let mut window =
            tokio::spawn(async move { inner.run(|s| inner.stage_window(s, &files)).await })
                .await
                .map_err(|_| AppError::Other("同步暂存任务意外中断。".into()))??;
        while let Some((tmp, target)) = window.pending.front() {
            if let Err(e) = before_publish() {
                window.discard().await;
                return Err(e);
            }
            // 序号已经持久化。改名回执丢失时不能重试整批，也不能越过这一段。
            if let Err(error) = commit_replace(&window.sftp, tmp, target).await {
                window.discard().await;
                return Err(match error {
                    Fail::Err(e) => e,
                    Fail::Dead(msg) => {
                        self.inner.drop_session(&window.session.id, None).await;
                        StorageError::Network(format!("与 SFTP 服务器的连接中断了：{msg}"))
                    }
                }
                .into());
            }
            window.pending.pop_front();
        }
        self.inner.touch().await;
        Ok(())
    }
}
