use super::{
    Endpoint, Error, HostCheck, HostPin, HostProbe, Link, Result, Session, VerifiedConnection,
    client, disconnect, probe_via, verified_via,
};
use tokio::sync::oneshot;

// Own the dedicated gateway until the inner transport is finished. Do not rely
// on dropping the russh handle to send a disconnect: channel streams can still
// hold senders while a rejected or cancelled handshake is winding down.
type Handle = client::Handle<HostCheck>;
pub(super) struct Gateway {
    first: Option<Handle>,
    second: Option<Handle>,
}
impl Gateway {
    fn handle(&self) -> &Handle {
        self.second
            .as_ref()
            .or(self.first.as_ref())
            .expect("live gateway")
    }
    // Transfer both handles before yielding: cancelling close detaches the
    // worker rather than abandoning the outer connection half way through.
    fn shutdown(&mut self) -> Option<tokio::task::JoinHandle<Result<()>>> {
        let rt = tokio::runtime::Handle::try_current().ok()?;
        let first = self.first.take()?;
        let second = self.second.take();
        Some(rt.spawn(async move {
            let inner = match second {
                Some(handle) => disconnect(handle).await,
                None => Ok(()),
            };
            inner.and(disconnect(first).await)
        }))
    }
    pub(super) async fn close(mut self) -> Result<()> {
        self.shutdown()
            .ok_or(Error::Cancelled)?
            .await
            .map_err(|_| Error::Cancelled)?
    }
}
impl Drop for Gateway {
    fn drop(&mut self) {
        drop(self.shutdown());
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
        let gateway = match session.gateway {
            None => Gateway {
                first: Some(session.handle),
                second: None,
            },
            Some(mut chain) if chain.second.is_none() => {
                chain.second = Some(session.handle);
                chain
            }
            Some(_) => return Err(Error::Limit("two SSH jumps")),
        };
        Ok(Self { gateway, target })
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
