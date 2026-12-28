//! SFTP 适配器的测试：纯函数（路径 / 错误映射）+ 对一个**内存 SFTP 服务器**的端到端。
//!
//! 内存服务器（`MemFs`）刻意学 OpenSSH 的几个脾气：`rename` 目标已存在就失败、`mkdir` 已存在就
//! 失败、`remove` 不删目录——这些正是适配器要兜住的地方。它跑在 `SshManager::
//! register_loopback_sftp_session` 登记的真实 russh 回环连接上，所以 `with_shared_sftp` /
//! `open_sftp` 走的是真实代码路径，不是 mock。

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};

use parking_lot::Mutex as PlMutex;
use russh_sftp::protocol::{
    Attrs, Data, ExtendedReply, File, FileAttributes, Handle, Name, OpenFlags, Packet, Status,
    Version,
};

use super::*;
use crate::error::KeyAuthCode;
use crate::sync::storage::contract_tests;

// ── 纯函数 ───────────────────────────────────────────────────────────────

#[test]
fn resolve_root_handles_relative_home_tilde_and_absolute_forms() {
    let home = "/home/alice";
    for (root, want) in [
        ("marcel-sync", "/home/alice/marcel-sync"),
        ("a/b/c", "/home/alice/a/b/c"),
        ("", "/home/alice"),
        ("~", "/home/alice"),
        ("~/sync", "/home/alice/sync"),
        ("/srv/sync", "/srv/sync"),
        ("/srv//sync/./x/..", "/srv/sync"),
        ("  marcel-sync  ", "/home/alice/marcel-sync"),
        ("../shared", "/home/shared"),
        ("/", "/"),
    ] {
        assert_eq!(resolve_root(home, root), want, "root={root:?}");
    }
    // 家目录自己带尾斜杠、或者就是 `/`（容器 / 某些 NAS）
    assert_eq!(resolve_root("/home/alice/", "x"), "/home/alice/x");
    assert_eq!(resolve_root("/", "x"), "/x");
}

#[test]
fn join_abs_never_doubles_or_drops_slashes() {
    assert_eq!(join_abs("/a/b", ""), "/a/b");
    assert_eq!(join_abs("/a/b", "c/d"), "/a/b/c/d");
    assert_eq!(join_abs("/", "c"), "/c");
    assert_eq!(join_abs("/", ""), "/");
}

#[test]
fn connect_errors_map_to_the_right_kind_and_never_carry_secrets() {
    let mismatch = map_connect_error(AppError::HostKeyMismatch {
        host: "nas.local".into(),
        port: 22,
        stored_algorithm: "ssh-ed25519".into(),
        stored_fingerprint: "SHA256:old".into(),
        presented_algorithm: "ssh-ed25519".into(),
        presented_fingerprint: "SHA256:new".into(),
    });
    match &mismatch {
        StorageError::HostKey(m) => {
            assert!(
                m.contains("nas.local:22") && m.contains("SHA256:old") && m.contains("SHA256:new"),
                "{m}"
            );
            assert!(m.contains("终端"), "要告诉用户去哪里确认：{m}");
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        map_connect_error(AppError::HostKeyVerification("x".into())),
        StorageError::HostKey(_)
    ));
    assert!(matches!(
        map_connect_error(AppError::KeyAuth {
            code: KeyAuthCode::Rejected,
            message: "认证失败：用户名或密码错误".into()
        }),
        StorageError::Auth(m) if m.contains("密码错误")
    ));
    assert!(matches!(
        map_connect_error(AppError::Config("未找到已保存的密码".into())),
        StorageError::Auth(_)
    ));
    assert!(matches!(
        map_connect_error(AppError::Config("同步用的服务器连接已经被删除了".into())),
        StorageError::Other(_)
    ));
    assert!(matches!(
        map_connect_error(AppError::Ssh("连接失败: 连接被拒绝".into())),
        StorageError::Network(m) if m.contains("连接被拒绝") && !m.contains("连接失败: ")
    ));
    assert!(matches!(
        map_connect_error(AppError::Ssh("密码认证错误: x".into())),
        StorageError::Auth(_)
    ));
}

#[test]
fn sftp_errors_are_classified_dead_vs_final() {
    use russh_sftp::protocol::StatusCode;
    let status = |code: StatusCode, msg: &str| {
        SftpError::Status(Status {
            id: 1,
            status_code: code,
            error_message: msg.into(),
            language_tag: "en".into(),
        })
    };
    assert!(matches!(
        sftp_fail(status(StatusCode::PermissionDenied, "x"), "写入文件"),
        Fail::Err(StorageError::Permission(_))
    ));
    assert!(matches!(
        sftp_fail(status(StatusCode::Failure, "Quota exceeded"), "写入文件"),
        Fail::Err(StorageError::Other(m)) if m.contains("空间")
    ));
    assert!(matches!(
        sftp_fail(status(StatusCode::OpUnsupported, "x"), "x"),
        Fail::Err(StorageError::Other(_))
    ));
    // 会话本身坏了的几种：值得重连
    assert!(matches!(sftp_fail(SftpError::Timeout, "x"), Fail::Dead(_)));
    assert!(matches!(
        sftp_fail(SftpError::UnexpectedBehavior("session closed".into()), "x"),
        Fail::Dead(_)
    ));
    assert!(matches!(
        sftp_fail(status(StatusCode::ConnectionLost, "x"), "x"),
        Fail::Dead(_)
    ));
    assert!(matches!(
        io_fail(
            io::Error::new(io::ErrorKind::BrokenPipe, "write channel closed"),
            "x"
        ),
        Fail::Dead(_)
    ));
    assert!(matches!(
        io_fail(io::Error::other("Permission denied"), "写入文件"),
        Fail::Err(StorageError::Permission(_))
    ));
}

// ── 内存 SFTP 服务器 ─────────────────────────────────────────────────────

const HOME: &str = "/home/tester";

#[derive(Clone)]
enum Node {
    Dir,
    File(Vec<u8>),
}

