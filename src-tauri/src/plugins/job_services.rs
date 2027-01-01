//! 授权、账号、依赖和窗口环境共同决定服务何时能领任务。检查点仍属于原修订；
//! 用户的停用选择属于插件入口，换账号、刷新权限或清除记录都不能绕过它。
use tokio::runtime::Handle;

use super::*;

pub(super) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS plugin_job_holds(
            plugin_id TEXT NOT NULL, job_id TEXT NOT NULL,
            PRIMARY KEY(plugin_id,job_id)
         ) WITHOUT ROWID;
         CREATE TRIGGER IF NOT EXISTS plugin_job_holds_remove AFTER DELETE ON plugins BEGIN
            DELETE FROM plugin_job_holds WHERE plugin_id=OLD.id;
         END;
         CREATE TEMP TABLE IF NOT EXISTS plugin_job_environment(
            singleton INTEGER PRIMARY KEY CHECK(singleton=1),
            foreground INTEGER NOT NULL, keep_alive INTEGER NOT NULL, online INTEGER NOT NULL,
            retry INTEGER NOT NULL DEFAULT 0
         );
         INSERT OR IGNORE INTO plugin_job_environment(singleton,foreground,keep_alive,online)
         VALUES(1,1,0,1);",
    )?;
    Ok(())
}

pub(super) fn remember_action(
    db: &Connection,
    id: &str,
    job: &JobSpec,
    action: JobAction,
) -> Result<()> {
    match action {
        JobAction::Pause | JobAction::Cancel | JobAction::Clear => {
            db.execute(
                "INSERT OR IGNORE INTO plugin_job_holds(plugin_id,job_id) VALUES(?1,?2)",
                params![id, job.id],
            )?;
        }
        JobAction::Start | JobAction::Resume => {
            db.execute(
                "DELETE FROM plugin_job_holds WHERE plugin_id=?1 AND job_id=?2",
                params![id, job.id],
            )?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Environment {
    foreground: bool,
    keep_alive: bool,
    online: bool,
}

impl Environment {
    fn current(db: &Connection) -> Result<Self> {
        Ok(db.query_row(
            "SELECT foreground,keep_alive,online FROM plugin_job_environment WHERE singleton=1",
            [],
            |row| {
                Ok(Self {
                    foreground: row.get(0)?,
                    keep_alive: row.get(1)?,
                    online: row.get(2)?,
                })
            },
        )?)
    }

    fn returning(self, previous: Self, event: JobWait) -> bool {
        match event {
            JobWait::Foreground => self.foreground && !previous.foreground,
            JobWait::NetworkOnline => self.online && !previous.online,
            _ => false,
        }
    }

    fn allows(self, job: &JobSpec, mobile: bool) -> bool {
        let Some(service) = &job.service else {
            return true;
        };
        (!mobile || self.foreground || (self.keep_alive && service.background))
            && (self.online || job.route().is_none())
    }
}

pub(super) fn permit(db: &Connection, item: &Installed, job: &JobSpec) -> Result<()> {
    if job.service.is_none() {
        return Ok(());
    }
    if !Environment::current(db)?.allows(job, cfg!(mobile)) {
        return Err(PluginError::Denied(
            "请回到前台或恢复网络后再启动服务".into(),
        ));
    }
    if let Some(route) = job.route() {
        let route = item
            .manifest
            .services
            .iter()
            .flat_map(|s| &s.routes)
            .find(|r| r.id == route && item.grants.contains(&r.permission()))
            .ok_or_else(|| PluginError::Denied("请先允许后台服务的网络路由".into()))?;
        if route.use_account
            && !item.services.as_ref().is_some_and(|state| {
                state
                    .accounts
                    .iter()
                    .any(|a| !a.needs_login && Some(&a.id) == state.active_account.as_ref())
            })
        {
            return Err(PluginError::Denied("请先选择可用的插件账号".into()));
        }
    }
    Ok(())
}

/// 即使没有外部事件，已撤销的依赖也不能继续占用监听器。新增绑定同样使
/// 等待中的快照失效，不能在旧检查点下把数据转交给新选中的目标。
fn bindings_current(db: &Connection, item: &Installed, attempt: &str) -> Result<bool> {
    if !item
        .manifest
        .services
        .as_ref()
        .is_some_and(|s| s.has_contracts())
    {
        return Ok(true);
    }
    let routes = exchange::snapshot(db, None)?.job_routes(&item.into());
    let routes = match routes {
        Ok(routes) => routes,
        Err(PluginError::Conflict | PluginError::Denied(_)) => return Ok(false),
        Err(error) => return Err(error),
    };
    let saved: String = db.query_row(
        "SELECT bindings FROM plugin_jobs WHERE attempt=?1",
        [attempt],
        |row| row.get(0),
    )?;
    Ok(saved == binding_digest(&routes)?)
}

fn held(db: &Connection, id: &str, job: &JobSpec) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM plugin_job_holds WHERE plugin_id=?1 AND job_id=?2)",
        params![id, job.id],
        |row| row.get(0),
    )?)
}

