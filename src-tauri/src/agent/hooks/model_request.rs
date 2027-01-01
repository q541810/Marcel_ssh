//! 最后一层请求检查。只给出当前副本的统计，不把模型、渠道、系统段、工具定义、
//! 参考资料、附件或正文结构交出去。每轮固定一次决定，重试不重复附加或增加预算。
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use tokio::sync::watch;

use super::{intercepted, meter, HookEvent, LlmMessage, LoopOutcome, PluginHooks, Projection};
use crate::error::AppError;
use crate::llm::manager::{PendingRetry, RetryPolicy};
use crate::llm::provider::LlmConfig;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RequestDecision {
    context: Option<String>,
    max_retries: Option<u32>,
    retry_on_timeout: Option<bool>,
    deny: Option<String>,
}

pub(in crate::agent) struct RequestPolicy<'a> {
    base: Option<&'a dyn RetryPolicy>,
    limits: Option<(u32, bool)>,
}

impl RequestPolicy<'_> {
    pub(in crate::agent) fn policy(&self) -> Option<&dyn RetryPolicy> {
        if self.limits.is_some() {
            Some(self)
        } else {
            self.base
        }
    }
}

#[async_trait::async_trait]
impl RetryPolicy for RequestPolicy<'_> {
    fn limits(&self) -> Option<(u32, bool)> {
        self.limits
    }

    async fn delay(&self, retry: PendingRetry) -> Result<Duration, AppError> {
        match self.base {
            Some(base) => base.delay(retry).await,
            None => Ok(retry.delay),
        }
    }

    async fn recheck(&self) -> Result<(), AppError> {
        match self.base {
            Some(base) => base.recheck().await,
            None => Ok(()),
        }
    }
}

impl Projection<'_> {
    pub(in crate::agent) async fn model_request<'a>(
        &mut self,
        plugins: &PluginHooks,
        tools: &meter::ToolSchema,
        window: u64,
        config: &LlmConfig,
        base: Option<&'a dyn RetryPolicy>,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<RequestPolicy<'a>, LoopOutcome> {
        let event = HookEvent::ModelRequest;
        let unchanged = RequestPolicy { base, limits: None };
        let Some(hooks) = plugins.active() else {
            return Ok(unchanged);
        };
        let Some(targets) = hooks.targets.get(&event) else {
            return Ok(unchanged);
        };
        let mut max_retries = config.max_retries;
        let mut retry_on_timeout = config.retry_on_timeout;
        for target in targets {
            let input = json!({
                "event":event,
                "contextWindow":window,
                "messages":self.messages().len(),
                "tools":tools.definitions().len(),
                "estimatedTokens":meter::estimate_total(self.messages(), tools),
                "maxRetries":max_retries,
                "retryOnTimeout":retry_on_timeout,
            });
            let decision: RequestDecision = hooks.control(target, event, input, cancel).await?;
            let invalid = || {
                intercepted(format!(
                    "插件 {} 返回的模型请求设置无效，不能增加重试次数或开启超时重试",
                    target.id
                ))
            };
            if let Some(reason) = decision.deny {
                if reason.trim().is_empty()
                    || decision.context.is_some()
                    || decision.max_retries.is_some()
                    || decision.retry_on_timeout.is_some()
                {
                    return Err(invalid());
                }
                return Err(intercepted(format!(
                    "插件 {} 阻止了模型请求：{reason}",
                    target.id
                )));
            }
            if let Some(count) = decision.max_retries {
                if count > max_retries {
                    return Err(invalid());
                }
                max_retries = count;
            }
            if let Some(allow) = decision.retry_on_timeout {
                if allow && !retry_on_timeout {
                    return Err(invalid());
                }
                retry_on_timeout = allow;
            }
            if let Some(reference) = decision.context {
                if reference.trim().is_empty() {
                    return Err(invalid());
                }
                self.append(LlmMessage::user(format!(
                    "[插件 {} 提供的参考资料]\n{reference}",
                    target.id
                )));
            }
        }
        Ok(RequestPolicy {
            base,
            limits: Some((max_retries, retry_on_timeout)),
        })
    }
}
