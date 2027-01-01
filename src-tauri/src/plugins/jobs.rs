//! 每个入口最多保留一条记录。一次运行占用独立编号。只有用户主动开始、恢复
//! 或本次启动后已登记的事件才可继续。重启后不自动重放检查点和事件。
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use rusqlite::{params, Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::OnceCell;
use uuid::Uuid;

use super::exchange::{self, ExchangeRoute};
use super::execution::{Execution, Target, Ticket};
use super::manager::blocking;
use super::package::JobWait;
use super::registry::active_services;
use super::{
    package, storage, workflow, ExtensionCall, ExtensionContext, ExtensionTarget, Installed,
    JobSpec, PluginError, PluginManager, Result, STORAGE_LOCAL,
};

#[cfg(test)]
#[path = "job_tests.rs"]
mod tests;
#[path = "job_wait.rs"]
mod waiting;
use waiting::{Begin, Source};

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum JobAction {
    Start,
    Pause,
    Resume,
    Cancel,
    Clear,
}

/// 状态由宿主产生。不要把检查点、外部响应或插件返回的文案带到管理页。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginJob {
    job_id: String,
    attempt: String,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<u8>,
    updated_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    wait_for: Option<JobWait>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    listening: bool,
    // 桌面进程可能并存，也可能已经退出。只说明登记属于别的窗口，不推断它是否存活。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    other_listener: bool,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub(super) fn init(db: &Connection) -> Result<()> {
    // 每次换包、改权、停用、更新设置、切换账号或清除数据都换修订。
    // 触发器覆盖旧版或其他进程发起的变更，连可回退包也不能恢复旧任务。
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS plugin_jobs(
            revision TEXT NOT NULL,
            job_id TEXT NOT NULL,
            attempt TEXT NOT NULL UNIQUE,
            status TEXT NOT NULL CHECK(status IN
               ('running','pausing','paused','interrupted','failed','completed','cancelled')),
            owner INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            bindings TEXT NOT NULL,
            progress INTEGER CHECK(progress BETWEEN 0 AND 100),
            checkpoint TEXT,
            cost INTEGER NOT NULL DEFAULT 0 CHECK(cost>=0),
            PRIMARY KEY(revision, job_id)
         ) WITHOUT ROWID;
         CREATE TRIGGER IF NOT EXISTS plugin_jobs_remove AFTER DELETE ON plugins BEGIN
            DELETE FROM plugin_jobs WHERE revision=OLD.revision;
         END;
         CREATE TRIGGER IF NOT EXISTS plugin_jobs_revoke AFTER UPDATE OF revision ON plugins
         WHEN NEW.revision<>OLD.revision BEGIN
            DELETE FROM plugin_jobs WHERE revision=OLD.revision;
         END;",
    )?;
    waiting::init(db)
}

pub(super) struct JobAttempt {
    pub(super) job_id: String,
    pub(super) attempt: String,
}

/// 根调用和嵌套调用在每次服务步骤前都查。其他进程取消、清除或重新开始
/// 后，即使当前实例尚未收到进程内信号，也不能继续动用宿主能力。
pub(super) fn verify(
    db: &Connection,
    target: &ExtensionTarget,
    job_id: &str,
    attempt: &str,
) -> Result<()> {
    let valid = db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM plugin_jobs WHERE revision=?1
             AND job_id=?2 AND attempt=?3 AND status IN ('running','pausing'))",
        )?
        .query_row(params![target.revision, job_id, attempt], |row| {
            row.get::<_, bool>(0)
        })?;
    if !valid {
        return Err(PluginError::Cancelled);
    }
    Ok(())
}

fn granted(item: &Installed) -> impl Iterator<Item = &JobSpec> {
    let permissions: HashSet<_> = item.grants.iter().map(String::as_str).collect();
    let enabled = item.services_available() && permissions.contains(STORAGE_LOCAL);
    item.manifest
        .services
        .iter()
        .flat_map(|s| &s.jobs)
        .filter(move |job| enabled && permissions.contains(job.permission().as_str()))
}

impl Installed {
    pub(super) fn has_job_summary(&self) -> bool {
        granted(self).next().is_some()
    }
}

