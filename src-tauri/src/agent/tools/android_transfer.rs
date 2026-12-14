//! 只有系统选择器能产生手机文件句柄。模型给出的 local_path 始终是任务绑定的 Debian 路径。
use super::*;
use crate::{
    agent::transfer::{self, AgentTransferFinishedPayload, AgentTransferStartPayload},
    ssh::{sftp_device::DeviceFile, sftp_transfer::stream_upload_single_file},
    util::{is_content_uri, local_file_name, validate_sftp_remote_path},
};
use serde_json::Value;

pub(super) fn upload_description() -> &'static str {
    "Upload one file from the bound local Debian environment to the current session or a selected host. Supply local_path (absolute Debian path) or user_pick=true to let the user choose one phone document. For transfers between servers use local_path, never a picker. Existing targets are not overwritten. Large public transfers over 1 GB require allow_large_transfer=true unless the user picked the file."
}
pub(super) fn download_description() -> &'static str {
    "Download one file from the current session or a selected host to the bound local Debian environment. The default destination is /root/Downloads. Returns its actual absolute local path. To export to the phone instead use user_pick=true. Only the user can choose a phone document. Public downloads over 1 GB or of unknown size require allow_large_transfer=true."
}
pub(super) fn parameters(tool: &str) -> Value {
    let upload = tool == "upload_file";
    let mut properties = json!({
        "remote_path":{"type":"string","description":if upload {"Absolute destination in the target session. A directory gets the original file name appended."}else{"Absolute source file in the target session."}},
        "local_path":{"type":"string","description":if upload {"Absolute file path in local Debian. Required unless user_pick=true. The Linux shared folder is /root/Shared."}else{"Absolute Debian save path. Omit for /root/Downloads/<filename>. Use /root/Shared/<filename> for the Linux shared folder."}},
        "phone_folder":{"type":"string","description":"Optional exact name of a saved phone folder supplied by the user. Only with user_pick=true. This suggests where Android's picker starts. Never specify a URI, use as a path, or assume permission to choose a file."},
        "user_pick":{"type":"boolean","description":"Ask the user to choose a phone document in Android. Omit local_path. Do not use for unattended transfers.","default":false},
        "host":{"type":"string","description":format!("Optional name of the current machine or another authorized target. {}",super::super::HOST_MATCH_RULE)},
        "allow_large_transfer":{"type":"boolean","description":"Set when a transfer over 1 GB on a public network is intended.","default":false}
    });
    if upload {
        properties["file_name"] = json!({"type":"string","description":"Single file name for renaming. remote_path must then be the destination directory."});
    } else {
        properties["overwrite"] = json!({"type":"boolean","description":"Replace an existing regular file in local Debian. Never follows target symlinks.","default":false});
    }
    json!({"type":"object","properties":properties,"required":["remote_path"]})
}

async fn pick(
    app: &tauri::AppHandle,
    save: Option<String>,
    folder: Option<&str>,
) -> Result<String, AppError> {
    // Android 系统选择器一次只显示一个。任务结束后的选择还需通过 register_transfer。
    static PICKER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let app = app.clone();
    let permit = PICKER.lock().await;
    if let Some(folder) = folder {
        let result = crate::linux_runtime::request(json!({
            "action":"phoneFolders", "op":"pick", "folder":folder, "save":save.unwrap_or_default()
        }))
        .await?;
        let uri = result["uri"]
            .as_str()
            .filter(|s| is_content_uri(s))
            .ok_or_else(|| {
                AppError::Cancelled("用户取消了文件选择，未执行传输。请尊重这个选择。".into())
            })?;
        return Ok(uri.to_owned());
    }
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let dialog = app.dialog().file();
        let result = match save {
            Some(name) => dialog.set_file_name(name).blocking_save_file(),
            None => dialog.blocking_pick_file(),
        };
        let uri = result
            .ok_or_else(|| {
                AppError::Cancelled("用户取消了文件选择，未执行传输。请尊重这个选择。".into())
            })?
            .to_string();
        if !is_content_uri(&uri) {
            return Err(AppError::Agent("没有取得所选手机文档的访问权限".into()));
        }
        Ok(uri)
    })
    .await
    .map_err(|_| AppError::Agent("打开系统文件选择器失败".into()))?
}

