//! 已授权的转换器只在一次性实例内读取用户选中的包。前后两次转换都从头开始，
//! 不运行新包，不进入多步协议，不注入账号、设置、已有存储或其他宿主能力。
//! 最终字节仍须由安装器按普通包解析、静态校验并独立核准所有权限。
use std::{
    borrow::Cow,
    collections::BTreeMap,
    io::{Cursor, Read, Write},
    sync::Arc,
};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;
use serde_json::Value;
use zip::{write::SimpleFileOptions, CompressionMethod, DateTime, ZipWriter};

use super::{
    importing::stamp,
    json_size,
    package::{self, Importer, Package, MAX_MANIFEST_BYTES, MAX_PACKAGE_BYTES},
    runtime::Guest,
    PluginError, Result,
};

type Sources<'a> = BTreeMap<String, Cow<'a, [u8]>>;
type Modules = BTreeMap<String, Vec<u8>>;

fn bad_archive() -> PluginError {
    PluginError::Invalid("请检查外部 ZIP 的文件路径、压缩方式和完整性".into())
}

fn bad_output() -> PluginError {
    PluginError::Invalid("请检查兼容插件返回的清单、模块和源文件引用".into())
}

fn too_large() -> PluginError {
    PluginError::Limit("外部文件、解压后的文件总量或转换生成的插件包超过 16 MiB".into())
}

fn check(cancel: &dyn Fn() -> bool) -> Result<()> {
    if cancel() {
        return Err(PluginError::Cancelled);
    }
    Ok(())
}

// ZIP 内一律是相对路径，不能在另一个系统上变成盘符、绝对路径或另一层目录。
// 不进行路径归一化、磁盘解压或文件查找，引用只能命中这次解包的精确名字。
fn relative_path(name: &str, directory: bool) -> bool {
    let path = if directory {
        let Some(path) = name.strip_suffix('/') else {
            return false;
        };
        path
    } else {
        name
    };
    name.len() <= u16::MAX as usize
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && !path.split('/').any(|part| matches!(part, "" | "." | ".."))
}

fn sources<'a>(bytes: &'a [u8], archive: bool, cancel: &dyn Fn() -> bool) -> Result<Sources<'a>> {
    if bytes.len() > MAX_PACKAGE_BYTES {
        return Err(too_large());
    }
    if !archive {
        return Ok(BTreeMap::from([("source".into(), Cow::Borrowed(bytes))]));
    }
    let mut zip = package::open_zip(bytes, |_, name, directory| {
        !cancel() && relative_path(name, directory)
    })
    .map_err(|_| {
        if cancel() {
            PluginError::Cancelled
        } else {
            bad_archive()
        }
    })?;
    let mut files = BTreeMap::new();
    let mut room = MAX_PACKAGE_BYTES;
    for index in 0..zip.len() {
        check(cancel)?;
        let mut file = zip.by_index(index).map_err(|_| bad_archive())?;
        if file.size() > room as u64 {
            return Err(too_large());
        }
        let mut data = vec![0; file.size() as usize];
        room -= data.len();
        for chunk in data.chunks_mut(64 * 1024) {
            check(cancel)?;
            file.read_exact(chunk).map_err(|_| bad_archive())?;
        }
        // 确认实际长度与 CRC，虚报长度时也只再探测一个字节。
        if file.read(&mut [0]).map_err(|_| bad_archive())? != 0 {
            return Err(bad_archive());
        }
        if !file.is_dir() {
            files.insert(file.name().to_owned(), Cow::Owned(data));
        }
    }
    if files.is_empty() {
        return Err(bad_archive());
    }
    check(cancel)?;
    Ok(files)
}

#[derive(Serialize)]
struct Input<'a> {
    format: &'a str,
    files: BTreeMap<&'a str, FileInfo<'a>>,
}

#[derive(Serialize)]
struct FileInfo<'a> {
    size: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    base64: Option<String>,
}

fn input(
    format: &str,
    files: &Sources<'_>,
    capacity: usize,
    cancel: &dyn Fn() -> bool,
) -> Result<String> {
    let mut request = Input {
        format,
        files: files
            .iter()
            .map(|(name, data)| {
                (
                    name.as_str(),
                    FileInfo {
                        size: data.len(),
                        text: None,
                        base64: None,
                    },
                )
            })
            .collect(),
    };
    let size = json_size(&request).map_err(|_| bad_archive())?;
    let mut room = capacity.checked_sub(size).ok_or_else(|| {
        PluginError::Limit("文件目录超过兼容插件的缓冲区容量，请更换兼容插件或精简包内文件".into())
    })?;
    // 同样大小按路径排序。小清单优先，大模块可用 source 引用，无须塞进 1 MiB 缓冲区。
    let mut order: Vec<_> = files.iter().collect();
    order.sort_by_key(|(_, data)| data.len());
    for (name, bytes) in order {
        check(cancel)?;
        if bytes.len() > room {
            continue;
        }
        let entry = request
            .files
            .get_mut(name.as_str())
            .ok_or_else(bad_archive)?;
        if let Some(text) = std::str::from_utf8(bytes)
            .ok()
            .filter(|s| !s.contains('\0'))
        {
            let cost = ",\"text\":".len() + json_size(text).map_err(|_| bad_archive())?;
            if cost <= room {
                entry.text = Some(text);
                room -= cost;
            }
        } else {
            let cost = ",\"base64\":\"\"".len() + bytes.len().div_ceil(3) * 4;
            if cost <= room {
                entry.base64 = Some(STANDARD.encode(bytes));
                room -= cost;
            }
        }
    }
    serde_json::to_string(&request).map_err(|_| bad_archive())
}

