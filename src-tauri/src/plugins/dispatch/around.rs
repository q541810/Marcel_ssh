//! 环绕处理方不是服务代理：只有发起方能点名自己的已选服务。宿主保存每层
//! 的入参和私有状态，分两次调用同一个订阅操作，不保留处理方的实例或权限。
use super::*;

#[derive(Clone, Copy, Serialize)]
#[serde(tag = "phase", rename_all = "camelCase")]
pub(super) enum Phase<'a> {
    Before,
    After {
        result: &'a Value,
        state: Option<&'a RawValue>,
    },
}

// 只在回程需要的数据以紧凑文本保存，避免手机上同时保留多层展开的 JSON 树。
struct Frame<'a> {
    route: &'a ExchangeRoute,
    arguments: Box<RawValue>,
    state: Option<Box<RawValue>>,
}

#[derive(Clone, Copy)]
struct Contracts<'a> {
    point: &'a EventExport,
    service: Option<&'a CapabilityExport>,
    // 即使处理方短路而不调用原服务，也必须遵守原生端声明的输入和返回类型。
    native: Option<&'static native::Contract>,
}

impl Contracts<'_> {
    fn arguments(self, value: &Value) -> Result<()> {
        if let Some(contract) = self.native {
            (contract.check_input)(value)?;
        }
        self.point
            .validate_arguments(value)
            .and_then(|()| self.service.map_or(Ok(()), |s| s.validate_arguments(value)))
            .map_err(PluginError::Invalid)
    }

    fn result(self, value: &Value) -> Result<()> {
        if value.get("files").is_some() {
            return Err(bad_step());
        }
        if let Some(contract) = self.native {
            (contract.check_result)(value)?;
        }
        self.point
            .validate_result(value)
            .and_then(|()| self.service.map_or(Ok(()), |s| s.validate_result(value)))
            .map_err(PluginError::Invalid)
    }
}

/// phase 为空时只运行原服务，不向它公开扩展点、回程状态或处理方信息。
#[derive(Clone, Copy)]
pub(super) struct Leg<'a> {
    contracts: Contracts<'a>,
    entered: &'a [Frame<'a>],
    pub(super) phase: Option<Phase<'a>>,
}

impl<'a> Leg<'a> {
    pub(super) fn event(self) -> Option<&'a EventExport> {
        self.phase.map(|_| self.contracts.point)
    }

    // 已交回实例的处理方仍在逻辑调用栈上。回程只弹出即将接收结果的那一层。
    pub(super) fn enter(self, ancestors: &mut Vec<String>, route: &ExchangeRoute) -> Result<()> {
        if self
            .entered
            .iter()
            .any(|frame| frame.route.target.id == route.target.id)
        {
            return Err(PluginError::Denied(
                "检测到循环调用，请检查插件之间的连接".into(),
            ));
        }
        ancestors.extend(
            self.entered
                .iter()
                .map(|frame| frame.route.target.id.clone()),
        );
        Ok(())
    }

    // 在接收方的诊断范围内核对回包，不能把无效结果记作成功后当成跳过。
    pub(super) fn validate(self, value: &Value) -> Result<()> {
        let Some(phase) = self.phase else {
            // 原服务自身的返回规则已在普通服务路径上核对过。
            return self
                .contracts
                .point
                .validate_result(value)
                .map_err(PluginError::Invalid);
        };
        let body = value.as_object().ok_or_else(bad_step)?;
        if let Some(next) = body.get("next") {
            let state = body.get("state");
            if !matches!(phase, Phase::Before)
                || body.len() != 1 + usize::from(state.is_some())
                || state.is_some_and(|s| !s.is_object())
            {
                return Err(bad_step());
            }
            return self.contracts.arguments(next);
        }
        if body.len() != 1 {
            return Err(bad_step());
        }
        self.contracts
            .result(body.get("result").ok_or_else(bad_step)?)
    }
}

struct Session<'a> {
    dispatch: &'a Dispatch,
    io: &'a ExtensionIo,
    pool: &'a Pool,
    contracts: Contracts<'a>,
    resume: Option<&'a RawValue>,
}

