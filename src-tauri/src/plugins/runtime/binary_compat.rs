//! 兼容层只在客体自己的内存中转换字节和网址。下列函数既不解析 DNS，
//! 也不持有宿主服务、文件或任何授权。按次核对执行预算，包括重复原生调用。

use super::javascript::NativeBudget;
use crate::{plugins::package::MAX_BUFFER_BYTES, utf8_carry::Utf8Carry};
use rquickjs::{
    function::MutFn, Ctx, Exception, Function, Object, Result, String as JsString, TypedArray,
};
use url::{quirks, Url};

fn check(ctx: &Ctx<'_>, budget: &NativeBudget) -> Result<()> {
    if budget.interrupted() {
        return Err(Exception::throw_internal(ctx, "Interrupted"));
    }
    Ok(())
}

/// fatal 模式需区分原文的 U+FFFD 和遇到错误后补上的 U+FFFD。
/// 只保留尚未交付的至多 3 个字节，以便核对解码后的原文与输入逐字节相等。
#[derive(Default)]
struct Decoder {
    carry: Utf8Carry,
    pending: Vec<u8>,
}

impl Decoder {
    fn decode(&mut self, bytes: &[u8], stream: bool, fatal: bool) -> Option<String> {
        let mut text = self.carry.decode(bytes).into_owned();
        if !stream {
            text.push_str(&self.carry.flush());
        }
        if fatal {
            if text.is_empty() {
                self.pending.extend_from_slice(bytes);
            } else {
                let current = text.as_bytes().strip_prefix(self.pending.as_slice())?;
                let tail = bytes.strip_prefix(current)?;
                self.pending.clear();
                self.pending.extend_from_slice(tail);
            }
        }
        Some(text)
    }
}

fn decoder<'js>(ctx: Ctx<'js>, budget: NativeBudget, fatal: bool) -> Result<Function<'js>> {
    let mut state = Decoder::default();
    Function::new(
        ctx,
        MutFn::new(
            move |ctx: Ctx<'js>, input: TypedArray<'js, u8>, stream: bool| {
                check(&ctx, &budget)?;
                // SAFETY: 当前 QuickJS 实例由此线程独占。切片只借给纯 Rust 解码器，
                // 在任何 JS 分配、抛错、回调或重新进入解释器前即结束借用。
                let decoded = unsafe { input.as_bytes() }
                    .filter(|bytes| bytes.len() <= MAX_BUFFER_BYTES)
                    .and_then(|bytes| state.decode(bytes, stream, fatal));
                decoded.ok_or_else(|| {
                    state = Decoder::default();
                    Exception::throw_type(&ctx, "Invalid UTF-8 input")
                })
            },
        ),
    )
}

// 仅对有效网络协议取元组来源。blob 只展开一层，不递归处理任意深度的嵌套网址。
fn origin(url: &Url) -> String {
    match url.scheme() {
        "http" | "https" | "ftp" | "ws" | "wss" => quirks::origin(url),
        "blob" => Url::parse(url.path())
            .ok()
            .filter(|inner| matches!(inner.scheme(), "http" | "https"))
            .map_or_else(|| "null".into(), |inner| quirks::origin(&inner)),
        _ => "null".into(),
    }
}

fn parse_url<'js>(
    ctx: &Ctx<'js>,
    input: &str,
    field: &str,
    value: Option<&str>,
) -> Result<Object<'js>> {
    let invalid = || Exception::throw_type(ctx, "Invalid URL");
    let size = || Exception::throw_range(ctx, "URL exceeds the plugin buffer limit");
    if input.len() > MAX_BUFFER_BYTES || value.is_some_and(|v| v.len() > MAX_BUFFER_BYTES) {
        return Err(size());
    }
    let mut url = if field.is_empty() {
        let base = value.map(Url::parse).transpose().map_err(|_| invalid())?;
        Url::options().base_url(base.as_ref()).parse(input)
    } else {
        Url::parse(input)
    }
    .map_err(|_| invalid())?;
    // 与浏览器一致，非法组件赋值保留原来的值。href 会重新走完整解析。
    let value = value.unwrap_or_default();
    match field {
        "" => (),
        "protocol" => {
            let _ = quirks::set_protocol(&mut url, value);
        }
        "username" => {
            let _ = quirks::set_username(&mut url, value);
        }
        "password" => {
            let _ = quirks::set_password(&mut url, value);
        }
        "host" => {
            let _ = quirks::set_host(&mut url, value);
        }
        "hostname" => {
            let _ = quirks::set_hostname(&mut url, value);
        }
        "port" => {
            let _ = quirks::set_port(&mut url, value);
        }
        "pathname" => quirks::set_pathname(&mut url, value),
        "search" => quirks::set_search(&mut url, value),
        "hash" => quirks::set_hash(&mut url, value),
        _ => return Err(invalid()),
    }
    if url.as_str().len() > MAX_BUFFER_BYTES {
        return Err(size());
    }
    let parts = Object::new(ctx.clone())?;
    parts.prop("href", quirks::href(&url))?;
    parts.prop("origin", origin(&url))?;
    parts.prop("protocol", quirks::protocol(&url))?;
    parts.prop("username", quirks::username(&url))?;
    parts.prop("password", quirks::password(&url))?;
    parts.prop("host", quirks::host(&url))?;
    parts.prop("hostname", quirks::hostname(&url))?;
    parts.prop("port", quirks::port(&url))?;
    parts.prop("pathname", quirks::pathname(&url))?;
    parts.prop("search", quirks::search(&url))?;
    parts.prop("hash", quirks::hash(&url))?;
    Ok(parts)
}

pub(super) fn install<'js>(ctx: &Ctx<'js>, budget: NativeBudget) -> Result<()> {
    let encoder_budget = budget.clone();
    let encode = Function::new(ctx.clone(), move |ctx: Ctx<'js>, input: JsString<'js>| {
        check(&ctx, &encoder_budget)?;
        let text = input.to_cstring()?.validate()?;
        // 用 QuickJS 自己分配的副本，计入实例的堆上限。
        TypedArray::<u8>::new_copy(ctx, text.as_bytes())
    })?;
    let decoder_budget = budget.clone();
    let new_decoder = Function::new(ctx.clone(), move |ctx: Ctx<'js>, fatal: bool| {
        check(&ctx, &decoder_budget)?;
        decoder(ctx, decoder_budget.clone(), fatal)
    })?;
    let url = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, input: JsString<'js>, name: String, value: Option<JsString<'js>>| {
            check(&ctx, &budget)?;
            // 只借用 QuickJS 的 UTF-8 视图。超长网址在复制到 Rust 堆之前就被拒绝。
            let input = input.to_cstring()?.validate()?;
            let value = value.map(|v| v.to_cstring()?.validate()).transpose()?;
            parse_url(
                &ctx,
                input.as_str(),
                &name,
                value.as_ref().map(|v| v.as_str()),
            )
        },
    )?;
    let setup: Function = ctx.eval(include_str!("binary_compat.js"))?;
    setup.call((encode, new_decoder, url, MAX_BUFFER_BYTES))
}
