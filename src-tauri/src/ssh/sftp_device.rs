//! 手机端文件端点。系统文档由选择器授权，Linux 和已连接的其他会话复用 SFTP 流。
use crate::{error::AppError, util::validate_sftp_remote_path};
use std::path::Path;

/// 本机中转的系统目录/凭据保护。Debian 的 /root 是工作目录，不是宿主机的 root。
pub(crate) fn linux_path(raw: &str, agent: bool) -> Result<String, AppError> {
    let expanded = raw.strip_prefix("~/").map(|path| format!("/root/{path}"));
    let path = validate_sftp_remote_path(expanded.as_deref().unwrap_or(raw))?;
    if path.contains('\\') || path.ends_with('/') || path.split('/').any(|s| s == ".") {
        return Err(AppError::Ssh("请提供完整的 Linux 文件路径".into()));
    }
    if agent
        && [
            "/root/.ssh",
            "/root/.gnupg",
            "/root/.aws",
            "/root/.config",
            "/root/.kube",
            "/etc",
            "/boot",
            "/usr",
            "/bin",
            "/sbin",
            "/lib",
            "/proc",
            "/sys",
            "/dev",
            "/var",
        ]
        .iter()
        .any(|dir| Path::new(&path).starts_with(dir))
    {
        return Err(AppError::Agent(
            "本机 Linux 中转路径位于受保护的目录，请改用普通工作目录。".into(),
        ));
    }
    Ok(path)
}

#[cfg(target_os = "android")]
pub(crate) use mobile::*;

#[cfg(target_os = "android")]
mod mobile {
    use super::*;
    use crate::{
        emit_event,
        linux_runtime::Environment,
        ssh::{
            connection::SshManager,
            sftp_atomic::{
                commit_resolved_temp_file, remote_parent_path, remote_sidecar_path, SftpSession,
            },
            sftp_transfer::{check_cancelled, stream_remote_to_writer, stream_to_document},
        },
        util::{is_content_uri, open_content_uri_file, ContentOpenMode},
    };
    use russh_sftp::{
        client::error::Error,
        protocol::{OpenFlags, StatusCode},
    };
    use tauri::AppHandle;
    use tokio::{
        io::{AsyncRead, AsyncWriteExt},
        sync::watch::Receiver,
    };

    pub(crate) enum FileHost {
        Linux(Environment),
        Connected(String),
    }

    impl FileHost {
        async fn session(&self, ssh: &SshManager) -> Result<(String, String), AppError> {
            match self {
                Self::Linux(guest) => {
                    Ok((ssh.open_linux(guest, None, None).await?, guest.name.clone()))
                }
                Self::Connected(id) => {
                    if !ssh.list_sessions().await.contains(id) {
                        return Err(AppError::Ssh("另一端的会话已断开，请重新选择".into()));
                    }
                    Ok((id.clone(), "所选会话".to_owned()))
                }
            }
        }
    }

    pub(crate) enum DeviceFile {
        Sftp {
            host: FileHost,
            path: String,
            agent: bool,
        },
        Document(String),
    }
    pub(crate) struct Source {
        pub reader: Box<dyn AsyncRead + Send + Unpin>,
        pub size: u64,
        pub known: bool,
    }
    impl DeviceFile {
        pub(crate) fn linux(guest: Environment, path: &str, agent: bool) -> Result<Self, AppError> {
            Ok(Self::Sftp {
                host: FileHost::Linux(guest),
                path: linux_path(path, agent)?,
                agent,
            })
        }

        /// Manual transfers only. The Agent's bound environment cannot be
        /// changed by a tool argument or by switching tabs.
        pub(crate) fn peer(current: &str, id: String, path: &str) -> Result<Self, AppError> {
            if current == id || id.is_empty() {
                return Err(AppError::Ssh("请另选一个已连接的会话".into()));
            }
            Ok(Self::Sftp {
                host: FileHost::Connected(id),
                path: linux_path(path, false)?,
                agent: false,
            })
        }

        pub(crate) async fn source(
            &self,
            ssh: &SshManager,
            app: &AppHandle,
        ) -> Result<Source, AppError> {
            match self {
                Self::Document(uri) if is_content_uri(uri) => {
                    let file = open_content_uri_file(app, uri.to_owned(), ContentOpenMode::Read)
                        .await
                        .map_err(|_| {
                            AppError::Ssh("无法读取选择的手机文档，请重新选择文件".into())
                        })?;
                    let size = file.metadata().await.map(|m| m.len()).unwrap_or_default();
                    Ok(Source {
                        reader: Box::new(file),
                        size,
                        known: size > 0,
                    })
                }
                Self::Document(_) => Err(AppError::Ssh("请选择手机文档".into())),
                Self::Sftp { host, path, agent } => {
                    let (id, label) = host.session(ssh).await?;
                    let sftp = ssh.open_sftp(&id).await?;
                    let real = sftp
                        .canonicalize(path)
                        .await
                        .map_err(|_| AppError::Ssh(format!("在「{label}」里找不到 {path}")))?;
                    let real = linux_path(&real, *agent)?;
                    let meta = sftp.symlink_metadata(&real).await.map_err(|e| {
                        AppError::Ssh(format!("无法读取「{label}」的文件信息，{e}"))
                    })?;
                    if !meta.is_regular() {
                        return Err(AppError::Ssh("只能上传普通文件".into()));
                    }
                    let file = sftp
                        .open(&real)
                        .await
                        .map_err(|e| AppError::Ssh(format!("无法打开「{label}」的文件，{e}")))?;
                    Ok(Source {
                        reader: Box::new(file),
                        size: meta.len(),
                        known: true,
                    })
                }
            }
        }

