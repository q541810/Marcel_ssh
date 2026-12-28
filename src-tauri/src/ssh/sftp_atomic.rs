use crate::error::AppError;

#[cfg(not(target_os = "android"))]
pub use russh_sftp::client::SftpSession;

// The phone volume rejects the hard link used by OpenSSH's v3 RENAME.
// Only the signed socket handshake can attach a mount. Keep the adaptation
// here for all SFTP users (editor, upload, Agent, paste).
#[cfg(target_os = "android")]
pub struct SftpSession {
    pub(super) inner: russh_sftp::client::SftpSession,
    pub(super) mount: Option<crate::linux_runtime::PhoneMount>,
}

#[cfg(target_os = "android")]
impl std::ops::Deref for SftpSession {
    type Target = russh_sftp::client::SftpSession;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

#[cfg(any(target_os = "android", test))]
fn mounted_rename(from: &str, to: &str) -> bool {
    [from, to]
        .iter()
        .any(|path| *path == "/mnt/phone" || path.starts_with("/mnt/phone/"))
}

#[cfg(target_os = "android")]
pub(super) async fn rename_on_mount(
    mount: Option<&crate::linux_runtime::PhoneMount>,
    from: &str,
    to: &str,
) -> Option<Result<(), russh_sftp::client::error::Error>> {
    let mount = mount.filter(|_| mounted_rename(from, to))?;
    Some(
        mount
            .rename(from, to)
            .await
            .map_err(|e| russh_sftp::client::error::Error::UnexpectedBehavior(e.to_string())),
    )
}

#[cfg(target_os = "android")]
impl SftpSession {
    pub async fn rename(
        &self,
        from: impl Into<String>,
        to: impl Into<String>,
    ) -> Result<(), russh_sftp::client::error::Error> {
        let (from, to) = (from.into(), to.into());
        if let Some(result) = rename_on_mount(self.mount.as_ref(), &from, &to).await {
            return result;
        }
        self.inner.rename(from, to).await
    }
}

/// 「新建文件」只允许独占创建。让服务端在一次 OPEN 中判断同名冲突；
/// 不走编辑器的替换流程，也不解析或跟随末端链接。
pub(crate) async fn create_new_remote_file(
    sftp: &russh_sftp::client::SftpSession,
    path: &str,
) -> Result<(), AppError> {
    use russh_sftp::protocol::OpenFlags;
    use tokio::io::AsyncWriteExt;

    let flags = OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE;
    let mut file = match sftp.open_with_flags(path, flags).await {
        Ok(file) => file,
        Err(e) => {
            // SFTP v3 的失败码不一定区分同名与权限问题。补查仅用于提示，
            // 无论查到什么都不能降级为普通 OPEN 或覆盖写。
            if sftp.symlink_metadata(path).await.is_ok() {
                return Err(AppError::Ssh("已存在同名文件或目录，请换一个名称".into()));
            }
            return Err(AppError::Ssh(format!("无法独占创建远程文件: {e}")));
        }
    };
    file.shutdown()
        .await
        .map_err(|e| AppError::Ssh(format!("未能确认新文件已关闭，请刷新目录: {e}")))
}

pub(crate) fn has_utf8_bom(data: &[u8]) -> bool {
    data.starts_with(b"\xEF\xBB\xBF")
}

/// 文件编辑器、Agent 读写和审批预览使用同一整读上限。
pub(crate) const MAX_READ_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// stat 只作预分配提示，不作为 EOF。服务器少报大小时仍然按真实长度报错，
/// 超限后的数据只计数，不扩大缓冲。调用方必须检查返回的实际字节数再使用内容。
pub(crate) async fn read_editable_file(
    sftp: &russh_sftp::client::SftpSession,
    path: &str,
    reported_len: u64,
) -> Result<(Vec<u8>, u64), russh_sftp::client::error::Error> {
    use tokio::io::AsyncReadExt;

    let mut file = sftp.open(path).await?;
    let mut data = Vec::with_capacity(reported_len.clamp(32, MAX_READ_FILE_BYTES) as usize + 1);
    (&mut file)
        .take(MAX_READ_FILE_BYTES + 1)
        .read_to_end(&mut data)
        .await?;
    let mut size = data.len() as u64;
    if size > MAX_READ_FILE_BYTES {
        // 复用已超限的前缀读到 EOF，尾部的 I/O 错误仍优先于大小错误。
        loop {
            let n = file.read(&mut data[..128 * 1024]).await?;
            if n == 0 {
                break;
            }
            size += n as u64;
        }
    }
    Ok((data, size))
}

pub(crate) fn remote_parent_path(path: &str) -> Result<&str, AppError> {
    let normalized = path.trim_end_matches('/');
    let Some(idx) = normalized.rfind('/') else {
        return Err(AppError::Ssh("远程路径无效".into()));
    };
    Ok(if idx == 0 { "/" } else { &normalized[..idx] })
}

/// 为远程路径生成隐藏 sidecar 临时路径（同目录，`.name.marcel-{label}-{uuid}`）。
/// `pub(crate)`：Agent 传输工具复用（上传/下载走临时文件 + 原子提交）。
pub(crate) fn remote_sidecar_path(path: &str, label: &str) -> Result<String, AppError> {
    let normalized = path.trim_end_matches('/');
    let parent = remote_parent_path(normalized)?;
    let name = &normalized[normalized.rfind('/').unwrap() + 1..];
    if name.is_empty() {
        return Err(AppError::Ssh("远程文件名不能为空".into()));
    }
    let sidecar = format!(".{}.marcel-{}-{}", name, label, uuid::Uuid::new_v4());
    Ok(if parent == "/" {
        format!("/{}", sidecar)
    } else {
        format!("{}/{}", parent, sidecar)
    })
}

/// 解析提交目标：目标是符号链接时返回链接指向的真实文件路径，
/// 让提交「写穿」链接（与 shell 里 `> link` 语义一致），而不是用普通文件
/// 把链接替换掉。相对链接目标按链接所在目录解析；悬空链接（canonicalize
/// 失败）退化为手工解析，因为用户的本意就是让那个路径出现文件。
async fn resolve_commit_target(
    sftp: &russh_sftp::client::SftpSession,
    target_path: &str,
) -> Result<String, AppError> {
    let mut current = target_path.to_string();
    // 上限 8 层：REALPATH 通常一次就解完，手工解析一次一层，防御链接环路。
    for _ in 0..8 {
        match sftp.symlink_metadata(&current).await {
            Ok(meta) if meta.is_symlink() => {
                if let Ok(real) = sftp.canonicalize(&current).await {
                    current = real;
                    continue;
                }
                let link = sftp
                    .read_link(&current)
                    .await
                    .map_err(|e| AppError::Ssh(format!("解析符号链接失败: {}", e)))?;
                current = if link.starts_with('/') {
                    link
                } else {
                    match current.rfind('/') {
                        Some(0) => format!("/{}", link),
                        Some(idx) => format!("{}/{}", &current[..idx], link),
                        None => link,
                    }
                };
            }
            _ => break,
        }
    }
    Ok(current)
}

/// 提交后还原目标原有权限位：rename 不继承被覆盖 inode 的 mode（sidecar 是
/// 新建文件，服务器按 umask 给 0644），不还原就会把 0600 的 .env / 脚本、
/// 0755 的可执行文件悄悄放宽或改窄。失败只告警——数据已经提交成功，
/// 这时报错会让调用方误以为没写进去。
async fn restore_remote_permissions(
    sftp: &russh_sftp::client::SftpSession,
    target_path: &str,
    mode: Option<u32>,
) {
    let Some(mode) = mode else {
        return;
    };
    let mut attrs = russh_sftp::protocol::FileAttributes::empty();
    // 只带 MODE 位（不含文件类型位），SETSTAT 只改权限，不动大小/时间。
    attrs.permissions = Some(mode & 0o7777);
    if let Err(e) = sftp.set_metadata(target_path, attrs).await {
        log::warn!(
            "[sftp] 还原远程文件权限位失败 {} (mode={:o}): {}",
            target_path,
            mode & 0o7777,
            e
        );
    }
}

/// 把临时远端文件原子提交到目标路径（可覆盖或拒绝覆盖已有）。
/// 编辑器与 Agent 写入走整段提交，传输任务在目标检查与改名之间另有取消点。
pub(crate) async fn commit_remote_temp_file(
    sftp: &SftpSession,
    temp_path: &str,
    target_path: &str,
    allow_replace: bool,
) -> Result<(), AppError> {
    let target = resolve_commit_target(sftp, target_path).await?;
    let result = async {
        let existing = check_commit_target(sftp, &target, allow_replace).await?;
        commit_checked_temp_file(sftp, temp_path, &target, existing).await
    }
    .await;
    if result.is_err() {
        let _ = sftp.remove_file(temp_path).await;
    }
    result
}

/// 上传在发出 RENAME 前仍可取消，因此先单独完成可中断的目标检查。
pub(super) async fn prepare_upload_target(
    sftp: &SftpSession,
    target_path: &str,
) -> Result<String, AppError> {
    let target = resolve_commit_target(sftp, target_path).await?;
    check_commit_target(sftp, &target, false).await?;
    Ok(target)
}

pub(super) async fn check_commit_target(
    sftp: &SftpSession,
    target: &str,
    allow_replace: bool,
) -> Result<Option<russh_sftp::protocol::FileAttributes>, AppError> {
    let existing = sftp.symlink_metadata(target).await.ok();
    if existing.as_ref().is_some_and(|m| m.is_symlink()) {
        return Err(AppError::Ssh("目标路径是符号链接，已取消写入".into()));
    }
    if let Some(meta) = &existing {
        if meta.is_dir() {
            return Err(AppError::Ssh("目标路径已存在同名目录".into()));
        }
        if !allow_replace {
            return Err(AppError::Ssh(
                "远程文件已存在，请先删除或重命名再上传".into(),
            ));
        }
    }
    Ok(existing)
}

/// 目标不存在时只发一次 RENAME，失败由持有临时文件的调用方清理。
pub(super) async fn commit_new_file(
    sftp: &SftpSession,
    temp_path: &str,
    target: &str,
) -> Result<(), AppError> {
    sftp.rename(temp_path, target)
        .await
        .map_err(|e| AppError::Ssh(format!("提交远程文件失败: {}", e)))
}

/// 目标检查已完成。第一次改名可能会移走原文件，此后必须完成提交或回滚。
/// 失败时由持有临时文件的调用方清理。
pub(super) async fn commit_checked_temp_file(
    sftp: &SftpSession,
    temp_path: &str,
    target: &str,
    existing: Option<russh_sftp::protocol::FileAttributes>,
) -> Result<(), AppError> {
    let Some(existing) = existing else {
        return commit_new_file(sftp, temp_path, target).await;
    };

    let backup_path = remote_sidecar_path(target, "backup")?;
    if let Err(e) = sftp.rename(target, &backup_path).await {
        return Err(AppError::Ssh(format!("备份远程文件失败: {}", e)));
    }

    if let Err(e) = sftp.rename(temp_path, target).await {
        let _ = sftp.rename(&backup_path, target).await;
        return Err(AppError::Ssh(format!("提交远程文件失败: {}", e)));
    }

    let _ = sftp.remove_file(&backup_path).await;
    restore_remote_permissions(sftp, target, existing.permissions).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{has_utf8_bom, remote_sidecar_path};

    #[tokio::test]
    async fn editable_file_reads_to_eof_but_does_not_grow_the_buffer_after_the_limit() {
        use russh_sftp::protocol::{Data, FileAttributes, Handle, OpenFlags, StatusCode};
        use russh_sftp::server;

        struct Source;
        impl server::Handler for Source {
            type Error = StatusCode;
            fn unimplemented(&self) -> StatusCode {
                StatusCode::OpUnsupported
            }
            async fn open(
                &mut self,
                id: u32,
                path: String,
                flags: OpenFlags,
                _: FileAttributes,
            ) -> Result<Handle, StatusCode> {
                assert_eq!(flags.bits(), OpenFlags::READ.bits());
                Ok(Handle { id, handle: path })
            }
            async fn read(
                &mut self,
                id: u32,
                handle: String,
                offset: u64,
                len: u32,
            ) -> Result<Data, StatusCode> {
                let size = match handle.as_str() {
                    "/small" => 135,
                    "/exact" => super::MAX_READ_FILE_BYTES,
                    "/broken" if offset > super::MAX_READ_FILE_BYTES => {
                        return Err(StatusCode::Failure)
                    }
                    _ => super::MAX_READ_FILE_BYTES + 1000,
                };
                if offset >= size {
                    return Err(StatusCode::Eof);
                }
                let chunk = u64::from(len).min(size - offset).min(32 * 1024);
                Ok(Data {
                    id,
                    data: vec![b'x'; chunk as usize],
                })
            }
        }

        let (client, peer) = tokio::io::duplex(64 * 1024);
        server::run(peer, Source).await;
        let sftp = russh_sftp::client::SftpSession::new(client).await.unwrap();
        let limit = super::MAX_READ_FILE_BYTES;
        for (path, hint, expected) in [
            ("/small", 0, 135),
            ("/small", 2048, 135),
            ("/exact", limit, limit),
            ("/growing", 123, limit + 1000),
        ] {
            let (data, size) = super::read_editable_file(&sftp, path, hint).await.unwrap();
            assert_eq!(size, expected);
            assert_eq!(data.len() as u64, expected.min(limit + 1));
            assert!(data.iter().all(|&value| value == b'x'));
        }
        assert!(super::read_editable_file(&sftp, "/broken", limit)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn new_file_uses_exclusive_open_and_reports_name_conflicts() {
        use russh_sftp::protocol::{Attrs, FileAttributes, Handle, OpenFlags, Status, StatusCode};
        use russh_sftp::server;

        struct MockDir {
            created: bool,
        }

        impl server::Handler for MockDir {
            type Error = StatusCode;
            fn unimplemented(&self) -> StatusCode {
                StatusCode::OpUnsupported
            }
            async fn open(
                &mut self,
                id: u32,
                path: String,
                flags: OpenFlags,
                _: FileAttributes,
            ) -> Result<Handle, StatusCode> {
                let expected = OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE;
                if path != "/notes.txt" || flags.bits() != expected.bits() {
                    return Err(StatusCode::OpUnsupported);
                }
                if self.created {
                    return Err(StatusCode::Failure);
                }
                self.created = true;
                Ok(Handle { id, handle: path })
            }
            async fn close(&mut self, id: u32, _: String) -> Result<Status, StatusCode> {
                Ok(Status {
                    id,
                    status_code: StatusCode::Ok,
                    error_message: String::new(),
                    language_tag: String::new(),
                })
            }
            async fn lstat(&mut self, id: u32, _: String) -> Result<Attrs, StatusCode> {
                if !self.created {
                    return Err(StatusCode::NoSuchFile);
                }
                Ok(Attrs {
                    id,
                    attrs: FileAttributes::default(),
                })
            }
        }

        let (client, peer) = tokio::io::duplex(64 * 1024);
        server::run(peer, MockDir { created: false }).await;
        let sftp = russh_sftp::client::SftpSession::new(client).await.unwrap();
        super::create_new_remote_file(&sftp, "/notes.txt")
            .await
            .unwrap();
        let conflict = super::create_new_remote_file(&sftp, "/notes.txt")
            .await
            .unwrap_err();
        assert!(conflict.to_string().contains("已存在同名"));
    }

    #[test]
    fn phone_mount_match_respects_component_boundaries() {
        assert!(super::mounted_rename("/mnt/phone/.tmp", "/mnt/phone/文档"));
        assert!(super::mounted_rename("/root/dir", "/mnt/phone"));
        assert!(super::mounted_rename("/mnt/phone", "/root/dir"));
        assert!(!super::mounted_rename(
            "/mnt/phone-2/file",
            "/root/mnt/phone"
        ));
    }

    #[test]
    fn detects_utf8_bom() {
        assert!(has_utf8_bom(b"\xEF\xBB\xBFtext"));
        assert!(!has_utf8_bom(b"text"));
    }

    #[test]
    fn sidecar_path_stays_next_to_target() {
        // 与人类编辑器同款：临时文件与目标同目录，rename 才是同文件系统的原子替换
        let sidecar = remote_sidecar_path("./notes.txt", "edit").unwrap();
        assert!(
            sidecar.starts_with("./.notes.txt.marcel-edit-"),
            "{}",
            sidecar
        );

        let abs = remote_sidecar_path("/etc/ssh/sshd_config", "edit").unwrap();
        assert!(
            abs.starts_with("/etc/ssh/.sshd_config.marcel-edit-"),
            "{}",
            abs
        );

        assert!(remote_sidecar_path("notes.txt", "edit").is_err());
    }
}
