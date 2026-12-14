//! Optional Linux provider. Only a validated Binder socket can enter the SSH
//! manager as a local environment. Saved host names never select this path.
#[cfg(target_os = "android")]
use crate::error::AppError;
#[cfg(target_os = "android")]
use serde_json::json;
use serde_json::Value;

/// A model can suggest a picker starting folder, never a phone URI or file.
/// It cannot change a path-based transfer into an interactive one.
#[cfg(any(target_os = "android", test))]
pub(crate) fn picker_folder(params: &Value) -> Result<Option<&str>, &'static str> {
    let Some(value) = params.get("phone_folder") else {
        return Ok(None);
    };
    let name = value.as_str().map(str::trim).unwrap_or_default();
    if params["user_pick"] != true || name.is_empty() || name.contains(['/', '\\', '\0']) {
        return Err("常用手机文件夹仅接受名称，并且必须由用户选择具体文件（user_pick=true）");
    }
    Ok(Some(name))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Environment {
    pub id: String,
    pub name: String,
    pub phone_mounted: bool,
    pub shared_folder: bool,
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
        phone_mounted: item["phoneMounted"] == true,
        shared_folder: item["sharing"]["enabled"] == true
            && item["sharing"]["folders"]
                .as_array()
                .is_some_and(|folders| folders.iter().any(|f| f["path"] == "/root/Shared")),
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

/// Issued only with a signed socket. Never exposed in the public session snapshot.
#[cfg(target_os = "android")]
#[derive(Clone)]
pub(crate) struct PhoneMount {
    id: String,
    session: String,
}

#[cfg(target_os = "android")]
impl PhoneMount {
    pub(crate) async fn rename(&self, from: &str, to: &str) -> Result<(), AppError> {
        request(json!({
            "action":"renamePhone", "id":self.id, "phoneSession":self.session, "from":from, "to":to
        }))
        .await?;
        Ok(())
    }
}

#[cfg(target_os = "android")]
pub(crate) async fn socket(
    guest: &Environment,
) -> Result<(tokio::net::UnixStream, Option<PhoneMount>), AppError> {
    use std::os::{fd::FromRawFd, unix::net::UnixStream};
    let id = guest.id.clone();
    // Convert the detached descriptor to an owned socket on the worker itself.
    // Cancelling the caller must also close a late Binder result.
    let (org, mount) = tokio::task::spawn_blocking(move || {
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
        let socket = unsafe { UnixStream::from_raw_fd(fd) };
        let mount = result["phoneSession"]
            .as_str()
            .filter(|key| !key.is_empty())
            .map(|key| PhoneMount {
                id,
                session: key.to_owned(),
            });
        Ok::<_, AppError>((socket, mount))
    })
    .await
    .map_err(|_| AppError::Other("本机 Linux 服务已中断".into()))??;
    org.set_nonblocking(true)?;
    Ok((tokio::net::UnixStream::from_std(org)?, mount))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn bookmarks_only_hint_at_the_system_picker_start() {
        assert_eq!(picker_folder(&json!({})), Ok(None));
        assert_eq!(
            picker_folder(&json!({"phone_folder":"项目","user_pick":true})),
            Ok(Some("项目"))
        );
        assert!(picker_folder(&json!({"phone_folder":"项目"})).is_err());
        for name in ["", "content://storage/tree/primary", "/sdcard/DCIM", "a/b"] {
            assert!(picker_folder(&json!({"phone_folder":name,"user_pick":true})).is_err());
        }
    }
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
        let original = resolve(&status, None).unwrap();
        assert!(!original.phone_mounted && !original.shared_folder);
        status["environments"][0]["phoneMounted"] = json!(true);
        status["environments"][0]["sharing"] =
            json!({"enabled":true,"folders":[{"path":"/root/Shared"}]});
        let mounted = resolve(&status, None).unwrap();
        assert!(mounted.phone_mounted && mounted.shared_folder);
        status["environments"][0]["sharing"]["enabled"] = json!(false);
        assert!(!resolve(&status, None).unwrap().shared_folder);
        assert_eq!(resolve(&status, Some("../secret")), None);
        status["state"] = json!("untrusted");
        assert_eq!(resolve(&status, Some(&id)), None);
    }
}
