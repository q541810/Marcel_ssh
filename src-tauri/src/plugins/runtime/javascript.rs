//! 每个实例独占一个 QuickJS 堆和微任务队列。兼容模块只使用内存、清单和本次授权。
//! step 只交回原多步协议的 JSON，实际调用、复核授权和取消始终在 Workflow 内。

use super::{
    checkpoint, imports::granted_info, Manifest, PluginError, Result, CALL_TIME, INIT_TIME,
};
use crate::plugins::package::{js_segment, js_sources, JS_MAIN};
use parking_lot::Mutex;
use rquickjs::{
    loader::{BuiltinLoader, ImportAttributes, Resolver},
    Context, Ctx, Function, Module, Runtime,
};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};

pub(in crate::plugins) const JS_MAX_HEAP_BYTES: usize = 32 * 1024 * 1024;
pub(in crate::plugins) const JS_MAX_STACK_BYTES: usize = 512 * 1024;
pub(in crate::plugins) const JS_MAX_IMPORT_DEPTH: usize = 64;
const ROOT: &str = "marcel";

// 全部依赖来自内存。内置兼容模块只引用同一客体内已安装的受限实现。
const COMPAT_MODULES: &[(&str, &str)] = &[
    ("node:buffer", "export const {Buffer,btoa,atob}=globalThis; export default {Buffer,btoa,atob};"),
    ("node:url", "export const {URL,URLSearchParams}=globalThis; export default {URL,URLSearchParams};"),
    ("node:util", "export const {TextEncoder,TextDecoder}=globalThis; export default {TextEncoder,TextDecoder};"),
    ("node:stream/web", "export const {ReadableStream}=globalThis; export default {ReadableStream};"),
];

/// 相对路径在包内解析，始终大小写敏感，不借用平台文件系统、URL 或 Node 的查找规则。
fn relative(base: &str, name: &str, compat: bool) -> Option<String> {
    if !compat {
        return name.strip_prefix("./").map(str::to_owned);
    }
    let mut path = base
        .rsplit_once('/')
        .map_or(String::new(), |(dir, _)| dir.to_owned());
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        match part {
            "." if parts.peek().is_some() => {}
            ".." if !path.is_empty() && parts.peek().is_some() => {
                path.truncate(path.rfind('/').unwrap_or(0));
            }
            part if js_segment(part) => {
                if !path.is_empty() {
                    path.push('/');
                }
                path.push_str(part);
            }
            _ => return None,
        }
    }
    Some(path)
}

// QuickJS 的 JS 栈预算不涵盖 Rust 模块加载回调。每一次新增依赖都向下更新最深层级，
// 防止先平铺加载子模块、再通过重导出组成深链。环会不断增加深度，同样在界限内停止。
#[derive(Default)]
struct Imports {
    ids: HashMap<String, usize>,
    depths: Vec<usize>,
    children: Vec<Vec<usize>>,
}

impl Imports {
    fn register(&mut self, name: &str) {
        self.ids.insert(name.to_owned(), self.depths.len());
        self.depths.push(0);
        self.children.push(Vec::new());
    }

    fn resolve(&mut self, base: &str, name: &str, compat: bool) -> Result<String> {
        let path = if name.starts_with("node:") {
            if !self.ids.contains_key(name) {
                return Err(PluginError::Incompatible(if compat {
                    "插件依赖此版本未提供的 Node.js 模块，请换用兼容版本或在打包前替换该依赖".into()
                } else {
                    "插件依赖 Node.js 模块。接口 2.9 的 js.compat 仅提供部分兼容模块".into()
                }));
            }
            name.to_owned()
        } else if name.starts_with("./") || name.starts_with("../") {
            relative(base, name, compat).ok_or_else(invalid)?
        } else {
            return Err(PluginError::Incompatible(
                "插件引用了外部依赖或绝对路径。请将依赖一起打包，并按相对路径导入".into(),
            ));
        };
        self.link(base, &path).then_some(path).ok_or_else(invalid)
    }

    fn link(&mut self, base: &str, name: &str) -> bool {
        let (Some(&parent), Some(&module)) = (self.ids.get(base), self.ids.get(name)) else {
            return false;
        };
        if name == ROOT {
            return false;
        }
        self.children[parent].push(module);
        if self.depths[parent] < self.depths[module] {
            return true;
        }
        self.depths[module] = self.depths[parent] + 1;
        let mut pending = VecDeque::from([module]);
        while let Some(node) = pending.pop_front() {
            let depth = self.depths[node];
            if depth > JS_MAX_IMPORT_DEPTH {
                return false;
            }
            for &child in &self.children[node] {
                if self.depths[child] <= depth {
                    self.depths[child] = depth + 1;
                    pending.push_back(child);
                }
            }
        }
        true
    }
}

fn invalid() -> PluginError {
    PluginError::Invalid(format!("JavaScript 编译失败，请检查语法和包内相对导入。依赖不能成环或超过 {JS_MAX_IMPORT_DEPTH} 层"))
}

