//! 这里是全部可用的宿主函数。只提供 WASI 反应器启动所需的最小环境。
//! 校验和链接共用函数定义，不能照抄不可信模块自报的签名。

use super::limits::Limits;
use crate::plugins::{
    package::{Manifest, API_VERSION, HOST_INFO},
    PluginError, Result,
};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use wasmi::{Caller, Extern, Func, Linker, Memory, Module, Store};

const WASI: &str = "wasi_snapshot_preview1";
const ABI: &str = "marcel_v1";
const EBADF: i32 = 8;
const EINVAL: i32 = 28;
const ENOSYS: i32 = 52;
type HostResult<T> = std::result::Result<T, wasmi::Error>;

pub(super) struct Host {
    pub limits: Limits,
    pub deadline: Instant,
    clock: Instant,
    info: Option<Vec<u8>>,
}

pub(super) fn granted_info(grants: &[String]) -> Option<String> {
    grants.iter().any(|g| g == HOST_INFO).then(|| {
        serde_json::json!({
            "platform": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "app": env!("CARGO_PKG_VERSION"),
            "api": API_VERSION,
        })
        .to_string()
    })
}

impl Host {
    pub fn new(grants: &[String]) -> Self {
        let info = granted_info(grants).map(String::into_bytes);
        let clock = Instant::now();
        Self {
            limits: Limits,
            clock,
            deadline: clock,
            info,
        }
    }
}

fn bad_access() -> wasmi::Error {
    wasmi::Error::new("invalid guest access")
}

// WASM 指令的燃料不包含 Rust 回调成本。按额外工作量扣减这一段，
// 避免循环取随机数、丢弃输出等把单段执行时间放大数千倍。
fn charge(caller: &mut Caller<'_, Host>, extra: u64) -> HostResult<()> {
    // 同一基本块内可能有连续的宿主调用，解释器只在块边界检查剩余燃料。
    if Instant::now() >= caller.data().deadline {
        return Err(wasmi::Error::new("timeout"));
    }
    let fuel = caller.get_fuel()?;
    caller.set_fuel(fuel.saturating_sub(256 + extra))
}

fn memory(caller: &Caller<'_, Host>) -> HostResult<Memory> {
    caller
        .get_export("memory")
        .and_then(Extern::into_memory)
        .ok_or_else(bad_access)
}

fn write(bytes: &mut [u8], ptr: u32, data: &[u8]) -> HostResult<()> {
    bytes
        .get_mut(ptr as usize..)
        .and_then(|s| s.get_mut(..data.len()))
        .ok_or_else(bad_access)?
        .copy_from_slice(data);
    Ok(())
}

fn host_info(mut c: Caller<'_, Host>, ptr: u32, cap: u32) -> HostResult<i32> {
    charge(&mut c, 0)?;
    let (mem, host) = memory(&c)?.data_and_store_mut(&mut c);
    let Some(info) = &host.info else {
        return Ok(-1);
    };
    if info.len() > cap as usize {
        return Ok(-2);
    }
    write(mem, ptr, info)?;
    Ok(info.len() as i32)
}

fn empty_sizes(mut c: Caller<'_, Host>, count: u32, size: u32) -> HostResult<i32> {
    charge(&mut c, 0)?;
    let mem = memory(&c)?.data_mut(&mut c);
    write(mem, count, &[0; 4])?;
    write(mem, size, &[0; 4])?;
    Ok(0)
}

fn clock_time_get(mut c: Caller<'_, Host>, id: u32, _: u64, ptr: u32) -> HostResult<i32> {
    charge(&mut c, 0)?;
    let t = match id {
        0 => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default(),
        1 => c.data().clock.elapsed(),
        _ => return Ok(EINVAL),
    };
    let mem = memory(&c)?.data_mut(&mut c);
    write(mem, ptr, &(t.as_nanos() as u64).to_le_bytes())?;
    Ok(0)
}

