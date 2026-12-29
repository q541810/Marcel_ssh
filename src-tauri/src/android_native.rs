//! Shared Rust worker → MainActivity bridge. All calls use the String ABI
//! retained by app/proguard-rules.pro, including minified builds.
use jni::objects::{GlobalRef, JObject, JString, JValue};
use jni::JNIEnv;
use std::{sync::mpsc, time::Duration};

/// ndk-context 持有的是 Application。每次经 Wry 取当前 Activity，避免界面
/// 重建后继续使用旧实例。主线程只创建跨线程引用，不能在这里执行方法：
/// Linux 绑定服务、文件选择等操作需要等主线程回调。
fn current_activity() -> Result<GlobalRef, String> {
    let (tx, rx) = mpsc::channel();
    tauri::wry::prelude::dispatch(move |env, activity, _| {
        let result = if activity.is_null() {
            Err("主界面尚未就绪，请返回 Marcel SSH 后重试".to_owned())
        } else {
            env.new_global_ref(activity).map_err(|e| {
                let _ = env.exception_clear();
                format!("获取主界面引用失败: {e}")
            })
        };
        let _ = tx.send(result);
    });
    rx.recv_timeout(Duration::from_secs(10))
        .map_err(|_| "主界面未响应，请稍后重试".to_owned())?
}

/// 调用 MainActivity 上的原生方法（见 `gen/android/.../MainActivity.kt`）。
///
/// 与 `util.rs` 的 content URI 查询同一套惯用法：JNI 失败一律返回 Err，
/// 不 panic、不留 pending exception（留着会让后续 JNI 调用处于非法状态）。
/// 入参/返回都用字符串，避免每个方法各写一套签名。
pub(crate) fn call_activity(method: &str, arg: Option<&str>) -> Result<String, String> {
    let ctx = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }
        .map_err(|e| format!("获取 JavaVM 失败: {}", e))?;
    let mut guard = vm
        .attach_current_thread()
        .map_err(|e| format!("attach JVM 线程失败: {}", e))?;
    let env: &mut JNIEnv = &mut guard;
    let activity = current_activity()?;

    // 闭包内完成「调用 + 取出字符串」，避免把 JNI 局部引用（JString）带出
    // 闭包 —— 它的生命周期绑定在本次 JNI 调用上。
    let call = |env: &mut JNIEnv| -> jni::errors::Result<String> {
        let returned: JObject = match arg {
            Some(value) => {
                let jarg: JObject = env.new_string(value)?.into();
                env.call_method(
                    activity.as_obj(),
                    method,
                    "(Ljava/lang/String;)Ljava/lang/String;",
                    &[JValue::Object(&jarg)],
                )?
                .l()?
            }
            None => env
                .call_method(activity.as_obj(), method, "()Ljava/lang/String;", &[])?
                .l()?,
        };
        let jstr = JString::from(returned);
        env.get_string(&jstr)
            .map(|s| s.to_string_lossy().into_owned())
    };

    match env.with_local_frame(8, call) {
        Ok(value) => Ok(value),
        Err(e) => {
            // 先取异常详情再清除：异常内容（类名 + message）是定位「方法不
            // 存在」这类问题的唯一线索，直接丢掉就只剩 jni crate 那句笼统的
            // "Java exception was thrown"（v1.4.1 的 release 包「立即安装」
            // 失败就是这么被挡住的 —— 真因是 R8 把方法整个裁掉了）。
            let detail = take_pending_exception(env);
            // 兜底：上面提前返回（拿不到 throwable）时异常可能还挂着，
            // pending exception 必须清掉，否则后续 JNI 调用处于非法状态。
            let _ = env.exception_clear();
            Err(match detail {
                Some(text) => format!("调用原生方法 {} 失败: {}（{}）", method, text, e),
                None => format!("调用原生方法 {} 失败: {}", method, e),
            })
        }
    }
}