pub(super) async fn upload_execute(
    ctx: &ToolContext,
    params: Value,
) -> Result<ToolOutput, AppError> {
    Ok(run(ctx, params, true)
        .await
        .unwrap_or_else(|e| ToolOutput::fail("upload_file", e.to_string())))
}
pub(super) async fn download_execute(
    ctx: &ToolContext,
    params: Value,
) -> Result<ToolOutput, AppError> {
    Ok(run(ctx, params, false)
        .await
        .unwrap_or_else(|e| ToolOutput::fail("download_file", e.to_string())))
}

async fn run(ctx: &ToolContext, params: Value, upload: bool) -> Result<ToolOutput, AppError> {
    if !ctx.can_transfer() {
        return Err(AppError::Agent("当前任务不能使用本机中转".into()));
    }
    let guest = ctx
        .linux
        .as_ref()
        .ok_or_else(|| AppError::Agent("请先启用本机 Linux".into()))?;
    let raw = params["remote_path"].as_str().unwrap_or_default();
    let remote = if upload {
        validate_upload_remote_path(raw)?
    } else {
        validate_sftp_remote_path(raw)?
    };
    let side = resolve_local_side(&params);
    if side == LocalSide::Conflict {
        return Err(AppError::Agent(LOCAL_SIDE_CONFLICT.into()));
    }
    let picked = side == LocalSide::UserPick;
    let folder = crate::linux_runtime::picker_folder(&params)
        .map_err(|message| AppError::Agent(message.into()))?;
    let target_connection_id = ctx.ssh.get_connection_id(&ctx.session_id).await;
    let current_linux = target_connection_id.as_deref() == Some(guest.connection_id().as_str());
    if current_linux && !picked {
        return Err(AppError::Agent("当前目标与本机是同一个 Debian 环境。环境内复制请使用文件命令，和手机交换请用 user_pick=true，和服务器交换请指定已授权的 host。".into()));
    }
    let app = &ctx.app_handle;
    let state = app.state::<crate::AppState>();
    let task_id = ctx
        .task_id
        .clone()
        .ok_or_else(|| AppError::Agent("缺少传输任务".into()))?;
    let sftp = ctx.ssh.open_sftp(&ctx.session_id).await?;
    let confirmed = allow_large_transfer(&params);
    let mut total = 0;
    let mut download_size = None;
    if !upload {
        let stat = sftp
            .metadata(&remote)
            .await
            .map_err(|e| AppError::Ssh(format!("无法读取文件信息，{e}")))?;
        if !stat.is_regular() {
            return Err(AppError::Ssh("只能下载普通文件".into()));
        }
        download_size = stat.size;
        total = download_size.unwrap_or_default();
        if !current_linux {
            if let Some(notice) = download_confirmation_notice(ctx, download_size, confirmed).await {
                return Err(AppError::Agent(notice));
            }
        }
    }
    let suggested = remote_file_name(&remote).unwrap_or_else(|| "download".into());
    if !upload {
        validate_upload_remote_file_name(&suggested)?;
    }
    let file = match side {
        LocalSide::UserPick => {
            DeviceFile::Document(pick(app, (!upload).then_some(suggested.clone()), folder).await?)
        }
        LocalSide::Given(path) => DeviceFile::linux(guest.clone(), &path.to_string_lossy(), true)?,
        LocalSide::Missing if !upload => {
            DeviceFile::linux(guest.clone(), &format!("/root/Downloads/{suggested}"), true)?
        }
        _ => {
            return Err(AppError::Agent(
                "请提供 Debian 文件的 local_path，或用 user_pick=true 选择手机文件".into(),
            ))
        }
    };
    let (name, local_path) = match &file {
        DeviceFile::Document(uri) => {
            let name = local_file_name(uri.clone())
                .await
                .map_err(|_| AppError::Ssh("无法读取手机文档名称，请重新选择".into()))?;
            validate_upload_remote_file_name(&name)?;
            (name.clone(), name)
        }
        DeviceFile::Sftp { path, .. } => {
            let name = path.rsplit('/').next().unwrap_or_default().to_owned();
            validate_upload_remote_file_name(&name)?;
            (name, path.clone())
        }
    };
    let mut source = None;
    let remote = if upload {
        let dest = resolve_upload_remote_path(&sftp, Path::new(&name), &remote, &params).await?;
        let src = file.source(&ctx.ssh, app).await?;
        total = src.size;
        if !current_linux && large_transfer_needs_confirmation(ctx, total, confirmed, picked).await
        {
            return Err(AppError::Agent(large_upload_notice(total)));
        }
        source = Some(src);
        dest
    } else {
        remote
    };
    let transfer_id = transfer::new_transfer_id();
    let registration = if upload {
        state.upload_cancel.register(&transfer_id)
    } else {
        state.download_cancel.register(&transfer_id)
    };
    let mut cancel = registration.receiver();
    if !transfer::register_transfer(&state, &task_id, &transfer_id).await {
        return Err(AppError::Cancelled("任务已结束，未开始传输".into()));
    }
    let kind = if upload { "upload" } else { "download" };
    let linux_id = (!picked).then(|| guest.id.clone());
    let linux_name = (!picked).then(|| guest.name.clone());
    let origin_session_id = {
        let tasks = state.agent_tasks.read();
        let task = tasks.get(&task_id);
        task.and_then(|t| t.parent_task_id.as_ref())
            .and_then(|p| tasks.get(p))
            .or(task)
            .map(|t| t.session_id.clone())
            .unwrap_or_else(|| ctx.session_id.clone())
    };
    transfer::emit_start(
        app,
        &AgentTransferStartPayload {
            origin_session_id,
            target_connection_id,
            transfer_id: transfer_id.clone(),
            kind: kind.into(),
            session_id: ctx.session_id.clone(),
            task_id,
            // 系统文档地址只用于传输中心的「查看」。工具结果、对话历史和日志不保存地址。
            local_path: match &file {
                DeviceFile::Document(uri) => uri.clone(),
                _ => local_path.clone(),
            },
            remote_path: remote.clone(),
            file_name: name.clone(),
            total,
            linux_id: linux_id.clone(),
            linux_name: linux_name.clone(),
            from_picker: picked,
            target_host_label: ctx.target_host_label.clone(),
        },
    );
    let result = async {
        let _permit = tokio::select! {
            permit=transfer::acquire_mutex(&state)=>permit,
            _=cancel.changed()=>return Err(AppError::Cancelled("传输已取消".into())),
        };
        crate::ssh::sftp_transfer::check_cancelled(&cancel, "传输已取消")?;
        match source {
            Some(mut src) => {
                stream_upload_single_file(
                    Some(app),
                    &sftp,
                    &mut src.reader,
                    total,
                    src.known,
                    &remote,
                    &transfer_id,
                    &mut cancel,
                    None,
                )
                .await
                .map(|_| total)
            }
            None => {
                file.download(
                    &ctx.ssh,
                    app,
                    &ctx.session_id,
                    &remote,
                    &transfer_id,
                    download_size,
                    params["overwrite"] == true,
                    &mut cancel,
                )
                .await
            }
        }
    }
    .await;
    transfer::cancel_transfer_record(&state, &transfer_id).await;
    let status = match &result {
        Ok(_) => "done",
        Err(AppError::Cancelled(_)) => "cancelled",
        _ => "error",
    };
    transfer::emit_finished(
        app,
        &AgentTransferFinishedPayload {
            transfer_id,
            status: status.into(),
            message: result.as_ref().err().map(ToString::to_string),
        },
    );
    let total = result?;
    let local = if picked {
        format!("手机文档「{name}」")
    } else {
        format!("本机 Linux「{}」 {local_path}", guest.name)
    };
    let text = if upload {
        format!("已上传 {local} 到 {remote}")
    } else {
        format!("已下载 {remote} 到 {local}")
    };
    let mut meta = json!({"remote_path":remote,"bytes":total,"file_name":name});
    if !picked {
        meta["local_path"] = json!(local_path);
        meta["linux_id"] = json!(linux_id);
        meta["linux_name"] = json!(linux_name);
    } else {
        meta["from_picker"] = json!(true);
    }
    if let Some(label) = &ctx.target_host_label {
        meta["targetHostLabel"] = json!(label);
    }
    Ok(ToolOutput::ok(format!("{kind} {remote}"), text).with_metadata(meta))
}