// 同一进程内不同管理器也共用取消入口。弱引用不会让退出中的应用或已完成的任务常驻。
struct Active {
    execution: Weak<Execution>,
    // 仅在上次检查点已提交且尚未向插件交付下一段时允许立即暂停。
    in_slice: bool,
}
static ACTIVE: LazyLock<Mutex<HashMap<String, Active>>> = LazyLock::new(Mutex::default);
const HEARTBEAT: Duration = Duration::from_secs(5);
const EXPIRES_MS: u64 = 15_000;

fn recover(db: &Connection, revision: &str) -> Result<()> {
    let time = now();
    let mut abandoned = Vec::new();
    let mut statement = db.prepare(
        "SELECT attempt,owner,updated_at FROM plugin_jobs WHERE revision=?1
         AND status IN ('running','pausing')",
    )?;
    let mut rows = statement.query([revision])?;
    while let Some(row) = rows.next()? {
        let attempt: String = row.get(0)?;
        let owner: u32 = row.get(1)?;
        // 桌面开发版和正式版可能共用插件库。短时没有本地票据不能抢走另一个进程的任务。
        let live = if owner == std::process::id() {
            ACTIVE.lock().contains_key(&attempt)
        } else {
            !cfg!(mobile) && time.abs_diff(row.get::<_, i64>(2)?) <= EXPIRES_MS
        };
        if !live {
            abandoned.push(attempt);
        }
    }
    for attempt in abandoned {
        db.execute(
            "UPDATE plugin_jobs SET status='interrupted',updated_at=?2 WHERE attempt=?1",
            params![attempt, time],
        )?;
    }
    Ok(())
}

fn list(db: &Connection, item: &Installed, owner: Option<&str>) -> Result<Vec<PluginJob>> {
    let allowed: HashSet<_> = granted(item).map(|job| job.id.as_str()).collect();
    let mut statement = db.prepare(
        "SELECT j.job_id,j.attempt,j.status,j.progress,j.updated_at,w.reason,
             COALESCE(w.owner=?2 AND j.status='paused',0),
             w.owner IS NOT NULL AND w.owner IS NOT ?2 AND j.status='paused'
         FROM plugin_jobs j LEFT JOIN plugin_job_waits w
         ON w.revision=j.revision AND w.job_id=j.job_id
         AND j.status IN ('paused','failed','interrupted')
         WHERE j.revision=?1 ORDER BY j.job_id",
    )?;
    let mut rows = statement.query(params![item.revision, owner])?;
    let mut jobs = Vec::new();
    while let Some(row) = rows.next()? {
        let job_id: String = row.get(0)?;
        if !allowed.contains(job_id.as_str()) {
            continue;
        }
        jobs.push(PluginJob {
            job_id,
            attempt: row.get(1)?,
            status: row.get(2)?,
            progress: row.get(3)?,
            updated_at: row.get(4)?,
            wait_for: row
                .get::<_, Option<String>>(5)?
                .map(waiting::decode)
                .transpose()?,
            listening: row.get(6)?,
            other_listener: !cfg!(mobile) && row.get(7)?,
        });
    }
    Ok(jobs)
}

