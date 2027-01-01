use serde::Serialize;

/// 凭据（**私钥或密码**）认证失败的具体原因。
///
/// 存在的理由：前端要据此决定**下一步该让用户做什么**。大部分取值只出现在私钥
/// 流程，只有 `NeedsPassphrase` / `BadPassphrase` 该弹私钥密码框；`Rejected` 两条
/// 流程共用——私钥流程里是"这把密钥被服务器拒了"，密码流程里是"这份密码被服务器
/// 拒了"（见 `ssh/manager.rs` 的 `authenticate`）。前端在各自的流程里读同一个码做
/// 各自该做的事：密码被拒要重新追问并覆盖密钥链里那份打错的（`src/lib/privateKey.ts`
/// 的 `isPasswordRejected`）。此前所有私钥失败都退化成同一个字符串，于是
/// "密钥文件根本不存在"也会弹密码框，用户输完还是失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyAuthCode {
    /// 本设备未保存 SSH 登录密码
    NeedsPassword,
    /// 私钥文件不存在或已被移动
    KeyNotFound,
    /// 私钥读不出来（权限不足、内容损坏、不是文本）
    KeyUnreadable,
    /// 私钥带密码，需要用户输入
    NeedsPassphrase,
    /// 私钥密码不正确
    BadPassphrase,
    /// 不是可识别的私钥格式
    UnsupportedKey,
    /// 连接引用的密钥已从密钥库删除
    KeyMissingFromStore,
    /// 服务器拒绝了这份凭据：私钥流程里是这把密钥，密码流程里是这份密码。
    /// 两条流程共用这一档，前端据此决定"要不要让用户重输"（见枚举文档）。
    Rejected,
}

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("SSH error: {0}")]
    Ssh(String),
    #[error("SFTP error (code {code}): {message}")]
    Sftp { message: String, code: u32 },
    #[error("Agent error: {0}")]
    Agent(String),
    #[error("{0}")]
    ConversationBusy(String),
    #[error("{0}")]
    PluginConflict(String),
    #[error("LLM error: {0}")]
    Llm(String),
    /// 只供宿主判断终态，保留前端已有的 Llm 错误契约。
    #[error("LLM error: {0}")]
    LlmTimeout(String),
    #[error("Config error: {0}")]
    Config(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error(
        "Host key mismatch for {host}:{port} (stored {stored_algorithm} {stored_fingerprint}, presented {presented_algorithm} {presented_fingerprint})"
    )]
    HostKeyMismatch {
        host: String,
        port: u16,
        stored_algorithm: String,
        stored_fingerprint: String,
        presented_algorithm: String,
        presented_fingerprint: String,
    },
    #[error("Host key verification failed: {0}")]
    HostKeyVerification(String),
    #[error("Update error: {0}")]
    Update(String),
    #[error("Network error: {0}")]
    Network(String),
    #[error("已取消: {0}")]
    Cancelled(String),
    /// 凭据（私钥或密码）认证失败，带机器可读的原因码（见 `KeyAuthCode`）。
    /// `message` 已是给用户看的中文文案，前端直接展示。
    #[error("{message}")]
    KeyAuth { code: KeyAuthCode, message: String },
    #[error("跳板机认证失败：{message}")]
    JumpAuth { code: KeyAuthCode, message: String },
    #[error("sudo 没有可用的自动凭据，或密码已被服务器拒绝；这次调用不会弹密码框。命令可能已部分执行，请勿整段重试")]
    SudoAuthRequired,
    #[error("{0}")]
    Other(String),
}

impl AppError {
    pub(crate) fn for_jump(self) -> Self {
        match self {
            Self::KeyAuth { code, message } => Self::JumpAuth { code, message },
            other => other,
        }
    }

    pub(crate) fn needs_password() -> Self {
        Self::KeyAuth {
            code: KeyAuthCode::NeedsPassword,
            message: "本设备未保存 SSH 密码，请输入密码".into(),
        }
    }
}

