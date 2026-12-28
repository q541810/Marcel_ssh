//! 建连分为 SSH 登录和 SFTP 家目录确认。停止信号只中断建连，不打断文件提交或进度记账。

use super::*;

pub(super) fn stopping() -> StorageError {
    StorageError::Other("正在停止同步。".into())
}

fn timed_out() -> StorageError {
    StorageError::Network(format!(
        "连接 SFTP 服务器超时（{} 秒），请检查服务器是否在线、网络是否通畅。",
        CONNECT_TIMEOUT.as_secs()
    ))
}

impl Inner {
    pub(super) async fn connect(
        &self,
        mut stop: watch::Receiver<usize>,
    ) -> Result<(String, String), StorageError> {
        // 等锁期间也可能已收到停止命令，优先检查当前值，不能只等下一次变更。
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        let sid = tokio::select! {
            biased;
            _ = stop.wait_for(|n| *n != 0) => return Err(stopping()),
            _ = tokio::time::sleep_until(deadline) => return Err(timed_out()),
            result = self.connector.connect(&self.connection_id) => result.map_err(map_connect_error)?,
        };
        // 已经登记了无头会话。确认家目录时被停止或超时也要从 SSH 管理器摘掉它。
        let home = tokio::select! {
            biased;
            _ = stop.wait_for(|n| *n != 0) => Err(stopping()),
            _ = tokio::time::sleep_until(deadline) => Err(timed_out()),
            result = self.home(&sid) => result,
        };
        match home {
            Ok(home) => Ok((sid, home)),
            Err(e) => {
                self.ssh.disconnect_headless(&sid).await;
                Err(e)
            }
        }
    }

    async fn home(&self, sid: &str) -> Result<String, StorageError> {
        match self
            .ssh
            .with_shared_sftp(sid, |sftp| async move { sftp.canonicalize(".").await })
            .await
        {
            Ok(Ok(home)) => Ok(home),
            Ok(Err(e)) => Err(match sftp_fail(e, "读取家目录") {
                Fail::Dead(m) => StorageError::Network(format!("与 SFTP 服务器的连接中断了：{m}")),
                Fail::Err(e) => e,
            }),
            Err(e) => Err(StorageError::Other(format!(
                "这台服务器没有开启 SFTP 服务，或者账号不允许使用 SFTP，无法用来同步。（{}）",
                match e {
                    AppError::Ssh(m) => m,
                    other => other.to_string(),
                }
            ))),
        }
    }
}
