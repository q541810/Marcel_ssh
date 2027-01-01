//! 后端执行边界。调用方在阻塞线程上独占实例，错误后必须丢弃。
//! 不传递 AppHandle、目录、外部句柄、系统环境变量或凭据。

mod binary_compat;
#[cfg(test)]
mod binary_compat_tests;
mod external;
#[cfg(test)]
mod external_tests;
mod imports;
mod javascript;
#[cfg(test)]
mod javascript_loader_tests;
#[cfg(test)]
mod javascript_tests;
mod limits;
mod storage_compat;
#[cfg(test)]
mod storage_compat_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod web_compat_tests;

use self::imports::Host;
use crate::plugins::{
    package::{Manifest, Package, RUNTIME_JS},
    PluginError, Result,
};
pub(super) use javascript::{JS_MAX_HEAP_BYTES, JS_MAX_IMPORT_DEPTH, JS_MAX_STACK_BYTES};
pub(super) use limits::MEMORY_BYTES as WASM_LINEAR_MEMORY_BYTES;
use std::time::{Duration, Instant};
use wasmi::{
    Config, Engine, ExternType, Linker, Memory, Module, Store, TrapCode, TypedFunc,
    TypedResumableCall, ValType, WasmParams, WasmResults,
};
use zeroize::Zeroize;

const INIT_TIME: Duration = Duration::from_secs(3);
const CALL_TIME: Duration = Duration::from_secs(2);
// 每段只决定多快响应取消。批量内存操作或首次翻译一个函数可能需要更长的单段。
const SLICE: u64 = 500_000;
const MAX_SLICE: u64 = 32 * 1024 * 1024;

pub struct Guest(Instance);

enum Instance {
    Wasm(Box<WasmGuest>),
    Javascript(javascript::Engine),
}

struct WasmGuest {
    store: Store<Host>,
    memory: Memory,
    ptr: usize,
    capacity: usize,
    run: TypedFunc<(u32, u32), i32>,
}

/// 可复用部分只含从已核验的包得到的程序和清单。不能保存调用方的凭据、
/// 宿主函数、实例、执行栈或线性内存。
pub(super) struct Program {
    pub manifest: Manifest,
    pub digest: String,
    module: Code,
}

enum Code {
    Wasm(Module),
    // 只缓存包内源码。执行时新建解释器、模块图和事件队列，不复用任何请求的状态。
    Javascript(Vec<u8>),
}

impl Program {
    pub fn compile(pkg: Package) -> Result<Self> {
        Ok(Self {
            module: if pkg.manifest.runtime == RUNTIME_JS {
                Code::Javascript(pkg.wasm)
            } else {
                Code::Wasm(compile(&pkg.wasm, 0)?)
            },
            manifest: pkg.manifest,
            digest: pkg.digest,
        })
    }

