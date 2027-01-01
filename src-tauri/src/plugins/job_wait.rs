//! 等待只保存原因、登记序号和计时间隔。只有登记后的事件可以继续，
//! 用户输入、待发消息和接收到的内容都不写入等待表。
use std::collections::VecDeque;

use rusqlite::{params, Connection};
use serde_json::{json, Value};

use super::{
    blocking, now, JobAction, JobSpec, JobWait, PluginError, PluginJob, PluginManager, Result,
};
use crate::plugins::AutomationEvent;

pub(super) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS plugin_job_waits(
            revision TEXT NOT NULL,
            job_id TEXT NOT NULL,
            reason TEXT NOT NULL,
            owner TEXT,
            sequence INTEGER,
            PRIMARY KEY(revision,job_id)
         ) WITHOUT ROWID;
         CREATE TRIGGER IF NOT EXISTS plugin_job_waits_remove AFTER DELETE ON plugin_jobs BEGIN
            DELETE FROM plugin_job_waits WHERE revision=OLD.revision AND job_id=OLD.job_id;
         END;
         CREATE TRIGGER IF NOT EXISTS plugin_job_waits_suspend AFTER UPDATE OF status ON plugin_jobs
         WHEN NEW.status='paused' AND OLD.status='running' BEGIN
            UPDATE plugin_job_waits SET sequence=NULL WHERE revision=OLD.revision AND job_id=OLD.job_id;
         END;
         CREATE TRIGGER IF NOT EXISTS plugin_job_waits_finish AFTER UPDATE OF status ON plugin_jobs
         WHEN NEW.status IN ('completed','cancelled') BEGIN
            DELETE FROM plugin_job_waits WHERE revision=OLD.revision AND job_id=OLD.job_id;
         END;",
    )?;
    // 旧表没有计时字段。只在首次升级时增加，不改变原任务的等待原因和登记序号。
    let has_timer = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('plugin_job_waits') WHERE name='delay_seconds')",
        [],
        |r| r.get::<_, bool>(0),
    )?;
    if !has_timer {
        db.execute_batch("ALTER TABLE plugin_job_waits ADD COLUMN delay_seconds INTEGER")?;
    }
    Ok(())
}

pub(super) fn delay(
    db: &Connection,
    revision: &str,
    job_id: &str,
    event: JobWait,
) -> Result<Option<u32>> {
    if event != JobWait::Timer {
        return Ok(None);
    }
    let seconds: u32 = db.query_row(
        "SELECT delay_seconds FROM plugin_job_waits WHERE revision=?1 AND job_id=?2 AND delay_seconds>0",
        params![revision,job_id], |r| r.get(0))?;
    Ok(Some(seconds))
}

pub(super) fn decode(reason: String) -> Result<JobWait> {
    serde_json::from_str(&reason).map_err(|_| PluginError::Storage)
}

pub(super) fn save(
    db: &Connection,
    host: &PluginManager,
    revision: &str,
    job_id: &str,
    wait: Option<JobWait>,
    listen: bool,
    delay: Option<u32>,
) -> Result<()> {
    let Some(reason) = wait else {
        db.execute(
            "DELETE FROM plugin_job_waits WHERE revision=?1 AND job_id=?2",
            params![revision, job_id],
        )?;
        return Ok(());
    };
    let stamp = if listen && reason != JobWait::Input {
        Some(host.registry.automations.arm_job()?)
    } else {
        None
    };
    db.execute(
        "INSERT OR REPLACE INTO plugin_job_waits(revision,job_id,reason,owner,sequence,delay_seconds)
         VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            revision,
            job_id,
            serde_json::to_string(&reason).map_err(|_| PluginError::Storage)?,
            stamp.map(|s| s.0),
            stamp.map(|s| s.1),
            delay,
        ],
    )?;
    Ok(())
}

pub(super) fn disarm(db: &Connection, revision: &str, job_id: &str) -> Result<()> {
    // 交出后仍保留等待原因，便于在本段失败或进程中止后提示用户重新输入或恢复监听。
    db.execute(
        "UPDATE plugin_job_waits SET owner=NULL,sequence=NULL WHERE revision=?1 AND job_id=?2",
        params![revision, job_id],
    )?;
    Ok(())
}

/// 检查点不能占掉下一次唤醒所需的缓冲区。输入至少留出一个 ASCII 字符，
/// 实际输入按 JSON 转义后的字节数在提交之前再次校验，超出时仍可编辑并重试。
pub(super) fn extra_capacity(job: &JobSpec, wait: Option<JobWait>) -> Result<usize> {
    let Some(event) = wait else {
        return Ok(0);
    };
    if !job.allows_wait(event) {
        return Err(PluginError::Denied("长任务不能等待未声明的事件".into()));
    }
    let wake = event.wake(match event {
        JobWait::Input => Some("x".into()),
        JobWait::Message => Some(String::new()),
        _ => None,
    })?;
    // 追加在已有 JSON 对象末尾，去掉一对花括号再加一个逗号。
    Ok(json!({"wake":wake}).to_string().len() - 1)
}

