//! 由本机插件设置页手动查询当前账号的额度。只向界面交付通过校验的字段。
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    execution::Target, package::label, ExtensionCall, ExtensionContext, ExtensionTarget, Installed,
    PluginError, PluginManager, Result, ACCOUNT_QUOTA, ACCOUNT_USE,
};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginQuota {
    remaining: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resets_at: Option<String>,
}

impl PluginQuota {
    fn parse(value: Value) -> Result<Self> {
        let invalid = || PluginError::Invalid("插件返回的额度格式不正确，请联系插件作者".into());
        // serde 也接受按字段顺序排列的数组和显式 null，协议只允许省略可选字段。
        if value
            .as_object()
            .is_none_or(|map| map.values().any(Value::is_null))
        {
            return Err(invalid());
        }
        let mut quota: Self = serde_json::from_value(value).map_err(|_| invalid())?;
        if quota.remaining < 0.0
            || quota.limit.is_some_and(|limit| limit < 0.0)
            || quota.unit.as_deref().is_some_and(|unit| !label(unit))
        {
            return Err(invalid());
        }
        if let Some(time) = &mut quota.resets_at {
            // 将各时区和小数精度统一成两端 WebView 都能解析的 UTC 时间。
            *time = chrono::DateTime::parse_from_rfc3339(time)
                .map_err(|_| invalid())?
                .to_utc()
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        }
        Ok(quota)
    }
}

impl Installed {
    /// 即使查询过程中登录失效，也允许更新设置页账号状态。查询本身另验当前账号。
    pub(super) fn has_quota_summary(&self) -> bool {
        self.services_available()
            && self
                .manifest
                .services
                .as_ref()
                .is_some_and(|spec| spec.quota_op.is_some())
            && self.grants.iter().any(|g| g == ACCOUNT_USE)
            && self.grants.iter().any(|g| g == ACCOUNT_QUOTA)
            && self
                .services
                .as_ref()
                .is_some_and(|state| state.active_account.is_some())
    }
}