        #[allow(clippy::too_many_arguments)]
        pub(crate) async fn download(
            &self,
            ssh: &SshManager,
            app: &AppHandle,
            session_id: &str,
            remote: &str,
            transfer_id: &str,
            total: Option<u64>,
            overwrite: bool,
            cancel: &mut Receiver<bool>,
        ) -> Result<u64, AppError> {
            check_cancelled(cancel, "下载已取消")?;
            let (raw, chunk) = ssh.open_sftp_raw(session_id).await?;
            let raw = std::sync::Arc::new(raw);
            let handle = raw
                .open(remote, OpenFlags::READ, Default::default())
                .await
                .map_err(|e| AppError::Ssh(format!("打开源文件失败，{e}")))?
                .handle;
            match self {
                Self::Document(uri) if is_content_uri(uri) => {
                    stream_to_document(app, uri, raw, &handle, chunk, cancel, transfer_id, total)
                        .await
                        .map_err(|e| match e {
                            AppError::Cancelled(_) => e,
                            _ => AppError::Ssh("写入手机文档失败，请确认可用空间和文件权限".into()),
                        })
                }
                Self::Document(_) => Err(AppError::Ssh("请选择手机保存位置".into())),
                Self::Sftp { host, path, agent } => {
                    let (local_id, label) = host.session(ssh).await?;
                    let sftp = ssh.open_sftp(&local_id).await?;
                    let target = prepare_target(&sftp, path, *agent, overwrite).await?;
                    let temp = remote_sidecar_path(&target, "download")?;
                    check_cancelled(cancel, "下载已取消")?;
                    let mut file = sftp
                        .open_with_flags(
                            &temp,
                            OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                        )
                        .await
                        .map_err(|e| AppError::Ssh(format!("在「{label}」中创建文件失败，{e}")))?;
                    let result = async {
                        let written = stream_remote_to_writer(
                            Some(app),
                            raw,
                            &handle,
                            chunk,
                            &mut file,
                            cancel,
                            transfer_id,
                            total,
                            None,
                        )
                        .await?;
                        file.shutdown()
                            .await
                            .map_err(|e| AppError::Ssh(format!("保存文件失败，{e}")))?;
                        check_cancelled(cancel, "下载已取消")?;
                        commit_resolved_temp_file(&sftp, &temp, &target, overwrite).await?;
                        Ok(written)
                    }
                    .await;
                    let written = match result {
                        Ok(written) => written,
                        Err(e) => {
                            drop(file);
                            let _ = sftp.remove_file(&temp).await;
                            return Err(e);
                        }
                    };
                    emit_event(
                        app,
                        "sftp-download-done",
                        serde_json::json!({"downloadId":transfer_id,"written":written}),
                    );
                    Ok(written)
                }
            }
        }
    }

    fn absent(e: &Error) -> bool {
        matches!(e, Error::Status(s) if s.status_code==StatusCode::NoSuchFile)
    }

    async fn prepare_target(
        sftp: &SftpSession,
        path: &str,
        agent: bool,
        overwrite: bool,
    ) -> Result<String, AppError> {
        let parent = remote_parent_path(path)?;
        let mut current = String::new();
        for part in parent.split('/').filter(|s| !s.is_empty()) {
            current.push('/');
            current.push_str(part);
            match sftp.symlink_metadata(&current).await {
                Ok(m) if m.is_dir() => {}
                Ok(m) if m.is_symlink() => {
                    let real = sftp
                        .canonicalize(&current)
                        .await
                        .map_err(|_| AppError::Ssh("无法解析目标目录链接".into()))?;
                    current = linux_path(&real, agent)?;
                }
                Ok(_) => return Err(AppError::Ssh("目标的上级路径不是文件夹".into())),
                Err(e) if agent && absent(&e) => {
                    sftp.create_dir(&current)
                        .await
                        .map_err(|e| AppError::Ssh(format!("无法创建目标目录 {current}，{e}")))?;
                }
                Err(e) => return Err(AppError::Ssh(format!("无法进入目标目录 {current}，{e}"))),
            }
        }
        let leaf = path.rsplit('/').next().unwrap_or_default();
        let target = linux_path(&format!("{current}/{leaf}"), agent)?;
        match sftp.symlink_metadata(&target).await {
            Ok(m) if !m.is_regular() => Err(AppError::Ssh(
                "目标位置已有同名目录、链接或特殊文件，无法覆盖".into(),
            )),
            Ok(_) if !overwrite => Err(AppError::Ssh(
                "目标位置已有同名文件，请换一个文件名或确认覆盖".into(),
            )),
            Err(e) if !absent(&e) => Err(AppError::Ssh(format!("无法检查目标文件，{e}"))),
            _ => Ok(target),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linux_paths_do_not_interpret_android_handles_or_traversal() {
        for path in [
            "content://foo/item",
            "file:///tmp/data",
            "../file",
            "/tmp/../root/test",
            "/tmp/\0",
            "/root/",
            "/root/./.ssh/key",
            r"C:\foo",
        ] {
            assert!(linux_path(path, false).is_err(), "{path}");
        }
        assert_eq!(
            linux_path("~/Downloads/资料.tar", true).unwrap(),
            "/root/Downloads/资料.tar"
        );
    }
    #[test]
    fn agent_protects_linux_secrets_even_with_aliases() {
        for path in [
            "~/.ssh/id_ed25519",
            "//root///.aws/profile",
            "/etc/passwd",
            "/proc/self/mem",
            "/dev/zero",
        ] {
            assert!(linux_path(path, true).is_err(), "{path}");
        }
        assert!(linux_path("/root/.ssh-notes", true).is_ok());
        assert!(linux_path("/etc/hosts", false).is_ok());
    }
}
