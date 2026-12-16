//! In-process application controller. Only the trusted backend has access to the store or sockets.
mod clipboard;
mod interchange;
#[cfg(feature = "desktop")]
mod launch;
mod rdp;
mod routing;
mod socks_lane;
mod ssh;
mod terminals;
use anyhow::{Context, Result, anyhow, bail};
#[cfg(feature = "desktop")]
pub use launch::desktop_entry;
use ptsr_model::command_queue::{
    self, COMMAND_CAPACITY, CommandReceiver, CommandSender, Delivery, MAX_PANES,
    RDP_INPUT_CANCELLED,
};
use ptsr_model::{Command, Event, PaneId, ProfileMeta, Protocol, Stage};
use ptsr_profiles::Store;
use ptsr_terminal::TerminalSize;
use routing::{Bus, FileOp, Gate, Lane, Op, Reply, SharedStore, answer, guard};
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::Duration,
};
use tokio::{
    runtime::{Builder, Runtime},
    sync::{mpsc as aq, watch},
    task::JoinHandle,
};

pub struct Backend(thread::JoinHandle<Result<()>>);
impl Backend {
    /// Drop the window's command sender and event receiver before calling join.
    pub fn join(self) -> Result<()> {
        self.0
            .join()
            .map_err(|_| anyhow!("Application thread stopped unexpectedly"))?
    }
}
/// The application and its live sessions share exactly one process-exclusive native store.
pub fn start(profile_dir: &Path) -> Result<(CommandSender, Receiver<Event>, Backend)> {
    start_with_pcm(profile_dir, Arc::new(|_, _| None))
}

use ptsr_rdp::session::Audio;
pub use ptsr_rdp::session::{PcmBlock, PcmSink, PcmSource, PrintSink, ReaderSource, SourceState};

enum LoginGrant {
    Audio(Audio),
    Printer(Box<dyn PrintSink>),
    Reader(Box<dyn ReaderSource>),
}
struct RdpSetup {
    playback: PcmFactory,
    grant: Option<(PaneId, ProfileMeta, LoginGrant)>,
}

/// Grant a source only to the first connection, for this exact pane and target.
/// No device lookup, saved preference, or reuse on automatic reconnect.
pub fn start_with_audin(
    profile_dir: &Path,
    pane: PaneId,
    target: ProfileMeta,
    source: Box<dyn PcmSource>,
) -> Result<(CommandSender, Receiver<Event>, Backend)> {
    start_with_login_audio(profile_dir, pane, target, Audio::Input(source))
}

/// Bind both directions to one attempt on the exact pane and profile.
/// Neither endpoint is retained by the playback factory for reconnects.
pub fn start_with_duplex(
    profile_dir: &Path,
    pane: PaneId,
    target: ProfileMeta,
    source: Box<dyn PcmSource>,
    sink: Box<dyn PcmSink>,
) -> Result<(CommandSender, Receiver<Event>, Backend)> {
    start_with_login_audio(profile_dir, pane, target, Audio::Duplex { source, sink })
}

fn start_with_login_audio(
    profile_dir: &Path,
    pane: PaneId,
    target: ProfileMeta,
    audio: Audio,
) -> Result<(CommandSender, Receiver<Event>, Backend)> {
    start_with_setup(
        profile_dir,
        RdpSetup {
            playback: Arc::new(|_, _| None),
            grant: Some((pane, target, LoginGrant::Audio(audio))),
        },
    )
}

/// Expose one virtual reader name only for the first login on this pane and profile.
/// No cards, OS access or reuse on reconnect.
pub fn start_with_reader(
    profile_dir: &Path,
    pane: PaneId,
    target: ProfileMeta,
    source: Box<dyn ReaderSource>,
) -> Result<(CommandSender, Receiver<Event>, Backend)> {
    start_with_setup(
        profile_dir,
        RdpSetup {
            playback: Arc::new(|_, _| None),
            grant: Some((pane, target, LoginGrant::Reader(source))),
        },
    )
}

/// Grant one memory print job to the first login on this exact pane and profile.
/// No automatic reuse and no operating-system printer discovery.
pub fn start_with_printer(
    profile_dir: &Path,
    pane: PaneId,
    target: ProfileMeta,
    sink: Box<dyn PrintSink>,
) -> Result<(CommandSender, Receiver<Event>, Backend)> {
    start_with_setup(
        profile_dir,
        RdpSetup {
            playback: Arc::new(|_, _| None),
            grant: Some((pane, target, LoginGrant::Printer(sink))),
        },
    )
}

/// Return a new sink for this login only, or None to omit audio entirely.
pub type PcmFactory = Arc<dyn Fn(PaneId, &ProfileMeta) -> Option<Box<dyn PcmSink>> + Send + Sync>;