/// 只让领取者根据自己的网络状态挂起服务。另一桌面进程应等原租约过期，
/// 既不能抢占活动连接，也不能因为自己正好离线就停掉对方。
fn local(attempt: &str, host: &PluginManager) -> bool {
    ACTIVE
        .lock()
        .get(attempt)
        .is_some_and(|state| state.execution.ptr_eq(&Arc::downgrade(&host.execution)))
}

fn schedule(
    host: &PluginManager,
    runtime: &Handle,
    db: &mut Connection,
    target: &Target,
    demand: bool,
    transition: Option<(Environment, Environment)>,
) -> Result<bool> {
    let mut tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let item = active_services(&tx, &target.id, &target.revision)?;
    let jobs = granted(&item)
        .filter(|j| j.service.is_some())
        .collect::<Vec<_>>();
    if jobs.is_empty() {
        return Ok(false);
    }
    recover(&tx, &target.revision)?;
    let owner = host.registry.automations.job_owner();
    let rows = list(&tx, &item, owner)?;
    let mut launch = Vec::new();
    let mut stop = Vec::new();
    let mut retry = false;
    for job in jobs {
        let Some(service) = &job.service else {
            continue;
        };
        if held(&tx, &target.id, job)? {
            continue;
        }
        let old = rows.iter().find(|r| r.job_id == job.id);
        let allowed = permit(&tx, &item, job).is_ok();
        let begin = match old {
            None if allowed && job.starts_on(demand) => Begin::Start,
            Some(row) if row.parked || row.status == "running" || row.status == "pausing" => {
                if !bindings_current(&tx, &item, &row.attempt)? {
                    tx.execute(
                        "UPDATE plugin_jobs SET status='failed',updated_at=?2 WHERE attempt=?1",
                        params![row.attempt, now()],
                    )?;
                    waiting::disarm(&tx, &item.revision, &job.id)?;
                    stop.push(&row.attempt);
                } else if local(&row.attempt, host) {
                    if !allowed {
                        // 保留系统挂起的登记；用户手动暂停则会撤销登记。
                        let state = if row.parked { "paused" } else { "interrupted" };
                        tx.execute(
                            "UPDATE plugin_jobs SET status=?2,updated_at=?3 WHERE attempt=?1",
                            params![row.attempt, state, now()],
                        )?;
                        stop.push(&row.attempt);
                    }
                } else if !cfg!(mobile) && service.restore {
                    retry = true;
                }
                continue;
            }
            Some(row)
                if allowed
                    && row.status == "paused"
                    && row.armed_by.is_some()
                    && (service.restore || row.armed_by.as_deref() == owner) =>
            {
                let Some(event) = row
                    .wait_for
                    .filter(|&e| e != JobWait::Input && job.allows_wait(e))
                else {
                    continue;
                };
                if !bindings_current(&tx, &item, &row.attempt)? {
                    tx.execute(
                        "UPDATE plugin_jobs SET status='failed',updated_at=?2 WHERE attempt=?1",
                        params![row.attempt, now()],
                    )?;
                    waiting::disarm(&tx, &item.revision, &job.id)?;
                    continue;
                }
                // 恢复监听本身发生在调度器派发该次前台/联网信号之前。若重登记再等，
                // 新序号会把这次真实的恢复事件当作旧消息；仅原进程可领取本次变化。
                if row.armed_by.as_deref() == owner
                    && transition.is_some_and(|(before, after)| after.returning(before, event))
                {
                    Begin::Wake(event.wake(None)?)
                } else {
                    Begin::Listen(event)
                }
            }
            // 用户停止、完成、等待输入、失败或执行时中断，只由用户显式继续。
            _ => continue,
        };
        // 一项缺依赖或检查点不匹配不应回滚其他服务，也不能留下半个运行编号。
        let save = tx.savepoint()?;
        if let Ok(Some(worker)) = Worker::claim(host.clone(), &save, &item, job, begin) {
            save.commit()?;
            launch.push(worker);
        }
    }
    tx.commit()?;
    for attempt in stop {
        cancel_attempt(attempt);
    }
    for (worker, input) in launch {
        runtime.spawn(worker.run(input));
    }
    Ok(retry)
}

