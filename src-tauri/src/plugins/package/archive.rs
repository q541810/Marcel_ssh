//! V2 包使用普通单卷 ZIP。只在内存读取清单及对应的后端模块。
//! 文件内容、路径和底层解码错误均不写日志，也不作为错误消息拼给调用方。

use std::{
    collections::BTreeMap,
    io::{Cursor, Read},
};

use sha2::{Digest, Sha256};
use zip::{CompressionMethod, ZipArchive};

use super::{
    incompatible, invalid, ui, Device, Manifest, Services, FORMAT_VERSION, RUNTIME_JS, RUNTIME_UI,
    RUNTIME_WASM,
};
use crate::plugins::{PluginError, Result};

const MANIFEST: &str = "manifest.json";
const MODULE: &str = "plugin.wasm";
pub(in crate::plugins) const JS_MAIN: &str = "plugin.js";

pub const MAX_PACKAGE_BYTES: usize = 16 * 1024 * 1024;
pub(in crate::plugins) const MAX_MANIFEST_BYTES: usize = 64 * 1024;

#[derive(Debug)]
pub struct Package {
    pub manifest: Manifest,
    /// 已核验的后端载荷。JS 单文件为源码，多文件为下方定义的有序模块表。
    pub wasm: Vec<u8>,
    pub digest: String,
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn broken() -> PluginError {
    invalid("插件包不完整或 ZIP 格式有误，请重新获取插件包")
}

fn layout_error() -> PluginError {
    invalid("请在 ZIP 根目录放 manifest.json，WASM 包另加 plugin.wasm，JavaScript 包另加 plugin.js 和所需的 .js 模块")
}

fn js_name(name: &str) -> bool {
    name.strip_suffix(".js").is_some_and(|stem| {
        !stem.is_empty()
            && !stem.starts_with('.')
            && stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    })
}

// zip 2 用文件名构建索引，同名的记录会被覆盖。先看 ZIP 目录尾的原始条目数，
// 再核验库解析出的数量。小包不需要分卷或 ZIP64。ZIP 注释最长 65535 字节。
fn directory_range(bytes: &[u8]) -> Result<(std::ops::Range<usize>, usize)> {
    const END: usize = 22;
    let start = bytes.len().saturating_sub(END + u16::MAX as usize);
    let end = start
        + bytes[start..]
            .windows(END)
            .rposition(|w| w.starts_with(b"PK\x05\x06"))
            .ok_or_else(broken)?;
    let tail = &bytes[end..];
    let comment_len = u16::from_le_bytes([tail[20], tail[21]]) as usize;
    let size = u32::from_le_bytes([tail[12], tail[13], tail[14], tail[15]]) as u64;
    let offset = u32::from_le_bytes([tail[16], tail[17], tail[18], tail[19]]) as u64;
    if tail[4..8] != [0; 4] || offset + size != end as u64 || tail.len() != END + comment_len {
        return Err(broken());
    }
    let entries = u16::from_le_bytes([tail[10], tail[11]]) as usize;
    if entries == 0 || entries == u16::MAX as usize || tail[8..10] != tail[10..12] {
        return Err(layout_error());
    }
    Ok((offset as usize..end, entries))
}

type Archive<'a> = ZipArchive<Cursor<&'a [u8]>>;

fn open(bytes: &[u8]) -> Result<Archive<'_>> {
    if bytes.len() > MAX_PACKAGE_BYTES {
        return Err(PluginError::Limit("插件包超过 16 MiB".into()));
    }
    let (directory, entries) = directory_range(bytes)?;
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|_| broken())?;
    if archive.offset() != 0
        || archive.central_directory_start() != directory.start as u64
        || archive.len() != entries
    {
        return Err(layout_error());
    }
    // 在初始化任何解压器前排除非常规文件、额外压缩算法和冲突的文件名。
    let mut ranges = vec![(0, 0); entries];
    let mut next_record = directory.start;
    for (index, range) in ranges.iter_mut().enumerate() {
        let file = archive.by_index_raw(index).map_err(|_| broken())?;
        if !(matches!((entries, file.name()), (_, MANIFEST) | (2, MODULE)) || js_name(file.name()))
            || file.name_raw() != file.name().as_bytes()
            || !file.is_file()
            || !matches!(file.unix_mode().unwrap_or(0) & 0o170000, 0 | 0o100000)
        {
            return Err(layout_error());
        }
        if file.encrypted()
            || !matches!(
                file.compression(),
                CompressionMethod::Stored | CompressionMethod::Deflated
            )
        {
            return Err(invalid(
                "请使用未加密的普通 ZIP 插件包，压缩方式为存储或 Deflate",
            ));
        }
        // zip 的目录名可能与本地文件头不同。拒绝两种解包器会读到不同名字、
        // 加密标志或压缩方式的包。目录所占字节数必须恰好对应声明的记录。
        let local = bytes
            .get(file.header_start() as usize..)
            .ok_or_else(broken)?;
        let central = bytes.get(next_record..directory.end).ok_or_else(broken)?;
        if file.central_header_start() != next_record as u64
            || central.len() < 46
            || local.get(6..10) != central.get(8..12)
        {
            return Err(broken());
        }
        let field_len = |at: usize| u16::from_le_bytes([central[at], central[at + 1]]) as usize;
        next_record += 46 + field_len(28) + field_len(30) + field_len(32);
        for (header, len_at, name_at) in [(local, 26, 30), (central, 28, 46)] {
            let name = file.name_raw();
            if header.get(len_at..len_at + 2) != Some(&(name.len() as u16).to_le_bytes())
                || header.get(name_at..name_at + name.len()) != Some(name)
            {
                return Err(layout_error());
            }
        }
        *range = (
            file.header_start(),
            file.data_start()
                .checked_add(file.compressed_size())
                .ok_or_else(broken)?,
        );
    }
    ranges.sort_unstable();
    // 每个文件数据的终点必须紧邻下一个文件头或主目录，流式 ZIP 可附数据描述符。
    let mut next = directory.start as u64;
    for &(start, end) in ranges.iter().rev() {
        if !matches!(next.checked_sub(end), Some(0 | 12 | 16)) {
            return Err(broken());
        }
        next = start;
    }
    if next_record != directory.end || next != 0 {
        return Err(broken());
    }
    Ok(archive)
}