/// Controller with an explicit, per-login PCM consumer. Never opens an audio device.
pub fn start_with_pcm(
    profile_dir: &Path,
    pcm: PcmFactory,
) -> Result<(CommandSender, Receiver<Event>, Backend)> {
    start_with_setup(
        profile_dir,
        RdpSetup {
            playback: pcm,
            grant: None,
        },
    )
}
fn start_with_setup(
    profile_dir: &Path,
    rdp_setup: RdpSetup,
) -> Result<(CommandSender, Receiver<Event>, Backend)> {
    let store = Store::open(profile_dir)?;
    let (tx, commands) = command_queue::channel(COMMAND_CAPACITY);
    let (events, rx) = mpsc::sync_channel(128);
    let bus = Bus(events);
    bus.send(Event::Snapshot(store.snapshot()))?;
    let layout = store.layout_record();
    // An absent record arms saving. A failed read must not do so.
    if let Some(record) = &layout {
        bus.send(Event::Layout(record.clone()))?;
    } else {
        bus.send(Event::Notice(
            store
                .snapshot()
                .settings
                .language
                .text(
                    "Не удалось прочитать раскладку. Автосохранение раскладки отключено.",
                    "Cannot read the layout. Layout autosave is disabled.",
                )
                .into(),
        ))?;
    }
    // Retain the exact bytes shown to the UI, not a re-rendered rule list.
    let forwards = store.forward_record();
    bus.send(forward_reply(&forwards))?;
    // And for the saved key descriptions: same rule, same reason.
    bus.send(Event::Keys(store.keys()))?;
    let rt = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("ptsr-io")
        .build()?;
    let thread = thread::Builder::new()
        .name("ptsr-controller".into())
        .spawn(move || {
            drive(
                rt,
                commands,
                bus,
                Arc::new(Mutex::new(store)),
                forwards,
                layout,
                rdp_setup,
            )
        })?;
    Ok((tx, rx, Backend(thread)))
}
fn forward_reply(record: &Option<String>) -> Event {
    record
        .clone()
        .map_or(Event::ForwardsUnavailable, Event::Forwards)
}
fn pin_list(rows: &[(String, u16, String)]) -> Event {
    match ptsr_model::pins::encode(rows) {
        Some(record) => Event::RdpPins(Some(record)),
        None => Event::RdpPinsTooLarge,
    }
}
struct Route {
    ssh: bool,
    graphical: bool,
    stops: Arc<rdp::Stops>,
    tx: aq::Sender<Op>,
    halt: watch::Sender<bool>,
    ready: Arc<AtomicBool>,
    gate: Gate,
    task: JoinHandle<()>,
}
struct PrintOnce(Option<std::sync::mpsc::SyncSender<Vec<u8>>>);

impl PrintSink for PrintOnce {
    fn accept(&mut self, job: &[u8]) -> bool {
        self.0
            .take()
            .is_some_and(|tx| tx.try_send(job.to_vec()).is_ok())
    }
}

struct SoundCheck(ptsr_model::rdp::SoundFeed);

impl PcmSink for SoundCheck {
    fn consume(&mut self, block: PcmBlock<'_>) -> bool {
        let (frames, trailing) = block.data.as_chunks::<4>();
        if (block.sample_rate, block.channels, block.bits_per_sample) != (48_000, 2, 16)
            || !trailing.is_empty()
        {
            return false;
        }
        let mut left = 0;
        let mut right = 0;
        for &[l0, l1, r0, r1] in frames {
            left = left.max(i16::from_le_bytes([l0, l1]).unsigned_abs());
            right = right.max(i16::from_le_bytes([r0, r1]).unsigned_abs());
        }
        self.0.add(frames.len() as u64, left, right)
    }
}

