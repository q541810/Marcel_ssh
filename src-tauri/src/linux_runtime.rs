//! Optional Linux provider. Only a validated Binder socket can enter the SSH
//! manager as a local environment. Saved host names never select this path.
#[cfg(target_os = "android")]
use crate::error::AppError;
#[cfg(target_os = "android")]
use serde_json::json;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Environment {
    pub id: String,
    pub name: String,
}

impl Environment {
    pub fn session_id(&self) -> String {
        format!("device:{}", self.connection_id())
    }
    pub fn connection_id(&self) -> String {
        format!("linux:{}", self.id)
    }
}

fn resolve(status: &Value, id: Option<&str>) -> Option<Environment> {
    if status["state"] != "ready" {
        return None;
    }
    let id = id.or_else(|| status["defaultId"].as_str())?;
    if uuid::Uuid::parse_str(id).ok()?.to_string() != id {
        return None;
    }
    let item = status["environments"]
        .as_array()?
        .iter()
        .find(|env| env["id"] == id)?;
    if !matches!(
        item["phase"].as_str()?,
        "running" | "stopped" | "interrupted"
    ) {
        return None;
    }
    Some(Environment {
        id: id.into(),
        name: item["name"].as_str()?.into(),
    })
}

#[cfg(target_os = "android")]
pub(crate) async fn request(input: Value) -> Result<Value, AppError> {
    tokio::task::spawn_blocking(move || {
        let raw = crate::android_native::call_activity("linuxRuntime", Some(&input.to_string()))
            .map_err(AppError::Other)?;
        let value: Value = serde_json::from_str(&raw)
            .map_err(|_| AppError::Other("运行组件返回了无法解析的结果，请检查更新".into()))?;
        if let Some(message) = value["error"].as_str() {
            return Err(AppError::Other(message.to_owned()));
        }
        Ok(value)
    })
    .await
    .map_err(|_| AppError::Other("本机 Linux 服务已中断".into()))?
}

#[cfg(target_os = "android")]
pub(crate) async fn environment(id: Option<&str>) -> Result<Environment, AppError> {
    let status = request(json!({"action":"status"})).await?;
    resolve(&status, id)
        .ok_or_else(|| AppError::Other("本机 Linux 尚未就绪，请在设置中检查环境".into()))
}

#[cfg(target_os = "android")]
pub(crate) async fn socket(guest: &Environment) -> Result<tokio::net::UnixStream, AppError> {
    use std::os::{fd::FromRawFd, unix::net::UnixStream};
    let id = guest.id.clone();
    // Convert the detached descriptor to an owned socket on the worker itself.
    // Cancelling the caller must also close a late Binder result.
    let org = tokio::task::spawn_blocking(move || {
        let raw = crate::android_native::call_activity(
            "linuxRuntime",
            Some(&json!({"action":"open","id":id}).to_string()),
        )
        .map_err(AppError::Other)?;
        let result: Value =
            serde_json::from_str(&raw).map_err(|_| AppError::Other("组件通道未就绪".into()))?;
        let fd = result["fd"]
            .as_u64()
            .and_then(|n| i32::try_from(n).ok())
            .filter(|n| *n > 2)
            .ok_or_else(|| {
                AppError::Other(
                    result["error"]
                        .as_str()
                        .unwrap_or("组件通道未就绪")
                        .to_owned(),
                )
            })?;
        // LinuxRuntimeClient.detachFd transfers exactly one private socket.
        Ok::<_, AppError>(unsafe { UnixStream::from_raw_fd(fd) })
    })
    .await
    .map_err(|_| AppError::Other("本机 Linux 服务已中断".into()))??;
    org.set_nonblocking(true)?;
    Ok(tokio::net::UnixStream::from_std(org)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn only_ready_environments_become_targets() {
        let id = uuid::Uuid::new_v4().to_string();
        let mut status = json!({"state":"ready","defaultId":id,"environments":[{"id":id,"name":"Debian","phase":"creating"}]});
        assert_eq!(resolve(&status, None), None);
        status["environments"][0]["phase"] = json!("stopped");
        assert_eq!(
            resolve(&status, None).unwrap().connection_id(),
            format!("linux:{id}")
        );
        assert_eq!(resolve(&status, Some("../secret")), None);
        status["state"] = json!("untrusted");
        assert_eq!(resolve(&status, Some(&id)), None);
    }
}