struct FsState {
    nodes: BTreeMap<String, Node>,
    /// 这个目录（含其下）禁止一切写操作 → PermissionDenied。
    deny_writes_under: Option<String>,
    /// 第 N 次 `rename`（从 `rename_calls` 清零后数起，1 起）强制失败，用来测覆盖写的回滚。
    rename_calls: usize,
    fail_rename_number: Option<usize>,
    /// 打开 / 列出不存在的路径时回笼统的 `Failure` 而不是 `NoSuchFile`（个别服务器的做法）。
    missing_as_failure: bool,
    /// 一共收到过几次读请求（含「读到末尾」那次）。测试清零后数。
    read_calls: usize,
    short_read_once: Option<usize>,
    /// 模拟服务器在握手时声明的并发句柄上限。默认不声明。
    handle_limit: Option<u64>,
    peak_handles: usize,
    closed_handles: usize,
    fail_read_once: bool,
    pause_read_once: Option<Arc<tokio::sync::Notify>>,
    pause_write_once: Option<Arc<tokio::sync::Notify>>,
    pause_home_once: Option<Arc<tokio::sync::Notify>>,
    disconnect_in_peer_dirs: bool,
}

type SharedFs = Arc<PlMutex<FsState>>;

fn new_fs() -> SharedFs {
    let mut nodes = BTreeMap::new();
    for d in ["/", "/home", HOME, "/srv"] {
        nodes.insert(d.to_string(), Node::Dir);
    }
    Arc::new(PlMutex::new(FsState {
        nodes,
        deny_writes_under: None,
        rename_calls: 0,
        fail_rename_number: None,
        missing_as_failure: false,
        read_calls: 0,
        short_read_once: None,
        handle_limit: None,
        peak_handles: 0,
        closed_handles: 0,
        fail_read_once: false,
        pause_read_once: None,
        pause_write_once: None,
        pause_home_once: None,
        disconnect_in_peer_dirs: false,
    }))
}

enum OpenHandle {
    File { path: String },
    Dir { path: String, drained: bool },
}

struct MemFs {
    fs: SharedFs,
    handles: HashMap<String, OpenHandle>,
    next: u32,
}

impl MemFs {
    fn new(fs: SharedFs) -> Self {
        Self {
            fs,
            handles: HashMap::new(),
            next: 0,
        }
    }

    fn norm(path: &str) -> String {
        if path.starts_with('/') {
            normalize_abs(path)
        } else {
            normalize_abs(&format!("{HOME}/{path}"))
        }
    }

    fn new_handle(&mut self, h: OpenHandle) -> String {
        self.next += 1;
        let name = format!("h{}", self.next);
        self.handles.insert(name.clone(), h);
        let mut st = self.fs.lock();
        st.peak_handles = st.peak_handles.max(self.handles.len());
        name
    }

    fn denied(st: &FsState, p: &str) -> bool {
        st.deny_writes_under
            .as_ref()
            .is_some_and(|d| p == d || p.starts_with(&format!("{d}/")))
    }

    fn parent(p: &str) -> String {
        match p.rsplit_once('/') {
            Some(("", _)) | None => "/".to_string(),
            Some((parent, _)) => parent.to_string(),
        }
    }

    fn attrs(node: &Node) -> FileAttributes {
        match node {
            Node::Dir => FileAttributes {
                permissions: Some(0o040755),
                ..Default::default()
            },
            Node::File(b) => FileAttributes {
                size: Some(b.len() as u64),
                permissions: Some(0o100644),
                ..Default::default()
            },
        }
    }
}

fn ok(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".into(),
        language_tag: "en-US".into(),
    }
}

