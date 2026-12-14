use russh::{server::Msg, Channel, ChannelMsg};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStringExt,
    },
    path::PathBuf,
    process::Stdio,
};
use tokio::{
    io::{unix::AsyncFd, AsyncWriteExt},
    process::{Child, Command},
    sync::watch,
};

pub struct Guest {
    pub root: PathBuf,
    pub tmp: PathBuf,
    pub libs: PathBuf,
    pub timezone: String,
    pub phone: Option<String>,
}

pub enum Request {
    Shell,
    Exec(Vec<u8>),
    Files,
}

impl Guest {
    fn command(&self, request: Request) -> Command {
        let mut cmd = Command::new(self.libs.join("libproot.so"));
        cmd.kill_on_drop(true)
            .current_dir(&self.root)
            .env_clear()
            .env("LD_LIBRARY_PATH", &self.libs)
            .env("PROOT_LOADER", self.libs.join("libproot_loader.so"))
            .env("PROOT_TMP_DIR", &self.tmp)
            .env("TMPDIR", &self.tmp)
            .args(["--kill-on-exit", "--link2symlink", "--sysvipc", "-0", "-r"])
            .arg(&self.root);
        if let Some(phone) = &self.phone {
            cmd.arg("-b").arg(format!("{phone}:/mnt/phone!"));
        }
        cmd.args([
            "-b",
            "/dev",
            "-b",
            "/proc",
            "-b",
            "/sys",
            "-w",
            "/root",
            "/usr/bin/env",
            "-i",
            "HOME=/root",
            "USER=root",
            "LOGNAME=root",
            "SHELL=/bin/bash",
            "TERM=xterm-256color",
            "LANG=C.UTF-8",
            "TMPDIR=/tmp",
            "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        ])
        .arg(format!("TZ={}", self.timezone));
        // Never interpolate into a second shell.
        match request {
            Request::Shell => cmd.args(["/bin/bash", "-il"]),
            Request::Exec(raw) => cmd.args(["/bin/bash", "-c"]).arg(OsString::from_vec(raw)),
            Request::Files => cmd.args(["/usr/lib/openssh/sftp-server", "-e"]),
        };
        cmd
    }
}

#[derive(Clone, Copy)]
pub struct Size {
    cols: u16,
    rows: u16,
}
impl Size {
    pub fn new(cols: u32, rows: u32) -> Self {
        Self {
            cols: cols.clamp(1, u16::MAX.into()) as _,
            rows: rows.clamp(1, u16::MAX.into()) as _,
        }
    }
    fn apply(self, fd: &File) {
        let ws = libc::winsize {
            ws_col: self.cols,
            ws_row: self.rows,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        unsafe {
            libc::ioctl(fd.as_raw_fd(), libc::TIOCSWINSZ as _, &ws);
        }
    }
}

fn tty(size: Size, cmd: &mut Command) -> io::Result<AsyncFd<File>> {
    // Create the master with CLOEXEC set atomically even under concurrent opens.
    unsafe {
        let fd =
            libc::posix_openpt(libc::O_RDWR | libc::O_CLOEXEC | libc::O_NOCTTY | libc::O_NONBLOCK);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let master = File::from_raw_fd(fd);
        let mut name = [0; 256];
        if libc::grantpt(fd) != 0
            || libc::unlockpt(fd) != 0
            || libc::ptsname_r(fd, name.as_mut_ptr(), name.len()) != 0
        {
            return Err(io::Error::last_os_error());
        }
        let slave = libc::open(
            name.as_ptr(),
            libc::O_RDWR | libc::O_CLOEXEC | libc::O_NOCTTY,
        );
        if slave < 0 {
            return Err(io::Error::last_os_error());
        }
        let slave = File::from_raw_fd(slave);
        size.apply(&master);
        cmd.stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave);
        Ok(AsyncFd::register(master)?)
    }
}

pub async fn run(
    guest: &Guest,
    request: Request,
    pty: Option<Size>,
    channel: Channel<Msg>,
    mut stop: watch::Receiver<bool>,
) -> io::Result<u32> {
    if *stop.borrow() {
        return Ok(130);
    }
    let mut cmd = guest.command(request);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let master = pty.map(|size| tty(size, &mut cmd)).transpose()?;
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 || (pty.is_some() && libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0)
            {
                return Err(io::Error::last_os_error());
            }
            // Do not orphan the tracer when Android kills the companion.
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    drop(cmd);
    let (mut input, output) = channel.split();
    let mut stdout = output.make_writer();
    let mut stderr = output.make_writer_ext(Some(1));
    let mut stdin = child.stdin.take();
    let mut pipe = child.stdout.take();
    let mut errors = child.stderr.take();
    let out = async {
        if let Some(master) = &master {
            let mut data = [0; 16384];
            loop {
                let mut ready = master.readable().await?;
                match ready.try_io(|fd| fd.get_ref().read(&mut data)) {
                    Err(_) => continue,
                    Ok(Ok(0)) => break,
                    Ok(Err(e)) if e.raw_os_error() == Some(libc::EIO) => break,
                    Ok(Ok(n)) => stdout.write_all(&data[..n]).await?,
                    Ok(Err(e)) => return Err(e),
                }
            }
        } else if let Some(pipe) = &mut pipe {
            tokio::io::copy(pipe, &mut stdout).await?;
        }
        stdout.flush().await
    };
    let err = async {
        if let Some(src) = &mut errors {
            tokio::io::copy(src, &mut stderr).await?;
            stderr.flush().await?;
        }
        Ok::<(), io::Error>(())
    };
    let consume = async {
        while let Some(message) = input.wait().await {
            match message {
                ChannelMsg::WindowChange {
                    col_width,
                    row_height,
                    ..
                } => {
                    if let Some(m) = &master {
                        Size::new(col_width, row_height).apply(m.get_ref());
                    }
                }
                ChannelMsg::Data { data } => {
                    if let Some(m) = &master {
                        let mut slice = &data[..];
                        while !slice.is_empty() {
                            let mut ready = m.writable().await?;
                            match ready.try_io(|fd| fd.get_ref().write(slice)) {
                                Err(_) => continue,
                                Ok(Ok(0)) => break,
                                Ok(n) => slice = &slice[n?..],
                            }
                        }
                    } else if let Some(s) = &mut stdin {
                        s.write_all(&data).await?;
                    }
                }
                ChannelMsg::Eof => {
                    stdin.take();
                }
                ChannelMsg::Close | ChannelMsg::Signal { .. } => break,
                _ => {}
            }
        }
        Ok::<(), io::Error>(())
    };
    tokio::select! {
        _ = stop.changed() => {}
        _ = consume => {}
        done = async {tokio::try_join!(out,err,child.wait())} => {
            if let Ok((_, _, status)) = done {
                return Ok(status.code().unwrap_or(128).max(0) as u32);
            }
        }
    }
    terminate(&mut child).await;
    Ok(130)
}

async fn terminate(child: &mut Child) {
    if let Some(id) = child.id() {
        // Each child is a session leader. Never signal the Android app's group.
        unsafe {
            libc::kill(-(id as i32), libc::SIGKILL);
        }
    }
    let _ = child.kill().await;
}
