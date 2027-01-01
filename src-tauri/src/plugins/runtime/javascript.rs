//! 每个实例独占一个 QuickJS 堆和微任务队列。只有带授权的宿主信息和输入文本进入 JS。
//! step 只交回原多步协议的 JSON，实际调用、复核授权和取消始终在 Workflow 内。

use super::{
    checkpoint, imports::granted_info, Manifest, PluginError, Result, CALL_TIME, INIT_TIME,
};
use crate::plugins::package::{js_sources, JS_MAIN};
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

impl<F: FnMut(&str, &str) -> bool> Resolver for LocalOnly<F> {
    fn resolve<'js>(
        &mut self,
        _: &Ctx<'js>,
        base: &str,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        if attributes.is_none() {
            if let Some(path) = name.strip_prefix("./").filter(|path| (self.0)(base, path)) {
                // BuiltinLoader 只做精确键匹配，不清理路径、不查文件或联网。
                return Ok(path.to_owned());
            }
        }
        Err(rquickjs::Error::new_resolving("plugin", "module"))
    }
}

pub(super) struct Engine {
    context: Context,
    runtime: Runtime,
    capacity: usize,
    services: bool,
}

pub(super) fn validate(
    bytes: &[u8],
    cancel: impl Fn() -> bool + Send + Sync + 'static,
) -> Result<()> {
    Engine::build(bytes, None, &[], cancel).map(drop)
}

impl Engine {
    pub(super) fn load(
        bytes: &[u8],
        manifest: &Manifest,
        grants: &[String],
        cancel: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::build(bytes, Some(manifest), grants, cancel)
    }

    fn build(
        bytes: &[u8],
        manifest: Option<&Manifest>,
        grants: &[String],
        cancel: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        let deadline = Instant::now() + INIT_TIME;
        let cancel = Arc::new(cancel);
        checkpoint(&*cancel, deadline)?;
        let sources = js_sources(bytes)?;
        let runtime = Runtime::new().map_err(|_| failed())?;
        runtime.set_memory_limit(JS_MAX_HEAP_BYTES);
        runtime.set_max_stack_size(JS_MAX_STACK_BYTES);
        let open = Arc::new(AtomicBool::new(true));
        let mut loader = BuiltinLoader::default();
        let mut imports = Imports::default();
        imports.register(ROOT);
        let mut root = String::new();
        for (name, source) in sources {
            checkpoint(&*cancel, deadline)?;
            imports.register(name);
            if manifest.is_none() || name == JS_MAIN {
                // 包解析只允许 ASCII 文件名，不含引号或路径分隔符。
                root.push_str(&format!("import './{name}';\n"));
            }
            loader.add_module(name, source);
        }
        root.push_str(&format!("export {{ run }} from './{JS_MAIN}';"));
        let parsing = open.clone();
        let probe = cancel.clone();
        runtime.set_loader(
            LocalOnly(move |base: &str, name: &str| {
                parsing.load(Ordering::Relaxed)
                    && Instant::now() < deadline
                    && !probe()
                    && imports.link(base, name)
            }),
            loader,
        );
        let context = Context::full(&runtime).map_err(|_| failed())?;
        let engine = Self {
            context,
            runtime,
            capacity: manifest.map_or(0, |m| m.buffer_bytes as usize),
            services: manifest.is_some_and(|m| m.services.is_some()),
        };
        engine.budget(deadline, cancel, |ctx| {
            let module = Module::declare(ctx.clone(), ROOT, root).map_err(|_| invalid())?;
            open.store(false, Ordering::Relaxed);
            if manifest.is_none() {
                // 预览到此为止，入口和依赖模块的顶层代码均不能执行。
                return Ok(());
            }
            let prepare: Function = ctx.eval(include_str!("driver.js")).map_err(|_| failed())?;
            let (module, ready) = module.eval().map_err(|_| failed())?;
            ctx.drain_jobs().map_err(|_| failed())?;
            ready
                .result::<()>()
                .ok_or_else(failed)?
                .map_err(|_| failed())?;
            let run: Function = module
                .get("run")
                .map_err(|_| PluginError::Incompatible("请在 plugin.js 中导出 run 函数".into()))?;
            let driver: Function = prepare
                .call((run, granted_info(grants)))
                .map_err(|_| failed())?;
            // 保存到本运行时私有的数据表，不向 globalThis 挂可重入的执行入口。
            ctx.store_userdata(driver).map_err(|_| failed())?;
            Ok(())
        })?;
        // 去掉未被静态引用的源码和加载票据，空闲手动实例也不会留着整包副本。
        engine.runtime.set_loader(
            LocalOnly(|_: &str, _: &str| false),
            BuiltinLoader::default(),
        );
        Ok(engine)
    }

    fn budget<T>(
        &self,
        deadline: Instant,
        cancel: Arc<dyn Fn() -> bool + Send + Sync>,
        f: impl for<'js> FnOnce(Ctx<'js>) -> Result<T>,
    ) -> Result<T> {
        checkpoint(&*cancel, deadline)?;
        let interrupt = cancel.clone();
        self.runtime.set_interrupt_handler(Some(Box::new(move || {
            Instant::now() >= deadline || interrupt()
        })));
        let result = self.context.with(f);
        // 手动操作可复用实例，不让上一次的取消票据留在解释器中。
        self.runtime.set_interrupt_handler(None);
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
    let engine = Engine::build(b"export function run(){}", None, &[], || false).unwrap();
    let stop = Instant::now() + std::time::Duration::from_millis(15);
    let result = engine.budget(stop, Arc::new(|| false), |ctx| {
        ctx.eval::<(), _>("for (;;) {}").map_err(|_| failed())
    });
    assert!(matches!(result, Err(PluginError::Limit(_))));
}