impl russh_sftp::server::Handler for MemFs {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _: u32, _: HashMap<String, String>) -> Result<Version, Self::Error> {
        let mut version = Version::new();
        if self.fs.lock().handle_limit.is_some() {
            version
                .extensions
                .insert(russh_sftp::extensions::LIMITS.into(), "1".into());
        }
        Ok(version)
    }

    async fn extended(
        &mut self,
        id: u32,
        request: String,
        _: Vec<u8>,
    ) -> Result<Packet, Self::Error> {
        if request != russh_sftp::extensions::LIMITS {
            return Err(StatusCode::OpUnsupported);
        }
        let limit = self.fs.lock().handle_limit.unwrap();
        let data = [262_144u64, 32_768, 32_768, limit]
            .into_iter()
            .flat_map(u64::to_be_bytes)
            .collect();
        Ok(Packet::ExtendedReply(ExtendedReply { id, data }))
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        let stalled = self.fs.lock().pause_home_once.take();
        if let Some(started) = stalled {
            started.notify_one();
            return std::future::pending().await;
        }
        Ok(Name {
            id,
            files: vec![File::dummy(Self::norm(&path))],
        })
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        let p = Self::norm(&path);
        {
            let st = self.fs.lock();
            if st.disconnect_in_peer_dirs && p.contains("/devices/") {
                return Err(StatusCode::ConnectionLost);
            }
            match st.nodes.get(&p) {
                Some(Node::Dir) => {}
                Some(_) => return Err(StatusCode::Failure),
                None if st.missing_as_failure => return Err(StatusCode::Failure),
                None => return Err(StatusCode::NoSuchFile),
            }
        }
        let handle = self.new_handle(OpenHandle::Dir {
            path: p,
            drained: false,
        });
        Ok(Handle { id, handle })
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
        let Some(OpenHandle::Dir { path, drained }) = self.handles.get_mut(&handle) else {
            return Err(StatusCode::Failure);
        };
        if *drained {
            return Err(StatusCode::Eof);
        }
        *drained = true;
        let st = self.fs.lock();
        let files = st
            .nodes
            .iter()
            .filter(|(k, _)| k.as_str() != "/" && Self::parent(k) == *path)
            .map(|(k, n)| {
                let name = k.rsplit('/').next().unwrap_or(k).to_string();
                File::new(name, Self::attrs(n))
            })
            .collect();
        Ok(Name { id, files })
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        if self.handles.remove(&handle).is_some() {
            self.fs.lock().closed_handles += 1;
        }
        Ok(ok(id))
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        self.stat(id, path).await
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        match self.fs.lock().nodes.get(&Self::norm(&path)) {
            Some(n) => Ok(Attrs {
                id,
                attrs: Self::attrs(n),
            }),
            None => Err(StatusCode::NoSuchFile),
        }
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        pflags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let p = Self::norm(&filename);
        {
            let mut st = self.fs.lock();
            let writing = pflags.contains(OpenFlags::WRITE) || pflags.contains(OpenFlags::CREATE);
            if writing && Self::denied(&st, &p) {
                return Err(StatusCode::PermissionDenied);
            }
            match st.nodes.get(&p) {
                Some(Node::Dir) => return Err(StatusCode::Failure),
                Some(Node::File(_)) => {
                    if pflags.contains(OpenFlags::TRUNCATE) {
                        st.nodes.insert(p.clone(), Node::File(Vec::new()));
                    }
                }
                None => {
                    if !pflags.contains(OpenFlags::CREATE) {
                        return Err(if st.missing_as_failure {
                            StatusCode::Failure
                        } else {
                            StatusCode::NoSuchFile
                        });
                    }
                    if !matches!(st.nodes.get(&Self::parent(&p)), Some(Node::Dir)) {
                        return Err(StatusCode::NoSuchFile);
                    }
                    st.nodes.insert(p.clone(), Node::File(Vec::new()));
                }
            }
        }
        let handle = self.new_handle(OpenHandle::File { path: p });
        Ok(Handle { id, handle })
    }

    async fn read(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let pause = {
            let mut st = self.fs.lock();
            st.read_calls += 1;
            if std::mem::take(&mut st.fail_read_once) {
                return Err(StatusCode::PermissionDenied);
            }
            st.pause_read_once.take()
        };
        if let Some(pause) = pause {
            pause.notified().await;
        }
        let Some(OpenHandle::File { path }) = self.handles.get(&handle) else {
            return Err(StatusCode::Failure);
        };
        let mut st = self.fs.lock();
        let limit = st.short_read_once.take().unwrap_or(len as usize);
        let Some(Node::File(bytes)) = st.nodes.get(path) else {
            return Err(StatusCode::NoSuchFile);
        };
        let start = offset as usize;
        if start >= bytes.len() {
            return Err(StatusCode::Eof);
        }
        let end = (start + limit.min(len as usize)).min(bytes.len());
        Ok(Data {
            id,
            data: bytes[start..end].to_vec(),
        })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        let pause = self.fs.lock().pause_write_once.take();
        if let Some(pause) = pause {
            pause.notified().await;
        }
        let Some(OpenHandle::File { path }) = self.handles.get(&handle) else {
            return Err(StatusCode::Failure);
        };
        let mut st = self.fs.lock();
        let Some(Node::File(bytes)) = st.nodes.get_mut(path) else {
            return Err(StatusCode::NoSuchFile);
        };
        let start = offset as usize;
        if bytes.len() < start + data.len() {
            bytes.resize(start + data.len(), 0);
        }
        bytes[start..start + data.len()].copy_from_slice(&data);
        Ok(ok(id))
    }

    async fn remove(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
        let p = Self::norm(&filename);
        let mut st = self.fs.lock();
        if Self::denied(&st, &p) {
            return Err(StatusCode::PermissionDenied);
        }
        match st.nodes.get(&p) {
            Some(Node::File(_)) => {
                st.nodes.remove(&p);
                Ok(ok(id))
            }
            Some(Node::Dir) => Err(StatusCode::Failure), // OpenSSH：remove 不删目录
            None => Err(StatusCode::NoSuchFile),
        }
    }

    async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, Self::Error> {
        let p = Self::norm(&path);
        let mut st = self.fs.lock();
        if Self::denied(&st, &p) {
            return Err(StatusCode::PermissionDenied);
        }
        match st.nodes.get(&p) {
            Some(Node::Dir) => {
                if st.nodes.keys().any(|k| k != &p && Self::parent(k) == p) {
                    return Err(StatusCode::Failure); // 非空
                }
                st.nodes.remove(&p);
                Ok(ok(id))
            }
            Some(_) => Err(StatusCode::Failure),
            None => Err(StatusCode::NoSuchFile),
        }
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: String,
        _attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let p = Self::norm(&path);
        let mut st = self.fs.lock();
        if Self::denied(&st, &p) {
            return Err(StatusCode::PermissionDenied);
        }
        if st.nodes.contains_key(&p) {
            return Err(StatusCode::Failure); // OpenSSH：已存在就是 Failure
        }
        if !matches!(st.nodes.get(&Self::parent(&p)), Some(Node::Dir)) {
            return Err(StatusCode::NoSuchFile);
        }
        st.nodes.insert(p, Node::Dir);
        Ok(ok(id))
    }

    async fn rename(
        &mut self,
        id: u32,
        oldpath: String,
        newpath: String,
    ) -> Result<Status, Self::Error> {
        let (from, to) = (Self::norm(&oldpath), Self::norm(&newpath));
        let mut st = self.fs.lock();
        st.rename_calls += 1;
        if st.fail_rename_number == Some(st.rename_calls) {
            return Err(StatusCode::Failure);
        }
        if Self::denied(&st, &from) || Self::denied(&st, &to) {
            return Err(StatusCode::PermissionDenied);
        }
        if !st.nodes.contains_key(&from) {
            return Err(StatusCode::NoSuchFile);
        }
        if st.nodes.contains_key(&to) {
            return Err(StatusCode::Failure); // 关键：不覆盖已有文件
        }
        let node = st.nodes.remove(&from).unwrap();
        st.nodes.insert(to, node);
        Ok(ok(id))
    }
}

// ── 测试用连接器与装配 ───────────────────────────────────────────────────

struct LoopbackConnector {
    ssh: SshManager,
    fs: SharedFs,
    connects: AtomicUsize,
    attempts: AtomicUsize,
    offline: std::sync::atomic::AtomicBool,
    reconnecting: tokio::sync::Notify,
    closers: Arc<std::sync::Mutex<Vec<(russh::server::Handle, russh::ChannelId)>>>,
    /// 排队的连接失败（先进先出），用来测错误映射。
    failures: PlMutex<Vec<AppError>>,
}

#[async_trait]
impl SftpConnector for LoopbackConnector {
    async fn connect(&self, connection_id: &str) -> Result<String, AppError> {
        assert_eq!(connection_id, "conn-1", "适配器应当用配置里的连接 id");
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if self.offline.load(Ordering::SeqCst) {
            self.reconnecting.notify_one();
            return std::future::pending().await;
        }
        if let Some(e) = {
            let mut f = self.failures.lock();
            if f.is_empty() {
                None
            } else {
                Some(f.remove(0))
            }
        } {
            return Err(e);
        }
        let n = self.connects.fetch_add(1, Ordering::SeqCst) + 1;
        let sid = format!("loopback-{n}");
        let fs = self.fs.clone();
        self.ssh
            .register_loopback_sftp_session(
                &sid,
                move || MemFs::new(fs.clone()),
                self.closers.clone(),
            )
            .await;
        Ok(sid)
    }
}