impl PluginManager {
    pub async fn jobs(&self, id: String, revision: String) -> Result<Vec<PluginJob>> {
        let registry = self.registry.clone();
        blocking(move || {
            registry.with_db(|db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let item = active_services(&tx, &id, &revision)?;
                recover(&tx, &revision)?;
                let jobs = list(&tx, &item, registry.automations.job_owner())?;
                tx.commit()?;
                Ok(jobs)
            })
        })
        .await
    }

    pub async fn change_job(
        &self,
        id: String,
        revision: String,
        job_id: String,
        attempt: Option<String>,
        action: JobAction,
        input: Option<String>,
    ) -> Result<Vec<PluginJob>> {
        if input.is_some() && action != JobAction::Resume {
            return Err(PluginError::Invalid(
                "只有等待输入的任务才能接收文字".into(),
            ));
        }
        self.transition(id, revision, job_id, attempt, action, Source::User(input))
            .await
    }

    async fn transition(
        &self,
        id: String,
        revision: String,
        job_id: String,
        attempt: Option<String>,
        action: JobAction,
        source: Source,
    ) -> Result<Vec<PluginJob>> {
        let host = self.clone();
        let runtime = tokio::runtime::Handle::current();
        blocking(move || host.registry.with_db(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let item = active_services(&tx, &id, &revision)?;
            let job = granted(&item).find(|job| job.id == job_id)
                .ok_or_else(|| PluginError::Denied("请先允许本机存储并授权这项长任务".into()))?;
            recover(&tx, &revision)?;
            let records = list(&tx, &item, host.registry.automations.job_owner())?;
            let old = records.iter().find(|row| row.job_id == job_id);
            if old.map(|row| &row.attempt) != attempt.as_ref() {
                return Err(PluginError::Conflict);
            }
            let status = old.map(|row| row.status.as_str());
            let mut start = None;
            let mut stop = false;
            match (action, status) {
                (JobAction::Start, None | Some("completed" | "cancelled"))
                | (JobAction::Resume, Some("paused" | "interrupted" | "failed")) => {
                    let begin = source.begin(action, job, old)?;
                    start = Worker::claim(host.clone(), &tx, &item, job, begin)?;
                }
                (JobAction::Pause, Some("paused")) if old.is_some_and(|row| row.listening || row.other_listener) => {
                    // 轮换编号，已排队的唤醒和上一个窗口的继续请求都应失效。
                    tx.execute(
                        "UPDATE plugin_jobs SET updated_at=?2,attempt=?3 WHERE attempt=?1",
                        params![attempt, now(), Uuid::new_v4().to_string()],
                    )?;
                    waiting::disarm(&tx, &revision, &job_id)?;
                }
                (JobAction::Pause, Some("running")) => {
                    // 与 before_guest 持有同一库的写事务。排队中的本机任务可
                    // 直接退出队列，不必等另一个长任务交回手机上唯一的后台名额。
                    stop = attempt.as_ref().is_some_and(|key| {
                        ACTIVE.lock().get(key).is_some_and(|state| !state.in_slice)
                    });
                    let state = if stop { "paused" } else { "pausing" };
                    tx.execute(
                        "UPDATE plugin_jobs SET status=?3,updated_at=?2 WHERE attempt=?1",
                        params![attempt, now(), state],
                    )?;
                }
                (JobAction::Cancel, Some("running" | "pausing" | "paused" | "interrupted" | "failed")) => {
                    stop = true;
                    tx.execute(
                        "UPDATE plugin_jobs SET status='cancelled',updated_at=?2,checkpoint=NULL,cost=0
                         WHERE attempt=?1",
                        params![attempt, now()],
                    )?;
                }
                (JobAction::Clear, Some("paused" | "interrupted" | "failed" | "completed" | "cancelled")) => {
                    tx.execute("DELETE FROM plugin_jobs WHERE attempt=?1", [&attempt])?;
                }
                _ => return Err(PluginError::Conflict),
            }
            let jobs = list(&tx, &item, host.registry.automations.job_owner())?;
            tx.commit()?;
            if let Some((worker, input)) = start {
                runtime.spawn(worker.run(input));
            } else if stop {
                if let Some(key) = attempt {
                    let owner = ACTIVE.lock().get(&key).and_then(|state| state.execution.upgrade());
                    if let Some(owner) = owner {
                        owner.cancel(&format!("job:{key}"));
                    }
                }
            }
            Ok(jobs)
        })).await
    }
}

struct Worker {
    host: PluginManager,
    ticket: Ticket,
    target: ExtensionTarget,
    job: JobSpec,
    attempt: String,
    digest: String,
    routes: Vec<ExchangeRoute>,
    capacity: usize,
}

impl Drop for Worker {
    fn drop(&mut self) {
        ACTIVE.lock().remove(&self.attempt);
    }
}

