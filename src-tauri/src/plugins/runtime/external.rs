//! 外部模块与插件之间只复制有界文本。QuickJS 对同一 Runtime 的所有上下文共用锁、
//! 微任务队列、堆和中断器；先排空当前一侧，再交回 Rust 切换上下文，不在 JS 栈上重入。

use super::{javascript::failed, PluginError, Result};
use rquickjs::{Array, Ctx, Function, Module, String as JsString, Value};

pub(super) enum Message {
    Host(String),
    Start {
        source: String,
        context: String,
        names: String,
    },
    Answer(Option<String>),
}

pub(super) struct Response {
    // 没有索引时是最终返回。没有 JSON 文本代表失败，普通 JSON null 仍是字符串 "null"。
    pub index: Option<u32>,
    json: Option<String>,
}

fn bounded(value: &JsString<'_>, capacity: usize) -> Result<String> {
    let text = value
        .clone()
        .to_cstring()
        .and_then(|s| s.validate())
        .map_err(|_| failed())?;
    if text.as_str().len() > capacity {
        return Err(PluginError::Limit("插件返回的数据超过缓冲区容量".into()));
    }
    Ok(text.as_str().to_owned())
}

fn field(frame: &Array<'_>, index: usize, capacity: usize) -> Result<Option<String>> {
    let value: Option<JsString> = frame.get(index).map_err(|_| failed())?;
    value
        .as_ref()
        .map(|text| bounded(text, capacity))
        .transpose()
}

pub(super) fn parent(
    ctx: Ctx<'_>,
    op: u32,
    input: &str,
    workflow: bool,
    response: Option<Response>,
    capacity: usize,
) -> Result<Message> {
    let driver = ctx.userdata::<Function>().ok_or_else(failed)?;
    match response {
        // rquickjs 直接传 u32 会把高位为 1 的操作编号转为负数。JS Number 能精确表示整个 u32。
        None => driver.call::<_, ()>((f64::from(op), input, workflow)),
        Some(reply) => driver.call::<_, ()>((reply.index, reply.json)),
    }
    .map_err(|_| failed())?;
    ctx.drain_jobs().map_err(|_| failed())?;
    let value: Value = driver.call(()).map_err(|_| failed())?;
    if let Some(text) = value.as_string() {
        return bounded(text, capacity).map(Message::Host);
    }
    let frame = value.as_array().ok_or_else(failed)?;
    match frame.len() {
        3 => Ok(Message::Start {
            source: field(frame, 0, capacity)?.ok_or_else(failed)?,
            context: field(frame, 1, capacity)?.ok_or_else(failed)?,
            names: field(frame, 2, capacity)?.ok_or_else(failed)?,
        }),
        1 => Ok(Message::Answer(field(frame, 0, capacity)?)),
        _ => Err(failed()),
    }
}

fn start<'js>(
    ctx: &Ctx<'js>,
    source: String,
    context: String,
    names: String,
) -> Result<Function<'js>> {
    let prepare: Function = ctx
        .eval(include_str!("external.js"))
        .map_err(|_| failed())?;
    let driver: Function = prepare.call((context, names)).map_err(|_| failed())?;
    // 此时包内加载器已关闭。只编译这一份 ESM，不拼接用户源码、路径或其他模块。
    let entry = match Module::declare(ctx.clone(), "external", source).and_then(|m| m.eval()) {
        Ok((module, ready)) => {
            ctx.drain_jobs().map_err(|_| failed())?;
            match ready.result::<()>() {
                Some(Ok(())) => module.get::<_, Function>("default").ok(),
                _ => None,
            }
        }
        Err(_) => None,
    };
    // 编译、链接和初始化错误只让当前模块失败。异常槽属于整个 Runtime，不能带回父侧。
    if ctx.has_exception() {
        drop(ctx.catch());
    }
    driver.call::<_, ()>((entry,)).map_err(|_| failed())?;
    Ok(driver)
}

pub(super) fn child(ctx: Ctx<'_>, message: Message, capacity: usize) -> Result<Response> {
    // userdata 按 Runtime 和类型查找，不能用父驱动的 Function 槽。驱动栈与上下文栈
    // 同步压入和移除，只有最顶层可以运行；等待 host.step 时保留整条调用链。
    let mut drivers = ctx
        .remove_userdata::<Vec<Function>>()
        .map_err(|_| failed())?
        .unwrap_or_default();
    match message {
        Message::Start {
            source,
            context,
            names,
        } => {
            drivers.push(start(&ctx, source, context, names)?);
        }
        Message::Answer(json) => drivers
            .last()
            .ok_or_else(failed)?
            .call::<_, ()>((json,))
            .map_err(|_| failed())?,
        Message::Host(_) => return Err(failed()),
    }
    ctx.drain_jobs().map_err(|_| failed())?;
    let frame: Array = drivers
        .last()
        .ok_or_else(failed)?
        .call(())
        .map_err(|_| failed())?;
    let index: Option<u32> = frame.get(0).map_err(|_| failed())?;
    let json = field(&frame, 1, capacity)?;
    if index.is_none() {
        drivers.pop();
    }
    if !drivers.is_empty() {
        ctx.store_userdata(*drivers).map_err(|_| failed())?;
    }
    Ok(Response { index, json })
}
