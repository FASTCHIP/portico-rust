//! Loopback SOCKS5 listener bound to one live SSH session of a terminal pane.
//!
//! The proxy lives exactly as long as the pane's terminal loop: stopping it
//! closes the listener and aborts active clients so the peer sees EOF.
use portico_ssh::Session;
use std::sync::Arc;
use tokio::sync::watch;
use tokio::task::JoinHandle;

pub(crate) struct Running {
    port: u16,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl Running {
    /// Binds `127.0.0.1:0` and starts serving on the given session.
    pub(crate) async fn start(session: &Arc<Session>) -> std::io::Result<Self> {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let (stop, quit) = watch::channel(false);
        let session = Arc::clone(session);
        let task = tokio::spawn(async move {
            portico_ssh::serve_socks5(listener, session, quit).await;
        });
        Ok(Self { port, stop, task })
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    /// Signals the listener, aborts clients and waits for the task to finish.
    pub(crate) async fn stop(self) {
        let _ = self.stop.send(true);
        let _ = self.task.await;
    }
}
