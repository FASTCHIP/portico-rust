use super::{Error, Result, Session, VerifiedConnection, control};
use russh::{Disconnect, client::KeyboardInteractiveAuthResponse as Response};
use std::{future::Future, time::Duration};
use tokio::time::timeout;
use zeroize::Zeroizing;

// Bound the entire conversation as well as each network exchange. No fallback or retries.
const INTERACTION_LIMIT: Duration = Duration::from_secs(180);
const MAX_ROUNDS: usize = 8;
const MAX_FIELDS: usize = 8;
const MAX_REPLY_BYTES: usize = 4096;

/// Untrusted server text. Never interpret as markup or as a request to read a saved secret.
/// No Debug impl: challenge contents do not belong in logs.
pub struct InteractiveRequest {
    pub title: String,
    pub instructions: String,
    pub fields: Vec<InteractiveField>,
}
pub struct InteractiveField {
    pub label: String,
    pub echo: bool,
}

fn displayable(s: &str, max: usize, multiline: bool) -> bool {
    s.len() <= max && s.chars().all(|c| {
        (!c.is_control() || (multiline && matches!(c, '\r' | '\n' | '\t')))
            && !matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
    })
}

impl VerifiedConnection {
    /// Call only following explicit user selection. Invokes `ask` once per valid, bounded round on
    /// this verified handle, including informational rounds with no fields. The callback must
    /// return one answer per field (an answer may be empty). Returning `Error::Cancelled` sends
    /// no response for that round.
    pub async fn authenticate_interactive<F, Fut>(
        mut self,
        user: &str,
        mut ask: F,
    ) -> Result<Session>
    where
        F: FnMut(InteractiveRequest) -> Fut,
        Fut: Future<Output = Result<Vec<Zeroizing<String>>>>,
    {
        if user.is_empty() || !displayable(user, 1024, false) || self.handle.is_closed() {
            return Err(Error::AuthenticationRejected);
        }
        let exchange = async {
            let mut state = control(
                "start interactive authentication",
                self.handle
                    .authenticate_keyboard_interactive_start(user, None),
            )
            .await?;
            let mut rounds = 0;
            loop {
                match state {
                    Response::Success => return Ok(()),
                    Response::Failure { .. } => return Err(Error::AuthenticationRejected),
                    Response::InfoRequest {
                        name,
                        instructions,
                        prompts,
                    } => {
                        rounds += 1;
                        if rounds > MAX_ROUNDS
                            || prompts.len() > MAX_FIELDS
                            || !displayable(&name, 256, false)
                            || !displayable(&instructions, 2048, true)
                            // RFC 4256 §3.2 permits zero prompts, but not an empty prompt.
                            || prompts
                                .iter()
                                .any(|p| p.prompt.is_empty() || !displayable(&p.prompt, 512, false))
                        {
                            return Err(Error::Limit("interactive challenge"));
                        }
                        let field_count = prompts.len();
                        let req = InteractiveRequest {
                            title: name,
                            instructions,
                            fields: prompts
                                .into_iter()
                                .map(|p| InteractiveField {
                                    label: p.prompt,
                                    echo: p.echo,
                                })
                                .collect(),
                        };
                        let answers = ask(req).await?;
                        if answers.len() != field_count
                            || answers.iter().any(|s| {
                                s.len() > MAX_REPLY_BYTES || s.chars().any(char::is_control)
                            })
                        {
                            return Err(Error::InvalidInteractiveReply);
                        }
                        // russh requires owned Strings. Transfer buffers rather than making plaintext copies.
                        let wire = answers
                            .into_iter()
                            .map(|mut a| std::mem::take(&mut *a))
                            .collect();
                        state = control(
                            "respond to interactive authentication",
                            self.handle.authenticate_keyboard_interactive_respond(wire),
                        )
                        .await?;
                    }
                }
            }
        };
        let result = timeout(INTERACTION_LIMIT, exchange)
            .await
            .unwrap_or(Err(Error::Timeout("interactive authentication")));
        if let Err(e) = result {
            let _ = timeout(
                Duration::from_secs(2),
                self.handle
                    .disconnect(Disconnect::ByApplication, "Authentication ended", "en"),
            )
            .await;
            return Err(e);
        }
        Ok(self.into_session())
    }
}
