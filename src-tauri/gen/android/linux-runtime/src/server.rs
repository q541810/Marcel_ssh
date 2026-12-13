//! The peer of Marcel's existing terminal, file and command clients. Only a
//! signature-checked Binder transaction can hand us a connected socket.
use crate::process::{self, Guest, Request, Size};
use russh::{
    server::{self, Auth, Msg, Session},
    Channel, ChannelId, Pty,
};
use std::{collections::HashMap, os::unix::net::UnixStream, sync::Arc};
use tokio::sync::watch;

struct Pending {
    channel: Channel<Msg>,
    pty: Option<Size>,
}

struct Peer {
    guest: Arc<Guest>,
    pending: HashMap<ChannelId, Pending>,
    stop: watch::Receiver<bool>,
}

pub async fn serve(guest: Arc<Guest>, socket: UnixStream, mut stop: watch::Receiver<bool>) {
    let Ok(clone) = socket.try_clone() else {
        return;
    };
    let Ok(stream) = tokio::net::UnixStream::from_std(socket) else {
        return;
    };
    let key = {
        let mut seed = zeroize::Zeroizing::new([0u8; 32]);
        let Ok(()) = getrandom::fill(&mut *seed) else {
            return;
        };
        russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&seed)
    };
    let config = Arc::new(server::Config {
        keys: vec![key.into()],
        inactivity_timeout: None,
        ..Default::default()
    });
    let peer = Peer {
        guest,
        pending: HashMap::new(),
        stop: stop.clone(),
    };
    // Dropping RunningSession does not cancel the task inside russh. Close
    // the transport and each child explicitly when an environment stops.
    tokio::select! {
        _ = stop.changed() => { let _ = clone.shutdown(std::net::Shutdown::Both); }
        _ = async {
            if let Ok(session) = server::run_stream(config, stream, peer).await {
                let _ = session.await;
            }
        } => {}
    }
}

impl Peer {
    fn launch(
        &mut self,
        id: ChannelId,
        request: Request,
        session: &mut Session,
    ) -> Result<(), russh::Error> {
        let Some(pending) = self.pending.remove(&id) else {
            return session.channel_failure(id);
        };
        let guest = self.guest.clone();
        let handle = session.handle();
        let stop = self.stop.clone();
        session.channel_success(id)?;
        tokio::spawn(async move {
            let code = match process::run(&guest, request, pending.pty, pending.channel, stop).await
            {
                Ok(code) => code,
                Err(e) => {
                    let msg = format!("Marcel Linux 启动失败，{e}\r\n");
                    if pending.pty.is_some() {
                        let _ = handle.data(id, msg.into_bytes()).await;
                    } else {
                        let _ = handle.extended_data(id, 1, msg.into_bytes()).await;
                    }
                    126
                }
            };
            let _ = handle.exit_status_request(id, code).await;
            let _ = handle.eof(id).await;
            let _ = handle.close(id).await;
        });
        Ok(())
    }
}

impl server::Handler for Peer {
    type Error = russh::Error;

    async fn auth_none(&mut self, user: &str) -> Result<Auth, Self::Error> {
        Ok(if user == "root" {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        _: &mut Session,
    ) -> Result<bool, Self::Error> {
        self.pending
            .insert(channel.id(), Pending { channel, pty: None });
        Ok(true)
    }

    async fn channel_close(&mut self, id: ChannelId, _: &mut Session) -> Result<(), Self::Error> {
        self.pending.remove(&id);
        Ok(())
    }

    async fn pty_request(
        &mut self,
        id: ChannelId,
        _: &str,
        cols: u32,
        rows: u32,
        _: u32,
        _: u32,
        _: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(entry) = self.pending.get_mut(&id) {
            entry.pty = Some(Size::new(cols, rows));
            session.channel_success(id)
        } else {
            session.channel_failure(id)
        }
    }

    async fn window_change_request(
        &mut self,
        id: ChannelId,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        // Also delivered as ChannelMsg::WindowChange to the individual PTY.
        session.channel_success(id)
    }

    async fn shell_request(
        &mut self,
        id: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.launch(id, Request::Shell, session)
    }

    async fn exec_request(
        &mut self,
        id: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.launch(id, Request::Exec(data.to_vec()), session)
    }

    async fn subsystem_request(
        &mut self,
        id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name != "sftp" {
            return session.channel_failure(id);
        }
        self.launch(id, Request::Files, session)
    }
}