// Tauri requires Serialize for command return errors. Errors are serialized as
// a structured object `{ kind, message, data? }` so the frontend can reliably
// branch on `kind` (e.g. to drive the host-key-mismatch confirmation flow)
// without resorting to string parsing.
impl Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        let mut m = serializer.serialize_map(Some(3))?;
        match self {
            AppError::HostKeyMismatch {
                host,
                port,
                stored_algorithm,
                stored_fingerprint,
                presented_algorithm,
                presented_fingerprint,
            } => {
                m.serialize_entry("kind", "HostKeyMismatch")?;
                m.serialize_entry("message", &self.to_string())?;
                m.serialize_entry(
                    "data",
                    &serde_json::json!({
                        "host": host,
                        "port": port,
                        "storedAlgorithm": stored_algorithm,
                        "storedFingerprint": stored_fingerprint,
                        "presentedAlgorithm": presented_algorithm,
                        "presentedFingerprint": presented_fingerprint,
                    }),
                )?;
            }
            other => {
                let kind = match other {
                    AppError::Ssh(_) => "Ssh",
                    AppError::Sftp { .. } => "Sftp",
                    AppError::Agent(_) => "Agent",
                    AppError::ConversationBusy(_) => "ConversationBusy",
                    AppError::PluginConflict(_) => "PluginConflict",
                    AppError::Llm(_) | AppError::LlmTimeout(_) => "Llm",
                    AppError::Config(_) => "Config",
                    AppError::Update(_) => "Update",
                    AppError::Network(_) => "Network",
                    AppError::Cancelled(_) => "Cancelled",
                    AppError::Io(_) => "Io",
                    AppError::Serde(_) => "Serde",
                    AppError::HostKeyVerification(_) => "HostKeyVerification",
                    AppError::KeyAuth { .. } | AppError::JumpAuth { .. } => "KeyAuth",
                    AppError::SudoAuthRequired => "SudoAuthRequired",
                    AppError::Other(_) => "Other",
                    AppError::HostKeyMismatch { .. } => unreachable!(),
                };
                m.serialize_entry("kind", kind)?;
                m.serialize_entry("message", &other.to_string())?;
                match other {
                    AppError::Sftp { code, .. } => {
                        m.serialize_entry("data", &serde_json::json!({ "code": code }))?;
                    }
                    // 凭据失败的原因码：前端据此决定下一步（弹私钥密码框 / 重问密码）
                    AppError::KeyAuth { code, .. } => {
                        m.serialize_entry("data", &serde_json::json!({ "code": code }))?;
                    }
                    AppError::JumpAuth { code, .. } => {
                        m.serialize_entry(
                            "data",
                            &serde_json::json!({ "code": code, "hop": "jump" }),
                        )?;
                    }
                    _ => {}
                }
            }
        }
        m.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn serialize_err(err: &AppError) -> serde_json::Value {
        serde_json::to_value(err).expect("serialization should succeed")
    }

    fn kind_of(v: &serde_json::Value) -> &str {
        v.get("kind").and_then(|k| k.as_str()).unwrap_or("")
    }

    fn message_of(v: &serde_json::Value) -> &str {
        v.get("message").and_then(|k| k.as_str()).unwrap_or("")
    }

    #[test]
    fn ssh_serializes_correctly() {
        let v = serialize_err(&AppError::Ssh("connection refused".into()));
        assert_eq!(kind_of(&v), "Ssh");
        assert!(message_of(&v).contains("connection refused"));
    }

    #[test]
    fn sftp_serializes_with_code() {
        let v = serialize_err(&AppError::Sftp {
            message: "no such file".into(),
            code: 2,
        });
        assert_eq!(kind_of(&v), "Sftp");
        assert_eq!(
            v.get("data")
                .and_then(|d| d.get("code"))
                .and_then(|c| c.as_u64()),
            Some(2)
        );
    }

    #[test]
    fn sftp_serializes_without_code_on_old_variants() {
        let v = serialize_err(&AppError::Llm("timeout".into()));
        assert_eq!(kind_of(&v), "Llm");
        assert!(v.get("data").is_none());
    }

    #[test]
    fn host_key_mismatch_serializes_full_data() {
        let v = serialize_err(&AppError::HostKeyMismatch {
            host: "example.com".into(),
            port: 22,
            stored_algorithm: "ssh-ed25519".into(),
            stored_fingerprint: "SHA256:abc".into(),
            presented_algorithm: "ssh-ed25519".into(),
            presented_fingerprint: "SHA256:def".into(),
        });
        assert_eq!(kind_of(&v), "HostKeyMismatch");
        let data = v.get("data").expect("HostKeyMismatch must have data");
        assert_eq!(
            data.get("host").and_then(|h| h.as_str()),
            Some("example.com")
        );
        assert_eq!(data.get("port").and_then(|p| p.as_u64()), Some(22));
        assert_eq!(
            data.get("storedAlgorithm").and_then(|s| s.as_str()),
            Some("ssh-ed25519")
        );
    }

    #[test]
    fn key_auth_serializes_with_code_and_bare_message() {
        let err = AppError::KeyAuth {
            code: KeyAuthCode::NeedsPassphrase,
            message: "此私钥已加密，请输入私钥密码".into(),
        };
        let v = serialize_err(&err);
        assert_eq!(kind_of(&v), "KeyAuth");
        // message 就是给用户看的那句话，不带技术前缀
        assert_eq!(message_of(&v), "此私钥已加密，请输入私钥密码");
        assert_eq!(
            v.get("data")
                .and_then(|d| d.get("code"))
                .and_then(|c| c.as_str()),
            Some("needs_passphrase")
        );
    }

    #[test]
    fn every_key_auth_code_round_trips_as_snake_case() {
        for (code, expected) in [
            (KeyAuthCode::NeedsPassword, "needs_password"),
            (KeyAuthCode::KeyNotFound, "key_not_found"),
            (KeyAuthCode::KeyUnreadable, "key_unreadable"),
            (KeyAuthCode::NeedsPassphrase, "needs_passphrase"),
            (KeyAuthCode::BadPassphrase, "bad_passphrase"),
            (KeyAuthCode::UnsupportedKey, "unsupported_key"),
            (KeyAuthCode::KeyMissingFromStore, "key_missing_from_store"),
            (KeyAuthCode::Rejected, "rejected"),
        ] {
            let v = serde_json::to_value(code).expect("code should serialize");
            assert_eq!(v.as_str(), Some(expected));
        }
    }

    #[test]
    fn jump_auth_keeps_reason_and_hop() {
        for code in [
            KeyAuthCode::NeedsPassword,
            KeyAuthCode::NeedsPassphrase,
            KeyAuthCode::BadPassphrase,
            KeyAuthCode::Rejected,
        ] {
            let v = serialize_err(
                &AppError::KeyAuth {
                    code,
                    message: "test".into(),
                }
                .for_jump(),
            );
            assert_eq!(kind_of(&v), "KeyAuth");
            assert_eq!(v["data"]["hop"], "jump");
            assert_eq!(v["data"]["code"], serde_json::to_value(code).unwrap());
        }
        assert_eq!(
            kind_of(&serialize_err(&AppError::Ssh("network".into()).for_jump())),
            "Ssh"
        );
    }

    #[test]
    fn every_variant_serializes_with_kind() {
        let cases: Vec<(&str, AppError)> = vec![
            ("Agent", AppError::Agent("test".into())),
            (
                "ConversationBusy",
                AppError::ConversationBusy("busy".into()),
            ),
            ("Llm", AppError::Llm("test".into())),
            ("Config", AppError::Config("test".into())),
            (
                "Io",
                AppError::Io(std::io::Error::new(std::io::ErrorKind::Other, "test")),
            ),
            (
                "Serde",
                AppError::Serde(serde_json::from_str::<serde_json::Value>("invalid").unwrap_err()),
            ),
            ("Update", AppError::Update("test".into())),
            (
                "HostKeyVerification",
                AppError::HostKeyVerification("test".into()),
            ),
            ("Cancelled", AppError::Cancelled("test".into())),
            (
                "KeyAuth",
                AppError::KeyAuth {
                    code: KeyAuthCode::Rejected,
                    message: "test".into(),
                },
            ),
            ("Other", AppError::Other("test".into())),
        ];
        for (expected_kind, err) in cases {
            let v = serialize_err(&err);
            assert_eq!(
                kind_of(&v),
                expected_kind,
                "variant should serialize as kind={expected_kind}"
            );
            assert!(!message_of(&v).is_empty(), "message must not be empty");
        }
    }

    #[test]
    fn io_error_from_conversion() {
        let io_err = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
        let app_err: AppError = io_err.into();
        let v = serialize_err(&app_err);
        assert_eq!(kind_of(&v), "Io");
        assert!(message_of(&v).contains("denied"));
    }

    #[test]
    fn serde_error_from_conversion() {
        let json_err = serde_json::from_str::<i32>("not a number").unwrap_err();
        let app_err: AppError = json_err.into();
        let v = serialize_err(&app_err);
        assert_eq!(kind_of(&v), "Serde");
    }

    #[test]
    fn display_output_is_meaningful() {
        let err = AppError::Ssh("refused".into());
        assert!(err.to_string().contains("refused"));

        let err = AppError::Sftp {
            message: "no file".into(),
            code: 2,
        };
        let s = err.to_string();
        assert!(s.contains("no file"));
        assert!(s.contains("2"));
    }
}