impl PluginManager {
    pub async fn query_quota(
        &self,
        id: String,
        revision: String,
        account_id: String,
        request_id: String,
    ) -> Result<PluginQuota> {
        // 外层登记页面的取消编号，等待实例、访问服务和最终校验期间都可停止。
        let mut ticket = self.execution.start(
            request_id,
            Some(Target {
                id: id.clone(),
                revision: revision.clone(),
            }),
        )?;
        let target = ExtensionTarget {
            id,
            revision,
            selection: None,
        };
        let call = ExtensionCall::Quota(&account_id);
        let output = ticket
            .wait(self.invoke_extension(&target, call, json!({}), ExtensionContext::default()))
            .await?;
        let quota = PluginQuota::parse(output.result)?;
        // 服务可能在查询时返回 401，或另一进程已更换账号。禁止用旧值覆盖新状态。
        ticket
            .wait(self.verify_extension_target(&target, call))
            .await?;
        ticket.before_commit()?;
        Ok(quota)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{execution::SLOTS, test_plugin_bundle, Change, ServiceChange};
    use zeroize::Zeroizing;

    const ID: &str = "quota.test";
    const FAKE_KEY: &str = "quota-offline-test";

    #[test]
    fn quota_allows_zero_and_fractional_amounts_and_normalizes_the_reset_time() {
        for (value, expected) in [
            (json!({"remaining":0}), json!({"remaining":0.0})),
            (
                json!({"remaining":0.00007, "limit":12.5, "unit":"积分","resetsAt":"2030-01-01T12:00:00+08:00"}),
                json!({"remaining":0.00007, "limit":12.5, "unit":"积分","resetsAt":"2030-01-01T04:00:00.000Z"}),
            ),
        ] {
            let quota = PluginQuota::parse(value).unwrap();
            assert_eq!(serde_json::to_value(quota).unwrap(), expected);
        }
    }

    #[test]
    fn quota_rejects_non_objects_invalid_fields_and_unexpected_service_details_without_echo() {
        for value in [
            json!([2, 10, "次", "2030-01-01T00:00:00Z"]),
            json!({}),
            json!({"remaining":"42"}),
            json!({"remaining":-0.01}),
            json!({"remaining":1,"limit":-1}),
            json!({"remaining":1,"unit":null}),
            json!({"remaining":1,"unit":" "}),
            json!({"remaining":1,"unit":"次\nsecret-detail"}),
            json!({"remaining":1,"unit":"次\u{202e}secret-detail"}),
            json!({"remaining":1,"resetsAt":"2030-01-01"}),
            json!({"remaining":1,"body":"secret-detail"}),
        ] {
            let Err(err) = PluginQuota::parse(value) else {
                panic!("不应接收此回包")
            };
            assert!(!err.to_string().contains("secret-detail"));
        }
    }

    async fn fixture(manager: &PluginManager) -> Installed {
        // 固定返回数字，未授权任何网络路由。账号仅存在于测试密钥仓库和临时数据库。
        let result = r#"{"result":{"remaining":8.25}}"#;
        let code = format!(
            r#"(data (i32.const 8192) {result:?})
               (func (export "run") (param i32 i32) (result i32)
                 local.get 0 i32.const 2 i32.ne if unreachable end
                 i32.const 0 i32.const 8192 i32.const {n} memory.copy i32.const {n})"#,
            n = result.len()
        );
        let bytes = test_plugin_bundle(ID, "1.0.0", &code, |m| {
            m["api"] = json!("^2.6");
            m["permissions"] =
                json!({"required":[ACCOUNT_USE],"optional":[ACCOUNT_QUOTA,"network:balance"]});
            m["services"] = json!({
                "accounts":{},"quotaOp":2,
                "routes":[{"id":"balance","name":"额度","method":"GET",
                    "endpoint":"https://example.invalid/quota","useAccount":true}]
            });
        });
        let activation = manager
            .inspect(async { Ok(bytes.clone()) }, "inspect".into())
            .await
            .unwrap();
        manager
            .install(
                async { Ok(bytes) },
                activation.digest,
                None,
                vec![ACCOUNT_USE.into(), ACCOUNT_QUOTA.into()],
                "install".into(),
            )
            .await
            .unwrap()
    }

    async fn add(manager: &PluginManager, item: &Installed, name: &str) -> Installed {
        manager
            .configure(
                ID.into(),
                item.revision.clone(),
                ServiceChange::AddKey {
                    label: name.into(),
                    key: Zeroizing::new(FAKE_KEY.into()),
                },
                "add".into(),
            )
            .await
            .unwrap()
    }

    fn active(item: &Installed) -> String {
        item.services
            .as_ref()
            .unwrap()
            .active_account
            .clone()
            .unwrap()
    }

    #[tokio::test]
    async fn quota_checks_the_current_account_and_permissions_without_a_ui_contribution() {
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(dir.path());
        let empty = fixture(&manager).await;
        let query = |item: &Installed, account: String| {
            manager.query_quota(ID.into(), item.revision.clone(), account, "query".into())
        };
        assert!(matches!(
            query(&empty, "unknown".into()).await,
            Err(PluginError::Denied(_))
        ));
        let first = add(&manager, &empty, "个人").await;
        assert_eq!(query(&first, active(&first)).await.unwrap().remaining, 8.25);
        assert!(manager.ui_list().await.unwrap().is_empty());
        assert!(manager
            .ui_service_state(ID.into(), first.revision.clone())
            .await
            .is_ok());

        let second = add(&manager, &first, "工作").await;
        assert!(matches!(
            query(&first, active(&first)).await,
            Err(PluginError::Conflict)
        ));
        assert!(matches!(
            query(&second, active(&first)).await,
            Err(PluginError::Denied(_))
        ));
        let revoked = manager
            .change(
                ID.into(),
                second.revision.clone(),
                Change::Permissions,
                vec![ACCOUNT_USE.into()],
                "revoke".into(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(active(&second), active(&revoked));
        assert!(matches!(
            query(&revoked, active(&revoked)).await,
            Err(PluginError::Denied(_))
        ));
        assert!(manager
            .ui_service_state(ID.into(), revoked.revision.clone())
            .await
            .is_err());
        assert_eq!(manager.counts().0, 0);
    }

    #[tokio::test]
    async fn quota_rejects_expired_account_but_settings_can_refresh_its_login_status() {
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(dir.path());
        let item = add(&manager, &fixture(&manager).await, "个人").await;
        // 模拟同一修订的服务拒绝凭据，不发网络请求。
        manager
            .registry
            .reject_account(ID, &item.revision, &active(&item), FAKE_KEY)
            .unwrap();
        let summary = manager
            .ui_service_state(ID.into(), item.revision.clone())
            .await
            .unwrap();
        assert!(summary.accounts[0].needs_login);
        let result = manager
            .query_quota(
                ID.into(),
                item.revision.clone(),
                active(&item),
                "query".into(),
            )
            .await;
        assert!(matches!(result, Err(PluginError::Denied(_))));
    }

    #[tokio::test]
    async fn quota_cancels_queued_work_on_close_or_account_switch() {
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(dir.path());
        let first = add(&manager, &fixture(&manager).await, "个人").await;
        let slots = manager
            .execution
            .reserve_group(None, false, SLOTS)
            .await
            .unwrap();
        let query = || {
            manager.query_quota(
                ID.into(),
                first.revision.clone(),
                active(&first),
                "query".into(),
            )
        };
        let mut pending = std::pin::pin!(query());
        assert!(futures::poll!(&mut pending).is_pending());
        assert!(manager.cancel("query"));
        assert!(matches!(pending.await, Err(PluginError::Cancelled)));
        assert_eq!(manager.counts().0, 0);
        let mut pending = std::pin::pin!(query());
        assert!(futures::poll!(&mut pending).is_pending());
        let second = add(&manager, &first, "工作").await;
        drop(slots);
        assert!(matches!(pending.await, Err(PluginError::Cancelled)));
        assert_ne!(active(&second), active(&first));
        assert_eq!(manager.counts().0, 0);
    }
}