fn read_entry(archive: &mut Archive<'_>, name: &str, limit: usize) -> Result<Vec<u8>> {
    let mut file = archive.by_name(name).map_err(|_| broken())?;
    if file.size() > limit as u64 {
        if name != MANIFEST && name != MODULE {
            return Err(PluginError::Limit(
                "JavaScript 模块解压后合计超过 16 MiB".into(),
            ));
        }
        let label = if name == MANIFEST {
            "manifest.json"
        } else {
            "插件模块"
        };
        return Err(PluginError::Limit(format!(
            "{label} 解压后不能超过 {} KiB",
            limit / 1024
        )));
    }
    // 只读声明长度，并多探测一个字节，既验证 EOF 时的 CRC，又阻止虚报大小的压缩包。
    let mut bytes = vec![0; file.size() as usize];
    file.read_exact(&mut bytes).map_err(|_| broken())?;
    if file.read(&mut [0u8; 1]).map_err(|_| broken())? != 0 {
        return Err(broken());
    }
    Ok(bytes)
}

fn read_manifest(bytes: &[u8]) -> Result<Manifest> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let bad_json =
        |_: serde_json::Error| invalid("插件清单格式有误，请检查必填项、未知字段或重复字段");
    // serde 的结构体反序列化也接受按字段排序的数组。对外的清单格式必须是命名对象。
    // 最终仍从原文反序列化，避免 Value 丢掉重复的键。
    let json: serde_json::Value = serde_json::from_slice(bytes).map_err(bad_json)?;
    if json
        .get("formatVersion")
        .and_then(|v| v.as_u64())
        .is_some_and(|n| n != u64::from(FORMAT_VERSION))
    {
        return Err(incompatible("当前应用不支持这种插件清单格式"));
    }
    // 新接口通常会带来旧应用不认识的字段。优先提示版本不兼容，避免让
    // 用户误以为文件损坏。这里只会提前拒绝，不能跳过后面的原文校验。
    if let Some(api) = json["api"].as_str() {
        // 各能力实际要求的接口下限统一在 Manifest::check_for 里复核。
        let range = Device::CURRENT.check_versions(
            api,
            json["app"].as_str(),
            semver::Version::new(2, 0, 0),
        )?;
        let services = &json["services"];
        if range.matches(&semver::Version::new(2, 7, u64::MAX))
            && (["hostOperations", "outputTools"]
                .iter()
                .any(|&name| services[name].as_array().is_some_and(Vec::is_empty))
                || services["shareOutput"] == false)
        {
            return Err(invalid("兼容 2.7 时请省略空的 hostOperations、outputTools 和关闭的 shareOutput，或把 api 下限设为 2.8"));
        }
        if json["services"]["jobs"]
            .as_array()
            .is_some_and(Vec::is_empty)
            && range.matches(&semver::Version::new(2, 6, u64::MAX))
        {
            return Err(invalid(
                "兼容 2.6 时请省略空的 jobs 列表，或把 api 下限设为 2.7",
            ));
        }
        let empty_routes = json["services"]["routes"].as_array().is_some_and(|routes| {
            routes
                .iter()
                .any(|r| r["queryKeys"].as_array().is_some_and(Vec::is_empty))
        });
        if (empty_routes
            || ["modelProviders", "automations"].iter().any(|key| {
                json["services"]
                    .get(*key)
                    .and_then(|v| v.as_array())
                    .is_some_and(Vec::is_empty)
            }))
            && range.matches(&semver::Version::new(2, 5, u64::MAX))
        {
            return Err(invalid("兼容 2.5 时请省略空的 modelProviders、automations 和 queryKeys 列表，或把 api 下限设为 2.6"));
        }
        if Services::only_empty_contract_fields(&json["services"])
            && range.matches(&semver::Version::new(2, 4, u64::MAX))
        {
            return Err(invalid(
                "兼容 2.4 时请省略空的 provides、requires、publishes 和 subscribes 列表，或把 api 下限设为 2.5",
            ));
        }
        if json
            .get("ui")
            .and_then(|v| v.as_array())
            .is_some_and(Vec::is_empty)
            && range.matches(&semver::Version::new(2, 3, u64::MAX))
        {
            return Err(invalid(
                "兼容 2.3 时请省略空的 ui 列表，或把 api 下限设为 2.4",
            ));
        }
        // 2.2 不认识扩展字段，哪怕只是空数组。已知范围包含当前稳定版，
        // 再检查 2.2 的最大补丁版本即可覆盖 >=2.2.5 等跨版本区间。
        if Services::only_empty_extension_fields(&json["services"])
            && range.matches(&semver::Version::new(2, 2, u64::MAX))
        {
            return Err(invalid(
                "兼容 2.2 时请省略空的 tools、providers 和 hooks 列表，或把 api 下限设为 2.3",
            ));
        }
    }
    if json["runtime"] == RUNTIME_UI
        && (json.get("bufferBytes").is_some() || json.get("moduleSha256").is_some())
    {
        return Err(invalid("纯界面清单请省略 bufferBytes 和 moduleSha256"));
    }
    if matches!(json["runtime"].as_str(), Some(RUNTIME_WASM | RUNTIME_JS))
        && (json.get("bufferBytes").is_none() || json.get("moduleSha256").is_none())
    {
        return Err(invalid("后端插件必须声明 bufferBytes 和 moduleSha256"));
    }
    if !json["permissions"].is_object()
        || json.get("ui").is_some_and(|ui| !ui::named_fields(ui))
        || json.get("app").is_some_and(|v| !v.is_string())
        || json.get("actions").is_some_and(|actions| {
            !actions
                .as_array()
                .is_some_and(|v| v.iter().all(serde_json::Value::is_object))
        })
        || json.get("modelProvider").is_some_and(|model| {
            !model.is_object()
                || !model["auth"].is_string()
                || model.get("streamFormat").is_some_and(|v| !v.is_string())
        })
        || json
            .get("services")
            .is_some_and(|services| !Services::named_fields(services))
    {
        return Err(invalid(
            "请检查插件清单的权限、操作、服务、界面声明和应用版本范围",
        ));
    }
    let manifest: Manifest = serde_json::from_slice(bytes).map_err(bad_json)?;
    manifest.check()?;
    Ok(manifest)
}