struct Rig {
    storage: SftpStorage,
    connector: Arc<LoopbackConnector>,
    fs: SharedFs,
    ssh: SshManager,
}

fn rig(root: &str) -> Rig {
    let ssh = SshManager::new();
    let fs = new_fs();
    let connector = Arc::new(LoopbackConnector {
        ssh: ssh.clone(),
        fs: fs.clone(),
        connects: AtomicUsize::new(0),
        attempts: AtomicUsize::new(0),
        offline: Default::default(),
        reconnecting: Default::default(),
        closers: Arc::new(std::sync::Mutex::new(Vec::new())),
        failures: PlMutex::new(Vec::new()),
    });
    let storage = SftpStorage::new(ssh.clone(), connector.clone(), "conn-1", root);
    Rig {
        storage,
        connector,
        fs,
        ssh,
    }
}

fn names_under(fs: &SharedFs, prefix: &str) -> Vec<String> {
    fs.lock()
        .nodes
        .keys()
        .filter(|k| k.starts_with(prefix))
        .cloned()
        .collect()
}

impl Rig {
    fn disconnect_after_device_discovery(&self) {
        let mut fs = self.fs.lock();
        for _ in 0..3 {
            let id = crate::sync::core::format::new_device_id();
            fs.nodes
                .insert(format!("{HOME}/marcel-sync/devices/{id}"), Node::Dir);
        }
        fs.disconnect_in_peer_dirs = true;
    }
}