enum Requested {
    RdpOnce(ProfileMeta, LoginGrant),
    Local,
    Saved(String),
    Confirmed(ProfileMeta),
    Interactive(ProfileMeta),
    Agent(ProfileMeta),
}
impl Requested {
    fn resolve(
        self,
        profiles: Vec<ProfileMeta>,
    ) -> Result<(Option<ProfileMeta>, Option<LoginGrant>)> {
        let mut grant = None;
        let profile = match self {
            Self::RdpOnce(target, once) => {
                grant = Some(once);
                profiles
                    .into_iter()
                    .find(|p| p.protocol == Protocol::Rdp && p == &target)
                    .context("Назначение RDP изменилось / RDP destination changed")?
            }
            Self::Local => return Ok((None, None)),
            Self::Saved(id) => profiles
                .into_iter()
                .find(|p| p.id == id)
                .context("Подключение не найдено / Profile no longer exists")?,
            Self::Confirmed(target) | Self::Interactive(target) | Self::Agent(target) => profiles
                .into_iter()
                .find(|p| p.same_destination(&target))
                .context("Назначение профиля изменилось / Profile destination changed")?,
        };
        Ok((Some(profile), grant))
    }
}
struct Controller {
    importer: interchange::Importer,
    panes: HashMap<PaneId, Route>,
    highest: PaneId,
    bus: Bus,
    store: SharedStore,
    forwards: Option<String>,
    layout: Option<String>,
    rdp_setup: RdpSetup,
}
fn drive(
    rt: Runtime,
    commands: CommandReceiver,
    bus: Bus,
    store: SharedStore,
    forwards: Option<String>,
    layout: Option<String>,
    rdp_setup: RdpSetup,
) -> Result<()> {
    let mut app = Controller {
        rdp_setup,
        forwards,
        layout,
        importer: interchange::Importer::default(),
        panes: HashMap::new(),
        highest: 0,
        bus,
        store,
    };
    loop {
        let next = commands.recv();
        let closing = match &next {
            Delivery::Shutdown => break,
            Delivery::Close { pane, .. } => Some(*pane),
            _ => None,
        };
        app.panes.retain(|&id, r| {
            if !r.task.is_finished() || closing == Some(id) {
                true
            } else {
                commands.retire(id);
                false
            }
        });
        let result = match next {
            Delivery::Shutdown => unreachable!(),
            Delivery::Close {
                pane,
                input_rejected,
            } => app.close(pane, input_rejected),
            Delivery::Command(command) => {
                let opening = command_queue::opening(&command);
                let result = app.command(&rt, command);
                if let Some(pane) = opening
                    && !app.panes.contains_key(&pane)
                {
                    commands.retire(pane);
                }
                result
            }
        };
        if let Err(err) = result
            && app.bus.send(Event::Notice(err.to_string())).is_err()
        {
            break;
        }
    }
    for r in app.panes.values() {
        r.halt.send_replace(true);
    }
    rt.block_on(async {
        let until = tokio::time::Instant::now() + Duration::from_secs(24);
        for (_, r) in app.panes.drain() {
            let mut task = r.task;
            if tokio::time::timeout_at(until, &mut task).await.is_err() {
                task.abort();
                let _ = task.await;
            }
        }
    });
    rt.shutdown_timeout(Duration::from_secs(2));
    Ok(())
}
impl Controller {
    // Distinguish a refused change with a verified value from a failed read.
    // Release the store lock before sending on the bounded event channel.
    fn share_reply(
        &self,
        request: u64,
        profile: String,
        change: impl FnOnce(&mut Store, &str) -> Result<()>,
    ) -> Result<()> {
        let result = guard(&self.store).and_then(|mut store| {
            let error = change(&mut store, &profile).err().map(|e| e.to_string());
            Ok((store.rdp_grant(&profile)?, error))
        });
        use ptsr_model::rdp::DriveAccess;
        self.bus.send(match result {
            Ok((Some((root, DriveAccess::ReadOnlyFolder)), error)) => Event::RdpReadOnlyFolder {
                request,
                profile,
                root,
                error,
            },
            Ok((Some((path, DriveAccess::SingleFile)), error)) => Event::RdpFileShare {
                request,
                profile,
                path,
                error,
            },
            Ok((grant, error)) => Event::RdpShare {
                request,
                profile,
                root: grant.map(|(root, _)| root),
                error,
            },
            Err(e) => Event::RdpShareUnavailable {
                request,
                profile,
                error: e.to_string(),
            },
        })
    }