fn checked_manifest(archive: &mut Archive<'_>) -> Result<Manifest> {
    let manifest = read_manifest(&read_entry(archive, MANIFEST, MAX_MANIFEST_BYTES)?)?;
    let valid = match manifest.runtime.as_str() {
        RUNTIME_UI => archive.len() == 1,
        RUNTIME_WASM => archive.len() == 2 && archive.file_names().any(|name| name == MODULE),
        RUNTIME_JS => archive.file_names().any(|name| name == JS_MAIN),
        _ => false,
    };
    if !valid {
        return Err(layout_error());
    }
    Ok(manifest)
}

/// 刷新界面时由注册表核对安装包摘要，再从包内复核声明，不解压后端模块。
pub(in crate::plugins) fn read_ui_manifest(bytes: &[u8]) -> Result<Manifest> {
    checked_manifest(&mut open(bytes)?)
}

pub fn parse(bytes: &[u8]) -> Result<Package> {
    let mut archive = open(bytes)?;
    let manifest = checked_manifest(&mut archive)?;
    let wasm = if manifest.is_ui_only() {
        Vec::new()
    } else {
        let wasm = if manifest.runtime == RUNTIME_JS {
            read_javascript(&mut archive)?
        } else {
            read_entry(&mut archive, MODULE, MAX_PACKAGE_BYTES)?
        };
        if wasm.is_empty() || digest(&wasm) != manifest.module_sha256 {
            return Err(invalid("插件模块缺失或内容与清单不符，请重新获取插件包"));
        }
        wasm
    };
    Ok(Package {
        manifest,
        wasm,
        digest: digest(bytes),
    })
}