/// 读取 pending exception 的 `toString()`，形如
/// `java.lang.NoSuchMethodError: no non-static method
/// "Lcom/marcel/ssh/MainActivity;.installUpdateApk(Ljava/lang/String;)Ljava/lang/String;"`。
///
/// 顺序不能颠倒：存在 pending exception 时 JNI 只允许调用极少数函数（取异常、
/// 清异常等），所以必须先用 `exception_occurred()` 拿到 throwable 引用、再
/// `exception_clear()` 清掉异常，之后才能安全地对它调 `toString()`。
/// 取不到（本来就没有异常 / 中途失败）时返回 None，由调用方回落到原错误文本。
fn take_pending_exception(env: &mut JNIEnv) -> Option<String> {
    let throwable = env.exception_occurred().ok()?;
    if throwable.is_null() {
        return None;
    }
    env.exception_clear().ok()?;
    let text = env
        .call_method(&throwable, "toString", "()Ljava/lang/String;", &[])
        .ok()?
        .l()
        .ok()?;
    let text = JString::from(text);
    env.get_string(&text)
        .ok()
        .map(|s| s.to_string_lossy().into_owned())
}

pub(crate) fn content_uri<'a>(
    env: &mut JNIEnv<'a>,
    uri: &str,
) -> jni::errors::Result<(JObject<'a>, JObject<'a>)> {
    let ctx = ndk_context::android_context();
    let context = unsafe { JObject::from_raw(ctx.context() as jni::sys::jobject) };
    let resolver = env
        .call_method(
            &context,
            "getContentResolver",
            "()Landroid/content/ContentResolver;",
            &[],
        )?
        .l()?;
    let text: JObject = env.new_string(uri)?.into();
    let parsed = env
        .call_static_method(
            "android/net/Uri",
            "parse",
            "(Ljava/lang/String;)Landroid/net/Uri;",
            &[JValue::Object(&text)],
        )?
        .l()?;
    Ok((resolver, parsed))
}

// Android's Downloads provider publishes length and mtime when the original
// ParcelFileDescriptor closes. Detaching it at open time advertises an empty
// file before SFTP has written anything. Keep it through the final flush.
pub(crate) struct DocumentClose(jni::objects::GlobalRef);

impl Drop for DocumentClose {
    fn drop(&mut self) {
        let ctx = ndk_context::android_context();
        if let Ok(vm) = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) } {
            if let Ok(mut env) = vm.attach_current_thread() {
                if env
                    .call_method(self.0.as_obj(), "close", "()V", &[])
                    .is_err()
                {
                    let _ = env.exception_clear();
                }
            }
        }
    }
}

pub(crate) fn document_output(uri: &str) -> Option<(std::fs::File, DocumentClose)> {
    use std::os::fd::BorrowedFd;
    if !crate::util::is_content_uri(uri) {
        return None;
    }
    let ctx = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }.ok()?;
    let mut guard = vm.attach_current_thread().ok()?;
    let result = guard.with_local_frame(12, |env| -> jni::errors::Result<_> {
        let (resolver, parsed) = content_uri(env, uri)?;
        let mode: JObject = env.new_string("wt")?.into();
        let pfd = env
            .call_method(
                &resolver,
                "openFileDescriptor",
                "(Landroid/net/Uri;Ljava/lang/String;)Landroid/os/ParcelFileDescriptor;",
                &[JValue::Object(&parsed), JValue::Object(&mode)],
            )?
            .l()?;
        if pfd.is_null() {
            return Ok(None);
        }
        let owner = DocumentClose(env.new_global_ref(&pfd)?);
        let fd = env.call_method(&pfd, "getFd", "()I", &[])?.i()?;
        if fd < 0 {
            return Ok(None);
        }
        // The global reference owns this fd until the guard is dropped. Rust
        // gets its own CLOEXEC duplicate and never closes the Java-owned fd.
        let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
        Ok(borrowed
            .try_clone_to_owned()
            .ok()
            .map(|owned| (std::fs::File::from(owned), owner)))
    });
    if result.is_err() {
        let _ = guard.exception_clear();
    }
    result.ok().flatten()
}

/// 只向系统分享面板交付当前附件的缓存副本，不对 WebView 增加原生桥接入口。
pub(crate) fn share_plugin_artifact(path: &std::path::Path, media_type: &str) -> bool {
    let Some(path) = path.to_str() else {
        return false;
    };
    let request = serde_json::json!({"path": path, "mediaType": media_type}).to_string();
    call_activity("sharePluginArtifact", Some(&request)).is_ok_and(|result| result == "started")
}
