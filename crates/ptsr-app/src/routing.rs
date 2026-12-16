use anyhow::{Result, anyhow, bail};
use ptsr_model::{Event, Language, PaneId, SecretText, Stage};
use ptsr_profiles::Store;
use ptsr_terminal::TerminalSize;
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, TrySendError},
    },
    time::Duration,
};
use tokio::sync::{oneshot, watch};

pub(crate) type SharedStore = Arc<Mutex<Store>>;
pub(crate) fn guard<T>(m: &Mutex<T>) -> Result<MutexGuard<'_, T>> {
    m.lock().map_err(|_| anyhow!("Internal state unavailable"))
}
const TICK: Duration = Duration::from_millis(5);
#[derive(Clone)]
pub(crate) struct Bus(pub SyncSender<Event>);
impl Bus {
    pub fn send(&self, event: Event) -> Result<()> {
        self.0.send(event).map_err(|_| anyhow!("Window closed"))
    }
    pub async fn emit(&self, event: Event, stop: &watch::Receiver<bool>) -> Result<()> {
        self.emit_checked(event, stop, None, || Ok(())).await
    }
    // Keep the validation guard through the nonblocking send, but never across a retry.
    async fn emit_checked<T>(
        &self,
        mut event: Event,
        stop: &watch::Receiver<bool>,
        gate: Option<&Gate>,
        check: impl Fn() -> Result<T>,
    ) -> Result<()> {
        loop {
            {
                let _validated = check()?;
                let stopped = stop.borrow();
                if *stopped {
                    bail!("Cancelled");
                }
                let mut pending = gate.map(|g| guard(g)).transpose()?;
                match self.0.try_send(event) {
                    Ok(()) => {
                        if let Some(request) = pending.as_mut().and_then(|g| g.as_mut()) {
                            request.published = true;
                        }
                        return Ok(());
                    }
                    Err(TrySendError::Full(e)) => event = e,
                    Err(TrySendError::Disconnected(_)) => bail!("Window closed"),
                }
            }
            tokio::time::sleep(TICK).await;
        }
    }
    pub fn emit_blocking(&self, mut event: Event, stop: &watch::Receiver<bool>) -> Result<()> {
        loop {
            if *stop.borrow() {
                bail!("Cancelled");
            }
            match self.0.try_send(event) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Full(e)) => event = e,
                Err(TrySendError::Disconnected(_)) => bail!("Window closed"),
            };
            std::thread::sleep(TICK);
        }
    }
}
pub(crate) enum FileOp {
    /// Start or stop the read-only host metrics poll of this pane.
    Watch(bool),
    /// Start or stop the local tunnel of this pane. `local` is the preferred
    /// loopback port; a busy port is refused, never replaced.
    Tunnel {
        remote_port: Option<u16>,
        local_port: Option<u16>,
    },
    /// Start or stop the loopback SOCKS5 proxy of this pane.
    Socks(bool),
    OpenText {
        doc: u64,
        path: String,
    },
    CheckText {
        doc: u64,
        text: SecretText,
    },
    SaveText {
        doc: u64,
        text: SecretText,
        encoding: ptsr_model::EditorEncoding,
    },
    ForgetText(u64),
    List {
        request: u64,
        path: String,
    },
    Upload {
        dir: String,
        local: PathBuf,
    },
    Download {
        dir: String,
        name: String,
        local: PathBuf,
    },
    /// Stop one transfer of this lane. It travels on a separate, unbounded
    /// channel: a cancel must never be dropped because the job queue is full,
    /// and it must still arrive while another transfer is running.
    Cancel(u64),
    Pause(u64, bool),
    Delete {
        dir: String,
        name: String,
        is_dir: bool,
    },
    /// Change permissions of one entry. `shown` is the mode the row displayed;
    /// `requested` holds only the nine permission bits.
    Chmod {
        dir: String,
        name: String,
        shown: u32,
        requested: u32,
    },
    /// Compare one remote directory with one local folder. Read-only on both
    /// sides: no staging file, no upload, no delete.
    Compare {
        request: u64,
        path: String,
        local: PathBuf,
    },
    /// Send the confirmed names of a comparison. Creates only: an existing
    /// remote entry is refused, nothing is overwritten or deleted.
    Sync {
        request: u64,
        path: String,
        local: PathBuf,
        names: Vec<String>,
    },
}
impl FileOp {
    pub fn error(&self, pane: PaneId, message: String) -> Event {
        match self {
            Self::Watch(_) => Event::Metrics {
                pane,
                state: ptsr_model::MetricsState::Ended,
            },
            Self::OpenText { doc, .. }
            | Self::CheckText { doc, .. }
            | Self::SaveText { doc, .. }
            | Self::ForgetText(doc) => Event::Editor {
                pane,
                doc: *doc,
                reply: ptsr_model::EditorReply::Failed(message),
            },
            Self::List { request, .. } => Event::DirectoryError {
                pane,
                request: *request,
                message,
            },
            Self::Compare { request, .. } => Event::CompareFailed {
                pane,
                request: *request,
                message,
            },
            Self::Sync { request, .. } => Event::SyncFailed {
                pane,
                request: *request,
                message,
            },
            _ => Event::Transfer { pane, message },
        }
    }
}
pub(crate) enum Op {
    Mux(u64, ptsr_model::mux::Request),
    Rdp(Vec<ptsr_model::rdp::Input>),
    /// Ask the Display Control channel to switch the remote desktop size.
    RdpResize {
        width: u16,
        height: u16,
    },
    Input(Vec<u8>),
    Resize(TerminalSize),
    File(FileOp),
}
pub(crate) enum Reply {
    Jump(ptsr_model::JumpStep, Option<String>, bool),
    Trust {
        fingerprint: String,
        accept: bool,
    },
    Password(SecretText),
    KeyFile {
        path: PathBuf,
        saved: Option<Box<ptsr_model::keys::KeyEntry>>,
        passphrase: Option<SecretText>,
    },
    Interactive {
        pane: PaneId,
        round: u64,
        answers: Vec<SecretText>,
    },
}
pub(crate) enum Expected {
    Jump(ptsr_model::JumpStep, Option<String>),
    Trust(String),
    Credential,
    PasswordOnly,
    Interactive {
        pane: PaneId,
        round: u64,
        count: usize,
    },
}
impl Expected {
    fn accepts(&self, reply: &Reply) -> bool {
        match (self, reply) {
            (Self::Jump(s, f), Reply::Jump(step, fp, _)) => s == step && f == fp,
            (Self::PasswordOnly, Reply::Password(_)) => true,
            (Self::Credential, Reply::Password(_) | Reply::KeyFile { .. }) => true,
            (Self::Trust(want), Reply::Trust { fingerprint, .. }) => fingerprint == want,
            (
                Self::Interactive { pane, round, count },
                Reply::Interactive {
                    pane: source,
                    round: reply_round,
                    answers,
                },
            ) => pane == source && round == reply_round && *count == answers.len(),
            _ => false,
        }
    }
}
pub(crate) struct Pending {
    expected: Expected,
    target: oneshot::Sender<Reply>,
    published: bool,
}
pub(crate) type Gate = Arc<Mutex<Option<Pending>>>;
pub(crate) fn answer(gate: &Gate, reply: Reply) -> Result<()> {
    let mut pending = guard(gate)?;
    if !pending
        .as_ref()
        .is_some_and(|request| request.published && request.expected.accepts(&reply))
    {
        bail!("No matching request in this tab");
    }
    pending
        .take()
        .expect("checked under lock")
        .target
        .send(reply)
        .map_err(|_| anyhow!("The request has ended"))
}
#[derive(Clone)]
pub(crate) struct Lane {
    pub id: PaneId,
    pub lang: Language,
    pub bus: Bus,
    pub stop: watch::Receiver<bool>,
    pub gate: Gate,
    pub ready: Arc<AtomicBool>,
    pub connected_at: Arc<std::sync::OnceLock<std::time::Instant>>,
}
impl Lane {
    pub fn text(&self, ru: &str, en: &str) -> String {
        self.lang.text(ru, en).to_owned()
    }
    pub fn state(&self, stage: Stage, message: String) -> Event {
        Event::State {
            pane: self.id,
            stage,
            message,
        }
    }
    pub async fn publish(&self, event: Event) -> Result<()> {
        self.bus.emit(event, &self.stop).await
    }
    pub async fn connected(&self) -> Result<()> {
        self.ready.store(true, Ordering::Release);
        let now = std::time::Instant::now();
        self.publish(self.state(Stage::Connected, String::new()))
            .await?;
        // Reconnecting the same pane must not restart its clock.
        self.connected_at.get_or_init(|| now);
        Ok(())
    }
    pub async fn ask(&self, expected: Expected, event: Event) -> Result<Reply> {
        self.ask_checked(expected, event, || Ok(())).await
    }
    pub async fn ask_checked<T>(
        &self,
        expected: Expected,
        event: Event,
        check: impl Fn() -> Result<T>,
    ) -> Result<Reply> {
        struct Clear(Gate);
        impl Drop for Clear {
            fn drop(&mut self) {
                if let Ok(mut g) = self.0.lock() {
                    g.take();
                }
            }
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = guard(&self.gate)?;
            if pending.is_some() {
                bail!("Request already pending");
            }
            *pending = Some(Pending {
                expected,
                target: tx,
                published: false,
            });
        }
        let _clear = Clear(self.gate.clone());
        self.bus
            .emit_checked(event, &self.stop, Some(&self.gate), check)
            .await?;
        let mut shutdown = self.stop.clone();
        tokio::select! {biased;_=cancelled(&mut shutdown)=>bail!("Cancelled"),r=tokio::time::timeout(Duration::from_secs(60),rx)=>Ok(r.map_err(|_|anyhow!(self.text("Время ответа истекло","Prompt timed out")))?.map_err(|_|anyhow!("Cancelled"))?)}
    }
}
pub(crate) async fn cancelled(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|b| *b).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_fingerprint_cannot_approve_another_jump_step() {
        use ptsr_model::JumpStep::*;
        let f = Some(String::from("same-fingerprint"));
        let target = Expected::Jump(TargetKey, f.clone());
        assert!(!target.accepts(&Reply::Jump(GatewayKey, f.clone(), true)));
        assert!(!target.accepts(&Reply::Jump(Continue, None, true)));
        assert!(!target.accepts(&Reply::Trust {
            fingerprint: f.clone().unwrap(),
            accept: true
        }));
        assert!(target.accepts(&Reply::Jump(TargetKey, f, true)));
    }
    fn response(pane: PaneId, round: u64, count: usize) -> Reply {
        Reply::Interactive {
            pane,
            round,
            answers: (0..count).map(|_| SecretText::new("test".into())).collect(),
        }
    }

    #[test]
    fn unpublished_mismatched_and_replayed_responses_cannot_consume_two_field_prompt() {
        let (target, mut received) = oneshot::channel();
        let gate = Arc::new(Mutex::new(Some(Pending {
            expected: Expected::Interactive {
                pane: 5,
                round: 7,
                count: 2,
            },
            target,
            published: false,
        })));
        assert!(answer(&gate, response(5, 7, 2)).is_err());
        gate.lock().unwrap().as_mut().unwrap().published = true;
        for r in [
            response(6, 7, 2),
            response(5, 8, 2),
            response(5, 7, 1),
            response(5, 7, 3),
        ] {
            assert!(answer(&gate, r).is_err());
        }
        assert!(matches!(
            received.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(answer(&gate, response(5, 7, 2)).is_ok());
        assert!(
            matches!(received.try_recv(), Ok(Reply::Interactive { answers, .. }) if answers.len() == 2)
        );
        assert!(answer(&gate, response(5, 7, 2)).is_err());
    }

    #[tokio::test]
    async fn blocked_event_is_revalidated_before_a_retry_can_publish_it() {
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        let bus = Bus(send);
        bus.send(Event::Notice("filler".into())).unwrap();
        let (_halt, stop) = watch::channel(false);
        let allowed = AtomicBool::new(true);
        let result = bus
            .emit_checked(
                Event::Notice("must not publish".into()),
                &stop,
                None,
                || {
                    if allowed.swap(false, Ordering::Relaxed) {
                        Ok(())
                    } else {
                        assert!(matches!(receive.try_recv(), Ok(Event::Notice(_))));
                        bail!("identity changed");
                    }
                },
            )
            .await;
        assert_eq!(result.unwrap_err().to_string(), "identity changed");
        assert!(receive.try_recv().is_err());
    }
}