fn js_utf8(bytes: &[u8]) -> Result<&str> {
    // 原始单文件不能伪装成模块表。ZIP 文件名最长 65535，其 u32 长度一定含 NUL。
    std::str::from_utf8(bytes)
        .ok()
        .filter(|s| !s.contains('\0'))
        .ok_or_else(|| invalid("JavaScript 模块须为不含空字节的 UTF-8 源码"))
}

/// 一个文件直接校验原字节。多个文件按 ASCII 名排序，名称和源码分别用
/// u32 小端字节长度前缀分隔，摘要同时绑定名称、边界、顺序和内容。
fn read_javascript(archive: &mut Archive<'_>) -> Result<Vec<u8>> {
    let mut files: Vec<_> = archive
        .file_names()
        .filter(|n| *n != MANIFEST)
        .map(str::to_owned)
        .collect();
    files.sort_unstable();
    let mut out = Vec::new();
    for name in &files {
        let limit = || PluginError::Limit("JavaScript 模块解压后合计超过 16 MiB".into());
        let room = MAX_PACKAGE_BYTES
            .checked_sub(out.len() + name.len() + 8)
            .ok_or_else(limit)?;
        let code = read_entry(
            archive,
            name,
            if files.len() == 1 {
                MAX_PACKAGE_BYTES
            } else {
                room
            },
        )?;
        js_utf8(&code)?;
        if name == JS_MAIN && code.is_empty() {
            return Err(invalid("JavaScript 插件入口 plugin.js 不能为空"));
        }
        if files.len() == 1 {
            return Ok(code);
        }
        for field in [name.as_bytes(), &code] {
            out.extend_from_slice(&(field.len() as u32).to_le_bytes());
            out.extend_from_slice(field);
        }
    }
    Ok(out)
}

pub(in crate::plugins) fn js_sources(mut bytes: &[u8]) -> Result<BTreeMap<&str, &[u8]>> {
    fn read_field<'a>(data: &mut &'a [u8]) -> Result<&'a [u8]> {
        let (size, rest) = data.split_first_chunk::<4>().ok_or_else(broken)?;
        let (value, rest) = rest
            .split_at_checked(u32::from_le_bytes(*size) as usize)
            .ok_or_else(broken)?;
        *data = rest;
        Ok(value)
    }
    if !bytes.contains(&0) {
        js_utf8(bytes)?;
        return Ok(BTreeMap::from([(JS_MAIN, bytes)]));
    }
    let mut modules = BTreeMap::new();
    while !bytes.is_empty() {
        let name = js_utf8(read_field(&mut bytes)?)?;
        let code = read_field(&mut bytes)?;
        js_utf8(code)?;
        if !js_name(name) || modules.insert(name, code).is_some() {
            return Err(layout_error());
        }
    }
    if !modules.contains_key(JS_MAIN) || modules.len() < 2 {
        return Err(layout_error());
    }
    Ok(modules)
}