    pub fn instantiate(
        &self,
        grants: &[String],
        cancel: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Guest> {
        self.manifest.check_grants(grants)?;
        if cancel() {
            return Err(PluginError::Cancelled);
        }
        match &self.module {
            Code::Wasm(module) => Guest::wasm(module.clone(), &self.manifest, grants, &cancel),
            Code::Javascript(bytes) => Guest::js(bytes, &self.manifest, grants, cancel),
        }
    }
}

struct Prepared {
    module: Module,
    linker: Linker<Host>,
    store: Store<Host>,
}

fn invalid_abi() -> PluginError {
    PluginError::Incompatible("请按 Marcel 插件接口导出 memory、buf 和 run，并检查函数签名".into())
}

fn compile(wasm: &[u8], cached_stacks: usize) -> Result<Module> {
    limits::preflight(wasm)?;
    let mut config = Config::default();
    config
        .consume_fuel(true)
        .allow_start_fn(false)
        .ignore_custom_sections(true)
        .wasm_multi_memory(false)
        // 实例化只接受简单初始化表达式；计算放在可中断的 _initialize 内。
        .wasm_extended_const(false)
        .set_max_cached_stacks(cached_stacks);
    let engine = Engine::new(&config);
    // 保持 Wasmi 默认的即时验证、按需翻译。预览不能触发客体的初始化代码。
    Module::new(&engine, wasm)
        .map_err(|_| PluginError::Invalid("WASM 校验失败，文件损坏或使用了不支持的特性".into()))
}

fn prepare(module: Module, manifest: &Manifest, grants: &[String]) -> Result<Prepared> {
    let mut store = Store::new(module.engine(), Host::new(grants));
    store.limiter(|host| &mut host.limits);
    let linker = imports::link(&module, manifest, &mut store)?;

    let check = |name: &str, params: &[ValType], results: &[ValType]| {
        matches!(module.get_export(name), Some(ExternType::Func(f))
            if f.params() == params && f.results() == results)
    };
    use ValType::I32;
    if !matches!(module.get_export("memory"), Some(ExternType::Memory(_)))
        || !check("buf", &[], &[I32])
        || !check("run", &[I32, I32], &[I32])
        || module.get_export("_initialize").is_some() && !check("_initialize", &[], &[])
    {
        return Err(invalid_abi());
    }
    Ok(Prepared {
        module,
        linker,
        store,
    })
}

#[cfg(test)]
pub fn validate(wasm: &[u8], manifest: &Manifest) -> Result<()> {
    validate_with_cancel(wasm, manifest, || false)
}

pub(super) fn validate_with_cancel(
    wasm: &[u8],
    manifest: &Manifest,
    cancel: impl Fn() -> bool + Send + Sync + 'static,
) -> Result<()> {
    manifest.check()?;
    if manifest.runtime == RUNTIME_JS {
        return javascript::validate(wasm, manifest, cancel);
    }
    prepare(compile(wasm, 1)?, manifest, &[]).map(|_| ())
}

fn execution_error(err: wasmi::Error) -> PluginError {
    match err.as_trap_code() {
        Some(TrapCode::GrowthOperationLimited | TrapCode::StackOverflow | TrapCode::OutOfFuel) => {
            PluginError::Limit("插件超出内存、调用栈或执行预算".into())
        }
        _ => PluginError::Runtime("插件执行异常，已停止该实例".into()),
    }
}

fn checkpoint(cancel: &dyn Fn() -> bool, deadline: Instant) -> Result<()> {
    if cancel() {
        return Err(PluginError::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(PluginError::Limit("插件运行超时，已停止该实例".into()));
    }
    Ok(())
}

fn execute<P: WasmParams, R: WasmResults>(
    store: &mut Store<Host>,
    func: TypedFunc<P, R>,
    args: P,
    cancel: &dyn Fn() -> bool,
    deadline: Instant,
) -> Result<R> {
    checkpoint(cancel, deadline)?;
    store.data_mut().deadline = deadline;
    store.set_fuel(SLICE).map_err(execution_error)?;
    let mut call = func.call_resumable(&mut *store, args);
    loop {
        // 即使在最后一段完成，也不能把用户已取消的结果送回调用方。
        checkpoint(cancel, deadline)?;
        match call.map_err(execution_error)? {
            TypedResumableCall::Finished(output) => return Ok(output),
            TypedResumableCall::HostTrap(_) => {
                return Err(PluginError::Runtime(
                    "插件提前退出或调用宿主接口失败".into(),
                ));
            }
            TypedResumableCall::OutOfFuel(paused) => {
                let needed = paused.required_fuel();
                if needed > MAX_SLICE {
                    return Err(PluginError::Limit("插件单次操作需要的资源过多".into()));
                }
                store.set_fuel(SLICE.max(needed)).map_err(execution_error)?;
                call = paused.resume(&mut *store);
            }
        }
    }
}

impl Guest {
    /// 转换器只处理本次用户指定的文件。上层已核对转换入口授权，这里绝不带入原插件的
    /// 服务调用权、系统信息或已有实例。包括声明为必需的其他权限也不能在转换中使用。
    pub(super) fn load_offline(
        wasm: &[u8],
        manifest: &Manifest,
        cancel: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        manifest.check()?;
        if cancel() {
            return Err(PluginError::Cancelled);
        }
        if manifest.runtime == RUNTIME_JS {
            javascript::Engine::offline(wasm, manifest, cancel)
                .map(|guest| Self(Instance::Javascript(guest)))
        } else {
            Self::wasm(compile(wasm, 1)?, manifest, &[], &cancel)
        }
    }

    pub fn load(
        wasm: &[u8],
        manifest: &Manifest,
        grants: &[String],
        cancel: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        manifest.check_grants(grants)?;
        if cancel() {
            return Err(PluginError::Cancelled);
        }
        if manifest.runtime == RUNTIME_JS {
            Self::js(wasm, manifest, grants, cancel)
        } else {
            Self::wasm(compile(wasm, 1)?, manifest, grants, &cancel)
        }
    }

    fn wasm(
        module: Module,
        manifest: &Manifest,
        grants: &[String],
        cancel: &dyn Fn() -> bool,
    ) -> Result<Self> {
        WasmGuest::instantiate(module, manifest, grants, cancel)
            .map(|guest| Self(Instance::Wasm(Box::new(guest))))
    }

    fn js(
        bytes: &[u8],
        manifest: &Manifest,
        grants: &[String],
        cancel: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        javascript::Engine::load(bytes, manifest, grants, cancel)
            .map(|guest| Self(Instance::Javascript(guest)))
    }

    pub fn call(
        &mut self,
        op: u32,
        input: &str,
        cancel: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<String> {
        self.invoke(op, input, false, cancel)
    }

    pub(super) fn invoke(
        &mut self,
        op: u32,
        input: &str,
        workflow: bool,
        cancel: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<String> {
        match &mut self.0 {
            Instance::Wasm(guest) => guest.call(op, input, &cancel),
            Instance::Javascript(guest) => guest.call(op, input, workflow, cancel),
        }
    }

    pub fn memory_bytes(&self) -> usize {
        match &self.0 {
            Instance::Wasm(guest) => guest.memory.data_size(&guest.store),
            Instance::Javascript(guest) => guest.memory_bytes(),
        }
    }
}

impl WasmGuest {
    fn instantiate(
        module: Module,
        manifest: &Manifest,
        grants: &[String],
        cancel: &dyn Fn() -> bool,
    ) -> Result<Self> {
        let Prepared {
            module,
            linker,
            mut store,
        } = prepare(module, manifest, grants)?;
        let deadline = Instant::now() + INIT_TIME;
        checkpoint(cancel, deadline)?;
        // 禁用 start 段，实例化只布局内存和表。所有客体入口都经分段执行。
        store.set_fuel(MAX_SLICE).map_err(execution_error)?;
        let instance = linker
            .instantiate_and_start(&mut store, &module)
            .map_err(|_| PluginError::Invalid("插件内存或函数表初始化失败".into()))?;
        if let Some(init) = instance.get_func(&store, "_initialize") {
            let init = init.typed::<(), ()>(&store).map_err(|_| invalid_abi())?;
            execute(&mut store, init, (), cancel, deadline)?;
        }
        let buffer = instance
            .get_typed_func::<(), u32>(&store, "buf")
            .map_err(|_| invalid_abi())?;
        let ptr = execute(&mut store, buffer, (), cancel, deadline)? as usize;
        let memory = instance
            .get_memory(&store, "memory")
            .ok_or_else(invalid_abi)?;
        let capacity = manifest.buffer_bytes as usize;
        if ptr
            .checked_add(capacity)
            .is_none_or(|end| end > memory.data_size(&store))
        {
            return Err(PluginError::Invalid("插件缓冲区超出线性内存范围".into()));
        }
        let run = instance
            .get_typed_func(&store, "run")
            .map_err(|_| invalid_abi())?;
        Ok(Self {
            store,
            memory,
            ptr,
            capacity,
            run,
        })
    }

    pub fn call(&mut self, op: u32, input: &str, cancel: &dyn Fn() -> bool) -> Result<String> {
        if input.len() > self.capacity {
            return Err(PluginError::Limit("输入超过插件声明的缓冲区容量".into()));
        }
        let deadline = Instant::now() + CALL_TIME;
        checkpoint(cancel, deadline)?;
        self.memory
            .write(&mut self.store, self.ptr, input.as_bytes())
            .map_err(|_| invalid_abi())?;
        let response = execute(
            &mut self.store,
            self.run,
            (op, input.len() as u32),
            cancel,
            deadline,
        );
        // run 期间客体可能增长内存，不能沿用先前的视图。
        let buffer = self
            .memory
            .data_mut(&mut self.store)
            .get_mut(self.ptr..self.ptr + self.capacity)
            .ok_or_else(invalid_abi)?;
        let n = match response {
            Ok(n) if n >= 0 && (n as usize) <= buffer.len() => n as usize,
            result => {
                buffer.zeroize();
                return Err(match result {
                    Err(err) => err,
                    Ok(n) if n < 0 => {
                        PluginError::Runtime("插件拒绝了本次请求，请检查输入内容".into())
                    }
                    Ok(_) => PluginError::Runtime("插件返回的数据超过缓冲区容量".into()),
                });
            }
        };
        let output = std::str::from_utf8(&buffer[..n])
            .map(str::to_owned)
            .map_err(|_| PluginError::Runtime("插件返回的内容不是有效 UTF-8 文本".into()));
        buffer[..n.max(input.len())].zeroize();
        output
    }
}
