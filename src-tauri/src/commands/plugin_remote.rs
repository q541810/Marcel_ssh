//! 文件菜单/预览里的远程元数据操作。选中项来自宿主，插件只能提交一个新名称。
//! 确认前不访问远端。确认后复核连接代次、插件修订和受保护路径策略，不执行 shell。
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::{FileAttributes, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, Write};
use std::sync::Arc;
use tauri::State;

use crate::agent::risk::{Disposition, SecurityPolicy};
use crate::error::AppError;
use crate::plugins::{PluginManager, MAX_BUFFER_BYTES};
use crate::ssh::sftp_shared::MetadataSession;
use crate::util::validate_sftp_remote_path;
use crate::AppState;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileRequest {
    id: String,
    revision: String,
    entry: String,
    operation: String,
    request_id: String,
    permit: Option<String>,
    session_id: String,
    path: String,
    is_directory: bool,
    size: Option<u64>,
    input: String,
}

/// 仅给 Marcel 的确认层。UI 用握手信息显示目标，操作结果不会包含它们。
#[derive(Serialize)]
pub struct FileReview {
    host: String,
    port: u16,
    username: String,
    protected: bool,
    stamp: String,
}

struct Plan {
    directory: String,
    destination: Option<String>,
}

fn invalid() -> AppError {
    AppError::Other("请从文件管理器重新选择普通文件或文件夹".into())
}

fn changed() -> AppError {
    AppError::Other("文件、连接或审批规则已变化，请刷新后重新确认".into())
}