    fn close(&self, id: PaneId, input_rejected: bool) -> Result<()> {
        if let Some(r) = self.panes.get(&id) {
            r.halt.send_replace(true);
            if let Ok(mut g) = r.gate.lock() {
                g.take();
            }
            let (stage, message) = if input_rejected {
                (
                    Stage::Failed,
                    format!("{} / {}", RDP_INPUT_CANCELLED.0, RDP_INPUT_CANCELLED.1),
                )
            } else {
                (Stage::Closed, String::new())
            };
            self.bus.send(Event::State {
                pane: id,
                stage,
                message,
            })?;
        }
        Ok(())
    }
    fn route(&self, id: PaneId) -> Result<&Route> {
        self.panes
            .get(&id)
            .filter(|r| !r.task.is_finished() && !*r.halt.borrow())
            .context("Вкладка уже закрыта / Tab closed")
    }
    fn input(&self, id: PaneId, op: Op) -> Result<()> {
        let r = self.route(id)?;
        if r.graphical != matches!(&op, Op::Rdp(_) | Op::RdpResize { .. }) {
            bail!("Неверный тип ввода / Wrong input type for this pane");
        }
        if !r.ready.load(Ordering::Acquire) {
            bail!("Вкладка не подключена / Tab not connected");
        }
        r.tx.try_send(op).map_err(|err| {
            // Never strand a pressed key after a graphical input overflow. Do not retry inputs.
            if r.graphical && matches!(err, aq::error::TrySendError::Full(_)) {
                r.halt.send_replace(true);
                let _ = self.bus.send(Event::State {
                    pane: id,
                    stage: Stage::Failed,
                    message: "Переполнение очереди ввода RDP / RDP input overflow".into(),
                });
            }
            match err {
                aq::error::TrySendError::Full(_) => anyhow!("Очередь вкладки занята / Tab is busy"),
                aq::error::TrySendError::Closed(_) => anyhow!("Вкладка уже закрыта / Tab closed"),
            }
        })
    }
    fn files(&self, id: PaneId, op: FileOp) -> Result<()> {
        let err = op.error(
            id,
            "Файловая панель недоступна или занята / File pane unavailable or busy".into(),
        );
        if self.input(id, Op::File(op)).is_err() {
            self.bus.send(err)?;
        }
        Ok(())
    }
    fn spawn(
        &mut self,
        rt: &Runtime,
        id: PaneId,
        profile: Requested,
        cols: u16,
        rows: u16,
    ) -> Result<()> {
        if id <= self.highest {
            bail!("Повторный идентификатор вкладки / Duplicate tab ID");
        }
        self.highest = id;
        let size = TerminalSize::new(cols, rows)?;
        if self.panes.len() >= MAX_PANES {
            bail!("Слишком много вкладок / Too many tabs");
        }
        let snap = guard(&self.store)?.snapshot();
        let lang = snap.settings.language;
        use ptsr_model::SshLogin;
        let login = match &profile {
            Requested::Interactive(_) => SshLogin::Interactive,
            Requested::Agent(_) => SshLogin::Agent,
            _ => SshLogin::Standard,
        };
        let (meta, explicit) = profile.resolve(snap.profiles)?;
        if login != SshLogin::Standard
            && !meta.as_ref().is_some_and(|p| p.protocol == Protocol::Ssh)
        {
            bail!(lang.text(
                "Этот способ входа доступен только для SSH.",
                "This login method is only available for SSH."
            ));
        }
        let ssh = meta.as_ref().is_some_and(|p| p.protocol == Protocol::Ssh);
        let graphical = meta.as_ref().is_some_and(|p| p.protocol == Protocol::Rdp);
        if graphical && self.panes.values().filter(|r| r.graphical).count() >= 4 {
            bail!(lang.text(
                "Одновременно доступны четыре RDP-вкладки.",
                "Four simultaneous RDP tabs are supported."
            ));
        }
        let (tx, ops) = aq::channel(32);
        let (halt, stop) = watch::channel(false);
        let gate = Arc::new(Mutex::new(None));
        let ready = Arc::new(AtomicBool::new(false));
        let lane = Lane {
            id,
            lang,
            bus: self.bus.clone(),
            stop,
            gate: gate.clone(),
            ready: ready.clone(),
            connected_at: Arc::default(),
        };
        let history = meta.as_ref().map(|p| (self.store.clone(), p.id.clone()));
        let store = self.store.clone();
        self.bus
            .send(lane.state(Stage::Connecting, String::new()))?;
        let pcm = self.rdp_setup.playback.clone();
        let grant = self
            .rdp_setup
            .grant
            .take()
            .and_then(|(pane, expected, grant)| {
                (pane == id && meta.as_ref() == Some(&expected)).then_some(grant)
            });
        let grant = explicit.or(grant);
        let stops = Arc::new(rdp::Stops::default());
        let worker_stops = stops.clone();
        let task = rt.spawn(async move {
            let end = match meta {
                Some(p) if p.protocol == Protocol::Rdp => {
                    rdp::run(&lane, store, p, ops, pcm, grant, worker_stops).await
                }
                Some(p) if p.protocol == Protocol::Ssh => {
                    ssh::run(&lane, store, p, login, size, ops).await
                }
                Some(p) => terminals::telnet(&lane, p, size, ops).await,
                None => terminals::local(&lane, size, ops).await,
            };
            lane.ready.store(false, Ordering::Release);
            if let Ok(mut g) = lane.gate.lock() {
                g.take();
            }
            // Exactly once per completed transport, including an explicit close
            // or application shutdown. Never wait for the UI while holding Store.
            if let (Some((book, profile)), Some(start)) = (history, lane.connected_at.get()) {
                let ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
                let saved = tokio::task::spawn_blocking(move || -> Result<()> {
                    guard(&book)?.record_session(&profile, ms)?;
                    Ok(())
                })
                .await;
                if !matches!(saved, Ok(Ok(()))) {
                    let _ = lane.bus.0.try_send(Event::Notice(lane.text(
                        "Не удалось сохранить длительность сеанса.",
                        "Could not save session duration.",
                    )));
                }
            }
            let (stage, message) = match end {
                Ok(m) => (Stage::Closed, m),
                Err(_) if *lane.stop.borrow() => (Stage::Closed, lane.text("Закрыто", "Closed")),
                Err(e) => (Stage::Failed, e.to_string()),
            };
            if !*lane.stop.borrow() {
                let _ = lane.publish(lane.state(stage, message)).await;
            }
        });
        self.panes.insert(
            id,
            Route {
                ssh,
                graphical,
                stops,
                tx,
                halt,
                ready,
                gate,
                task,
            },
        );
        Ok(())
    }
    fn opening(
        &mut self,
        rt: &Runtime,
        id: PaneId,
        p: Requested,
        cols: u16,
        rows: u16,
    ) -> Result<()> {
        if id <= self.highest {
            return Err(anyhow!(
                "Повторный идентификатор вкладки / Duplicate tab ID"
            ));
        }
        match self.spawn(rt, id, p, cols, rows) {
            Ok(()) => Ok(()),
            Err(e) => self.bus.send(Event::State {
                pane: id,
                stage: Stage::Failed,
                message: e.to_string(),
            }),
        }
    }
    fn command(&mut self, rt: &Runtime, c: Command) -> Result<()> {
        match c {
            Command::SaveKeys(text) => {
                let (result, record) = {
                    let mut store = guard(&self.store)?;
                    let result = store.save_keys(&text);
                    let record = if matches!(&result, Err(ptsr_profiles::Error::ChangedOnDisk)) {
                        None
                    } else {
                        store.keys()
                    };
                    (result, record)
                };
                if let Err(e) = result {
                    self.bus.send(Event::Notice(e.to_string()))?;
                }
                self.bus.send(Event::Keys(record))
            }
            Command::SaveLayout(text) => {
                use ptsr_profiles::Error;
                let result = guard(&self.store).and_then(|mut store| {
                    let expected = self.layout.as_deref().ok_or(Error::InvalidStore)?;
                    store.save_layout_checked(&text, expected)?;
                    if store.layout_record().as_deref() != Some(text.as_str()) {
                        return Err(Error::ChangedOnDisk.into());
                    }
                    Ok(())
                });
                if let Err(e) = &result {
                    self.bus.send(Event::Notice(e.to_string()))?;
                } else {
                    self.layout = Some(text);
                }
                self.bus.send(Event::LayoutSaved(result.is_ok()))
            }
            Command::SaveForwards(text) => {
                use ptsr_profiles::Error;
                let result = guard(&self.store).and_then(|mut store| {
                    let expected = self.forwards.as_deref().ok_or(Error::InvalidStore)?;
                    let saved = store.save_forwards_checked(&text, expected);
                    // Do not adopt a different (possibly auto-starting) rule
                    // from an external edit, even after a refused command.
                    let confirmed = if saved.is_ok() {
                        text.as_str()
                    } else {
                        expected
                    };
                    if matches!(saved, Err(Error::ChangedOnDisk))
                        || store.forward_record().as_deref() != Some(confirmed)
                    {
                        return Err(Error::ChangedOnDisk.into());
                    }
                    Ok(saved)
                });
                let error = match result {
                    Ok(Ok(())) => {
                        self.forwards = Some(text);
                        None
                    }
                    Ok(Err(e)) => Some(e.to_string()),
                    Err(e) => {
                        self.forwards = None;
                        Some(e.to_string())
                    }
                };
                if let Some(message) = error {
                    self.bus.send(Event::Notice(message))?;
                }
                self.bus.send(forward_reply(&self.forwards))
            }
            Command::ReadSecurityOverview { request } => {
                let overview = guard(&self.store)?.security_overview().ok();
                self.bus.send(Event::SecurityOverview { request, overview })
            }
            Command::RevokeRdpDrives { request, expected } => {
                let saved = guard(&self.store)?.revoke_rdp_drives(&expected).is_ok();
                self.bus.send(Event::RdpDrivesRevoked { request, saved })
            }
            Command::RevokeRdpText { request, expected } => {
                let (saved, snapshot) = {
                    let mut store = guard(&self.store)?;
                    let saved = store.revoke_rdp_text(&expected).is_ok();
                    (saved, store.snapshot())
                };
                self.bus.send(Event::Snapshot(snapshot))?;
                self.bus.send(Event::RdpTextRevoked { request, saved })
            }
            Command::ListDrafts => {
                let inventory = guard(&self.store)?.draft_inventory().ok();
                self.bus.send(Event::Drafts(inventory))
            }
            Command::RecoverDraft { name, destination } => {
                let saved = guard(&self.store)?
                    .recover_draft(&name, &destination)
                    .is_ok();
                self.bus.send(Event::DraftRecovered(saved))
            }
            Command::ListSshPins | Command::ForgetSshPin(_) => {
                let (rows, revoked) = {
                    let mut store = guard(&self.store)?;
                    let revoked = match c {
                        Command::ForgetSshPin(pin) => Some(
                            store
                                .forget_ssh_pin(&pin.host, pin.port, &pin.fingerprint)
                                .is_ok(),
                        ),
                        _ => None,
                    };
                    (store.ssh_pins(), revoked)
                };
                let rows = rows.ok().map(|rows| {
                    rows.into_iter()
                        .map(|(host, port, fingerprint)| ptsr_model::pins::Pin {
                            host,
                            port,
                            fingerprint,
                        })
                        .collect()
                });
                self.bus.send(Event::SshPins { rows, revoked })
            }
            Command::ListRdpPins => {
                let rows = guard(&self.store)?.rdp_pins();
                match rows {
                    Ok(rows) => self.bus.send(pin_list(&rows)),
                    Err(e) => {
                        self.bus.send(Event::Notice(e.to_string()))?;
                        self.bus.send(Event::RdpPins(None))
                    }
                }
            }
            Command::ForgetRdpPin {
                host,
                port,
                fingerprint,
            } => {
                // The store refuses a stale row, a missing row and a malformed
                // fingerprint on its own. The window only proposes; the record
                // that comes back is what the store holds now, so a refused
                // revoke re-renders the same rows instead of a stale list.
                let (result, record) = {
                    let mut store = guard(&self.store)?;
                    let result = store.forget_rdp_pin(&host, port, &fingerprint);
                    (result, store.rdp_pins())
                };
                if let Err(e) = result {
                    self.bus.send(Event::Notice(e.to_string()))?;
                }
                self.bus
                    .send(record.map_or(Event::RdpPins(None), |rows| pin_list(&rows)))
            }
            Command::RdpShareStatus { request, profile } => {
                self.share_reply(request, profile, |_, _| Ok(()))
            }
            Command::SetRdpShare {
                request,
                profile,
                root,
            } => self.share_reply(request, profile, |store, id| {
                // Re-selecting the same canonical folder must not rewrite the grant.
                match (std::fs::canonicalize(&root), store.rdp_share(id)) {
                    (Ok(picked), Ok(Some(kept))) if kept == picked => Ok(()),
                    _ => Ok(store.set_rdp_share(id, &root)?),
                }
            }),
            Command::SetRdpReadOnlyFolder {
                request,
                profile,
                root,
            } => self.share_reply(request, profile, |store, id| {
                Ok(store.set_rdp_read_only_folder(id, &root)?)
            }),
            Command::SetRdpFile {
                request,
                profile,
                path,
            } => self.share_reply(request, profile, |store, id| {
                Ok(store.set_rdp_file(id, &path)?)
            }),
            Command::ClearRdpShare { request, profile } => {
                self.share_reply(request, profile, |store, id| Ok(store.clear_rdp_share(id)?))
            }
            Command::Interchange(op) => self.importer.handle(rt, &self.bus, &self.store, op),
            Command::OpenLocal { pane, cols, rows } => {
                self.opening(rt, pane, Requested::Local, cols, rows)
            }
            Command::Connect {
                pane,
                profile,
                cols,
                rows,
            } => self.opening(rt, pane, Requested::Saved(profile), cols, rows),
            Command::ConnectChecked {
                pane,
                target,
                cols,
                rows,
            } => self.opening(rt, pane, Requested::Confirmed(target), cols, rows),
            Command::ConnectPrintOnce {
                pane,
                target,
                cols,
                rows,
                job,
            } => {
                let grant = LoginGrant::Printer(Box::new(PrintOnce(Some(job))));
                self.opening(rt, pane, Requested::RdpOnce(target, grant), cols, rows)
            }
            Command::ConnectSoundOnce {
                pane,
                target,
                cols,
                rows,
                feed,
            } => {
                let grant = LoginGrant::Audio(Audio::Playback(Box::new(SoundCheck(feed))));
                self.opening(rt, pane, Requested::RdpOnce(target, grant), cols, rows)
            }
            Command::ConnectAgent {
                pane,
                target,
                cols,
                rows,
            } => self.opening(rt, pane, Requested::Agent(target), cols, rows),
            Command::ConnectInteractive {
                pane,
                target,
                cols,
                rows,
            } => self.opening(rt, pane, Requested::Interactive(target), cols, rows),
            Command::Close(id) => self.close(id, false),
            Command::PlayMacro { pane, id } => {
                // Reject a dead/busy destination before unsealing any user-authored text.
                let route = self.route(pane)?;
                if route.graphical {
                    bail!(
                        "Терминальные макросы недоступны для RDP / Terminal macros cannot target RDP"
                    );
                }
                if !route.ready.load(Ordering::Acquire) {
                    bail!("Панель не подключена / Pane not connected");
                }
                let permit = route
                    .tx
                    .try_reserve()
                    .map_err(|_| anyhow!("Панель занята / Pane busy"))?;
                guard(&self.store)?.use_macro(&id, |body| {
                    let mut bytes = Vec::with_capacity(body.len() + 1);
                    for step in body.split('\n') {
                        bytes.extend_from_slice(step.as_bytes());
                        bytes.push(b'\r');
                    }
                    permit.send(Op::Input(bytes));
                })?;
                Ok(())
            }
            action @ (Command::StopRdpText { pane } | Command::StopRdpDrive { pane }) => {
                let route = self.route(pane)?;
                if !route.graphical {
                    bail!("Требуется панель RDP / RDP pane required");
                }
                // Unlike input, these requests survive the retry queue drain.
                // Only the worker reports a change in effective access.
                let stop = match action {
                    Command::StopRdpDrive { .. } => &route.stops.drive,
                    _ => &route.stops.text,
                };
                stop.store(true, Ordering::Release);
                Ok(())
            }
            Command::RdpInput { pane, events } => self.input(pane, Op::Rdp(events)),
            Command::RdpResize {
                pane,
                width,
                height,
            } => self.input(pane, Op::RdpResize { width, height }),
            Command::Mux {
                pane,
                epoch,
                request,
            } => {
                if !self.route(pane)?.ssh {
                    bail!("Только SSH / SSH only");
                }
                if self.input(pane, Op::Mux(epoch, request)).is_err() {
                    self.bus.send(Event::Mux {
                        pane,
                        epoch,
                        reply: ptsr_model::mux::Reply::Error(
                            "Очередь SSH занята / SSH queue busy".into(),
                        ),
                    })?;
                }
                Ok(())
            }
            Command::Input { pane, bytes } => self.input(pane, Op::Input(bytes)),
            Command::Resize { pane, cols, rows } => {
                let size = TerminalSize::new(cols, rows)?;
                let r = self.route(pane)?;
                if !r.graphical && r.ready.load(Ordering::Acquire) {
                    self.input(pane, Op::Resize(size))?;
                }
                Ok(())
            }
            Command::AnswerJump {
                pane,
                step,
                fingerprint,
                accept,
            } => answer(
                &self.route(pane)?.gate,
                Reply::Jump(step, fingerprint, accept),
            ),
            Command::AnswerTrust {
                pane,
                fingerprint,
                accept,
            } => answer(
                &self.route(pane)?.gate,
                Reply::Trust {
                    fingerprint,
                    accept,
                },
            ),
            Command::AnswerPassword {
                pane,
                answer: secret,
            } => answer(&self.route(pane)?.gate, Reply::Password(secret)),
            Command::AnswerKeyFile {
                pane,
                path,
                saved,
                passphrase,
            } => answer(
                &self.route(pane)?.gate,
                Reply::KeyFile {
                    path,
                    saved,
                    passphrase,
                },
            ),
            Command::AnswerInteractive {
                pane,
                round,
                answers,
            } => answer(
                &self.route(pane)?.gate,
                Reply::Interactive {
                    pane,
                    round,
                    answers,
                },
            ),
            Command::LocalTunnel {
                pane,
                remote_port,
                local_port,
            } => self.files(
                pane,
                FileOp::Tunnel {
                    remote_port,
                    local_port,
                },
            ),
            Command::SocksTunnel { pane, enable } => self.files(pane, FileOp::Socks(enable)),
            Command::WatchMetrics { pane, enable } => self.files(pane, FileOp::Watch(enable)),
            Command::ListDir {
                pane,
                request,
                path,
            } => self.files(pane, FileOp::List { request, path }),
            Command::OpenText { pane, doc, path } => {
                self.files(pane, FileOp::OpenText { doc, path })
            }
            Command::CheckText { pane, doc, text } => {
                self.files(pane, FileOp::CheckText { doc, text })
            }
            Command::SaveText {
                pane,
                doc,
                text,
                encoding,
            } => self.files(
                pane,
                FileOp::SaveText {
                    doc,
                    text,
                    encoding,
                },
            ),
            Command::ForgetText { pane, doc } => self.files(pane, FileOp::ForgetText(doc)),
            Command::Upload { pane, dir, local } => self.files(pane, FileOp::Upload { dir, local }),
            Command::Download {
                pane,
                dir,
                name,
                local,
            } => self.files(pane, FileOp::Download { dir, name, local }),
            Command::PauseTransfer {
                pane,
                transfer,
                paused,
            } => self.files(pane, FileOp::Pause(transfer, paused)),
            Command::CancelTransfer { pane, transfer } => {
                self.files(pane, FileOp::Cancel(transfer))
            }
            Command::Delete {
                pane,
                dir,
                name,
                is_dir,
            } => self.files(pane, FileOp::Delete { dir, name, is_dir }),
            Command::Chmod {
                pane,
                dir,
                name,
                shown,
                requested,
            } => self.files(
                pane,
                FileOp::Chmod {
                    dir,
                    name,
                    shown,
                    requested,
                },
            ),
            Command::CompareDirs {
                pane,
                request,
                path,
                local,
            } => self.files(
                pane,
                FileOp::Compare {
                    request,
                    path,
                    local,
                },
            ),
            Command::SyncLocal {
                pane,
                request,
                path,
                local,
                names,
            } => self.files(
                pane,
                FileOp::Sync {
                    request,
                    path,
                    local,
                    names,
                },
            ),
            c => {
                let (result, snap) = {
                    let mut s = guard(&self.store)?;
                    let op = match c {
                        Command::SaveMacro { name, body } => s.save_macro(name, body).map(|_| ()),
                        Command::DeleteMacro(id) => s.remove_macro(&id),
                        Command::SaveSettings(v) => s.save_settings(v),
                        Command::SaveProfile { draft, password } => {
                            s.save_profile(draft, password).map(|_| ())
                        }
                        Command::SaveGroup { drafts } => s.save_profiles(drafts).map(|_| ()),
                        Command::AddDynamicGroup(group) => s.add_dynamic_group(group),
                        Command::RemoveDynamicGroup(group) => s.remove_dynamic_group(&group),
                        Command::SetFavorite { id, enabled } => s.set_favorite(&id, enabled),
                        Command::DeleteProfile(expected) => s.delete_profile_checked(&expected),
                        Command::AddFolder(f) => s.add_folder(&f),
                        Command::SetFolderTags { path, tags } => s.set_folder_tags(&path, &tags),
                        Command::RenameFolder { path, name } => s.rename_folder(&path, &name),
                        Command::DeleteFolder { expected } => s.delete_folder_checked(&expected),
                        Command::MoveProfile { id, folder } => s.move_profile(&id, &folder),
                        Command::MoveFolder { path, parent } => s.move_folder(&path, &parent),
                        Command::DuplicateProfile(id) => s.duplicate_profile(&id).map(|_| ()),
                        Command::DuplicateFolder(path) => s.duplicate_folder(&path).map(|_| ()),
                        Command::CreateAccount {
                            name,
                            username,
                            password,
                        } => s.create_account(name, username, password).map(|_| ()),
                        Command::EditAccount {
                            id,
                            name,
                            username,
                            password,
                        } => s.edit_account(&id, name, username, password).map(|_| ()),
                        Command::DeleteAccount(expected) => s.remove_account_checked(&expected),
                        Command::PromoteProfile { id, name } => {
                            s.promote_profile(&id, name).map(|_| ())
                        }
                        _ => unreachable!("session commands handled above"),
                    };
                    (op, s.snapshot())
                };
                // Reconcile optimistic UI settings with disk even if a save was refused.
                if let Err(e) = result {
                    let message = match e {
                        ptsr_profiles::Error::DeleteTargetChanged => {
                            snap.settings.language.deletion_refused().to_owned()
                        }
                        ptsr_profiles::Error::RdpTextSharingActive => {
                            snap.settings.language.rdp_text_change_refused().to_owned()
                        }
                        ptsr_profiles::Error::RdpShareActive => snap
                            .settings
                            .language
                            .text(
                                "Не сохранено. Сначала отзовите доступ в разделе «Локальная папка» профиля RDP.",
                                "Not saved. Revoke access under Local folder in the RDP profile first.",
                            )
                            .to_owned(),
                        other => other.to_string(),
                    };
                    self.bus.send(Event::Notice(message))?;
                }
                self.bus.send(Event::Snapshot(snap))?;
                Ok(())
            }
        }
    }
}