pub(super) enum Source {
    User(Option<String>),
    Event(JobWait),
}

pub(super) enum Begin {
    Start,
    Resume,
    Listen(JobWait),
    Wake(Value),
}

impl Source {
    pub(super) fn begin(
        self,
        action: JobAction,
        job: &JobSpec,
        old: Option<&PluginJob>,
    ) -> Result<Begin> {
        let wait = old.and_then(|r| r.wait_for);
        if wait.is_some_and(|event| !job.allows_wait(event)) {
            return Err(PluginError::Conflict);
        }
        let listening = old.is_some_and(|r| r.listening);
        match (self, action, wait) {
            (Self::User(None), JobAction::Start, None) => Ok(Begin::Start),
            (Self::User(None), JobAction::Resume, None) => Ok(Begin::Resume),
            (Self::User(text), JobAction::Resume, Some(JobWait::Input)) => {
                JobWait::Input.wake(text).map(Begin::Wake)
            }
            (Self::User(None), JobAction::Resume, Some(event)) if !listening => {
                Ok(Begin::Listen(event))
            }
            (Self::Event(signal), JobAction::Resume, Some(event))
                if listening && event == signal =>
            {
                event.wake(None).map(Begin::Wake)
            }
            _ => Err(PluginError::Conflict),
        }
    }
}

struct Ready {
    id: String,
    revision: String,
    job: String,
    attempt: String,
    event: JobWait,
}

fn ready(db: &Connection, owner: &str, events: &[(JobWait, i64)]) -> Result<Vec<Ready>> {
    let mut query = db.prepare(
        "SELECT p.id, j.revision, j.job_id, j.attempt, w.reason, w.sequence
         FROM plugin_job_waits w JOIN plugin_jobs j USING (revision,job_id)
         JOIN plugins p ON j.revision=p.revision
         WHERE w.owner=?1 AND w.sequence IS NOT NULL AND j.status IN ('paused','running')",
    )?;
    let mut rows = query.query([owner])?;
    let mut matches = Vec::new();
    while let Some(row) = rows.next()? {
        let event = decode(row.get(4)?)?;
        let since: i64 = row.get(5)?;
        if events
            .iter()
            .any(|&(kind, seq)| kind == event && seq > since)
        {
            matches.push(Ready {
                id: row.get(0)?,
                revision: row.get(1)?,
                job: row.get(2)?,
                attempt: row.get(3)?,
                event,
            });
        }
    }
    Ok(matches)
}

impl PluginManager {
    /// 自动化调度器只负责投递信号。实际重新启动沿用手动恢复事务，重新验证
    /// 等待者、授权、绑定和检查点。失去资格时不重试，也不改投其他服务。
    pub(in crate::plugins) async fn wake_jobs(&self, events: &VecDeque<(AutomationEvent, i64)>) {
        let Some(owner) = self.registry.automations.job_owner() else {
            return;
        };
        let owner = owner.to_owned();
        let triggers = events
            .iter()
            .filter_map(|(e, seq)| JobWait::from_event(*e).map(|kind| (kind, *seq)))
            .collect::<Vec<_>>();
        let db = self.registry.clone();
        let Ok(items) = blocking(move || db.with_db(|db| ready(db, &owner, &triggers))).await
        else {
            return;
        };
        let mut stopping = Vec::new();
        for item in items {
            let result = self
                .transition(
                    item.id,
                    item.revision,
                    item.job,
                    Some(item.attempt.clone()),
                    JobAction::Resume,
                    Source::Event(item.event),
                )
                .await;
            if let Ok((_, started)) = result {
                if item.event == JobWait::AppStopping {
                    stopping.extend(started);
                }
            } else {
                // 协作目标变化等错误不能每次连接时都重试。若用户已暂停、取消、
                // 手动恢复或其他窗口抢先领取，新编号和状态会阻止这里覆盖结果。
                let db = self.registry.clone();
                let _ = blocking(move || {
                    db.with_db(|db| {
                        db.execute(
                            "UPDATE plugin_jobs SET status='failed',updated_at=?2
                         WHERE attempt=?1 AND status IN ('running','paused') AND EXISTS(
                           SELECT 1 FROM plugin_job_waits w WHERE w.revision=plugin_jobs.revision
                           AND w.job_id=plugin_jobs.job_id AND w.owner IS NOT NULL AND w.sequence IS NOT NULL)",
                            params![item.attempt, now()],
                        )?;
                        super::cancel_attempt(&item.attempt);
                        Ok(())
                    })
                })
                .await;
            }
        }
        // 共用 finish_automations 的退出宽限。只等本批刚唤醒的任务，超时由
        // shutdown 取消；普通事件和历史上已经运行的监听均不阻塞事件队列。
        for task in stopping {
            let _ = task.await;
        }
    }
}