#[cfg(test)]
mod javascript_tests {
    use super::*;
    use crate::plugins::{
        package::tests::{manifest, zip},
        runtime::{validate, Guest},
    };

    fn javascript(hash: String) -> Manifest {
        let mut m = manifest();
        m.runtime = RUNTIME_JS.to_owned();
        m.api = "^2.7".to_owned();
        m.module_sha256 = hash;
        m
    }

    #[test]
    fn raw_js_hash_is_bound_to_runtime_entry_and_api_minimum() {
        let source = b"export function run(){return 1;}";
        let mut m = javascript(digest(source));
        let pack = |m: &Manifest, file: &str, body: &[u8]| {
            zip(
                &[(MANIFEST, &serde_json::to_vec(m).unwrap()), (file, body)],
                CompressionMethod::Stored,
            )
        };
        let pkg = parse(&pack(&m, JS_MAIN, source)).unwrap();
        assert_eq!(pkg.wasm, source);
        for name in [
            MODULE,
            "other.js",
            "../plugin.js",
            "./plugin.js",
            "dir\\plugin.js",
            "C:plugin.js",
        ] {
            assert!(parse(&pack(&m, name, source)).is_err());
        }
        assert!(parse(&pack(&m, JS_MAIN, b"changed")).is_err());
        for bytes in [&b"invalid\xff"[..], b"\0encoded", b""] {
            assert!(parse(&pack(&javascript(digest(bytes)), JS_MAIN, bytes)).is_err());
        }
        m.api = "^2.6".into();
        // 范围 ^2.6 也包含 2.7，但旧宿主不能选中带 JS 运行时的包。
        let old = Device {
            api: "2.6.99",
            ..Device::CURRENT
        };
        assert!(m.check_for(old).is_err());
        assert!(parse(&pack(&m, JS_MAIN, source)).is_ok());
        m.runtime = RUNTIME_WASM.into();
        assert!(parse(&pack(&m, JS_MAIN, source)).is_err());
    }

    #[test]
    fn supports_static_modules_and_binds_name_and_content_of_every_module() {
        let entry =
            b"import { upper } from './lib.js';export function run(op,input){return upper(input)}";
        let helper = b"export const upper = s => s.toUpperCase()";
        let mut serialized = vec![];
        for field in [&b"lib.js"[..], helper, JS_MAIN.as_bytes(), entry] {
            serialized.extend_from_slice(&(field.len() as u32).to_le_bytes());
            serialized.extend_from_slice(field);
        }
        let m = javascript(digest(&serialized));
        let json = serde_json::to_vec(&m).unwrap();
        let pack = |name: &str, code: &[u8]| {
            zip(
                &[(JS_MAIN, entry), (MANIFEST, &json), (name, code)],
                CompressionMethod::Deflated,
            )
        };
        let pkg = parse(&pack("lib.js", helper)).unwrap();
        assert_eq!(pkg.wasm, serialized);
        validate(&pkg.wasm, &m).unwrap();
        let mut guest = Guest::load(&pkg.wasm, &m, &[], || false).unwrap();
        assert_eq!(guest.call(1, "hello 世界", || false).unwrap(), "HELLO 世界");
        for name in [
            "renamed.js",
            "lib.txt",
            "lib/extra.js",
            "lib.js/../lib.js",
            MODULE,
        ] {
            assert!(parse(&pack(name, helper)).is_err());
        }
        assert!(parse(&pack("lib.js", b"altered")).is_err());
        // 不允许用一份看似独立的 plugin.js 冒充已授权的整张模块表。
        assert!(parse(&zip(
            &[(MANIFEST, &json), (JS_MAIN, &serialized)],
            CompressionMethod::Stored
        ))
        .is_err());
    }
}
