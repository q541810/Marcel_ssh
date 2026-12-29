//! 插件管理页的本机操作。别名、权限及版本检查均由宿主完成，登录期间
//! 不占用 WASM 名额或数据库锁。用户确认后若包、授权或账号已变，结果作废。
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};
use zeroize::Zeroizing;

use super::accounts::{self, AccountEdit};
use super::execution::Target;
use super::manager::{blocking, enabled};
use super::{oauth, Installed, PluginError, PluginManager, Result, ACCOUNT_USE};

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ServiceChange {
    Settings {
        values: Map<String, Value>,
    },
    ClearData,
    AddKey {
        label: String,
        #[serde(deserialize_with = "read_secret")]
        key: Zeroizing<String>,
    },
    SelectAccount {
        account_id: String,
    },
    RemoveAccount {
        account_id: String,
    },
}

fn read_secret<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Zeroizing<String>, D::Error> {
    String::deserialize(deserializer).map(Zeroizing::new)
}

impl PluginManager {
    pub async fn configure(
        &self,
        id: String,
        revision: String,
        change: ServiceChange,
        request_id: String,
    ) -> Result<Installed> {
        let target = Target { id, revision };
        let ticket = self.execution.start(request_id, Some(target.clone()))?;
        let db = self.registry.clone();
        blocking(move || {
            ticket.check()?;
            let Target { id, revision } = target;
            let edit = match change {
                ServiceChange::Settings { values } => {
                    return db.configure_data(&id, &revision, ticket, Some(values));
                }
                ServiceChange::ClearData => {
                    return db.configure_data(&id, &revision, ticket, None);
                }
                ServiceChange::AddKey { label, key } => AccountEdit::AddKey { label, key },
                ServiceChange::SelectAccount { account_id } => AccountEdit::Select { account_id },
                ServiceChange::RemoveAccount { account_id } => AccountEdit::Remove { account_id },
            };
            db.edit_account(&id, &revision, ticket, edit)
        })
        .await
    }

    pub async fn login(
        &self,
        id: String,
        revision: String,
        label: String,
        request_id: String,
        open: impl FnOnce(String) -> Result<()> + Send,
    ) -> Result<Installed> {
        let target = Target { id, revision };
        let ticket = self.execution.start(request_id, Some(target.clone()))?;
        let db = self.registry.clone();
        let (target, label, spec) = ticket
            .wait(blocking(move || {
                let item = enabled(&db, &target)?;
                if !item.grants.iter().any(|grant| grant == ACCOUNT_USE) {
                    return Err(PluginError::Denied("此插件没有账号权限".into()));
                }
                accounts::validate_label(&item, &label)?;
                let pkg = db.package(&target.id, &target.revision, false)?;
                let spec = pkg
                    .manifest
                    .services
                    .and_then(|s| s.accounts)
                    .and_then(|a| a.oauth)
                    .ok_or_else(|| PluginError::Denied("此插件没有声明浏览器登录".into()))?;
                Ok((target, label, spec))
            }))
            .await?;
        let tokens = ticket.wait(oauth::login(&spec, open)).await?;
        ticket.check()?;
        let db = self.registry.clone();
        blocking(move || {
            db.edit_account(
                &target.id,
                &target.revision,
                ticket,
                AccountEdit::Login { label, tokens },
            )
        })
        .await
    }
}