impl Session<'_> {
    async fn run(
        &self,
        route: &ExchangeRoute,
        input: &RawValue,
        entered: &[Frame<'_>],
        phase: Option<Phase<'_>>,
    ) -> Result<Value> {
        let leg = Leg {
            contracts: self.contracts,
            entered,
            phase,
        };
        let request = Outbound {
            id: route.module_id().to_owned(),
            input,
            files: Vec::new(),
            resume: self.resume,
        };
        self.io.authority.verify().await?;
        let output = self
            .dispatch
            .invoke(self.io, self.pool, &request, route, Channel::Wrap(leg))
            .await?;
        Ok(output.result)
    }

    async fn process(
        &self,
        input: &RawValue,
        routes: &[ExchangeRoute],
        service: &ExchangeRoute,
    ) -> Result<Value> {
        let mut entered = Vec::new();
        let mut arguments = input.to_owned();
        let mut answer = None;
        for route in routes {
            let mut reply = self
                .run(route, &arguments, &entered, Some(Phase::Before))
                .await?;
            let Some(next) = reply.get("next") else {
                answer = Some(reply["result"].take());
                break;
            };
            // Workflow 已为首次投递扣过一步。每个 next 还必需一次下游调用和
            // 一次回程，先留足两步，不能在已无预算回程时继续提交下游副作用。
            self.dispatch.chain.charge(2)?;
            let state = reply
                .get("state")
                .map(serde_json::value::to_raw_value)
                .transpose()
                .map_err(|_| bad_step())?;
            entered.push(Frame {
                route,
                arguments,
                state,
            });
            arguments = serde_json::value::to_raw_value(next).map_err(|_| bad_step())?;
        }
        let mut result = match answer {
            Some(value) => value,
            None => self.run(service, &arguments, &entered, None).await?,
        };
        while let Some(frame) = entered.pop() {
            let phase = Phase::After {
                result: &result,
                state: frame.state.as_deref(),
            };
            let mut reply = self
                .run(frame.route, &frame.arguments, &entered, Some(phase))
                .await?;
            result = reply["result"].take();
        }
        Ok(result)
    }
}

impl Dispatch {
    // 短路也不能代替选择、授权或契约检查。预检只读取本机清单，不加载原服务、
    // 不启动按需任务；真正执行时仍由 run_receiver 核对同一修订与包体。
    async fn original(&self, route: &ExchangeRoute, id: &str) -> Result<Option<CapabilityExport>> {
        if route.target.id == native::ID {
            // 选择及内置版本已由 authority 复核。短路前不能为预检执行原服务。
            return Ok(None);
        }
        let (mut ticket, item) = self.host.extension_item(&route.target).await?;
        let export = Self::provider(&item, route, id)?.clone();
        ticket.before_commit()?;
        Ok(Some(export))
    }

    pub(super) async fn around(
        &self,
        guest: &mut GuestSession,
        io: &mut ExtensionIo,
        services: &Services,
        request: Wrap<'_>,
    ) -> Result<String> {
        let Wrap {
            id,
            service,
            input,
            resume,
        } = request;
        if let Some(state) = resume {
            checked_object(state)?;
        }
        let who = &self.current;
        let routes = self.snapshot.subscribers(&who.id, &who.revision, &id)?;
        let point = services
            .publishes
            .iter()
            .find(|p| p.id == id && p.dispatch == Some(EventDispatch::Around))
            .ok_or_else(bad_step)?;
        let original = self.service_route(&service)?;
        // 登记后再查库。包括可选的原服务和所有已选处理方，换绑时不能让
        // 上游继续写入，或把携带私有状态的回程改投另一份实例。
        for route in std::iter::once(&original).chain(&routes) {
            self.observe(route)?;
            self.chain
                .require(&self.snapshot, &Target::from(&route.target))?;
        }
        io.authority.verify().await?;
        let export = self.original(&original, &service).await?;
        let contracts = Contracts {
            point,
            service: export.as_ref(),
            native: if export.is_none() {
                native::contract(&service)
            } else {
                None
            },
        };
        contracts.arguments(&checked_object(input)?)?;
        let mut reply = Reply {
            ack: Ack::Wrapped {
                id: &id,
                result: Value::Object(Default::default()),
            },
            resume,
        };
        if crate::plugins::json_size(&reply).map_err(|_| bad_step())? > self.capacity {
            return Err(point_limit());
        }
        let pool = guest.pool()?;
        let paused = resume.map(|_| guest.pause()).transpose()?;
        let session = Session {
            dispatch: self,
            io,
            pool: &pool,
            contracts,
            resume,
        };
        let result = session.process(input, &routes, &original).await?;
        reply.ack = Ack::Wrapped { id: &id, result };
        // 恢复会重新装载发起方，不能等重载后才发现完整回复放不下。
        if crate::plugins::json_size(&reply).map_err(|_| bad_step())? > self.capacity {
            return Err(point_limit());
        }
        self.reply(guest, io, &pool, paused, reply).await
    }
}