fn failed() -> PluginError {
    // 异常对象、堆栈和模块名都可能携带请求正文，不格式化客体提供的错误。
    PluginError::Runtime("JavaScript 执行失败，请检查返回值、异步步骤和资源用量".into())
}

/// 只有编译静态依赖时可以访问包内的模块表。运行后连动态 import 也不再解析。
struct LocalOnly<F>(F);

impl<F: FnMut(&str, &str) -> Option<String>> Resolver for LocalOnly<F> {
    fn resolve<'js>(
        &mut self,
        _: &Ctx<'js>,
        base: &str,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        if attributes.is_none() {
            if let Some(path) = (self.0)(base, name) {
                // BuiltinLoader 只做精确键匹配，不清理路径、不查文件或联网。
                return Ok(path);
            }
        }
        Err(rquickjs::Error::new_resolving("plugin", "module"))
    }
}

type Interrupt = Arc<dyn Fn() -> bool + Send + Sync>;

/// QuickJS 的中断回调不会在 Rust 编解码中间执行。原生兼容函数分批检查同一时限，
/// 只持有随调用切换的空槽，避免长期持有旧调用的取消票据。
#[derive(Clone, Default)]
pub(super) struct NativeBudget(Arc<Mutex<Option<Interrupt>>>);

impl NativeBudget {
    pub(super) fn interrupted(&self) -> bool {
        self.0.lock().as_ref().is_none_or(|check| check())
    }
}

enum Mode<'a> {
    Preview,
    Offline,
    Run(&'a [String]),
}

pub(super) struct Engine {
    context: Context,
    runtime: Runtime,
    capacity: usize,
    services: bool,
    native: NativeBudget,
}

pub(super) fn validate(
    bytes: &[u8],
    manifest: &Manifest,
    cancel: impl Fn() -> bool + Send + Sync + 'static,
) -> Result<()> {
    Engine::build(bytes, manifest, Mode::Preview, cancel).map(drop)
}

impl Engine {
    pub(super) fn load(
        bytes: &[u8],
        manifest: &Manifest,
        grants: &[String],
        cancel: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::build(bytes, manifest, Mode::Run(grants), cancel)
    }

    pub(super) fn offline(
        bytes: &[u8],
        manifest: &Manifest,
        cancel: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::build(bytes, manifest, Mode::Offline, cancel)
    }

    fn build(
        bytes: &[u8],
        manifest: &Manifest,
        mode: Mode<'_>,
        cancel: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        let deadline = Instant::now() + INIT_TIME;
        let cancel = Arc::new(cancel);
        checkpoint(&*cancel, deadline)?;
        let preview = matches!(mode, Mode::Preview);
        let compat = manifest.js_compat();
        let sources = js_sources(bytes, compat)?;
        let runtime = Runtime::new().map_err(|_| failed())?;
        runtime.set_memory_limit(JS_MAX_HEAP_BYTES);
        runtime.set_max_stack_size(JS_MAX_STACK_BYTES);
        let open = Arc::new(AtomicBool::new(true));
        let mut loader = BuiltinLoader::default();
        let mut imports = Imports::default();
        imports.register(ROOT);
        if compat {
            for &(name, source) in COMPAT_MODULES.iter().chain(super::storage_compat::MODULES) {
                imports.register(name);
                loader.add_module(name, source.as_bytes());
            }
        }
        let mut root = String::new();
        for (name, source) in sources {
            checkpoint(&*cancel, deadline)?;
            imports.register(name);
            if preview || name == JS_MAIN {
                // js_sources 已逐段核对路径，只允许安全 ASCII 字符和 '/'。
                root.push_str(&format!("import './{name}';\n"));
            }
            loader.add_module(name, source);
        }
        root.push_str(&format!("export {{ run }} from './{JS_MAIN}';"));
        let parsing = open.clone();
        let probe = cancel.clone();
        // 只记录错误类别，不回显可能含路径、请求参数或用户输入的模块名。
        let import_error = Arc::new(Mutex::new(None));
        let report = import_error.clone();
        runtime.set_loader(
            LocalOnly(move |base: &str, name: &str| {
                if !parsing.load(Ordering::Relaxed) || Instant::now() >= deadline || probe() {
                    return None;
                }
                match imports.resolve(base, name, compat) {
                    Ok(path) => Some(path),
                    Err(error) => {
                        *report.lock() = Some(error);
                        None
                    }
                }
            }),
            loader,
        );
        let context = Context::full(&runtime).map_err(|_| failed())?;
        let engine = Self {
            context,
            runtime,
            capacity: manifest.buffer_bytes as usize,
            services: matches!(mode, Mode::Run(_)) && manifest.services.is_some(),
            native: NativeBudget::default(),
        };
        engine.budget(deadline, cancel, |ctx| {
            let module = Module::declare(ctx.clone(), ROOT, root)
                .map_err(|_| import_error.lock().take().unwrap_or_else(invalid))?;
            open.store(false, Ordering::Relaxed);
            let grants = match mode {
                // 预览到此为止，入口和依赖模块的顶层代码均不能执行。
                Mode::Preview => return Ok(()),
                Mode::Offline => &[][..],
                Mode::Run(grants) => grants,
            };
            let prepare: Function = ctx.eval(include_str!("driver.js")).map_err(|_| failed())?;
            let (bind_web, bind_storage) = if compat {
                super::binary_compat::install(&ctx, engine.native.clone()).map_err(|_| failed())?;
                let routes = serde_json::to_string(&manifest.services.as_ref().map(|s| &s.routes))
                    .map_err(|_| failed())?;
                let web: Function = ctx.eval(include_str!("web_compat.js"))
                    .and_then(|factory: Function| factory.call((routes,)))
                    .map_err(|_| failed())?;
                let storage = super::storage_compat::install(&ctx, grants, engine.native.clone())
                    .map_err(|_| failed())?;
                (Some(web), Some(storage))
            } else {
                (None, None)
            };
            // QuickJS 的静态解析检查模块路径，具名导出匹配直到链接阶段才检查。
            let (module, ready) = module.eval().map_err(|_| {
                if compat {
                    PluginError::Incompatible(
                        "JavaScript 模块链接或初始化失败，请核对导入和导出的名称。兼容模块仅提供部分接口".into()
                    )
                } else {
                    failed()
                }
            })?;
            ctx.drain_jobs().map_err(|_| failed())?;
            ready
                .result::<()>()
                .ok_or_else(failed)?
                .map_err(|_| failed())?;
            let run: Function = module
                .get("run")
                .map_err(|_| PluginError::Incompatible("请在 plugin.js 中导出 run 函数".into()))?;
            let driver: Function = prepare
                .call((run, granted_info(grants), bind_web, bind_storage))
                .map_err(|_| failed())?;
            // 保存到本运行时私有的数据表，不向 globalThis 挂可重入的执行入口。
            ctx.store_userdata(driver).map_err(|_| failed())?;
            Ok(())
        })?;
        // 去掉未被静态引用的源码和加载票据，空闲手动实例也不会留着整包副本。
        engine
            .runtime
            .set_loader(LocalOnly(|_: &str, _: &str| None), BuiltinLoader::default());
        Ok(engine)
    }