impl PluginManager {
    fn schedule_services(
        &self,
        env: Option<Environment>,
        demand: Option<Target>,
        runtime: Handle,
    ) -> Result<()> {
        // 服务不继承发起按需加载的对话、一次性界面许可或工具回调。
        let mut host = self.clone();
        host.invocation_conversation = None;
        host.profile_targets = None;
        host.exchange = None;
        host.ui_permit = None;
        if demand.is_none() && !self.service_db_exists() {
            return Ok(());
        }
        host.registry.with_db(|db| {
            let transition = if let Some(env) = env {
                let previous = Environment::current(db)?;
                db.execute(
                    "UPDATE plugin_job_environment SET foreground=?1,keep_alive=?2,online=?3",
                    params![env.foreground, env.keep_alive, env.online],
                )?;
                Some((previous, env))
            } else { None };
            let demanded = demand.is_some();
            let targets = {
                // 手动调用和模型请求也经过这里，未声明服务时不占用写锁或再加载包。
                let mut statement = db.prepare_cached(
                    r#"SELECT id,revision FROM plugins WHERE enabled=1
                        AND (?1 IS NULL OR (id=?1 AND revision=?2))
                        AND instr(grants,'"job:')>0 AND instr(manifest,'"service":')>0 ORDER BY id"#,
                )?;
                let rows = statement.query_map(params![
                    demand.as_ref().map(|t| &t.id), demand.as_ref().map(|t| &t.revision)
                ], |row| {
                    Ok(Target {
                        id: row.get(0)?,
                        revision: row.get(1)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut retry = false;
            for target in targets {
                if let Ok(again) = schedule(&host, &runtime, db, &target, demanded, transition) {
                    retry |= again;
                }
            }
            if retry
                && db.execute(
                    "UPDATE plugin_job_environment SET retry=1 WHERE retry=0",
                    [],
                )? == 1
            {
                // 只在另一个进程仍持有可恢复的租约时登记一次复查。退出时不保留管理器。
                let registry = Arc::downgrade(&host.registry);
                runtime.spawn(async move {
                    tokio::time::sleep(Duration::from_millis(EXPIRES_MS + 1)).await;
                    let Some(registry) = registry.upgrade() else {
                        return;
                    };
                    let _ = blocking(move || {
                        registry.with_db(|db| {
                            db.execute("UPDATE plugin_job_environment SET retry=0", [])?;
                            registry.automations.changed();
                            Ok(())
                        })
                    })
                    .await;
                });
            }
            Ok(())
        })
    }

    fn service_db_exists(&self) -> bool {
        #[cfg(test)]
        if self.registry.simulation.is_some() {
            return true;
        }
        // 和界面及自动化一样，未安装过插件的设备不在启动时创建插件库。
        self.artifacts_dir.parent().is_some_and(|base| {
            crate::data::DataSourceId::PluginRegistry
                .path(base)
                .exists()
        })
    }

    pub(crate) async fn reconcile_services(
        &self,
        foreground: bool,
        keep_alive: bool,
        online: bool,
    ) {
        let runtime = Handle::current();
        let host = self.clone();
        let env = Environment {
            foreground,
            keep_alive,
            online,
        };
        let _ = blocking(move || host.schedule_services(Some(env), None, runtime)).await;
    }

    pub(crate) async fn demand_services(&self, id: &str, revision: &str) {
        // 无头调用没有生命周期调度，不能替界面进程领取并续租监听。
        if !self.registry.automations.running() {
            return;
        }
        let runtime = Handle::current();
        let host = self.clone();
        let target = Target {
            id: id.to_owned(),
            revision: revision.to_owned(),
        };
        let _ = blocking(move || host.schedule_services(None, Some(target), runtime)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn background_requires_both_device_and_plugin_opt_in_only_on_mobile() {
        let mut job: JobSpec = serde_json::from_value(json!({"id":"index","name":"索引","op":1,
            "service":{"start":"auto"}}))
        .unwrap();
        let mut env = Environment {
            foreground: false,
            keep_alive: false,
            online: true,
        };
        assert!(env.allows(&job, false));
        assert!(!env.allows(&job, true));
        job.service.as_mut().unwrap().background = true;
        assert!(!env.allows(&job, true));
        env.keep_alive = true;
        assert!(env.allows(&job, true));
        job.service.as_mut().unwrap().background = false;
        assert!(!env.allows(&job, true));
        env.foreground = true;
        assert!(env.allows(&job, true));
        env.online = false;
        assert!(env.allows(&job, true));
        job.service.as_mut().unwrap().route = Some("inbox".into());
        assert!(!env.allows(&job, false));
    }
}
