//! 工具回调只随本轮最外层的工具进入，不传给订阅者、协作方或嵌套工具。
//! 显式 resume 让用户在手机上核对参数、结果时不用保留调用方实例。
use super::{bad_step, object, Authority, GuestSession, PluginError, RawValue, Result, Workflow};
use crate::plugins::{
    execution::Reservation, package::read_unique_value, PluginManager, ToolInvoker,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeroize::Zeroizing;

pub(in crate::plugins) struct ToolSession {
    pub(in crate::plugins) host: PluginManager,
    pub(in crate::plugins) slots: usize,
    pub(in crate::plugins) invoke: ToolInvoker,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    name: String,
    #[serde(deserialize_with = "read_unique_value")]
    arguments: Value,
    #[serde(deserialize_with = "read_unique_value")]
    resume: Value,
}

#[derive(Serialize)]
struct Reply<'a> {
    tool: &'a Value,
    resume: &'a Value,
}

impl ToolSession {
    pub(super) async fn call(
        &self,
        workflow: &Workflow,
        guest: &mut GuestSession,
        authority: &Authority,
        raw: &RawValue,
    ) -> Result<String> {
        let Request {
            name,
            arguments,
            resume,
        } = object(raw.get())?;
        if !arguments.is_object() || !resume.is_object() {
            return Err(bad_step());
        }
        if !workflow.services.call_tools.contains(&name) {
            return Err(PluginError::Denied("没有声明本次申请的工具".into()));
        }
        workflow.require(&format!("invoke:tool.{name}"), "调用对话工具")?;
        let minimal = serde_json::json!({"success":true,"text":""});
        let needed = crate::plugins::json_size(&Reply {
            tool: &minimal,
            resume: &resume,
        })
        .map_err(|_| bad_step())?;
        if needed > workflow.capacity {
            return Err(PluginError::Limit("恢复状态没有为工具结果留出空间".into()));
        }
        let paused = guest.pause()?;
        // 上游 GuestSession::extension 在撤权时直接取消整个 Future。跨进程改权
        // 则在恢复实例前和再次投递前按原来的修订、服务选择与依赖重新核对。
        authority.verify().await?;
        // 查询目标的授权守卫也覆盖等待重新分配实例的时间。否则在手机运行名额
        // 耗尽时，用户确认后再撤销目标授权，旧结果仍可能被交给恢复的实例。
        let restore = Box::pin(async move {
            authority.verify().await?;
            guest
                .resume(
                    &self.host.registry,
                    Reservation::Group(self.slots),
                    &workflow.target,
                    paused,
                )
                .await?;
            authority.verify().await
        });
        let result = (self.invoke)(name, arguments, restore).await?;
        let mut reply = Zeroizing::new(
            serde_json::to_string(&Reply {
                tool: &result,
                resume: &resume,
            })
            .map_err(|_| bad_step())?,
        );
        workflow.check_size(&reply)?;
        authority.verify().await?;
        Ok(std::mem::take(&mut *reply))
    }
}
