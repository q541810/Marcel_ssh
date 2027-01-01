//! 调用级的文件表。客体只持有不透明 id，不能指定宿主路径、下载地址或请求头。
//! 失败、取消或未作为结果交回的工作文件跟随表释放。

mod encoded;
#[cfg(test)]
mod exchange_tests;
mod reflection;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use serde_json::{json, value::RawValue, Value};
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::watch;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::artifacts::check_output;
use super::extensions::Authority;
use super::manager::blocking;
use super::package::{FILES_READ, FILES_SHARE, FILES_WRITE, MAX_BUFFER_BYTES};
use super::workflow::{active, bad_step, object, present, RequestMode, Workflow};
use super::{
    ExtensionContext, FilePicker, PluginError, PluginFile, PluginManager, Result,
    MAX_PLUGIN_FILE_BYTES,
};
pub(super) use reflection::EchoGuard;

// 每个读取步骤最终仍要装进 WASM 声明的缓冲区。先按宿主最大值限制分配。
const MAX_CHUNK: usize =
    (MAX_BUFFER_BYTES - r#"{"chunk":{"base64":"","eof":false}}"#.len()) / 4 * 3;

pub(super) struct Media {
    host: PluginManager,
    picker: Option<FilePicker>,
    files: Vec<PluginFile>,
    remaining: u64,
    read: bool,
    write: bool,
    share: bool,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
enum FileStep {
    Pick {},
    Create {
        name: String,
        #[serde(default)]
        mime: String,
        base64: String,
    },
    Read {
        id: String,
        offset: u64,
        length: usize,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Transfer<'a> {
    route: String,
    #[serde(default, deserialize_with = "present")]
    input: Option<String>,
    #[serde(default, borrow, deserialize_with = "present")]
    body: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "present")]
    output: Option<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Output {
    name: String,
    #[serde(default)]
    mime: String,
    #[serde(default, deserialize_with = "present")]
    base64_path: Option<String>,
}

fn quota() -> PluginError {
    PluginError::Limit(format!(
        "本次插件操作的文件总大小不能超过 {} MiB",
        MAX_PLUGIN_FILE_BYTES / 1024 / 1024
    ))
}

fn unknown_file() -> PluginError {
    PluginError::Denied("插件引用的文件无效、重复或不属于本次操作".into())
}

fn bad_base64() -> PluginError {
    PluginError::Runtime("插件文件的 Base64 数据无效".into())
}

impl Media {
    pub(super) fn new(
        host: PluginManager,
        context: &mut ExtensionContext,
        grants: &[String],
    ) -> Result<Self> {
        let mut media = Self {
            host,
            picker: context.pick.take(),
            files: Vec::new(),
            remaining: MAX_PLUGIN_FILE_BYTES,
            read: grants.iter().any(|g| g == FILES_READ),
            write: grants.iter().any(|g| g == FILES_WRITE),
            share: grants.iter().any(|g| g == FILES_SHARE),
        };
        for file in std::mem::take(&mut context.files) {
            media.require_read()?;
            media.insert(file)?;
        }
        Ok(media)
    }

    pub(super) fn inputs(&self) -> Vec<Value> {
        self.files.iter().map(PluginFile::descriptor).collect()
    }

    pub(super) fn has_files(&self) -> bool {
        !self.files.is_empty()
    }

    /// 发布事件即使无人订阅，也先核对发送方的权限和引用。
    pub(super) fn validate_share(&self, ids: &[String]) -> Result<()> {
        self.shared_files(ids).map(drop)
    }

    fn shared_files(&self, ids: &[String]) -> Result<Vec<&PluginFile>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        if !self.share {
            return Err(PluginError::Denied(
                "请先在「本机插件」中授权此插件将文件交给其他插件".into(),
            ));
        }
        self.require_read()?;
        if ids.len() > self.files.len() {
            return Err(unknown_file());
        }
        let mut source: HashMap<_, _> = self.files.iter().map(|f| (&f.id, f)).collect();
        ids.iter()
            .map(|id| source.remove(id).ok_or_else(unknown_file))
            .collect()
    }

    /// 只借出这一步显式列出的文件。不同接收方各有新编号，临时文件本身由 Arc
    /// 共享，不复制字节，也不把调用方的选择器、读写权限或其它句柄带给接收方。
    pub(super) fn child(&self, ids: &[String], grants: &[String]) -> Result<Self> {
        let mut child = Self::new(self.host.clone(), &mut ExtensionContext::default(), grants)?;
        // 同一父调用逐个执行服务和订阅者。已在父表记过账的输入不重复占用额度。
        child.remaining = self.remaining;
        let borrowed = self.shared_files(ids)?;
        if !borrowed.is_empty() {
            child.require_read()?;
        }
        for original in borrowed {
            let mut file = original.clone();
            file.id = Uuid::new_v4().to_string();
            child.files.push(file);
        }
        Ok(child)
    }

    /// 仅接收子调用经 finish 验过输出权限的文件。先核对整批再移交，任何一项失败时
    /// 父表和额度保持不变。原样退回的文件沿用父编号，避免生成重复副本或累计句柄。
    pub(super) fn accept(&mut self, files: Vec<PluginFile>) -> Result<Vec<Value>> {
        if files.is_empty() {
            return Ok(Vec::new());
        }
        self.require_read()?;
        let existing: HashMap<_, _> = self.files.iter().map(|f| (f.path(), f)).collect();
        let mut seen = HashSet::new();
        let mut remaining = self.remaining;
        for file in &files {
            if !seen.insert(file.path()) {
                return Err(unknown_file());
            }
            if !existing.contains_key(file.path()) {
                remaining = remaining.checked_sub(file.size).ok_or_else(quota)?;
            }
        }
        let mut descriptors = Vec::with_capacity(files.len());
        let mut received = Vec::new();
        for mut file in files {
            if let Some(original) = existing.get(file.path()) {
                descriptors.push(original.descriptor());
            } else {
                file.id = Uuid::new_v4().to_string();
                descriptors.push(file.descriptor());
                received.push(file);
            }
        }
        self.remaining = remaining;
        self.files.extend(received);
        Ok(descriptors)
    }

    fn require_read(&self) -> Result<()> {
        if !self.read {
            return Err(PluginError::Denied(
                "请先在「本机插件」中授权此插件读取本次选择的文件".into(),
            ));
        }
        Ok(())
    }

    fn require_write(&self) -> Result<()> {
        if !self.write {
            return Err(PluginError::Denied(
                "请先在「本机插件」中授权此插件输出文件".into(),
            ));
        }
        Ok(())
    }

    fn file_for_read(&self, id: &str) -> Result<&PluginFile> {
        self.require_read()?;
        self.files
            .iter()
            .find(|f| f.id == id)
            .ok_or_else(unknown_file)
    }

    fn insert(&mut self, file: PluginFile) -> Result<()> {
        if self.files.iter().any(|f| f.id == file.id) {
            return Err(unknown_file());
        }
        self.remaining = self.remaining.checked_sub(file.size).ok_or_else(quota)?;
        self.files.push(file);
        Ok(())
    }

    fn deliver(&mut self, file: PluginFile) -> Result<String> {
        let reply = json!({"file": file.descriptor()});
        self.insert(file)?;
        Ok(reply.to_string())
    }

    pub(super) async fn file(&mut self, raw: &RawValue) -> Result<String> {
        let file = match object(raw.get())? {
            FileStep::Pick {} => {
                self.require_read()?;
                let pick = self
                    .picker
                    .take()
                    .ok_or_else(|| PluginError::Denied("本次操作不能再次打开文件选择器".into()))?;
                pick().await?
            }
            FileStep::Create { name, mime, base64 } => {
                self.require_write()?;
                check_output(&name, &mime)?;
                let host = self.host.clone();
                let remaining = self.remaining;
                blocking(move || {
                    let bytes = Zeroizing::new(STANDARD.decode(base64).map_err(|_| bad_base64())?);
                    if bytes.len() as u64 > remaining {
                        return Err(quota());
                    }
                    let mut file = host.new_temp_file()?;
                    file.write_all(&bytes).map_err(|_| PluginError::Storage)?;
                    PluginFile::finish(file, &name, &mime)
                })
                .await?
            }
            FileStep::Read { id, offset, length } => {
                let file = self.file_for_read(&id)?.clone();
                if offset > file.size || length == 0 {
                    return Err(bad_step());
                }
                if length > MAX_CHUNK {
                    return Err(PluginError::Limit(
                        "文件读取块过大，请减小每次读取的长度".into(),
                    ));
                }
                return blocking(move || {
                    let left = file.size - offset;
                    let n = left.min(length as u64) as usize;
                    let mut bytes = Zeroizing::new(vec![0; n]);
                    let mut reader = file.reopen()?;
                    reader
                        .seek(SeekFrom::Start(offset))
                        .and_then(|_| reader.read_exact(&mut bytes))
                        .map_err(|_| PluginError::Storage)?;
                    Ok(
                        json!({"chunk":{"base64":STANDARD.encode(&*bytes),"eof":left == n as u64}})
                            .to_string(),
                    )
                })
                .await;
            }
        };
        self.deliver(file)
    }

    pub(super) async fn transfer(
        &mut self,
        workflow: &Workflow,
        raw: &RawValue,
        cancel: &watch::Receiver<bool>,
        authority: Option<&Authority>,
    ) -> Result<String> {
        active(cancel)?;
        let step: Transfer = object(raw.get())?;
        let input = step
            .input
            .as_deref()
            .map(|id| self.file_for_read(id))
            .transpose()?;
        // 先核验本地参数和权限，再发送可能计费或产生副作用的请求。
        let output = if let Some(raw) = step.output {
            self.require_write()?;
            let output: Output = object(raw.get())?;
            check_output(&output.name, &output.mime)?;
            if let Some(path) = &output.base64_path {
                encoded::check_pointer(path)?;
            }
            Some(output)
        } else if input.is_some() {
            None
        } else {
            return Err(bad_step());
        };
        let binary = output.as_ref().is_some_and(|o| o.base64_path.is_none());
        let mut reply = workflow
            .request_http(
                &step.route,
                step.body,
                input,
                RequestMode::Transfer { binary },
                cancel,
                authority,
            )
            .await?;
        let Some(output) = output else {
            return reply.json(cancel).await;
        };

        let host = self.host.clone();
        let mut remaining = self.remaining;
        let file = if let Some(path) = output.base64_path {
            let bytes = reply
                .read_bounded(encoded::MAX_JSON, encoded::too_large, cancel)
                .await?;
            let credential = reply.credential;
            let cancel = cancel.clone();
            blocking(move || {
                active(&cancel)?;
                let mut file = host.new_temp_file()?;
                encoded::decode(
                    &bytes,
                    &path,
                    &mut file,
                    remaining,
                    credential.as_ref(),
                    &cancel,
                )?;
                PluginFile::finish(file, &output.name, &output.mime)
            })
            .await?
        } else {
            if reply.content_length().is_some_and(|len| len > remaining) {
                return Err(quota());
            }
            let (file, writer) = blocking(move || {
                let file = host.new_temp_file()?;
                let writer = file.reopen().map_err(|_| PluginError::Storage)?;
                Ok((file, writer))
            })
            .await?;
            let mut writer = BufWriter::with_capacity(64 * 1024, tokio::fs::File::from_std(writer));
            let mut guard = EchoGuard::new(reply.credential.as_ref());
            while let Some(chunk) = reply.next_chunk(cancel).await? {
                let chunk = chunk.as_ref();
                remaining = remaining
                    .checked_sub(chunk.len() as u64)
                    .ok_or_else(quota)?;
                guard.check(chunk)?;
                writer
                    .write_all(chunk)
                    .await
                    .map_err(|_| PluginError::Storage)?;
            }
            guard.finish()?;
            writer.flush().await.map_err(|_| PluginError::Storage)?;
            drop(writer);
            active(cancel)?;
            blocking(move || PluginFile::finish(file, &output.name, &output.mime)).await?
        };
        active(cancel)?;
        self.deliver(file)
    }

    pub(super) fn finish(mut self, result: &mut Value) -> Result<Vec<PluginFile>> {
        let Some(files) = result.as_object_mut().ok_or_else(bad_step)?.remove("files") else {
            return Ok(Vec::new());
        };
        let ids = files.as_array().ok_or_else(bad_step)?;
        if !ids.is_empty() {
            self.require_write()?;
        }
        if ids.len() > self.files.len() {
            return Err(unknown_file());
        }
        let mut output = Vec::with_capacity(ids.len());
        // 取走即失效，同时保留插件指定的输出顺序、拒绝重复引用。
        for id in ids {
            let id = id.as_str().ok_or_else(bad_step)?;
            let index = self
                .files
                .iter()
                .position(|f| f.id == id)
                .ok_or_else(unknown_file)?;
            output.push(self.files.swap_remove(index));
        }
        Ok(output)
    }
}