#[tokio::test(start_paused = true)]
async fn sync_round_shares_one_reconnect_timeout_for_all_devices_and_streams() {
    use crate::sync::backends::Backend;
    use crate::sync::pull::list_round;
    use crate::sync::store::{PersistedState, StreamName};

    let r = rig("marcel-sync");
    let backend: Arc<dyn Backend> = Arc::new(r.storage.clone());
    let control = Arc::new(ConnectionControl::default());
    backend.set_connection_control(control.clone());
    backend.put("devices/marker", b"ok").await.unwrap();
    r.disconnect_after_device_discovery();
    r.connector.offline.store(true, Ordering::SeqCst);
    let round = control.begin_round();
    let state = PersistedState::default();
    let listed = tokio::time::timeout(
        CONNECT_TIMEOUT + Duration::from_secs(1),
        list_round(&backend, &state, StreamName::ALL, None),
    )
    .await
    .expect("同一轮不应为后续目录重复等 30 秒");
    assert_eq!(listed.len(), 3);
    for files in listed.values() {
        assert_eq!(files.len(), 3);
        assert!(files
            .iter()
            .all(|e| matches!(e, Err(StorageError::Network(msg)) if msg.contains("超时"))));
    }
    assert!(backend.get("devices/marker").await.is_err());
    assert!(backend.put("next", b"no").await.is_err());
    assert_eq!(r.connector.attempts.load(Ordering::SeqCst), 2);
    drop(round);
    r.connector.offline.store(false, Ordering::SeqCst);
    r.fs.lock().disconnect_in_peer_dirs = false;
    let _next = control.begin_round();
    assert_eq!(backend.get("devices/marker").await.unwrap().unwrap(), b"ok");
    assert_eq!(r.connector.attempts.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn sync_round_file_refusal_does_not_block_transparent_reconnect() {
    let r = rig("marcel-sync");
    let control = Arc::new(ConnectionControl::default());
    r.storage.bind_control(control.clone());
    let _round = control.begin_round();
    r.storage.put("ok", b"stored").await.unwrap();
    r.fs.lock().deny_writes_under = Some(format!("{HOME}/marcel-sync/restricted"));
    assert!(matches!(
        r.storage.put("restricted/file", b"x").await,
        Err(StorageError::Permission(_))
    ));
    r.ssh.disconnect_headless("loopback-1").await;
    assert_eq!(r.storage.get("ok").await.unwrap().unwrap(), b"stored");
    assert_eq!(r.connector.attempts.load(Ordering::SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn sync_round_stop_interrupts_reconnect_and_queued_retry_keeps_committed_upload() {
    let r = rig("marcel-sync");
    let (_dir, manager, settings) =
        crate::sync::tests::start_sftp_actor(Arc::new(r.storage.clone())).await;
    let device = manager.status().device_id.unwrap();
    let prefix = format!("{HOME}/marcel-sync/devices/{device}/seg-");
    let before = names_under(&r.fs, &prefix).len();
    settings
        .mutate(|s| {
            s.font_size = 23;
            Ok(())
        })
        .await
        .unwrap();
    r.disconnect_after_device_discovery();
    r.connector.offline.store(true, Ordering::SeqCst);
    let m = manager.clone();
    let sync = tokio::spawn(async move { m.sync_now().await });
    tokio::time::timeout(Duration::from_secs(5), r.connector.reconnecting.notified())
        .await
        .expect("读完设备列表后断线，等待重连");
    assert_eq!(names_under(&r.fs, &prefix).len(), before + 1);
    // 手动重试已排在停止前，即使它创建自己的轮次，也不能在停止请求排队时重新登录。
    let mut retry = Box::pin(manager.sync_now());
    assert!(futures::poll!(&mut retry).is_pending());
    tokio::time::timeout(Duration::from_secs(5), manager.disable(false))
        .await
        .expect("停止不应等待 SSH 建连超时")
        .unwrap();
    assert!(sync.await.unwrap().is_err());
    assert!(retry.await.is_err());
    assert!(!manager.status().enabled);
    assert_eq!(r.connector.attempts.load(Ordering::SeqCst), 2);
    assert_eq!(settings.read().await.font_size, 23);
    assert_eq!(names_under(&r.fs, &prefix).len(), before + 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn sync_round_auth_error_can_retry_manually_and_wipe_uses_its_own_connection() {
    let r = rig("marcel-sync");
    let (_dir, manager, _settings) =
        crate::sync::tests::start_sftp_actor(Arc::new(r.storage.clone())).await;
    let reject = || AppError::KeyAuth {
        code: KeyAuthCode::Rejected,
        message: "认证失败：本轮拒绝".into(),
    };
    r.disconnect_after_device_discovery();
    r.connector.failures.lock().push(reject());
    let error = manager.sync_now().await.unwrap_err();
    assert!(error.to_string().contains("本轮拒绝"), "{error}");
    assert_eq!(r.connector.attempts.load(Ordering::SeqCst), 2);
    r.fs.lock().disconnect_in_peer_dirs = false;
    manager.sync_now().await.unwrap();
    assert_eq!(r.connector.attempts.load(Ordering::SeqCst), 3);
    assert!(manager.status().last_error.is_none());
    r.storage.close().await;
    r.connector.failures.lock().push(reject());
    assert!(manager.disable(true).await.is_err());
    assert!(manager.status().enabled);
    manager.disable(true).await.unwrap();
    assert!(!manager.status().enabled);
    assert!(names_under(&r.fs, &format!("{HOME}/marcel-sync/devices")).is_empty());
    assert_eq!(r.connector.attempts.load(Ordering::SeqCst), 5);
}

#[tokio::test(start_paused = true)]
async fn sync_round_stop_during_home_lookup_releases_registered_ssh_session() {
    let r = rig("marcel-sync");
    let control = Arc::new(ConnectionControl::default());
    r.storage.bind_control(control.clone());
    let started = Arc::new(tokio::sync::Notify::new());
    r.fs.lock().pause_home_once = Some(started.clone());
    let storage = r.storage.clone();
    let list = tokio::spawn(async move { storage.list("").await });
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    assert!(r.ssh.get_connection("loopback-1").await.is_some());
    let stop = control.request_stop();
    let err = tokio::time::timeout(Duration::from_secs(1), list)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(err.to_string().contains("停止同步"));
    assert!(r.ssh.get_connection("loopback-1").await.is_none());
    drop(stop);
    r.storage.list("").await.unwrap();
}

// ── 端到端 ───────────────────────────────────────────────────────────────

fn segment_window() -> Vec<(String, Vec<u8>)> {
    (1..=6)
        .map(|seq| (format!("devices/d/conv/seg-{seq:012}.msync"), vec![seq]))
        .collect()
}

const SEGMENT_DIR: &str = "/home/tester/marcel-sync/devices/d/conv/";

#[tokio::test]
async fn parallel_staging_exposes_only_the_committed_prefix_to_old_clients() {
    let r = rig("marcel-sync");
    let mut count = 0usize;
    r.storage
        .put_ordered(segment_window(), &mut || {
            // 模拟紧邻改名前的序号落盘。此刻旧端只能看到前面已经发布的段。
            let files = names_under(&r.fs, SEGMENT_DIR);
            assert_eq!(r.fs.lock().closed_handles, 6);
            assert_eq!(files.len(), 6);
            let visible: Vec<_> = files.into_iter().filter(|p| !p.contains("/.")).collect();
            let expected: Vec<_> = (1..=count)
                .map(|seq| format!("{SEGMENT_DIR}seg-{seq:012}.msync"))
                .collect();
            assert_eq!(visible, expected);
            count += 1;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(count, 6);
    assert!(r.fs.lock().peak_handles > 1, "临时文件应同时写入");
    assert_eq!(names_under(&r.fs, SEGMENT_DIR).len(), 6);
    for (path, bytes) in segment_window() {
        assert_eq!(r.storage.get(&path).await.unwrap(), Some(bytes));
    }
}

#[tokio::test]
async fn failed_staging_does_not_reserve_any_sequence_or_leave_other_files() {
    let r = rig("marcel-sync");
    r.fs.lock().deny_writes_under = Some("/home/tester/marcel-sync/denied".into());
    let mut files = segment_window();
    files[2].0 = "denied/seg-000000000003.msync".into();
    let result = r
        .storage
        .put_ordered(files, &mut || panic!("暂存失败不得提前记账"))
        .await;
    assert!(result.is_err());
    assert_eq!(r.fs.lock().closed_handles, 5);
    assert!(names_under(&r.fs, SEGMENT_DIR).is_empty());
}

#[tokio::test]
async fn ledger_or_rename_failure_stops_publication_and_discards_the_tail() {
    for fail_rename in [false, true] {
        let r = rig("marcel-sync");
        if fail_rename {
            r.fs.lock().fail_rename_number = Some(2);
        }
        let mut count = 0;
        r.storage
            .put_ordered(segment_window(), &mut || {
                count += 1;
                if !fail_rename && count == 2 {
                    return Err(AppError::Other("模拟账本写入失败".into()));
                }
                Ok(())
            })
            .await
            .unwrap_err();
        assert_eq!(count, 2);
        assert_eq!(r.fs.lock().rename_calls, if fail_rename { 2 } else { 1 });
        assert_eq!(
            names_under(&r.fs, SEGMENT_DIR),
            vec![format!("{SEGMENT_DIR}seg-000000000001.msync")]
        );
    }
}

#[tokio::test]
async fn cancelled_staging_still_closes_all_handles_and_never_publishes() {
    let r = rig("marcel-sync");
    let pause = Arc::new(tokio::sync::Notify::new());
    r.fs.lock().pause_write_once = Some(pause.clone());
    let storage = r.storage.clone();
    tokio::time::timeout(Duration::from_secs(5), async {
        let task = tokio::spawn(async move {
            storage
                .put_ordered(segment_window(), &mut || panic!("取消后不得发布"))
                .await
        });
        while r.fs.lock().pause_write_once.is_some() {
            tokio::task::yield_now().await;
        }
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        pause.notify_one();
        while r.fs.lock().closed_handles != 6 {
            tokio::task::yield_now().await;
        }
        while !names_under(&r.fs, SEGMENT_DIR).is_empty() {
            tokio::task::yield_now().await;
        }
        assert_eq!(r.fs.lock().rename_calls, 0);
    })
    .await
    .expect("放弃暂存时也必须关闭句柄并回收临时文件");
}

#[tokio::test]
async fn a_server_without_exec_keeps_serving_sftp_while_the_probe_is_pending() {
    let r = rig("marcel-sync");
    let mut rx = r.storage.watch_changes("self");
    // 这台回环服务器只实现 SFTP，exec 请求没有响应。监听不能阻塞传输或另外登录。
    tokio::time::timeout(Duration::from_secs(4), async {
        r.storage
            .put("devices/self/seg-1.msync", b"hello")
            .await
            .unwrap();
        assert_eq!(
            r.storage
                .get("devices/self/seg-1.msync")
                .await
                .unwrap()
                .unwrap(),
            b"hello"
        );
        assert_eq!(r.connector.connects.load(Ordering::SeqCst), 1);
        assert!(!rx.borrow().listening);
        r.storage.close().await;
        drop(r);
        assert!(rx.changed().await.is_err());
    })
    .await
    .expect("监听不影响正常读写和连接回收");
}

#[tokio::test]
async fn satisfies_the_storage_contract() {
    let r = rig("marcel-sync");
    contract_tests::run(&r.storage).await;
    // 整个契约只用一条连接
    assert_eq!(r.connector.connects.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn contract_holds_for_an_absolute_root_outside_home() {
    let r = rig("/srv/team/marcel-sync");
    contract_tests::run(&r.storage).await;
    assert!(
        names_under(&r.fs, "/srv/team/marcel-sync").contains(&"/srv/team/marcel-sync".to_string())
    );
}

#[tokio::test]
async fn resolved_root_is_absolute_and_available_before_the_root_exists() {
    let r = rig("marcel-sync");
    assert_eq!(
        r.storage.resolved_root().await.unwrap(),
        "/home/tester/marcel-sync"
    );
    assert!(
        !r.fs.lock().nodes.contains_key("/home/tester/marcel-sync"),
        "只是解析路径，不应顺手把目录建出来"
    );
    let abs = rig("/srv/sync");
    assert_eq!(abs.storage.resolved_root().await.unwrap(), "/srv/sync");
}

#[tokio::test]
async fn overwrite_replaces_the_file_and_leaves_no_sidecars_behind() {
    let r = rig("marcel-sync");
    r.storage
        .put("devices/d1/seg-1.msync", b"first version")
        .await
        .unwrap();
    r.storage
        .put("devices/d1/seg-1.msync", b"v2")
        .await
        .unwrap();
    assert_eq!(
        r.storage.get("devices/d1/seg-1.msync").await.unwrap(),
        Some(b"v2".to_vec())
    );
    let leftovers: Vec<String> = names_under(&r.fs, "/home/tester/marcel-sync")
        .into_iter()
        .filter(|p| p.rsplit('/').next().is_some_and(|n| n.starts_with('.')))
        .collect();
    assert!(
        leftovers.is_empty(),
        "写入完成后不该残留临时文件：{leftovers:?}"
    );
}

#[tokio::test]
async fn failed_overwrite_keeps_the_old_content() {
    let r = rig("marcel-sync");
    r.storage
        .put("devices/d1/seg-1.msync", b"precious")
        .await
        .unwrap();
    // 之后整个目录变成只读：覆盖写在「写临时文件」这一步就失败
    r.fs.lock().deny_writes_under = Some("/home/tester/marcel-sync".into());
    let err = r
        .storage
        .put("devices/d1/seg-1.msync", b"overwritten")
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::Permission(_)), "{err:?}");
    r.fs.lock().deny_writes_under = None;
    assert_eq!(
        r.storage.get("devices/d1/seg-1.msync").await.unwrap(),
        Some(b"precious".to_vec())
    );
}

#[tokio::test]
async fn overwrite_that_fails_halfway_rolls_back_to_the_old_file() {
    let r = rig("marcel-sync");
    r.storage
        .put("devices/d1/seg-1.msync", b"precious")
        .await
        .unwrap();
    // 覆盖写的改名序列：① tmp→目标（目标已存在，必败）② 目标→备份 ③ tmp→目标 ④（回滚）备份→目标。
    // 让 ③ 失败：旧文件必须被 ④ 挪回来，临时文件不残留。
    {
        let mut st = r.fs.lock();
        st.rename_calls = 0;
        st.fail_rename_number = Some(3);
    }
    let err = r
        .storage
        .put("devices/d1/seg-1.msync", b"new")
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::Other(_)), "{err:?}");
    r.fs.lock().fail_rename_number = None;
    assert_eq!(
        r.storage.get("devices/d1/seg-1.msync").await.unwrap(),
        Some(b"precious".to_vec())
    );
    assert_eq!(
        names_under(&r.fs, "/home/tester/marcel-sync"),
        vec![
            "/home/tester/marcel-sync",
            "/home/tester/marcel-sync/devices",
            "/home/tester/marcel-sync/devices/d1",
            "/home/tester/marcel-sync/devices/d1/seg-1.msync",
        ]
    );
}

#[tokio::test]
async fn servers_that_report_missing_paths_as_generic_failure_still_read_as_missing() {
    let r = rig("marcel-sync");
    r.fs.lock().missing_as_failure = true;
    assert!(r.storage.list("devices").await.unwrap().is_empty());
    assert_eq!(r.storage.get("devices/d1/seg-1.msync").await.unwrap(), None);
    // 真正的失败仍然是失败：没权限不能被吞成「空目录」
    r.storage.put("devices/d1/seg-1.msync", b"x").await.unwrap();
    r.fs.lock().deny_writes_under = Some("/home/tester".into());
    r.fs.lock().nodes.insert(
        "/home/tester/marcel-sync/devices/d1/seg-1.msync".into(),
        Node::File(b"x".to_vec()),
    );
    assert_eq!(
        r.storage.get("devices/d1/seg-1.msync").await.unwrap(),
        Some(b"x".to_vec())
    );
}

#[tokio::test]
async fn read_only_location_is_reported_as_a_permission_problem() {
    let r = rig("marcel-sync");
    r.fs.lock().deny_writes_under = Some("/home/tester".into());
    let err = r.storage.probe().await.unwrap_err();
    assert!(matches!(err, StorageError::Permission(_)), "{err:?}");
    assert!(err.to_string().contains("权限"), "{err}");
}

#[tokio::test]
async fn list_hides_sidecars_and_delete_of_a_directory_sweeps_them() {
    let r = rig("marcel-sync");
    r.storage.put("devices/d1/seg-1.msync", b"x").await.unwrap();
    // 模拟一次崩溃留下的 sidecar
    r.fs.lock().nodes.insert(
        "/home/tester/marcel-sync/devices/d1/.seg-2.msync.marcel-sync-deadbeef".into(),
        Node::File(b"half".to_vec()),
    );
    let listed: Vec<String> = r
        .storage
        .list("devices/d1")
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(listed, vec!["seg-1.msync".to_string()]);
    r.storage.delete("devices").await.unwrap();
    assert!(names_under(&r.fs, "/home/tester/marcel-sync/devices").is_empty());
}

#[tokio::test]
async fn reconnects_when_the_session_vanished_from_the_manager() {
    let r = rig("marcel-sync");
    r.storage.put("a.txt", b"1").await.unwrap();
    assert_eq!(r.connector.connects.load(Ordering::SeqCst), 1);
    // 连接被别处关掉 / 断线后被清理
    r.ssh.disconnect_headless("loopback-1").await;
    assert_eq!(r.storage.get("a.txt").await.unwrap(), Some(b"1".to_vec()));
    assert_eq!(r.connector.connects.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn reconnects_once_when_the_transport_dies_mid_session() {
    let r = rig("marcel-sync");
    r.storage.put("a.txt", b"1").await.unwrap();
    // 对端把所有 SFTP 通道关了（连接在册，但已不可用）——正文通道与共享元数据会话都废了
    let closers: Vec<_> = r.connector.closers.lock().unwrap().clone();
    assert!(!closers.is_empty());
    for (handle, ch) in closers {
        handle.close(ch).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        r.storage.get("a.txt").await.unwrap(),
        Some(b"1".to_vec()),
        "读操作应当透明重连后成功"
    );
    r.storage.put("b.txt", b"2").await.unwrap();
    assert_eq!(r.storage.get("b.txt").await.unwrap(), Some(b"2".to_vec()));
    assert!(
        r.connector.connects.load(Ordering::SeqCst) <= 2,
        "只重连一次，之后复用"
    );
}

#[tokio::test]
async fn connect_failures_surface_with_the_right_kind() {
    let r = rig("marcel-sync");
    r.connector.failures.lock().push(AppError::KeyAuth {
        code: KeyAuthCode::Rejected,
        message: "认证失败：用户名或密码错误".into(),
    });
    assert!(matches!(
        r.storage.list("").await,
        Err(StorageError::Auth(_))
    ));

    r.connector.failures.lock().push(AppError::HostKeyMismatch {
        host: "nas".into(),
        port: 22,
        stored_algorithm: "a".into(),
        stored_fingerprint: "SHA256:aaa".into(),
        presented_algorithm: "a".into(),
        presented_fingerprint: "SHA256:bbb".into(),
    });
    let err = r.storage.get("x").await.unwrap_err();
    assert!(matches!(err, StorageError::HostKey(_)), "{err:?}");

    // 失败不留痕迹：条件恢复后下一次调用正常建连
    assert!(r.storage.list("").await.unwrap().is_empty());
    assert_eq!(r.connector.connects.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn concurrent_operations_share_one_connection() {
    let r = rig("marcel-sync");
    let (a, b, c) = tokio::join!(
        r.storage.put("devices/d1/a", b"a"),
        r.storage.put("devices/d1/b", b"b"),
        r.storage.list("")
    );
    a.unwrap();
    b.unwrap();
    c.unwrap();
    assert_eq!(r.connector.connects.load(Ordering::SeqCst), 1);
    assert_eq!(
        r.storage.get("devices/d1/a").await.unwrap(),
        Some(b"a".to_vec())
    );
}

#[tokio::test(start_paused = true)]
async fn idle_connection_is_dropped_after_two_minutes_and_rebuilt_on_demand() {
    let r = rig("marcel-sync");
    r.storage.put("a.txt", b"1").await.unwrap();
    assert!(r.ssh.get_connection("loopback-1").await.is_some());

    // 一分钟后又用了一次：闲置计时从头来，不该断
    tokio::time::advance(Duration::from_secs(60)).await;
    r.storage.get("a.txt").await.unwrap();
    tokio::time::advance(Duration::from_secs(90)).await;
    tokio::task::yield_now().await;
    assert!(
        r.ssh.get_connection("loopback-1").await.is_some(),
        "距上次使用才 90 秒"
    );

    // 再闲够 2 分钟：断开
    tokio::time::advance(Duration::from_secs(60)).await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(r.ssh.get_connection("loopback-1").await.is_none());

    // 下一次使用自动重连
    assert_eq!(r.storage.get("a.txt").await.unwrap(), Some(b"1".to_vec()));
    assert_eq!(r.connector.connects.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn close_and_drop_release_the_connection() {
    let r = rig("marcel-sync");
    r.storage.put("a.txt", b"1").await.unwrap();
    r.storage.close().await;
    assert!(r.ssh.get_connection("loopback-1").await.is_none());
    // 关了之后仍可使用（自动重连）
    assert_eq!(r.storage.get("a.txt").await.unwrap(), Some(b"1".to_vec()));
    assert!(r.ssh.get_connection("loopback-2").await.is_some());

    let Rig { storage, ssh, .. } = r;
    drop(storage);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        ssh.get_connection("loopback-2").await.is_none(),
        "适配器丢弃时连接要一起收掉"
    );
}

#[tokio::test]
async fn a_file_where_a_directory_is_needed_gets_a_clear_error() {
    let r = rig("marcel-sync");
    r.storage.put("devices", b"i am a file").await.unwrap();
    let err = r.storage.put("devices/d1/seg", b"x").await.unwrap_err();
    assert!(
        err.to_string().contains("不是文件夹") || err.to_string().contains("失败"),
        "{err}"
    );
}

/// 取文件必须「一次读完」。读库的「读到末尾」只按缓冲还剩多少发请求，空缓冲从 32 字节起翻倍：
/// 一个几 KB 的文件要读好多次，每个文件十来个往返，追平的耗时大半耗在这上面。读缓冲一开始就
/// 留出 [`READ_CHUNK`] 之后，不超过它的文件 = 读一次数据 + 读一次确认到末尾。
#[tokio::test]
async fn get_reads_a_small_file_in_two_requests() {
    let r = rig("marcel-sync");
    // 2268 字节：真实同步目录里增量段的中位大小。
    let median = vec![7u8; 2268];
    let exactly_full = vec![7u8; READ_CHUNK];
    let a_bit_over = vec![7u8; READ_CHUNK + 1000];
    for (name, body) in [
        ("a.msync", &median),
        ("b.msync", &exactly_full),
        ("c.msync", &a_bit_over),
    ] {
        r.storage
            .put(&format!("devices/d1/{name}"), body)
            .await
            .unwrap();
    }
    // 不超过缓冲大小：数据一次读完，再一次确认到末尾。刚超出一丁点也只多读一两次。
    for (name, body, at_most) in [
        ("a.msync", &median, 2),
        ("b.msync", &exactly_full, 2),
        ("c.msync", &a_bit_over, 4),
    ] {
        r.fs.lock().read_calls = 0;
        let got = r.storage.get(&format!("devices/d1/{name}")).await.unwrap();
        assert_eq!(got.as_deref(), Some(body.as_slice()), "{name} 内容不对");
        let reads = r.fs.lock().read_calls;
        assert!(
            reads <= at_most,
            "{name}（{} 字节）用了 {reads} 次读请求，应当不超过 {at_most} 次",
            body.len()
        );
    }
}

#[tokio::test]
async fn sized_reads_skip_eof_only_for_a_matching_first_chunk() {
    let r = rig("marcel-sync");
    let path = "devices/peer/conv/seg-000000000001.msync";
    let bytes = vec![42u8; 2268];
    r.storage.put(path, &bytes).await.unwrap();
    for (hint, short, reads) in [
        (2268, None, 1),
        (2268, Some(128), 3),
        (123, None, 2),
        (0, None, 2),
        (u64::MAX, None, 2),
    ] {
        {
            let mut fs = r.fs.lock();
            fs.read_calls = 0;
            fs.short_read_once = short;
        }
        let got = r.storage.get_sized(path, hint).await.unwrap().unwrap();
        assert_eq!(got, bytes);
        assert_eq!(r.fs.lock().read_calls, reads);
    }
    assert_eq!(r.fs.lock().closed_handles, 6);
}

#[tokio::test]
async fn a_short_read_matching_a_stale_size_is_rechecked_with_eof_before_apply() {
    use crate::sync::backends::Backend;
    use crate::sync::core::{crypto::DataKey, format};
    use crate::sync::pull::read_segment;
    let r = rig("marcel-sync");
    let dk = DataKey::generate().unwrap();
    let path = "devices/peer/conv/seg-000000000001.msync";
    let bytes = format::seal_json(&dk, "conv-seg", "peer", 1, b"payload").unwrap();
    let cloud: Arc<dyn Backend> = Arc::new(r.storage);
    cloud.put(path, &bytes).await.unwrap();
    r.fs.lock().short_read_once = Some(bytes.len() - 1);
    let (size, plain) = read_segment(&cloud, path, bytes.len() as u64 - 1, None, |sealed| {
        format::open_json(&dk, "conv-seg", "peer", 1, sealed)
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(size, bytes.len() as u64);
    assert_eq!(plain.unwrap(), b"payload");
    assert_eq!(r.fs.lock().read_calls, 3);
    assert_eq!(r.fs.lock().closed_handles, 3);
}

async fn repeat_reads_with_handle_limit(limit: u64, width: usize) {
    use futures::StreamExt;
    let r = rig("marcel-sync");
    r.fs.lock().handle_limit = Some(limit);
    let path = "devices/peer/conv/seg-000000000001.msync";
    r.storage.put(path, b"segment").await.unwrap();
    let count = 4 * limit as usize;
    let mut reads = futures::stream::iter(0..count)
        .map(|_| r.storage.get(path))
        .buffered(width);
    for i in 0..count {
        let got = reads.next().await.unwrap().unwrap_or_else(|err| {
            let st = r.fs.lock();
            panic!(
                "第 {} 次读取失败，限制 {limit}，峰值 {}，已关闭 {}：{err}",
                i + 1,
                st.peak_handles,
                st.closed_handles
            );
        });
        assert_eq!(got.as_deref(), Some(b"segment".as_slice()));
    }
    assert_eq!(r.connector.connects.load(Ordering::SeqCst), 1);
    let st = r.fs.lock();
    assert!(st.peak_handles <= limit as usize);
    assert_eq!(st.closed_handles, count + 1);
}

#[tokio::test]
async fn handle_limit_is_not_a_lifetime_read_budget() {
    repeat_reads_with_handle_limit(3, 1).await;
}

#[tokio::test]
async fn handle_limit_allows_many_batches_of_parallel_conversation_segments() {
    repeat_reads_with_handle_limit(32, PARALLEL_READS).await;
}

#[tokio::test]
async fn failed_reads_return_the_only_handle_without_masking_the_error() {
    let r = rig("marcel-sync");
    r.fs.lock().handle_limit = Some(1);
    r.storage.put("seg", b"data").await.unwrap();
    r.fs.lock().fail_read_once = true;
    let err = r.storage.get("seg").await.unwrap_err();
    assert!(matches!(err, StorageError::Permission(_)), "{err}");
    assert_eq!(r.storage.get("seg").await.unwrap().unwrap(), b"data");
    assert_eq!(r.fs.lock().closed_handles, 3);
    assert_eq!(r.connector.connects.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cancelled_prefetch_returns_its_handle_to_the_same_sftp_session() {
    let r = rig("marcel-sync");
    r.fs.lock().handle_limit = Some(1);
    r.storage.put("seg", b"data").await.unwrap();
    let pause = Arc::new(tokio::sync::Notify::new());
    r.fs.lock().pause_read_once = Some(pause.clone());
    tokio::time::timeout(Duration::from_secs(5), async {
        // 预取正等第一块数据时，上层发现前一段缺失，丢弃尚未完成的读取。
        let storage = r.storage.clone();
        let task = tokio::spawn(async move { storage.get("seg").await });
        while r.fs.lock().read_calls == 0 {
            tokio::task::yield_now().await;
        }
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        pause.notify_one();
        assert_eq!(r.storage.get("seg").await.unwrap().unwrap(), b"data");
        assert_eq!(r.fs.lock().closed_handles, 3);
        assert_eq!(r.connector.connects.load(Ordering::SeqCst), 1);
    })
    .await
    .expect("取消预取后必须能复用唯一的句柄");
}

/// 增量段一个几 KB，耗时全在文件数 × 延迟上：一条连接里同时挂 16 个读。
#[test]
fn reads_are_pipelined_wide_on_one_connection() {
    assert_eq!(rig("marcel-sync").storage.parallel_reads(), 16);
}