fn decode(
    output: &str,
    mut files: Sources<'_>,
    cancel: &dyn Fn() -> bool,
) -> Result<(Value, Modules)> {
    let mut decoder = serde_json::Deserializer::from_str(output);
    let mut response = package::read_unique_value(&mut decoder).map_err(|_| bad_output())?;
    decoder.end().map_err(|_| bad_output())?;
    let object = response.as_object_mut().ok_or_else(bad_output)?;
    let manifest = object.remove("manifest").ok_or_else(bad_output)?;
    let entries = match object.remove("files") {
        None => serde_json::Map::new(),
        Some(Value::Object(map)) => map,
        _ => return Err(bad_output()),
    };
    if !object.is_empty()
        || !manifest.is_object()
        || manifest.get("imported").is_some()
        || manifest.get("moduleSha256").is_some()
    {
        return Err(bad_output());
    }
    // 首次引用直接移动 ZIP 解压后的内存。重复引用才从已选模块复制，
    // 避免手机同时保留一整份解压包和一整份内容相同的新包。
    let mut mapped = BTreeMap::<&str, &str>::new();
    let mut modules = Modules::new();
    let mut room = MAX_PACKAGE_BYTES;
    for (name, spec) in &entries {
        check(cancel)?;
        if name == "manifest.json" || !relative_path(name, false) {
            return Err(bad_output());
        }
        let spec = spec
            .as_object()
            .filter(|s| s.len() == 1)
            .ok_or_else(bad_output)?;
        let data = if let Some(Value::String(text)) = spec.get("text") {
            Cow::Borrowed(text.as_bytes())
        } else if let Some(Value::String(b64)) = spec.get("base64") {
            Cow::Owned(STANDARD.decode(b64).map_err(|_| bad_output())?)
        } else if let Some(Value::String(path)) = spec.get("source") {
            if let Some(data) = files.remove(path) {
                mapped.insert(path, name);
                data
            } else {
                let previous = mapped.get(path.as_str()).ok_or_else(bad_output)?;
                Cow::Borrowed(modules.get(*previous).ok_or_else(bad_output)?.as_slice())
            }
        } else {
            return Err(bad_output());
        };
        // 每次引用都计入总量，先核验再复制，防止重复引用把小输入放大。
        room = room.checked_sub(data.len()).ok_or_else(too_large)?;
        let data = data.into_owned();
        modules.insert(name.clone(), data);
    }
    Ok((manifest, modules))
}

fn pack(mut manifest: Value, modules: Modules, cancel: &dyn Fn() -> bool) -> Result<Vec<u8>> {
    match manifest["runtime"].as_str() {
        Some(package::RUNTIME_UI) if modules.is_empty() => {}
        Some(package::RUNTIME_JS) if modules.contains_key(package::JS_MAIN) => {
            manifest["moduleSha256"] = Value::String(package::js_digest(&modules)?);
        }
        Some(package::RUNTIME_WASM) if modules.len() == 1 => {
            let code = modules.get("plugin.wasm").ok_or_else(bad_output)?;
            manifest["moduleSha256"] = Value::String(package::digest(code));
        }
        Some(package::RUNTIME_UI | package::RUNTIME_JS | package::RUNTIME_WASM) | None => {
            return Err(bad_output());
        }
        Some(_) => {
            return Err(PluginError::Incompatible(
                "转换后的插件需要本机不支持的运行环境".into(),
            ))
        }
    }
    manifest.sort_all_objects();
    let json = serde_json::to_vec(&manifest).map_err(|_| bad_output())?;
    if json.len() > MAX_MANIFEST_BYTES {
        return Err(PluginError::Limit("转换后的插件清单超过 64 KiB".into()));
    }
    // 默认 ZIP 时间是当前时间。固定时间、顺序和压缩方式，确保再次核准时摘要不漂移。
    let options = SimpleFileOptions::default()
        .last_modified_time(DateTime::default())
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(1));
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in std::iter::once(("manifest.json".to_owned(), json)).chain(modules) {
        check(cancel)?;
        zip.start_file(name, options).map_err(|_| bad_output())?;
        for chunk in data.chunks(64 * 1024) {
            check(cancel)?;
            zip.write_all(chunk).map_err(|_| bad_output())?;
        }
    }
    let bytes = zip.finish().map_err(|_| bad_output())?.into_inner();
    if bytes.len() > MAX_PACKAGE_BYTES {
        return Err(too_large());
    }
    check(cancel)?;
    Ok(bytes)
}

/// 调用方须持有执行名额并核对本次选择的转换器、授权与修订。这里只接收原包和操作声明。
pub(super) fn convert(
    adapter: &Package,
    importer: &Importer,
    bytes: &[u8],
    cancel: impl Fn() -> bool + Send + Sync + 'static,
) -> Result<Vec<u8>> {
    check(&cancel)?;
    if !adapter
        .manifest
        .services
        .as_ref()
        .is_some_and(|s| s.importers.contains(importer))
    {
        return Err(PluginError::Conflict);
    }
    let files = sources(bytes, importer.archive, &cancel)?;
    let cancel = Arc::new(cancel);
    let reply = {
        let input = input(
            &importer.id,
            &files,
            adapter.manifest.buffer_bytes as usize,
            &*cancel,
        )?;
        let probe = cancel.clone();
        let mut guest = Guest::load_offline(&adapter.wasm, &adapter.manifest, move || probe())?;
        let probe = cancel.clone();
        guest.call(importer.op, &input, move || probe())?
    };
    check(&*cancel)?;
    let (mut manifest, modules) = decode(&reply, files, &*cancel)?;
    stamp(adapter, importer, &mut manifest, package::digest(bytes))?;
    pack(manifest, modules, &*cancel)
}

#[cfg(test)]
#[path = "conversion_tests.rs"]
mod tests;