    fn budget<T>(
        &self,
        deadline: Instant,
        cancel: Interrupt,
        f: impl for<'js> FnOnce(Ctx<'js>) -> Result<T>,
    ) -> Result<T> {
        checkpoint(&*cancel, deadline)?;
        let probe = cancel.clone();
        let interrupt = Arc::new(move || Instant::now() >= deadline || probe());
        *self.native.0.lock() = Some(interrupt.clone());
        self.runtime
            .set_interrupt_handler(Some(Box::new(move || interrupt())));
        let result = self.context.with(f);
        // 手动操作可复用实例，不让上一次的取消票据留在解释器中。
        self.runtime.set_interrupt_handler(None);
        *self.native.0.lock() = None;
        checkpoint(&*cancel, deadline)?;
        result
    }

    pub(super) fn call(
        &mut self,
        op: u32,
        input: &str,
        workflow: bool,
        cancel: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<String> {
        if input.len() > self.capacity {
            return Err(PluginError::Limit("输入超过插件声明的缓冲区容量".into()));
        }
        self.budget(Instant::now() + CALL_TIME, Arc::new(cancel), |ctx| {
            let driver = ctx.userdata::<Function>().ok_or_else(failed)?;
            driver
                .call::<_, ()>((op, input, workflow && self.services))
                .map_err(|_| failed())?;
            ctx.drain_jobs().map_err(|_| failed())?;
            let value: rquickjs::String = driver.call(()).map_err(|_| failed())?;
            let text = value
                .to_cstring()
                .and_then(|s| s.validate())
                .map_err(|_| failed())?;
            if text.as_str().len() > self.capacity {
                return Err(PluginError::Limit("插件返回的数据超过缓冲区容量".into()));
            }
            Ok(text.as_str().to_owned())
        })
    }

    pub(super) fn memory_bytes(&self) -> usize {
        usize::try_from(self.runtime.memory_usage().memory_used_size).unwrap_or_default()
    }
}

#[test]
fn deadline_interrupts_uncooperative_script_without_a_cancel_request() {
    let engine = Engine::build(
        b"export function run(){}",
        &super::tests::manifest(),
        Mode::Preview,
        || false,
    )
    .unwrap();
    let stop = Instant::now() + std::time::Duration::from_millis(15);
    let result = engine.budget(stop, Arc::new(|| false), |ctx| {
        ctx.eval::<(), _>("for (;;) {}").map_err(|_| failed())
    });
    assert!(matches!(result, Err(PluginError::Limit(_))));
}
