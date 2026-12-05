use super::auth::{AuthMethod, JumpConfig};
use super::connection::ConnectionConfig;
use crate::config::connections::SavedConnection;
use crate::config::keychain::{self, SecretSlot};
use crate::error::AppError;

/// Build runtime jump config from a saved connection + keychain secrets.
/// Returns `Ok(None)` when jump is not enabled.
/// `pub(crate)`：多机操控（multi_host）静默拉起复用同一构建逻辑。
pub(crate) fn build_jump_config(
    saved: &SavedConnection,
    connection_id: &str,
    target_auth: &AuthMethod,
) -> Result<Option<JumpConfig>, AppError> {
    if !saved.use_jump {
        return Ok(None);
    }
    let host = saved
        .jump_host
        .as_deref()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| AppError::Config("已启用跳板机但未配置主机".into()))?
        .to_string();
    let port = saved.jump_port.unwrap_or(22);
    let username = saved
        .jump_username
        .as_deref()
        .filter(|u| !u.is_empty())
        .ok_or_else(|| AppError::Config("已启用跳板机但未配置用户名".into()))?
        .to_string();

    let method = saved.jump_auth_method.as_deref().unwrap_or("withTarget");
    let auth_method = match method {
        "withTarget" => clone_auth_method(target_auth),
        "Password" => {
            let password = keychain::get(&SecretSlot::JumpPassword(connection_id.to_string()))?
                .ok_or_else(|| AppError::needs_password().for_jump())?;
            AuthMethod::Password { password }
        }
        "PrivateKey" => {
            let passphrase =
                keychain::get(&SecretSlot::JumpKeyPassphrase(connection_id.to_string()))?;
            build_private_key_auth(
                saved.jump_key_id.as_deref(),
                saved.jump_key_path.as_deref(),
                passphrase,
                "跳板机的私钥",
            )
            .map_err(AppError::for_jump)?
        }
        other => {
            return Err(AppError::Config(format!(
                "不支持的跳板机认证方式: {}",
                other
            )));
        }
    };

    Ok(Some(JumpConfig {
        host,
        port,
        username,
        auth_method,
    }))
}

fn clone_auth_method(auth: &AuthMethod) -> AuthMethod {
    match auth {
        AuthMethod::Password { password } => AuthMethod::Password {
            password: password.clone(),
        },
        AuthMethod::PrivateKey {
            key_id,
            key_path,
            passphrase,
        } => AuthMethod::PrivateKey {
            key_id: key_id.clone(),
            key_path: key_path.clone(),
            passphrase: passphrase.clone(),
        },
    }
}

/// 组装私钥认证方式：优先密钥库 id（导入进来的私钥），否则回落到手填的文件路径。
///
/// 两者都为空时**在这里**给出一句能照做的提示——放进下层的话，用户看到的会是
/// 一句底层的"文件不存在"，而他真正缺的是"去选一把私钥"。`subject` 让跳板机
/// 那条路说清是哪一把私钥缺了。
pub(crate) fn build_private_key_auth(
    key_id: Option<&str>,
    key_path: Option<&str>,
    passphrase: Option<String>,
    subject: &str,
) -> Result<AuthMethod, AppError> {
    let key_id = key_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let key_path = key_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if key_id.is_none() && key_path.is_none() {
        return Err(AppError::Config(format!(
            "这个连接还没有指定{}，请在连接设置里选择或导入一把",
            subject
        )));
    }
    Ok(AuthMethod::PrivateKey {
        key_id,
        key_path,
        passphrase,
    })
}

/// 从 SavedConnection 的认证方式 + keychain 组装运行时 AuthMethod。
/// 密码 / 私钥 passphrase 在 Rust 侧读取，绝不进 WebView。
/// `pub(crate)`：多机操控静默拉起复用（`multi_host::spawn_connection`）。
pub(crate) fn build_connect_auth_method(saved: &SavedConnection) -> Result<AuthMethod, AppError> {
    match saved.auth_method.as_str() {
        "Password" => {
            let password = keychain::get(&SecretSlot::SshPassword(saved.id.clone()))?
                .ok_or_else(AppError::needs_password)?;
            Ok(AuthMethod::Password { password })
        }
        "PrivateKey" => {
            let passphrase = keychain::get(&SecretSlot::SshKeyPassphrase(saved.id.clone()))?;
            build_private_key_auth(
                saved.key_id.as_deref(),
                saved.key_path.as_deref(),
                passphrase,
                "私钥",
            )
        }
        other => Err(AppError::Config(format!("不支持的认证方式: {}", other))),
    }
}

///
/// 根据 saved connection 的 auth_method 从 keychain 取凭证：
/// - Password：从 keychain 取密码（account = connection_id）
/// - PrivateKey：从 keychain 取 passphrase（account = "pk:{connection_id}"），无 passphrase 则用 None（未加密私钥）
///
/// 密码缺失返回 `KeyAuth(needs_password)`，私钥解码时另行区分口令与文件问题。
/// 安全：密码/passphrase 都在 Rust 侧从 keychain 读取，不经过前端。
///
/// 从「已保存的连接 + 系统密钥链」装配运行时连接配置。
///
/// 密码与私钥密码短语都**只在 Rust 侧**从密钥链取，不经前端。
///
/// 这是装配已保存连接的**唯一入口**：`ssh_reconnect` 与 MCP 无头连接
/// （`mcp_server::external_executor`）共用它，避免两处各写一套认证装配
/// 而在某条路径上漏掉某个认证方式或跳板机配置。
pub(crate) fn build_saved_connection_config(
    saved: &SavedConnection,
    connection_id: &str,
    trust_new_host_key: bool,
) -> Result<ConnectionConfig, AppError> {
    let auth_method = match saved.auth_method.as_str() {
        "Password" => {
            let password = keychain::get(&SecretSlot::SshPassword(connection_id.to_string()))?
                .ok_or_else(AppError::needs_password)?;
            AuthMethod::Password { password }
        }
        "PrivateKey" => {
            let passphrase =
                keychain::get(&SecretSlot::SshKeyPassphrase(connection_id.to_string()))?;
            build_private_key_auth(
                saved.key_id.as_deref(),
                saved.key_path.as_deref(),
                passphrase,
                "私钥",
            )?
        }
        other => return Err(AppError::Config(format!("不支持的认证方式: {}", other))),
    };

    let jump = build_jump_config(saved, connection_id, &auth_method)?;

    Ok(ConnectionConfig {
        host: saved.host.clone(),
        port: saved.port,
        username: saved.username.clone(),
        auth_method,
        connection_id: Some(connection_id.to_string()),
        trust_new_host_key,
        jump,
    })
}
