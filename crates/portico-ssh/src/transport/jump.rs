use super::{
    Endpoint, Error, HostCheck, HostPin, HostProbe, Link, Result, Session, VerifiedConnection,
    client, disconnect, probe_via, verified_via,
};
use tokio::sync::oneshot;

// Own the dedicated gateway until the inner transport is finished. Do not rely
// on dropping the russh handle to send a disconnect: channel streams can still
// hold senders while a rejected or cancelled handshake is winding down.
pub(super) struct Gateway(Option<client::Handle<HostCheck>>);
impl Gateway {
    fn handle(&self) -> &client::Handle<HostCheck> {
        self.0.as_ref().expect("live gateway")
    }
    pub(super) async fn close(mut self) -> Result<()> {
        disconnect(self.0.take().expect("live gateway")).await
    }
}
impl Drop for Gateway {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            rt.spawn(async move {
                let _ = disconnect(handle).await;
            });
        }
    }
}

/// One explicitly selected SSH destination on a dedicated, authenticated gateway.
/// No forwarding listener, gateway shell, agent forwarding or direct fallback.
pub struct JumpRoute {
    gateway: Gateway,
    target: Endpoint,
}
impl JumpRoute {
    pub fn new(session: Session, target: Endpoint) -> Result<Self> {
        if session.gateway.is_some() {
            return Err(Error::Limit("one SSH jump"));
        }
        Ok(Self {
            gateway: Gateway(Some(session.handle)),
            target,
        })
    }
    /// Reject the presented key; preserve the gateway only for explicit approval.
    /// Dropping the returned route declines trust and closes the dedicated gateway.
    pub async fn probe(self, cancel: &mut oneshot::Receiver<()>) -> Result<(Self, HostProbe)> {
        let observed = tokio::select! {biased;
            _=cancel => return Err(Error::Cancelled),
            value=probe_via(Link::Gateway(self.gateway.handle()),&self.target)=>value?,
        };
        Ok((self, observed))
    }
    /// A closed or already-signalled cancellation channel wins before any
    /// direct-tcpip request. Once a request is sent, cancellation tears down
    /// the gateway but cannot retroactively prevent a target TCP connection.
    pub async fn connect(
        self,
        pin: &HostPin,
        cancel: &mut oneshot::Receiver<()>,
    ) -> Result<VerifiedConnection> {
        let mut verified = tokio::select! {biased;
            _=cancel => return Err(Error::Cancelled),
            value=verified_via(Link::Gateway(self.gateway.handle()),&self.target,pin)=>value?,
        };
        verified.gateway = Some(self.gateway);
        Ok(verified)
    }
}
