//! Local signing only: no forwarding, identity guessing or fallback.
use super::{Error, Result, Session, VerifiedConnection, control};
use russh::keys::agent::{AgentIdentity, client::AgentClient};
use russh::keys::{HashAlg, PublicKey};
use tokio::io::{AsyncRead, AsyncWrite};

struct CheckedSigner<S: AsyncRead + AsyncWrite, F> {
    client: AgentClient<S>,
    key: PublicKey,
    approved: F,
    requested: bool,
}

impl<S, F> russh::Signer for CheckedSigner<S, F>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
    F: Fn() -> bool + Send,
{
    type Error = russh::AgentAuthError;

    async fn auth_sign(
        &mut self,
        key: &AgentIdentity,
        hash: Option<HashAlg>,
        data: Vec<u8>,
    ) -> std::result::Result<Vec<u8>, Self::Error> {
        // Recheck the live pin after the server's public-key challenge. Do
        // not hold a store lock while waiting for the local agent to reply.
        if self.requested
            || !matches!(key, AgentIdentity::PublicKey { key, .. } if key.key_data() == self.key.key_data())
            || !(self.approved)()
        {
            return Err(russh::keys::Error::AgentFailure.into());
        }
        self.requested = true;
        self.client
            .sign_request(key, hash, data)
            .await
            .map_err(Into::into)
    }
}

impl VerifiedConnection {
    /// A local agent is opened only on explicit request, after host verification.
    pub async fn authenticate_agent(
        self,
        username: &str,
        approved: impl Fn() -> bool + Send,
    ) -> Result<Session> {
        #[cfg(windows)]
        let open = || AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent");
        #[cfg(unix)]
        let open = AgentClient::connect_env;
        #[cfg(any(unix, windows))]
        return self.authenticate_agent_with(username, approved, open).await;
        #[cfg(not(any(unix, windows)))]
        Err(Error::AgentUnavailable)
    }

    /// The opener supplies only a local agent transport, never an identity
    /// or a private key. A disposable in-memory peer uses the same path.
    pub async fn authenticate_agent_with<S, Fut>(
        mut self,
        username: &str,
        approved: impl Fn() -> bool + Send,
        open: impl FnOnce() -> Fut,
    ) -> Result<Session>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
        Fut: Future<Output = std::result::Result<AgentClient<S>, russh::keys::Error>>,
    {
        if username.is_empty() || username.len() > 1024 || username.chars().any(char::is_control) {
            return Err(Error::AuthenticationRejected);
        }
        if self.handle.is_closed() || !approved() {
            return Err(Error::Cancelled);
        }
        control("SSH agent authentication", async {
            let mut client = open().await.map_err(|_| Error::AgentUnavailable)?;
            let identities = client
                .request_identities()
                .await
                .map_err(|_| Error::AgentUnavailable)?;
            let [AgentIdentity::PublicKey { key, .. }] = identities.as_slice() else {
                return Err(Error::AgentIdentityRequired);
            };
            let hash = if key.algorithm().is_rsa() {
                Some(
                    self.handle
                        .best_supported_rsa_hash()
                        .await?
                        .flatten()
                        .ok_or(Error::AuthenticationRejected)?,
                )
            } else {
                None
            };
            if !approved() {
                return Err(Error::Cancelled);
            }
            let mut signer = CheckedSigner {
                client,
                key: key.clone(),
                approved,
                requested: false,
            };
            let response = self
                .handle
                .authenticate_publickey_with(username, key.clone(), hash, &mut signer)
                .await
                .map_err(|_| Error::AgentUnavailable)?;
            if !response.success() || !signer.requested {
                return Err(Error::AuthenticationRejected);
            }
            Ok(self.into_session())
        })
        .await
    }
}
