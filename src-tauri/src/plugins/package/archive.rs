//! V2 包使用普通单卷 ZIP。只在内存读取清单，以及非纯界面包的 WASM 模块。
//! 文件内容、路径和底层解码错误均不写日志，也不作为错误消息拼给调用方。

use std::io::{Cursor, Read};

use sha2::{Digest, Sha256};
use zip::{CompressionMethod, ZipArchive};

use super::{
    incompatible, invalid, ui, Device, Manifest, Services, FORMAT_VERSION, RUNTIME_UI, RUNTIME_WASM,
};
use crate::plugins::{PluginError, Result};

const MANIFEST: &str = "manifest.json";
const MODULE: &str = "plugin.wasm";

pub const MAX_PACKAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_MANIFEST_BYTES: usize = 64 * 1024;

#[derive(Debug)]
pub struct Package {
    pub manifest: Manifest,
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
    invalid("纯界面包只放 manifest.json，WASM 包另加 plugin.wasm，两者都放在根目录")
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
    if !(1..=2).contains(&entries) || tail[8..10] != tail[10..12] {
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
    let mut ranges = [(0, 0); 2];
    let ranges = &mut ranges[..entries];
    let mut next_record = directory.start;
    for (index, range) in ranges.iter_mut().enumerate() {
        let file = archive.by_index_raw(index).map_err(|_| broken())?;
        if !matches!((entries, file.name()), (_, MANIFEST) | (2, MODULE))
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
        return Err(PluginError::Limit(format!(
            "{name} 解压后不能超过 {} KiB",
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
    if json["runtime"] == RUNTIME_WASM
        && (json.get("bufferBytes").is_none() || json.get("moduleSha256").is_none())
    {
        return Err(invalid("WASM 插件必须声明 bufferBytes 和 moduleSha256"));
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
    if manifest.is_ui_only() != (archive.len() == 1) {
        return Err(layout_error());
    }
    Ok(manifest)
}

/// 刷新界面时由注册表核对安装包摘要，再从包内复核声明，不解压 WASM。
pub(in crate::plugins) fn read_ui_manifest(bytes: &[u8]) -> Result<Manifest> {
    checked_manifest(&mut open(bytes)?)
}

pub fn parse(bytes: &[u8]) -> Result<Package> {
    let mut archive = open(bytes)?;
    let manifest = checked_manifest(&mut archive)?;
    let wasm = if manifest.is_ui_only() {
        Vec::new()
    } else {
        let wasm = read_entry(&mut archive, MODULE, MAX_PACKAGE_BYTES)?;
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
