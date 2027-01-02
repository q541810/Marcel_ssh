//! 宿主作为服务调用方时没有父插件或运行名额。反向调用的内置实现是叶子，
//! 不再查询宿主选中的提供方，允许插件在同名服务中调用原实现。
use super::*;

impl PluginManager {
    /// 只执行已选的服务。失效的选择不能切换到另一插件或内置实现。
    pub(in crate::plugins) async fn invoke_module(
        &self,
        route: &ExchangeRoute,
        arguments: Value,
        mut ticket: Ticket,
    ) -> Result<Value> {
        use crate::plugins::diagnostics::{Kind, Outcome};

        if route.source().id != native::ID {
            return Err(PluginError::Conflict);
        }
        let target = &route.target;
        let trace = self
            .diagnostics
            .start(&target.id, &target.revision, Kind::CALL);
        let peak = trace.peak.clone();
        let run = timed(async {
            let key = Target::from(target);
            ticket.bind(key.clone())?;
            let db = self.registry.clone();
            let item = ticket
                .wait(blocking(move || {
                    crate::plugins::manager::enabled(&db, &key)
                }))
                .await?;
            let id = route.module_id();
            let export = Dispatch::provider(&item, route, id)?.clone();
            export
                .validate_arguments(&arguments)
                .map_err(PluginError::Invalid)?;
            let input = Zeroizing::new(
                serde_json::to_string(&Inbound {
                    id,
                    phase: None,
                    arguments,
                    files: Vec::new(),
                })
                .map_err(|_| bad_step())?,
            );

            // 这是当前插件的入边，不是从当前插件再调自己。与所有下游共用根票据，
            // 包括排队、恢复实例以及本机副作用所在事务内的复核。
            let plan = Dispatch::plan(self, &item, &ticket, true).await?;
            let dispatch = plan.0.as_ref().ok_or(PluginError::Conflict)?.clone();
            dispatch.chain.observe(route.clone());
            let io = dispatch.standalone(&item.grants, false)?;
            let authority = io.authority.clone();
            ticket.wait(authority.verify()).await?;
            let demand = item.has_demand_service();
            let guest = GuestSession::prepared(self, item, ticket, true, plan, peak).await?;
            if demand {
                authority.verify().await?;
                self.demand_services(&target.id, &target.revision).await;
            }
            let output = guest.extension(export.op, &input, io).await?;
            export
                .validate_result(&output.result)
                .map_err(PluginError::Invalid)?;
            // 客体完成后根票据已经注销，用收据复核入边及本次实际走过的可选依赖。
            dispatch
                .chain
                .receipt(authority)
                .ok_or(PluginError::Conflict)?
                .verify()
                .await?;
            Ok(output.result)
        });
        trace.record(run, Outcome::Returned).await
    }
}

impl Dispatch {
    // call 与 wrap 已在登记路由后校验授权；两者仍通过原有的 reply 复核并恢复调用方。
    pub(super) fn invoke_native(
        request: &Outbound<'_>,
        route: &ExchangeRoute,
        channel: Channel<'_>,
    ) -> Result<ExtensionOutput> {
        if channel.event().is_some() || request.id != route.module_id() {
            return Err(PluginError::Conflict);
        }
        let result = native::invoke(route.module_id(), &checked_object(request.input)?)?;
        if !result.is_object() || result.get("files").is_some() {
            return Err(bad_step());
        }
        if let Channel::Wrap(leg) = channel {
            leg.validate(&result)?;
        }
        Ok(ExtensionOutput {
            result,
            files: Vec::new(),
            receipt: None,
        })
    }
}
