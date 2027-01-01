//! 线性内存上限不包括解析器、函数表和翻译后的指令。先检查会让引擎按
//! 声明数量分配的结构，再交给 Wasmi 完整验证。这里只收 WASM 核心模块。

use crate::plugins::{package::MAX_PACKAGE_BYTES, PluginError, Result};
use wasmi::{errors::LimiterError, ResourceLimiter};
use wasmparser::{ElementItems, Encoding, ExternalKind, Operator, Parser, Payload, TypeRef};

pub(in crate::plugins) const MEMORY_BYTES: usize = 32 * 1024 * 1024;
const TABLE_ELEMENTS: usize = 65_536;
const MAX_FUNCTIONS: u32 = 32_768;
const MAX_SEGMENTS: u32 = 131_072;

/// 只在真正超出宿主预算时陷入。直接用 StoreLimits 的 trap_on_grow_failure
/// 会把合法的 memory.grow 需要下一段燃料也当成内存不足，导致偶发失败。
pub(super) struct Limits;

impl ResourceLimiter for Limits {
    fn memory_growing(
        &mut self,
        _: usize,
        desired: usize,
        _: Option<usize>,
    ) -> std::result::Result<bool, LimiterError> {
        if desired > MEMORY_BYTES {
            return Err(LimiterError::ResourceLimiterDeniedAllocation);
        }
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _: usize,
        desired: usize,
        _: Option<usize>,
    ) -> std::result::Result<bool, LimiterError> {
        if desired > TABLE_ELEMENTS {
            return Err(LimiterError::ResourceLimiterDeniedAllocation);
        }
        Ok(true)
    }

    fn instances(&self) -> usize {
        1
    }
    fn tables(&self) -> usize {
        1
    }
    fn memories(&self) -> usize {
        1
    }
}

fn invalid(_: wasmparser::BinaryReaderError) -> PluginError {
    PluginError::Invalid("WASM 模块结构无效".into())
}

fn check_size(within: bool) -> Result<()> {
    if within {
        Ok(())
    } else {
        Err(PluginError::Limit("WASM 模块过大或结构过于复杂".into()))
    }
}

fn check_body(body: wasmparser::FunctionBody<'_>) -> Result<()> {
    const DEPTH: usize = 2048;
    check_size(body.as_bytes().len() <= 256 * 1024)?;
    let mut locals = 0_u64;
    for group in body.get_locals_reader().map_err(invalid)? {
        locals += u64::from(group.map_err(invalid)?.0);
        check_size(locals <= 8192)?;
    }

    // 过深嵌套会放大控制栈。每个控制块至少两个字节，短函数无需多遍解码。
    if body.as_bytes().len() >= 2 * DEPTH {
        let mut depth = 0_usize;
        for op in body.get_operators_reader().map_err(invalid)? {
            match op.map_err(invalid)? {
                Operator::Block { .. } | Operator::Loop { .. } | Operator::If { .. } => {
                    depth += 1;
                    check_size(depth <= DEPTH)?;
                }
                Operator::End => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    Ok(())
}

pub(super) fn preflight(wasm: &[u8]) -> Result<()> {
    check_size(wasm.len() <= MAX_PACKAGE_BYTES)?;
    let mut imports = 0;
    for section in Parser::new(0).parse_all(wasm) {
        match section.map_err(invalid)? {
            Payload::Version { encoding, .. } if encoding != Encoding::Module => {
                return Err(PluginError::Incompatible("仅支持 WASM 核心模块".into()));
            }
            Payload::StartSection { .. } => {
                return Err(PluginError::Incompatible(
                    "插件不能带有 WASM 启动段，请改用 _initialize".into(),
                ));
            }
            Payload::TypeSection(types) => {
                check_size(types.count() <= 8192)?;
                for ty in types.into_iter_err_on_gc_types() {
                    let ty = ty.map_err(invalid)?;
                    check_size(ty.params().len() <= 64 && ty.results().len() <= 32)?;
                }
            }
            Payload::ImportSection(s) => {
                check_size(s.count() <= 256)?;
                imports = s.count();
                for import in s {
                    if !matches!(import.map_err(invalid)?.ty, TypeRef::Func(_)) {
                        return Err(PluginError::Incompatible("插件只能导入宿主函数".into()));
                    }
                }
            }
            Payload::ExportSection(s) => {
                check_size(s.count() <= 4096)?;
                // 不能将宿主函数直接重导出为入口。直接调用时没有客体调用栈，
                // 宿主回调也就不能取得属于这个插件的内存。
                for export in s {
                    let export = export.map_err(invalid)?;
                    if export.kind == ExternalKind::Func
                        && export.index < imports
                        && matches!(export.name, "_initialize" | "buf" | "run")
                    {
                        return Err(PluginError::Invalid("插件入口必须由模块自行实现".into()));
                    }
                }
            }
            Payload::GlobalSection(s) => check_size(s.count() <= 8192)?,
            Payload::FunctionSection(s) => check_size(s.count() <= MAX_FUNCTIONS)?,
            Payload::CodeSectionStart { count, .. } => check_size(count <= MAX_FUNCTIONS)?,
            Payload::CodeSectionEntry(body) => check_body(body)?,
            Payload::MemorySection(memories) => {
                check_size(memories.count() == 1)?;
                for memory in memories {
                    let memory = memory.map_err(invalid)?;
                    if memory.memory64 || memory.shared || memory.page_size_log2.is_some() {
                        return Err(PluginError::Incompatible(
                            "插件须使用独立的 wasm32 内存".into(),
                        ));
                    }
                    if memory.initial > (MEMORY_BYTES / 65536) as u64 {
                        return Err(PluginError::Limit("插件初始内存超过 32 MiB".into()));
                    }
                }
            }
            Payload::TableSection(tables) => {
                check_size(tables.count() <= 1)?;
                for table in tables {
                    check_size(table.map_err(invalid)?.ty.initial <= TABLE_ELEMENTS as u64)?;
                }
            }
            Payload::ElementSection(elements) => {
                check_size(elements.count() <= 4096)?;
                let mut count = 0_u64;
                for elem in elements {
                    count += u64::from(match elem.map_err(invalid)?.items {
                        ElementItems::Functions(f) => f.count(),
                        ElementItems::Expressions(_, e) => e.count(),
                    });
                    check_size(count <= TABLE_ELEMENTS as u64)?;
                }
            }
            // 标准 Go 的 WASI 模块会把初始化数据分成数万小段。
            Payload::DataCountSection { count, .. } => check_size(count <= MAX_SEGMENTS)?,
            Payload::DataSection(s) => check_size(s.count() <= MAX_SEGMENTS)?,
            _ => {}
        }
    }
    Ok(())
}
