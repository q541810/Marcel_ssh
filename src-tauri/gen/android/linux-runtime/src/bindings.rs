//! Private Binder socket endpoint for the optional Linux package.

use crate::{image, process, server};

use jni::{
    objects::{JObject, JString},
    sys::{jint, jlong, jlongArray, jstring},
    JNIEnv,
};
use std::{
    collections::HashMap,
    fs::File,
    io,
    os::{fd::FromRawFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::{runtime::Runtime, sync::watch};

struct Sessions {
    runtime: Runtime,
    guests: HashMap<PathBuf, watch::Sender<bool>>,
}

static SESSIONS: Mutex<Option<Sessions>> = Mutex::new(None);

fn input(env: &mut JNIEnv, value: &JString) -> io::Result<String> {
    env.get_string(value)
        .map(|s| s.into())
        .map_err(io::Error::other)
}

fn result(env: &mut JNIEnv, status: io::Result<()>) -> jstring {
    let msg = status.err().map(|e| e.to_string()).unwrap_or_default();
    env.new_string(msg)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

/// Both names are relative to pinned parents. Do not emulate NOREPLACE with
/// a check followed by rename(2) if this kernel lacks renameat2.
#[no_mangle]
pub extern "system" fn Java_com_marcel_ssh_linux_SharedFiles_renameExclusive(
    mut env: JNIEnv,
    _: JObject,
    source_dir: jint,
    old: JString,
    target_dir: jint,
    new: JString,
) -> jint {
    let mut leaf = |value: &JString| {
        let name = input(&mut env, value).ok()?;
        if name.is_empty() || matches!(name.as_str(), "." | "..") || name.contains('/') {
            return None;
        }
        std::ffi::CString::new(name).ok()
    };
    let (Some(old), Some(new)) = (leaf(&old), leaf(&new)) else {
        return libc::EINVAL;
    };
    // SAFETY: both NUL-terminated names and the borrowed directory descriptors
    // are retained until this synchronous call has completed.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            source_dir,
            old.as_ptr(),
            target_dir,
            new.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        0
    } else {
        io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO)
    }
}

// The FD is detached from a ParcelFileDescriptor exactly once. No listening
// socket, SSH credential, app directory mount or user-supplied executable.
#[no_mangle]
pub extern "system" fn Java_com_marcel_ssh_linux_LinuxService_nativeOpen(
    mut env: JNIEnv,
    _: JObject,
    root: JString,
    tmp: JString,
    lib: JString,
    timezone: JString,
    phone: JString,
    fd: jint,
) -> jstring {
    let socket = unsafe { UnixStream::from_raw_fd(fd) };
    let status = (|| {
        socket.set_nonblocking(true)?;
        let phone = input(&mut env, &phone)?;
        let guest = Arc::new(process::Guest {
            root: PathBuf::from(input(&mut env, &root)?),
            tmp: input(&mut env, &tmp)?.into(),
            libs: input(&mut env, &lib)?.into(),
            timezone: input(&mut env, &timezone)?,
            phone: (!phone.is_empty()).then_some(phone),
        });
        let mut registry = SESSIONS
            .lock()
            .map_err(|_| io::Error::other("进程服务不可用"))?;
        let sessions = registry.get_or_insert_with(|| Sessions {
            runtime: tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("runtime"),
            guests: HashMap::new(),
        });
        let signal = sessions
            .guests
            .entry(guest.root.clone())
            .or_insert_with(|| watch::channel(false).0);
        if *signal.borrow() {
            if signal.receiver_count() != 0 {
                return Err(io::Error::other("环境正在停止，请稍后重试"));
            }
            *signal = watch::channel(false).0;
        }
        sessions
            .runtime
            .spawn(server::serve(guest, socket, signal.subscribe()));
        Ok(())
    })();
    result(&mut env, status)
}

#[no_mangle]
pub extern "system" fn Java_com_marcel_ssh_linux_LinuxService_nativeStop(
    mut env: JNIEnv,
    _: JObject,
    root: JString,
) -> jstring {
    let status = (|| {
        let root = PathBuf::from(input(&mut env, &root)?);
        let mut registry = SESSIONS
            .lock()
            .map_err(|_| io::Error::other("进程服务不可用"))?;
        let Some(sessions) = registry.as_mut() else {
            return Ok(());
        };
        if let Some(signal) = sessions.guests.get(&root) {
            // A timeout leaves the drain in the registry for a subsequent stop.
            signal.send_replace(true);
            sessions.runtime.block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(5), signal.closed())
                    .await
                    .map_err(|_| io::Error::other("仍有任务正在结束，请稍后再试"))
            })?;
            sessions.guests.remove(&root);
        }
        Ok(())
    })();
    result(&mut env, status)
}

#[no_mangle]
pub extern "system" fn Java_com_marcel_ssh_linux_LinuxService_nativeClose(_: JNIEnv, _: JObject) {
    // Android may keep the package cached for its DocumentsProvider after the
    // service ends. Release the guest workers without killing the provider.
    if let Some(sessions) = SESSIONS
        .lock()
        .ok()
        .and_then(|mut registry| registry.take())
    {
        sessions.runtime.shutdown_background();
    }
}

#[no_mangle]
pub extern "system" fn Java_com_marcel_ssh_linux_LinuxService_nativeImage(
    mut env: JNIEnv,
    _: JObject,
    action: JString,
    root: JString,
    fd: jint,
    offset: jlong,
    length: jlong,
) -> jstring {
    let file = (fd >= 0).then(|| unsafe { File::from_raw_fd(fd) });
    let status = (|| {
        let root = PathBuf::from(input(&mut env, &root)?);
        let action = input(&mut env, &action)?;
        if action == "delete" {
            if root.try_exists()? {
                std::fs::remove_dir_all(&root)?;
            }
            return Ok(());
        }
        let mut file = file.ok_or_else(|| io::Error::other("未选择文件"))?;
        match action.as_str() {
            "create" => image::install(&root, &mut file, offset, length),
            "restore" => image::restore(&root, &mut file),
            "backup" => image::backup(&root, &mut file),
            _ => Err(io::Error::other("未知的环境操作")),
        }
    })();
    result(&mut env, status)
}

#[no_mangle]
pub extern "system" fn Java_com_marcel_ssh_linux_LinuxService_nativeSize(
    mut env: JNIEnv,
    _: JObject,
    root: JString,
) -> jlong {
    input(&mut env, &root)
        .map(|p| image::size(Path::new(&p)) as jlong)
        .unwrap_or(-1)
}

#[no_mangle]
pub extern "system" fn Java_com_marcel_ssh_linux_LinuxService_nativeStorageUsage(
    mut env: JNIEnv,
    _: JObject,
    guests: JString,
    temp: JString,
) -> jlongArray {
    let result = (|| {
        let guests: String = env.get_string(&guests)?.into();
        let temp: String = env.get_string(&temp)?.into();
        let (guest_bytes, guest_partial) = image::measure(Path::new(&guests));
        let (temp_bytes, temp_partial) = image::measure(Path::new(&temp));
        let bytes = guest_bytes
            .saturating_add(temp_bytes)
            .min(jlong::MAX as u64);
        let result = env.new_long_array(2)?;
        env.set_long_array_region(
            &result,
            0,
            &[bytes as jlong, jlong::from(guest_partial || temp_partial)],
        )?;
        Ok::<_, jni::errors::Error>(result.into_raw())
    })();
    result.unwrap_or(std::ptr::null_mut())
}