impl Worker {
    /// 取得本次协作快照、核对恢复条件、登记取消和占用运行编号都在同一短事务。
    /// 事务提交之前不启动插件；挂起和恢复之间选择了其他提供方也不能接手旧数据。
    fn claim(
        mut host: PluginManager,
        db: &Connection,
        item: &Installed,
        job: &JobSpec,
        begin: Begin,
    ) -> Result<Option<(Arc<Self>, Value)>> {
        let target = ExtensionTarget::from(item);
        let spec = item
            .manifest
            .services
            .as_ref()
            .ok_or(PluginError::Conflict)?;
        let state = item.services.as_ref().ok_or(PluginError::Conflict)?;
        let mut available = None;
        let mut routes = Vec::new();
        if spec.has_contracts() {
            let snapshot = exchange::snapshot(db, None)?;
            routes = snapshot.job_routes(&target)?;
            if !spec.requires.is_empty() {
                available = Some(snapshot.available(&target.id, &target.revision)?);
            }
            host.exchange = Some(Arc::new(OnceCell::new_with(Some(snapshot))));
        }
        let bindings = routes
            .iter()
            .map(|route| {
                (
                    route.selection.as_str(),
                    route.source().revision,
                    &route.target.revision,
                )
            })
            .collect::<Vec<_>>();
        let bindings =
            package::digest(&serde_json::to_vec(&bindings).map_err(|_| PluginError::Storage)?);
        let envelope = workflow::initial_input(
            &state.settings,
            state.active_account.as_deref(),
            &item.grants,
            job.input(Value::Null),
            available.as_deref(),
        )?;
        let capacity = (item.manifest.buffer_bytes as usize)
            .checked_sub(envelope.len())
            .ok_or_else(|| PluginError::Limit("长任务输入超过插件缓冲区".into()))?
            + "null".len();
        let attempt = Uuid::new_v4().to_string();
        let owner = std::process::id();
        let checkpoint = if !matches!(begin, Begin::Start) {
            let (saved, previous): (Option<String>, String) = db.query_row(
                "SELECT checkpoint,bindings FROM plugin_jobs WHERE revision=?1 AND job_id=?2",
                params![target.revision, job.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if previous != bindings {
                return Err(PluginError::Denied(
                    "长任务的协作插件或授权已更改，请取消后重新开始".into(),
                ));
            }
            let value = match saved {
                None => Value::Null,
                Some(raw) if raw.len() <= capacity => serde_json::from_str::<Value>(&raw)
                    .ok()
                    .filter(Value::is_object)
                    .ok_or(PluginError::Storage)?,
                Some(_) => return Err(PluginError::Storage),
            };
            if let Begin::Listen(wait) = begin {
                // 用户只恢复监听，绝不把「恢复」伪造成实际连接或文件事件。
                db.execute(
                    "UPDATE plugin_jobs SET attempt=?3,status='paused',owner=?4,updated_at=?5
                     WHERE revision=?1 AND job_id=?2",
                    params![target.revision, job.id, attempt, owner, now()],
                )?;
                waiting::save(db, &host, &target.revision, &job.id, Some(wait), true)?;
                return Ok(None);
            }
            waiting::disarm(db, &target.revision, &job.id)?;
            db.execute(
                "UPDATE plugin_jobs SET attempt=?3,status='running',owner=?4,updated_at=?5
                 WHERE revision=?1 AND job_id=?2",
                params![target.revision, job.id, attempt, owner, now()],
            )?;
            value
        } else {
            db.execute(
                "INSERT INTO plugin_jobs(revision,job_id,attempt,status,owner,updated_at,bindings)
                 VALUES(?1,?2,?3,'running',?4,?5,?6)
                 ON CONFLICT(revision,job_id) DO UPDATE SET
                    attempt=excluded.attempt,status='running',owner=excluded.owner,
                    updated_at=excluded.updated_at,bindings=excluded.bindings,
                    progress=NULL,checkpoint=NULL,cost=0",
                params![target.revision, job.id, attempt, owner, now(), bindings],
            )?;
            Value::Null
        };
        let mut input = job.input(checkpoint);
        if let Begin::Wake(wake) = begin {
            input["wake"] = wake;
            if input.to_string().len()
                > capacity + job.input(Value::Null).to_string().len() - "null".len()
            {
                return Err(PluginError::Limit(
                    "继续任务的输入超过插件容量，请缩短文字".into(),
                ));
            }
        }
        let ticket = host
            .execution
            .start(format!("job:{attempt}"), Some(Target::from(&target)))?;
        if !routes.is_empty() {
            let watch = ticket.watch_list()?;
            let mut observed = watch.lock();
            for route in &routes {
                observed.extend([
                    Target::from(&route.source()),
                    Target::from(&route.target),
                    Target {
                        id: route.scope(),
                        revision: route.selection.clone(),
                    },
                ]);
            }
        }
        ACTIVE.lock().insert(
            attempt.clone(),
            Active {
                execution: Arc::downgrade(&host.execution),
                in_slice: false,
            },
        );
        let worker = Arc::new(Self {
            host,
            ticket,
            target,
            job: job.clone(),
            attempt,
            digest: item.digest.clone(),
            routes,
            capacity,
        });
        Ok(Some((worker, input)))
    }

    /// 排队、执行插件、等待网络、处理跨插件步骤时均可取消。
    /// 关机或取消若恰好遇到阻塞写入，由事务中的运行编号复核决定先后。
    async fn run(self: Arc<Self>, input: Value) {
        let result = self.ticket.wait(self.drive(input)).await;
        if result.is_ok() {
            return;
        }
        let _ = blocking(move || {
            self.host.registry.with_db(|db| {
                let status = if self.ticket.cancelled() {
                    "interrupted"
                } else {
                    "failed"
                };
                // 只保留上一次已提交的检查点。失败原文可能含业务数据，绝不记录。
                db.execute(
                    "UPDATE plugin_jobs SET status=?2,updated_at=?3 WHERE attempt=?1
                 AND status IN ('running','pausing')",
                    params![self.attempt, status, now()],
                )?;
                Ok(())
            })
        })
        .await;
    }

    async fn commit<T: Send + 'static>(
        self: &Arc<Self>,
        apply: impl FnOnce(&Self, &Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let worker = self.clone();
        blocking(move || {
            worker.host.registry.with_db(|db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                worker.ticket.check()?;
                verify(&tx, &worker.target, &worker.job.id, &worker.attempt)?;
                for route in &worker.routes {
                    route.check(&tx)?;
                }
                let value = apply(&worker, &tx)?;
                worker.ticket.check()?;
                tx.commit()?;
                Ok(value)
            })
        })
        .await
    }

    /// 若在等名额期间按下暂停，在首次调用前就停，不再多做一次外部操作。
    async fn before_guest(self: &Arc<Self>) -> Result<()> {
        let paused = self
            .commit(|worker, db| {
                let paused = db.execute(
                    "UPDATE plugin_jobs SET status='paused',updated_at=?2
                 WHERE attempt=?1 AND status='pausing'",
                    params![worker.attempt, now()],
                )? == 1;
                if !paused {
                    ACTIVE
                        .lock()
                        .get_mut(&worker.attempt)
                        .ok_or(PluginError::Cancelled)?
                        .in_slice = true;
                }
                Ok(paused)
            })
            .await?;
        if paused {
            return Err(PluginError::Cancelled);
        }
        Ok(())
    }

    async fn drive(self: &Arc<Self>, mut input: Value) -> Result<()> {
        loop {
            let task = self.host.invoke_extension_checked(
                &self.target,
                ExtensionCall::Job(&self.job.id, &self.attempt),
                input,
                ExtensionContext::default(),
                Some(Box::pin(self.before_guest())),
            );
            tokio::pin!(task);
            let output = loop {
                tokio::select! {
                    biased;
                    output = &mut task => break output?,
                    // 只有桌面跨进程且单次等待较久时才需额外续期。手机不做定时写盘。
                    _ = tokio::time::sleep(HEARTBEAT), if !cfg!(mobile) => {
                        self.commit(|worker, db| {
                            db.execute("UPDATE plugin_jobs SET updated_at=?2 WHERE attempt=?1",
                                params![worker.attempt, now()])?;
                            Ok(())
                        }).await?;
                    }
                }
            };
            match Step::parse(output.result)? {
                Step::Done => {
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
                }
                Step::Continue {
                    value,
                    progress,
                    wait_for,
                } => {
                    let raw = serde_json::to_string(&value).map_err(|_| workflow::bad_step())?;
                    let extra = waiting::extra_capacity(&self.job, wait_for)?;
                    if raw.len() + extra > self.capacity {
                        return Err(PluginError::Limit("长任务检查点超过插件输入容量".into()));
                    }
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
                            if wait_for.is_some() && !paused_by_user {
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
                            )?;
                            storage::check_quota(
                                db,
                                &worker.target.id,
                                &worker.digest,
                                &worker.target.revision,
                            )?;
                            Ok(paused_by_user || wait_for.is_some())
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
                    // 每次重新排队前归还全部实例。避免有缺陷的插件空转刷盘。
                    tokio::time::sleep(Duration::from_millis(if cfg!(mobile) { 250 } else { 100 }))
                        .await;
                }
            }
        }
    }
}

enum Step {
    Done,
    Continue {
        value: Value,
        progress: Option<u8>,
        wait_for: Option<JobWait>,
    },
}

impl Step {
    fn parse(result: Value) -> Result<Self> {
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
        if !body.is_empty() {
            return Err(workflow::bad_step());
        }
        Ok(Self::Continue {
            value,
            progress,
            wait_for,
        })
    }
}