fn random_get(mut c: Caller<'_, Host>, ptr: u32, n: u32) -> HostResult<i32> {
    charge(&mut c, u64::from(n))?;
    if n > 65536 {
        return Ok(EINVAL);
    }
    let bytes = memory(&c)?
        .data_mut(&mut c)
        .get_mut(ptr as usize..)
        .and_then(|s| s.get_mut(..n as usize))
        .ok_or_else(bad_access)?;
    getrandom::getrandom(bytes).map_err(|_| wasmi::Error::new("random unavailable"))?;
    Ok(0)
}

// 标准输出和标准错误只向客体返回字节数。即使客体 panic，也不输出日志。
fn fd_write(
    mut c: Caller<'_, Host>,
    fd: u32,
    ptr: u32,
    count: u32,
    written: u32,
) -> HostResult<i32> {
    charge(&mut c, 16 * u64::from(count))?;
    if !matches!(fd, 1 | 2) {
        return Ok(EBADF);
    }
    if count > 1024 {
        return Ok(EINVAL);
    }
    let mem = memory(&c)?.data_mut(&mut c);
    let vectors = mem
        .get(ptr as usize..)
        .and_then(|s| s.get(..count as usize * 8))
        .ok_or_else(bad_access)?;
    let mut total = 0_u32;
    for pair in vectors.chunks_exact(8) {
        let ptr = u32::from_le_bytes(pair[..4].try_into().map_err(|_| bad_access())?);
        let len = u32::from_le_bytes(pair[4..].try_into().map_err(|_| bad_access())?);
        if u64::from(ptr) + u64::from(len) > mem.len() as u64 {
            return Err(bad_access());
        }
        total = total.checked_add(len).ok_or_else(bad_access)?;
    }
    write(mem, written, &total.to_le_bytes())?;
    Ok(0)
}

pub(super) fn link(
    module: &Module,
    manifest: &Manifest,
    store: &mut Store<Host>,
) -> Result<Linker<Host>> {
    let mut linker = Linker::new(module.engine());
    let mut bind = |namespace: &str, name: &str, func: Func| {
        linker
            .define(namespace, name, func)
            .map(|_| ())
            .map_err(|_| PluginError::Runtime("无法创建插件运行环境".into()))
    };
    macro_rules! wasi {
        ($name:literal, $func:expr) => {
            bind(WASI, $name, Func::wrap(&mut *store, $func))?;
        };
    }
    wasi!("args_sizes_get", empty_sizes);
    wasi!("environ_sizes_get", empty_sizes);
    wasi!("args_get", |_: u32, _: u32| 0_i32);
    wasi!("environ_get", |_: u32, _: u32| 0_i32);
    wasi!("clock_time_get", clock_time_get);
    wasi!("random_get", random_get);
    wasi!("fd_write", fd_write);
    wasi!("sched_yield", || 0_i32);
    wasi!("proc_exit", |_: i32| -> HostResult<()> {
        Err(wasmi::Error::new("guest exit"))
    });
    wasi!("poll_oneoff", |_: u32, _: u32, _: u32, _: u32| ENOSYS);
    wasi!("fd_close", |_: u32| EBADF);
    wasi!("fd_fdstat_get", |_: u32, _: u32| EBADF);
    wasi!("fd_fdstat_set_flags", |_: u32, _: u32| EBADF);
    wasi!("fd_prestat_get", |_: u32, _: u32| EBADF);
    wasi!("fd_prestat_dir_name", |_: u32, _: u32, _: u32| EBADF);
    bind(ABI, "host_info", Func::wrap(&mut *store, host_info))?;

    // 标准 Go 会多次导入同名 fd_write。每一次声明都必须逐项检查签名。
    for import in module.imports() {
        if import.module() == ABI
            && import.name() == "host_info"
            && !manifest
                .permissions
                .required
                .iter()
                .chain(&manifest.permissions.optional)
                .any(|p| p == HOST_INFO)
        {
            return Err(PluginError::Denied(
                "插件使用了未声明的 host.info 权限".into(),
            ));
        }
        let func = linker
            .get(&*store, import.module(), import.name())
            .and_then(Extern::into_func)
            .ok_or_else(|| PluginError::Incompatible("插件依赖本机不支持的宿主接口".into()))?;
        if import.ty().func() != Some(&func.ty(&*store)) {
            return Err(PluginError::Invalid("插件声明的宿主接口签名错误".into()));
        }
    }
    Ok(linker)
}