fn visible(s: &str) -> bool {
    !s.chars().any(|c| {
        c.is_control()
            || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && !matches!(name, "." | "..")
        && !name.contains(['/', '\\'])
        && visible(name)
}

impl FileRequest {
    fn plan(&self) -> Result<Plan, AppError> {
        let source = validate_sftp_remote_path(&self.path)?;
        if source != self.path
            || !visible(&source)
            || source.contains('\\')
            || source.split('/').any(|part| part == ".")
            || source != "/" && source.ends_with('/')
            || !self.is_directory && (source == "/" || self.size.is_none())
        {
            return Err(invalid());
        }
        let directory = match self.operation.as_str() {
            "files.list" if self.is_directory && self.input.is_empty() => {
                return Ok(Plan {
                    directory: source,
                    destination: None,
                });
            }
            "files.mkdir" if self.is_directory => source,
            "files.rename" if source != "/" => {
                let (parent, old_name) = source.rsplit_once('/').ok_or_else(invalid)?;
                if old_name == self.input {
                    return Err(AppError::Other("请输入不同的新名称".into()));
                }
                if parent.is_empty() {
                    "/".into()
                } else {
                    parent.to_owned()
                }
            }
            _ => return Err(invalid()),
        };
        if !valid_name(&self.input) {
            return Err(AppError::Other(
                "请输入单个有效名称，不能包含路径或控制字符".into(),
            ));
        }
        let destination = format!("{}/{}", directory.trim_end_matches('/'), self.input);
        Ok(Plan {
            directory,
            destination: Some(destination),
        })
    }

    fn protected(&self, plan: &Plan, policy: &SecurityPolicy) -> Result<bool, AppError> {
        let Some(dest) = &plan.destination else {
            return Ok(false);
        };
        let protected = policy.is_protected_path(&self.path) || policy.is_protected_path(dest);
        if protected && policy.protected_path_level() == Disposition::Deny {
            return Err(AppError::Other("当前规则禁止更改此受保护路径".into()));
        }
        Ok(protected)
    }

    fn stamp(&self, generation: u64, protected: bool) -> Result<String, AppError> {
        let bytes = serde_json::to_vec(&(self, generation, protected)).map_err(|_| invalid())?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }

    async fn review(&self, state: &AppState, plan: &Plan) -> Result<FileReview, AppError> {
        let conn = state
            .ssh_manager
            .get_connection(&self.session_id)
            .await
            // 本机 Linux 使用签名套接字，端口为 0；后台 SFTP 连接不属于文件菜单。
            .filter(|c| !c.headless && c.port != 0)
            .ok_or_else(|| AppError::Other("请从已连接的远程 SSH 会话打开文件管理器".into()))?;
        let protected = if plan.destination.is_some() {
            let policy = SecurityPolicy::from_app_settings(&*state.settings.read().await);
            self.protected(plan, &policy)?
        } else {
            false
        };
        Ok(FileReview {
            host: conn.host.clone(),
            port: conn.port,
            username: conn.username.clone(),
            protected,
            stamp: self.stamp(conn.generation, protected)?,
        })
    }

    async fn authorized(&self, plugins: &PluginManager) -> Result<(), AppError> {
        Ok(plugins
            .check_ui_host(
                self.id.clone(),
                self.revision.clone(),
                self.entry.clone(),
                self.operation.clone(),
            )
            .await?)
    }

    fn check_source(&self, metadata: &FileAttributes) -> Result<(), AppError> {
        // russh-sftp 2.3 的属性快捷方法按位包含判断，套接字会同时命中文件和目录。
        // file_type 按完整类型位判断，链接、设备和管道都不能充当实际目标。
        let kind = metadata.file_type();
        let matches = if self.is_directory {
            kind.is_dir()
        } else {
            kind.is_file() && metadata.size == self.size
        };
        if !matches {
            return Err(changed());
        }
        Ok(())
    }
}

#[tauri::command]
pub async fn plugin_files_prepare(
    state: State<'_, AppState>,
    plugins: State<'_, PluginManager>,
    request: FileRequest,
) -> Result<FileReview, AppError> {
    let host = plugins.for_ui(request.permit.as_deref(), &request.session_id)?;
    host.check_invoke_input(&request.entry, &request.input)?;
    request.authorized(&host).await?;
    request.review(&state, &request.plan()?).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Child {
    name: String,
    is_directory: bool,
    is_symlink: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
}

/// 只保留本页元数据与已编码的结果。按 JSON 转义后的字节数计量，给结尾的 ] 留一字节。
struct Listing {
    output: Vec<u8>,
    empty_pages: usize,
}

impl Write for Listing {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() >= MAX_BUFFER_BYTES - self.output.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        if self.output.len() + bytes.len() >= self.output.capacity()
            && self.output.capacity() > MAX_BUFFER_BYTES / 2
            && self.output.capacity() < MAX_BUFFER_BYTES
        {
            // 接近上限时不要让 Vec 的倍增策略多留一份大缓冲。
            self.output
                .reserve_exact(MAX_BUFFER_BYTES - self.output.len());
        }
        self.output.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Listing {
    fn new() -> Self {
        Self {
            output: vec![b'['],
            empty_pages: 0,
        }
    }

    fn add_page(&mut self, entries: Vec<(String, FileAttributes)>) -> Result<(), AppError> {
        // 允许中间有空页。但持续返回空页或只有 ./..，既不消耗输出预算也永远到不了 EOF。
        if entries.is_empty() {
            self.empty_pages += 1;
            if self.empty_pages >= 8 {
                return Err(AppError::Ssh("远端连续返回空页，请稍后再试".into()));
            }
            return Ok(());
        }
        self.empty_pages = 0;
        let too_large = || AppError::Other("目录信息超过插件输入上限，请选择较小的文件夹".into());
        for (name, attrs) in entries {
            if name.is_empty() || name.contains(['/', '\\', '\0']) {
                return Err(invalid());
            }
            if self.output.len() > 1 {
                self.write_all(b",").map_err(|_| too_large())?;
            }
            let kind = attrs.file_type();
            let child = Child {
                name,
                is_directory: kind.is_dir(),
                is_symlink: kind.is_symlink(),
                size: if kind.is_file() { attrs.size } else { None },
            };
            serde_json::to_writer(&mut *self, &child).map_err(|_| too_large())?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<String, AppError> {
        self.output.push(b']');
        String::from_utf8(self.output).map_err(|_| invalid())
    }
}

/// LSTAT 能识别悬空链接。访问失败或无法确认状态绝不等同于目标不存在。
fn destination_missing(result: Result<FileAttributes, SftpError>) -> Result<bool, SftpError> {
    match result {
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => Ok(true),
        Err(error) => Err(error),
        Ok(_) => Ok(false),
    }
}

struct Approved<'a> {
    state: &'a AppState,
    plugins: &'a PluginManager,
    request: &'a FileRequest,
    plan: &'a Plan,
    stamp: &'a str,
}

impl Approved<'_> {
    async fn verify_target(&self) -> Result<(), AppError> {
        if self.request.review(self.state, self.plan).await?.stamp != self.stamp {
            return Err(changed());
        }
        Ok(())
    }

    /// 持有共享会话之后再核对代次。每次重取租约都复核，不能改投同名的新连接。
    /// 让 SFTP 协议错误原样交给共享会话处理，只有发包前就失效才会重试。
    async fn run(&self, sftp: Arc<MetadataSession>) -> Result<Result<String, AppError>, SftpError> {
        if let Err(error) = self.verify_target().await {
            return Ok(Err(error));
        }
        let req = self.request;
        if let Err(error) = req.check_source(&sftp.symlink_metadata(&req.path).await?) {
            return Ok(Err(error));
        }
        // 文件夹或它的祖先变成符号链接时，不把操作静默转交给链接目标。
        if sftp.canonicalize(&self.plan.directory).await? != self.plan.directory {
            return Ok(Err(AppError::Other(
                "目录指向其他位置，请从实际路径打开后重试".into(),
            )));
        }
        let Some(dest) = &self.plan.destination else {
            let listing = sftp
                .try_fold_dir(&req.path, Listing::new(), Listing::add_page)
                .await?;
            return Ok(listing.and_then(Listing::finish));
        };
        if !destination_missing(sftp.symlink_metadata(dest).await)? {
            return Ok(Err(AppError::Other("已有同名项目，请换一个名称".into())));
        }
        // 申请与交付时均由 UiHostRequest 检查授权。写入前再核对一次，避免等待期间撤权。
        if let Err(error) = req.authorized(self.plugins).await {
            return Ok(Err(error));
        }
        if let Err(error) = self.verify_target().await {
            return Ok(Err(error));
        }
        let result = if req.operation == "files.mkdir" {
            sftp.create_dir(dest).await?;
            "已创建文件夹"
        } else {
            sftp.rename(req.path.clone(), dest.clone()).await?;
            "已重命名"
        };
        self.state.ssh_manager.files_changed();
        Ok(Ok(result.into()))
    }
}

#[tauri::command]
pub async fn plugin_files_operation(
    state: State<'_, AppState>,
    plugins: State<'_, PluginManager>,
    request: FileRequest,
    stamp: String,
) -> Result<String, AppError> {
    let host = plugins.for_ui(request.permit.as_deref(), &request.session_id)?;
    host.check_invoke_input(&request.entry, &request.input)?;
    let permit = host
        .ui_host_request(
            request.id.clone(),
            request.revision.clone(),
            request.entry.clone(),
            request.operation.clone(),
            request.request_id.clone(),
        )
        .await?;
    let plan = request.plan()?;
    let approved = Approved {
        state: &state,
        plugins: &host,
        request: &request,
        plan: &plan,
        stamp: &stamp,
    };
    let mut cancel = permit.cancel_receiver();
    let result = tokio::select! {
        biased;
        _ = cancel.wait_for(|stop| *stop) => return Err(AppError::Cancelled("文件操作".into())),
        result = async {
            approved.verify_target().await?;
            let result = state.ssh_manager
                .with_shared_sftp(&request.session_id, |sftp| approved.run(sftp))
                .await?
                .map_err(|_| AppError::Ssh("无法完成文件操作，请刷新目录核对结果和访问权限".into()))??;
            approved.verify_target().await?;
            Ok::<_, AppError>(result)
        } => result?,
    };
    permit.finish().await?;
    Ok(result)
}

#[cfg(test)]
#[path = "plugin_remote_tests.rs"]
mod tests;
