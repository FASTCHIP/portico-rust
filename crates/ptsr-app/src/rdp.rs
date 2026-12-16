//! Own exactly one graphical pane and one TCP connection throughout trust, login and display.
use crate::clipboard::{Bridge, Offered, Peer, System};
use crate::routing::{Expected, Lane, Op, Reply, SharedStore, cancelled, guard};
use anyhow::{Result, anyhow, bail};
use ptsr_model::rdp::DriveAccess;
use ptsr_model::rdp::reconnect::{Decision, Policy};
use ptsr_model::{Event, ProfileMeta, Protocol, SecretText, Stage, rdp::Screen};
use ptsr_profiles::{RDP_SHARE_DOS_NAME, Store};
use ptsr_rdp::{
    peer,
    session::{ClipboardSend, Desktop, Failure, Resize, Step},
};
use std::{
    net::{Shutdown, TcpStream},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    sync::mpsc,
    task::{self, JoinHandle},
    time::timeout,
};

// Interrupt the owning blocking read on close, timeout or task cancellation. No other pane knows its socket.
struct StopSocket(TcpStream);
impl StopSocket {
    fn interrupt(&self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}
impl Drop for StopSocket {
    fn drop(&mut self) {
        self.interrupt();
    }
}
// Recheck at each admission boundary, including after a prompt. A retry may
// lose permissions, but only a new explicit connection gets a fresh grant.
fn refresh_login(store: &Store, p: &mut ProfileMeta) -> Result<()> {
    let Some(saved) = store
        .snapshot()
        .profiles
        .into_iter()
        .find(|row| row.protocol == Protocol::Rdp && row.same_destination(p))
    else {
        bail!("Назначение RDP изменилось / RDP destination changed")
    };
    p.rdp_options.clipboard.to_remote &= saved.rdp_options.clipboard.to_remote;
    p.rdp_options.clipboard.to_local &= saved.rdp_options.clipboard.to_local;
    Ok(())
}
/// Monotonic per-pane requests, independent of the transient input queue.
#[derive(Default)]
pub(crate) struct Stops {
    pub text: std::sync::atomic::AtomicBool,
    pub drive: std::sync::atomic::AtomicBool,
}

/// One explicit connection, including all its automatic attempts. A missing
/// disk is a closed permission, not an instruction to fetch a new grant.
struct Login {
    profile: ProfileMeta,
    disk: Option<(std::path::PathBuf, DriveAccess)>,
    stops: Arc<Stops>,
}

impl Login {
    fn new(store: &Store, profile: ProfileMeta, stops: Arc<Stops>) -> Result<Self> {
        let disk = store.rdp_grant(&profile.id)?;
        Ok(Self {
            profile,
            disk,
            stops,
        })
    }

    fn refresh(&mut self, store: &Store) -> Result<()> {
        use DriveAccess::{ReadOnlyFolder, WritableFolder};
        refresh_login(store, &mut self.profile)?;
        if self.stops.drive.load(std::sync::atomic::Ordering::Acquire) {
            self.disk = None;
            return Ok(());
        }
        let saved = store.rdp_grant(&self.profile.id)?;
        self.disk = match (self.disk.take(), saved) {
            (Some((path, current)), Some((root, mode))) if path == root => match (current, mode) {
                (WritableFolder, ReadOnlyFolder) | (ReadOnlyFolder, WritableFolder) => {
                    Some((path, ReadOnlyFolder))
                }
                _ if current == mode => Some((path, current)),
                // A file and a folder never stand in for one another.
                _ => None,
            },
            _ => None,
        };
        Ok(())
    }
}

fn trusted(store: &Store, login: &mut Login, fp: &str) -> Result<()> {
    login.refresh(store)?;
    let p = &login.profile;
    if store.rdp_pin(&p.host, p.port)? != Some(fp) {
        bail!("Доверие к RDP изменилось / RDP trust changed")
    }
    Ok(())
}
fn alive(lane: &Lane) -> Result<()> {
    if *lane.stop.borrow() {
        bail!("Closed")
    }
    Ok(())
}
fn failure(lane: &Lane, f: Failure) -> anyhow::Error {
    anyhow!(match f {
        Failure::Credssp => lane.text(
            "Вход NLA не выполнен: проверьте учётную запись и разрешение NTLM.",
            "NLA login failed. Check the credentials and whether NTLM is allowed."
        ),
        Failure::Activation => lane.text(
            "Не удалось открыть рабочий стол RDP.",
            "RDP desktop activation failed."
        ),
        Failure::Graphics => lane.text(
            "Ошибка графики RDP или неподдерживаемый размер.",
            "RDP graphics failed or the desktop size is unsupported."
        ),
        Failure::Input => lane.text("Сервер не принял ввод RDP.", "RDP input failed."),
        Failure::Transport => lane.text("Соединение RDP прервано.", "RDP transport disconnected."),
    })
}
/// A pane message that must not rewrite the stage: the session is still alive.
fn tell(lane: &Lane, message: String) -> Result<()> {
    lane.bus.emit_blocking(
        Event::RdpMessage {
            pane: lane.id,
            message,
        },
        &lane.stop,
    )
}
/// The measured outcome of one profile's drive channel, for the page that owns
/// the grant. `folder` is the grant this session redirected, so the verdict
/// travels with the folder it was measured with. `None` state means the server
/// confirmed the channel; any other value is the channel's own state name, so
/// the page can show a refusal.
fn drive_outcome(
    lane: &Lane,
    profile: &str,
    folder: &std::path::Path,
    state: Option<&'static str>,
) -> Result<()> {
    lane.bus.emit_blocking(
        Event::RdpDrive {
            profile: profile.to_owned(),
            folder: folder.to_owned(),
            state: state.map(str::to_owned),
        },
        &lane.stop,
    )
}
/// Measured numbers of a live desktop, sent at most once per second.
fn report(lane: &Lane, reading: ptsr_model::rdp::metrics::Reading) -> Result<()> {
    lane.bus.emit_blocking(
        Event::RdpMetrics {
            pane: lane.id,
            reading,
        },
        &lane.stop,
    )
}
/// When to publish a reading: never before a frame arrived, and at most once per
/// period. Kept separate so the rule is testable without a server.
struct Cadence {
    meter: ptsr_model::rdp::metrics::Meter,
    next: Instant,
    period: Duration,
    /// Counted here as well so a caller can ask whether anything was published
    /// without recomputing a whole reading on every loop turn.
    frames: u64,
}
impl Cadence {
    fn new(period: Duration) -> Self {
        Self {
            meter: ptsr_model::rdp::metrics::Meter::new(),
            next: Instant::now() + period,
            period,
            frames: 0,
        }
    }
    fn sent(&mut self, at: Instant) {
        self.meter.input(at);
    }
    fn frame(&mut self, at: Instant) {
        self.frames += 1;
        self.meter.frame(at);
    }
    /// Whether the server's picture reached the pane at least once.
    fn seen_frame(&self) -> bool {
        self.frames > 0
    }
    /// The reading to publish now, if this moment is due and anything was seen.
    fn due(&mut self, at: Instant) -> Option<ptsr_model::rdp::metrics::Reading> {
        if at < self.next {
            return None;
        }
        let reading = self.meter.reading_at(at);
        // A pane that showed nothing yet has nothing to report, and the next
        // period is counted from a real report, not from an empty attempt.
        if reading.frames == 0 {
            return None;
        }
        self.next = at + self.period;
        Some(reading)
    }
}
/// What the pane is told about the redirected drive of this session.
///
/// The decision uses only two measured facts: the channel's own handshake state
/// and whether the server's picture reached the pane. A folder that was
/// configured but never confirmed by the server must never look like a shared
/// disk, and a session without a folder must say nothing at all.
#[derive(Default)]
struct DriveReport {
    attached: bool,
    unconfirmed: bool,
    live: Option<DriveAccess>,
}
/// One honest line about the drive, said at most once per session and per case.
enum DriveNotice {
    /// The handshake finished: the device is announced and served.
    Attached,
    /// A frame is on screen and the channel is still not ready after it.
    Unconfirmed(&'static str),
}
impl DriveReport {
    fn update_access(&mut self, state: Option<&str>, access: DriveAccess) -> bool {
        let current = (state == Some("ready")).then_some(access);
        std::mem::replace(&mut self.live, current) != current
    }
    /// `state` is `None` when no folder was chosen: nothing was advertised, so
    /// nothing is claimed. Any state other than `ready` after the first
    /// published frame is reported once, under the state's own name.
    fn observe(&mut self, frame_seen: bool, state: Option<&'static str>) -> Option<DriveNotice> {
        let state = state?;
        if state == "ready" {
            return (!std::mem::replace(&mut self.attached, true)).then_some(DriveNotice::Attached);
        }
        // Once the handshake finished, a later packet that restarts it is not
        // turned into a second claim: a reconnect builds a fresh report anyway.
        if self.attached || !frame_seen || self.unconfirmed {
            return None;
        }
        self.unconfirmed = true;
        Some(DriveNotice::Unconfirmed(state))
    }
}
/// The desktop can be active before Display Control opens. Hold only the latest
/// target for this login. Replacing it must not extend the wait indefinitely.
#[derive(Default)]
struct PendingResize {
    target: Option<((u16, u16), Instant)>,
    reported: bool,
}

impl PendingResize {
    fn replace(&mut self, width: u16, height: u16, now: Instant) {
        // A new decision after expiry gets its own window, even if the worker
        // was in a blocking read at the deadline. Allow for the 5 s UI cooldown.
        let deadline = match self.target {
            Some((_, deadline)) if now < deadline => deadline,
            _ => now + Duration::from_secs(10),
        };
        self.target = Some(((width, height), deadline));
    }

    fn flush(&mut self, desktop: &mut Desktop, lane: &Lane) -> Result<()> {
        let Some(((width, height), deadline)) = self.target else {
            return Ok(());
        };
        let result = match desktop.display_control_ready() {
            _ if Instant::now() >= deadline => Resize::Unavailable,
            Some(false) => return Ok(()),
            Some(true) => desktop.request_resize(width, height),
            None => Resize::Unavailable,
        };
        // Never replay a socket write, even on failure. Only a new frame
        // confirms the requested dimensions, not the result of this call.
        self.target = None;
        if self.reported {
            return Ok(());
        }
        let message = match result {
            Resize::Sent => return Ok(()),
            Resize::Unavailable => lane.text(
                "Не удалось отправить запрос размера через Display Control.",
                "Could not send the resize request over Display Control.",
            ),
            Resize::Invalid(error) => {
                lane.text(
                    "Запрос изменения размера отклонён: ",
                    "Resize request rejected: ",
                ) + &error.to_string()
            }
        };
        self.reported = true;
        tell(lane, message)
    }
}

/// Automatic attempts after an established link went away. Three tries with a
/// 1-2-4 second pause cover a network blip or a service restart and then stop:
/// a longer silent loop would hide the loss and burn the server's logins.
const ATTEMPTS: u32 = 3;
/// How one connection attempt ended.
enum End {
    /// The pane or the server closed the session on purpose.
    Closed,
    /// The established link went away by itself: a bounded retry is honest.
    Lost(anyhow::Error),
    /// Nothing a retry could fix: trust, credentials, activation, cancellation.
    Stop(anyhow::Error),
}
impl From<anyhow::Error> for End {
    fn from(error: anyhow::Error) -> Self {
        Self::Stop(error)
    }
}
/// A failure of a live desktop: only a lost transport is worth another attempt.
/// A rejected login or a broken activation would fail the same way again.
fn cut(lane: &Lane, error: Failure) -> End {
    match error {
        Failure::Transport => End::Lost(failure(lane, error)),
        _ => End::Stop(failure(lane, error)),
    }
}
async fn bounded<T: Send + 'static>(
    lane: &Lane,
    socket: &StopSocket,
    mut job: JoinHandle<T>,
    limit: Duration,
) -> Result<T> {
    let mut stop = lane.stop.clone();
    tokio::select! {biased;
     _=cancelled(&mut stop)=>{socket.interrupt();let _=job.await;bail!("Closed")},
     step=timeout(limit,&mut job)=>match step {Ok(out)=>out.map_err(|_|anyhow!("RDP worker stopped")),Err(_)=>{socket.interrupt();let _=job.await;bail!(lane.text("Время подключения RDP истекло.","RDP connection timed out."))}}
    }
}
impl Peer for Desktop {
    fn offer(&mut self, text: &str) -> Offered {
        match self.clipboard_offer(text) {
            ClipboardSend::Sent => Offered::Sent,
            ClipboardSend::Queued => Offered::Queued,
            ClipboardSend::Refused(refusal) => Offered::Refused(refusal.describe()),
            ClipboardSend::Unavailable => Offered::Unavailable,
        }
    }

    fn take(&mut self) -> Option<String> {
        self.clipboard_text()
    }
}

async fn credential(
    lane: &Lane,
    s: &SharedStore,
    login: &mut Login,
    fp: &str,
) -> Result<SecretText> {
    alive(lane)?;
    let stored = {
        let store = guard(s)?;
        trusted(&store, login, fp)?;
        alive(lane)?;
        let p = &login.profile;
        store.with_transport_password(&p.id, Protocol::Rdp, &p.host, p.port, &p.username, |v| {
            v.map(|pw| SecretText::new(pw.to_owned()))
        })?
    };
    let p = &login.profile;
    let secret = match stored {
        Some(secret) => secret,
        None => match lane
            .ask(
                Expected::PasswordOnly,
                Event::Password {
                    pane: lane.id,
                    label: format!("{}@{}:{} · NLA / NTLM", p.username, p.host, p.port),
                },
            )
            .await?
        {
            Reply::Password(secret) => secret,
            _ => bail!("Invalid RDP credential reply"),
        },
    };
    {
        let store = guard(s)?;
        trusted(&store, login, fp)?;
    }
    alive(lane)?;
    if secret.expose().is_empty() || secret.expose().len() > 64 * 1024 {
        bail!(lane.text(
            "Пароль RDP пуст или слишком длинный.",
            "RDP password empty or too long."
        ))
    }
    Ok(secret)
}
/// What the login may do with the disk of this profile, decided from the recorded
/// grant alone and always before the first socket byte leaves.
pub(crate) enum Admission {
    /// The profile may not connect at all: the folder it was allowed to share is gone.
    Refuse(&'static str),
    /// The login may proceed; the disk is offered only when a folder still exists.
    Login {
        share: Option<ptsr_rdp::session::rdpdr::Drive>,
    },
}

/// No grant is not a refusal: the profile logs in without a disk. A grant whose
/// folder is missing or is not a directory refuses the login, because silently
/// dropping the disk would hide that the shared folder is gone.
fn admit(granted: Option<std::path::PathBuf>, dos_name: &str) -> Admission {
    let Some(root) = granted else {
        return Admission::Login { share: None };
    };
    match ptsr_rdp::session::rdpdr::Drive::new(root, dos_name) {
        Ok(share) => Admission::Login { share: Some(share) },
        Err(_) => {
            Admission::Refuse("The RDP drive folder is unavailable. Choose the folder again.")
        }
    }
}

fn prepare_drive(lane: &Lane, login: &Login) -> Result<Option<ptsr_rdp::session::rdpdr::Drive>> {
    let share = match login.disk.clone() {
        Some((path, DriveAccess::SingleFile)) => {
            let drive = ptsr_rdp::session::rdpdr::Drive::single_file(path, RDP_SHARE_DOS_NAME)
                .map_err(|_| {
                    anyhow::anyhow!(lane.text(
                        "Файл для диска RDP недоступен. Выберите файл заново или отзовите доступ.",
                        "The RDP file is unavailable. Choose it again or revoke access."
                    ))
                })?;
            Some(drive)
        }
        Some((root, DriveAccess::ReadOnlyFolder)) => Some(
            ptsr_rdp::session::rdpdr::Drive::read_only_folder(root, RDP_SHARE_DOS_NAME).map_err(
                |_| {
                    anyhow::anyhow!(lane.text(
                        "Каталог для диска RDP недоступен. Выберите папку заново.",
                        "The RDP drive folder is unavailable. Choose the folder again."
                    ))
                },
            )?,
        ),
        folder @ (None | Some((_, DriveAccess::WritableFolder))) => {
            match admit(folder.map(|(root, _)| root), RDP_SHARE_DOS_NAME) {
                Admission::Login { share } => share,
                Admission::Refuse(message) => bail!(lane.text(
                    "Каталог для диска RDP недоступен. Выберите папку заново.",
                    message
                )),
            }
        }
    };
    // A writable drive canonicalizes its root on open. Do not follow a
    // replacement directory link to a different root than the one granted.
    if let (Some(drive), Some((root, DriveAccess::WritableFolder))) = (&share, &login.disk)
        && drive.root() != root
    {
        bail!(lane.text(
            "Путь к папке RDP изменился. Выберите папку заново.",
            "The RDP folder path changed. Choose the folder again."
        ));
    }
    Ok(share)
}

/// One connection attempt from the first byte to the last frame. Every attempt
/// is a brand-new TCP connection, a fresh certificate check and a fresh login:
/// a retry never reuses a socket.
async fn session(
    lane: &Lane,
    store: SharedStore,
    login: &mut Login,
    ops: Arc<Mutex<mpsc::Receiver<Op>>>,
    policy: &mut Policy,
    pcm: &crate::PcmFactory,
    grant: Option<crate::LoginGrant>,
) -> Result<End> {
    if login.profile.username.trim().is_empty() {
        bail!(lane.text(
            "Укажите пользователя в профиле RDP.",
            "Set a username in the RDP profile."
        ));
    }
    let prior = {
        let s = guard(&store)?;
        login.refresh(&s)?;
        let p = &login.profile;
        s.rdp_pin(&p.host, p.port)?.map(str::to_owned)
    };
    if login.disk.is_some() && matches!(grant, Some(crate::LoginGrant::Reader(_))) {
        bail!(lane.text(
            "Для виртуального считывателя нужен профиль без диска RDP.",
            "The virtual reader requires a profile without a redirected drive."
        ));
    }
    // Refuse a missing resource before opening a socket. Do not retain this
    // drive across prompts: its authority or the resource itself may change.
    prepare_drive(lane, login)?;
    let p = &login.profile;
    let mut stop = lane.stop.clone();
    let opened = tokio::select! {biased;_=cancelled(&mut stop)=>bail!("Closed"),result=timeout(Duration::from_secs(8),tokio::net::TcpStream::connect((p.host.as_str(),p.port)))=>result};
    // A refused or timed-out connect is exactly what a retry is for: the server
    // may be restoring the same port. It stays a lost link, not a hard failure.
    let stream = match opened.ok().and_then(Result::ok) {
        Some(stream) => stream,
        None => {
            return Ok(End::Lost(anyhow!(lane.text(
                "Не удалось соединиться с RDP-сервером.",
                "Could not connect to the RDP server."
            ))));
        }
    }
    .into_std()?;
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    let socket = StopSocket(stream.try_clone()?);
    let host = p.host.clone();
    let known = prior.clone();
    let warn_ip = !p.rdp_options.strict_name;
    let candidate = bounded(
        lane,
        &socket,
        task::spawn_blocking(move || peer::inspect_with_ip_warning(stream, host, known,warn_ip)),
        Duration::from_secs(18),
    )
    .await?
    .map_err(|e| {
        use ptsr_rdp::Error::*;
        anyhow!(match e {
            CertificateRejected(ref e) => match peer::CertIssue::classify(e) {
                peer::CertIssue::Name =>lane.text("Адрес подключения не указан в сертификате RDP (SAN). Укажите проверенное DNS-имя в поле «Удалённый хост» либо используйте сертификат с нужным IP. Пароль не отправлялся.","The RDP certificate does not cover the connection address (SAN). Set the verified DNS name in Remote host or use a certificate covering the IP. No password was sent."),
                peer::CertIssue::Expired =>lane.text("Срок действия сертификата RDP истёк. Проверьте часы и сертификат сервера. Пароль не отправлялся.","The RDP certificate has expired. Check the clock and server certificate. No password was sent."),
                peer::CertIssue::NotYetValid=>lane.text("Сертификат RDP ещё не вступил в силу. Проверьте часы и дату начала действия. Пароль не отправлялся.","The RDP certificate is not yet valid. Check the clock and validity dates. No password was sent."),
                peer::CertIssue::Changed=>lane.text("Сертификат RDP отличается от ранее закреплённого. Сверьте замену с администратором. Пароль не отправлялся.","The RDP certificate differs from the pinned certificate. Verify the change with the administrator. No password was sent."),
                peer::CertIssue::Other=>lane.text("Сертификат RDP не прошёл проверку подлинности. Проверьте цепочку, подпись и назначение сертификата. Пароль не отправлялся.","RDP certificate validation failed. Check the chain, signature and certificate usage. No password was sent."),
            },
            InvalidPin=>lane.text("Некорректное имя сервера или формат сертификата RDP. Пароль не отправлялся.","Invalid server name or RDP certificate encoding. No password was sent."),
            UnsupportedKey => lane.text(
                "Эта версия поддерживает сертификаты RDP с ключом RSA.",
                "This preview supports RSA RDP certificates."
            ),
            NlaRequired | ServerRefused(_) => lane.text(
                "Сервер не согласовал поддерживаемый режим NLA (HYBRID).",
                "The server did not negotiate the supported NLA mode (HYBRID)."
            ),
            _ => lane.text(
                "Не удалось проверить защищённое соединение RDP.",
                "Could not establish the verified RDP connection."
            ),
        })
    })?;
    alive(lane)?;
    let fp = candidate.fingerprint().to_owned();
    match &prior {
        Some(v) if v != &fp => bail!("RDP certificate changed"),
        Some(_) => {}
        None => {
            let ans = lane
                .ask(
                    Expected::Trust(fp.clone()),
                    Event::Trust {
                        name_mismatch: candidate.name_mismatch(),
                        pane: lane.id,
                        host: p.host.clone(),
                        port: p.port,
                        fingerprint: fp.clone(),
                    },
                )
                .await?;
            if !matches!(ans, Reply::Trust { accept: true, .. }) {
                bail!(lane.text(
                    "Сертификат RDP не принят. Вход отменён.",
                    "RDP certificate not trusted. Login cancelled."
                ));
            }
        }
    }
    alive(lane)?;
    let verified = candidate
        .approve(&fp)
        .map_err(|_| anyhow!("RDP certificate approval mismatch"))?;
    {
        let mut s = guard(&store)?;
        login.refresh(&s)?;
        let p = &login.profile;
        alive(lane)?;
        s.pin_rdp_leaf(&p.host, p.port, &fp)?;
    }
    lane.publish(lane.state(Stage::Authenticating, String::new()))
        .await?;
    let secret = credential(lane, &store, login, &fp).await?;
    let share = prepare_drive(lane, login)?;
    // This is the grant used by prepare_drive after all retry restrictions.
    // Never re-read the profile to describe an already running session.
    let mut disk = login.disk.clone();
    // Freeze the same permissions for channel negotiation and the local bridge.
    let mut p = login.profile.clone();
    let stops = login.stops.clone();
    if stops.text.load(std::sync::atomic::Ordering::Acquire) {
        p.rdp_options.clipboard = Default::default();
    }
    let clipboard = p.rdp_options.clipboard;
    use ptsr_rdp::session::{Audio, Rdpdr};
    let (device, audio) = match grant {
        Some(crate::LoginGrant::Reader(source)) => (Some(Rdpdr::reader(source)), None),
        Some(crate::LoginGrant::Printer(sink)) => {
            (Some(Rdpdr::printer_with_drive(sink, share)), None)
        }
        Some(crate::LoginGrant::Audio(audio)) => (share.map(Rdpdr::new), Some(audio)),
        None => (share.map(Rdpdr::new), pcm(lane.id, &p).map(Audio::Playback)),
    };
    let user = p.username;
    let cancel = lane.stop.clone();
    let login = task::spawn_blocking(move || {
        if *cancel.borrow() {
            return Err(Failure::Transport);
        }
        Desktop::login_with_devices(
            verified,
            &user,
            secret,
            p.resolution,
            p.rdp_options,
            device,
            audio,
        )
    });
    let mut desktop = bounded(lane, &socket, login, Duration::from_secs(25))
        .await?
        .map_err(|e| failure(lane, e))?;
    alive(lane)?;
    let screen = Screen::default();
    lane.connected().await?;
    // A login that reached the desktop resets the automatic retry budget.
    policy.settled();
    lane.publish(Event::RdpScreen {
        pane: lane.id,
        screen: screen.clone(),
    })
    .await?;
    // Report this login's policy even when no clipboard channel was requested.
    let pane = lane.id;
    let text_access = move |ready| Event::RdpTextAccess {
        pane,
        policy: clipboard,
        ready,
    };
    lane.publish(text_access(false)).await?;
    let own = lane.clone();
    let shared = ops;
    // The grant page is keyed by profile, not by pane: the same row it reads is
    // the row a session redirects.
    let profile = p.id.clone();
    let mut active = task::spawn_blocking(move || -> Result<End> {
        // The single input receiver is shared with the pane for the whole link:
        // input typed while reconnecting is dropped, never replayed after login.
        let mut ops = shared
            .lock()
            .map_err(|_| anyhow!("RDP input channel poisoned"))?;
        let mut resize = PendingResize::default();
        // The redirected disk is reported only from the channel's own handshake
        // state and from a frame that actually arrived: a session with no drive
        // never produces a claim, and a drive the server did not confirm is
        // named as not confirmed instead of being passed off as attached.
        let mut drive = DriveReport::default();
        // Clipboard text crosses the wire only while the profile allows it; the
        // local buffer is read at a fixed period, never per frame.
        let mut text_ready = false;
        let mut bridge = clipboard.advertised().then(|| Bridge::new(clipboard));
        let mut local = System;
        // Numbers come from events that happened: a published frame and a sent
        // input. Nothing here estimates what the server did not send.
        let mut cadence = Cadence::new(Duration::from_secs(1));
        loop {
            if *own.stop.borrow() {
                return Ok(End::Closed);
            }
            for _ in 0..8 {
                match ops.try_recv() {
                    Ok(Op::Rdp(events)) => {
                        if let Err(e) = desktop.input(&events) {
                            return Ok(cut(&own, e));
                        }
                        cadence.sent(Instant::now());
                    }
                    Ok(Op::RdpResize { width, height }) => {
                        // Display Control currently sends one monitor. Do not replace
                        // the fixed pair requested at login when the tab changes size.
                        if !p.rdp_options.dual_monitor {
                            resize.replace(width, height, Instant::now());
                        }
                    }
                    Ok(_) => bail!("Incorrect RDP input type"),
                    Err(mpsc::error::TryRecvError::Disconnected) => return Ok(End::Closed),
                    Err(mpsc::error::TryRecvError::Empty) => break,
                }
            }
            if *own.stop.borrow() {
                return Ok(End::Closed);
            }
            // The same worker dispatches all IRPs. Drop handles and stop reporting
            // the granted mode before acknowledging the cut to the pane.
            if disk.is_some() && stops.drive.load(std::sync::atomic::Ordering::Acquire) {
                if let Some(channel) = desktop.drive_channel() {
                    channel.stop_drive();
                }
                disk = None;
                own.bus
                    .emit_blocking(Event::RdpDriveAccess { pane, access: None }, &own.stop)?;
                tell(
                    &own,
                    own.text(
                        "Доступ к диску P: в этой панели отключён.",
                        "Drive P: access is off in this pane.",
                    ),
                )?;
            }
            // Serialize revocation with both protocol replies and local polling.
            // Never report "off" while an old offer can still be served.
            if bridge.is_some() && stops.text.load(std::sync::atomic::Ordering::Acquire) {
                if let Some(channel) = desktop.clipboard_channel() {
                    channel.stop_text();
                }
                bridge = None;
                own.bus.emit_blocking(
                    Event::RdpTextAccess {
                        pane,
                        policy: Default::default(),
                        ready: false,
                    },
                    &own.stop,
                )?;
            }
            resize.flush(&mut desktop, &own)?;
            let step = match desktop.advance(&screen) {
                Ok(step) => step,
                Err(e) => return Ok(cut(&own, e)),
            };
            match step {
                Step::Closed => return Ok(End::Closed),
                Step::Idle => {}
                Step::Updated => cadence.frame(Instant::now()),
            }
            if let Some(bridge) = &mut bridge {
                // Monitor Ready may arrive without a graphics update.
                let ready = desktop
                    .clipboard_channel()
                    .is_some_and(|c| c.channel().ready());
                if ready != text_ready {
                    own.bus.emit_blocking(text_access(ready), &own.stop)?;
                    text_ready = ready;
                }
                bridge.pump(&mut desktop, &mut local, Instant::now());
                if let Some(note) = bridge.take_notice() {
                    tell(&own, note)?;
                }
            }
            // The drive becomes usable only when its channel handshake finished.
            // Say that once; and if a picture is already on screen while the
            // channel is still not ready, say that instead, with the channel's
            // own state name. Nothing is inferred from the configured folder.
            let channel = desktop.drive_state();
            // Live access can disappear and return even within a single login.
            // Keep the profile's one-off history separate from these transitions.
            if let Some((folder, access)) = &disk {
                let changed = drive.update_access(channel, *access);
                if changed {
                    own.bus.emit_blocking(
                        Event::RdpDriveAccess {
                            pane: own.id,
                            access: drive.live,
                        },
                        &own.stop,
                    )?;
                }
                let notice = drive.observe(cadence.seen_frame(), channel);
                if changed && drive.live.is_some() {
                    tell(
                        &own,
                        own.text(
                            &format!("Диск {RDP_SHARE_DOS_NAME} подключён к сеансу."),
                            &format!("Drive {RDP_SHARE_DOS_NAME} is attached to the session."),
                        ),
                    )?;
                } else if changed || notice.is_some() {
                    let text = own.text(
                        "Сервер не подтвердил канал диска: ресурс в этом сеансе недоступен.",
                        "The server did not confirm the drive channel: the share is unavailable in this session.",
                    );
                    tell(&own, format!("{text} [{}]", channel.unwrap_or("offline")))?;
                }
                if let Some(notice) = notice {
                    let state = match notice {
                        DriveNotice::Attached => None,
                        DriveNotice::Unconfirmed(state) => Some(state),
                    };
                    drive_outcome(&own, &profile, folder, state)?;
                }
            }
            // A once-per-second report is enough for a human and keeps the bus quiet.
            if let Some(reading) = cadence.due(Instant::now()) {
                report(&own, reading)?;
            }
        }
    });
    // A cancel while the desktop runs is not a lost link: the pane asked for it.
    match tokio::select! {biased;
        _=cancelled(&mut stop)=>{socket.interrupt();let _=active.await;None},
        out=&mut active=>Some(out)
    } {
        None => Ok(End::Stop(anyhow!("Closed"))),
        Some(Err(_)) => Ok(End::Stop(anyhow!("RDP worker stopped"))),
        Some(Ok(end)) => end,
    }
}
/// Wait before a retry while staying answerable to the pane. Input typed during
/// the pause belongs to no session, so it is dropped here and never replayed
/// after the next login; a cancelled pane stops waiting at once.
async fn pause(lane: &Lane, wait: Duration) -> Result<bool> {
    let deadline = tokio::time::Instant::now() + wait;
    let mut stop = lane.stop.clone();
    tokio::select! {biased;
     _=cancelled(&mut stop)=>Ok(false),
     _=tokio::time::sleep_until(deadline)=>Ok(true)
    }
}
/// Own the pane for as long as it lives: connect, log in, show the desktop, and
/// after a lost link reconnect a bounded number of times with a growing pause.
/// Trust, credentials and activation are never retried — only a lost transport.
pub(crate) async fn run(
    lane: &Lane,
    store: SharedStore,
    p: ProfileMeta,
    ops: mpsc::Receiver<Op>,
    pcm: crate::PcmFactory,
    mut grant: Option<crate::LoginGrant>,
    stops: Arc<Stops>,
) -> Result<String> {
    let mut login = {
        let s = guard(&store)?;
        Login::new(&s, p, stops)?
    };
    let mut policy = Policy::new(ATTEMPTS);
    let ops = Arc::new(Mutex::new(ops));
    loop {
        match session(
            lane,
            store.clone(),
            &mut login,
            ops.clone(),
            &mut policy,
            &pcm,
            grant.take(),
        )
        .await
        {
            Ok(End::Closed) => {
                return Ok(lane.text("Соединение RDP закрыто.", "RDP connection closed."));
            }
            Ok(End::Stop(reason)) | Err(reason) => return Err(reason),
            Ok(End::Lost(reason)) => match policy.lost(Instant::now()) {
                Decision::GiveUp => {
                    return Err(anyhow!(
                        "{} {}",
                        reason,
                        lane.text(
                            "Автоматические попытки исчерпаны. Переподключитесь вручную.",
                            "Automatic attempts exhausted. Reconnect manually."
                        )
                    ));
                }
                Decision::Retry { after } => {
                    let attempt = policy.attempts();
                    lane.publish(lane.state(
                        Stage::Connecting,
                        format!(
                            "{} {}",
                            reason,
                            lane.text(
                                &format!(
                                    "Переподключение {attempt}/{ATTEMPTS} через {} с.",
                                    after.as_secs()
                                ),
                                &format!(
                                    "Reconnect {attempt}/{ATTEMPTS} in {} s.",
                                    after.as_secs()
                                ),
                            )
                        ),
                    ))
                    .await?;
                    if !pause(lane, after).await? {
                        return Ok(lane.text("Соединение RDP закрыто.", "RDP connection closed."));
                    }
                    // Anything typed while the link was down belongs to a session
                    // that no longer exists: it is dropped here so the next login
                    // cannot replay a keystroke meant for the dead desktop.
                    let dropped = discard(&ops);
                    if dropped > 0 {
                        lane.publish(lane.state(
                            Stage::Connecting,
                            format!(
                                "{} {}",
                                reason,
                                lane.text(
                                    &format!("Ввод за время паузы отброшен: {dropped}."),
                                    &format!(
                                        "Input typed while reconnecting was discarded: {dropped}."
                                    ),
                                )
                            ),
                        ))
                        .await?;
                    }
                }
            },
        }
    }
}
/// Drop input queued for a link that no longer exists: a keystroke meant
/// for the dead desktop must not be replayed into the next login. Returns
/// how many events were discarded so the pane can state the truth. Bounded,
/// so a flooding pane cannot stall the session loop.
fn discard(ops: &Arc<Mutex<mpsc::Receiver<Op>>>) -> usize {
    let Ok(mut inbox) = ops.lock() else {
        return 0;
    };
    let mut dropped = 0;
    while dropped < 4096 {
        match inbox.try_recv() {
            Ok(_) => dropped += 1,
            Err(_) => break,
        }
    }
    dropped
}
#[cfg(test)]
mod retry_tests {
    use super::*;
    use ptsr_model::Language;
    use std::sync::atomic::AtomicBool;
    use tokio::sync::watch;

    fn lane(stop: watch::Receiver<bool>) -> Lane {
        let (tx, _rx) = std::sync::mpsc::sync_channel(8);
        Lane {
            id: 1,
            lang: Language::Ru,
            bus: crate::routing::Bus(tx),
            stop,
            gate: Arc::new(Mutex::new(None)),
            connected_at: Arc::default(),
            ready: Arc::new(AtomicBool::new(false)),
        }
    }

    #[test]
    fn only_a_lost_transport_is_worth_another_attempt() {
        let (_halt, stop) = watch::channel(false);
        let lane = lane(stop);
        // A dropped socket can come back; a rejected login or activation cannot.
        assert!(matches!(cut(&lane, Failure::Transport), End::Lost(_)));
        for failure in [
            Failure::Credssp,
            Failure::Activation,
            Failure::Graphics,
            Failure::Input,
        ] {
            assert!(
                matches!(cut(&lane, failure), End::Stop(_)),
                "{failure:?} must not be retried"
            );
        }
    }

    #[tokio::test]
    async fn a_closed_pane_stops_waiting_at_once() {
        let (_halt, stop) = watch::channel(true);
        let lane = lane(stop);
        let started = Instant::now();
        let waited = pause(&lane, Duration::from_secs(5)).await.expect("no bus");
        assert!(!waited, "a closed pane never waits for a retry");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn a_close_that_arrives_during_the_pause_ends_it() {
        let (halt, stop) = watch::channel(false);
        let lane = lane(stop);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = halt.send(true);
        });
        let started = Instant::now();
        let waited = pause(&lane, Duration::from_secs(30)).await.expect("no bus");
        assert!(!waited, "the pane closed while waiting");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn a_zero_pause_returns_immediately_and_allows_the_retry() {
        let (_halt, stop) = watch::channel(false);
        let lane = lane(stop);
        assert!(pause(&lane, Duration::ZERO).await.expect("no bus"));
    }

    #[test]
    fn the_policy_and_the_loop_agree_on_the_budget() {
        // Three automatic attempts, then a hard stop: the same numbers the pane
        // announces, so the message cannot promise more tries than the loop makes.
        let mut policy = Policy::new(ATTEMPTS);
        let now = Instant::now();
        let mut t = now;
        let mut pauses = Vec::new();
        for _ in 0..ATTEMPTS {
            match policy.lost(t) {
                Decision::Retry { after } => {
                    pauses.push(after.as_secs());
                    t += after;
                }
                Decision::GiveUp => panic!("budget of {ATTEMPTS} gave up early"),
            }
        }
        assert_eq!(pauses, vec![1, 2, 4]);
        assert_eq!(policy.lost(t), Decision::GiveUp);
        assert!(!policy.waiting());
    }

    fn inbox(items: Vec<Op>) -> Arc<Mutex<mpsc::Receiver<Op>>> {
        let (tx, rx) = mpsc::channel(items.len() + 4);
        for item in items {
            tx.try_send(item).expect("channel has room");
        }
        Arc::new(Mutex::new(rx))
    }

    fn key(down: bool) -> Op {
        Op::Rdp(vec![ptsr_model::rdp::Input::Key {
            code: 30,
            extended: false,
            down,
        }])
    }

    #[test]
    fn input_typed_for_a_dead_session_is_dropped_and_counted() {
        let ops = inbox(vec![
            key(true),
            key(false),
            Op::RdpResize {
                width: 800,
                height: 600,
            },
        ]);
        assert_eq!(
            discard(&ops),
            3,
            "every event queued for the dead link is gone"
        );
        assert_eq!(discard(&ops), 0, "a second drain has nothing left to drop");
    }

    #[test]
    fn a_keystroke_that_arrives_after_the_drop_stays_in_the_inbox() {
        let (tx, rx) = mpsc::channel(8);
        let ops = Arc::new(Mutex::new(rx));
        tx.try_send(key(true)).expect("room");
        assert_eq!(discard(&ops), 1, "the stale keystroke is gone");
        tx.try_send(key(false)).expect("room");
        // The drop already happened: this keystroke belongs to the new session.
        let mut guard = ops.lock().expect("not poisoned");
        assert!(
            matches!(guard.try_recv(), Ok(Op::Rdp(_))),
            "a fresh keystroke must reach the next login, not be discarded"
        );
        assert!(guard.try_recv().is_err());
    }
}
#[cfg(test)]
mod cadence_tests {
    use super::Cadence;
    use std::time::{Duration, Instant};
    #[test]
    fn nothing_is_due_before_a_frame_or_before_the_period() {
        let period = Duration::from_secs(1);
        let start = Instant::now();
        let mut cadence = Cadence::new(period);
        assert!(cadence.due(start).is_none());
        assert!(cadence.due(start + Duration::from_millis(900)).is_none());
        // A second passed but no frame was ever published.
        assert!(cadence.due(start + Duration::from_millis(1_500)).is_none());
        cadence.frame(start + Duration::from_millis(1_600));
        let reading = cadence
            .due(start + Duration::from_millis(1_700))
            .expect("frames exist and the period passed");
        assert_eq!(reading.frames, 1);
        assert_eq!(reading.fps, None, "one frame cannot prove a rate");
        assert_eq!(reading.latency_ms, None, "no input was sent");
    }
    #[test]
    fn one_input_is_measured_once_and_reports_come_at_most_per_period() {
        let period = Duration::from_secs(1);
        let start = Instant::now();
        let mut cadence = Cadence::new(period);
        cadence.sent(start);
        cadence.frame(start + Duration::from_millis(40));
        let first = cadence
            .due(start + Duration::from_millis(1_100))
            .expect("due");
        assert_eq!(first.latency_ms, Some(40));
        assert_eq!(first.frames, 1);
        // The next call inside the same period reports nothing at all.
        cadence.frame(start + Duration::from_millis(1_200));
        assert!(cadence.due(start + Duration::from_millis(1_300)).is_none());
        let second = cadence
            .due(start + Duration::from_millis(2_200))
            .expect("due");
        assert_eq!(second.frames, 2);
        // The frame did not answer a new input, so the latency sample is unchanged.
        assert_eq!(second.latency_ms, Some(40));
    }
    #[test]
    fn idle_reports_expire_fps_without_losing_latency_or_frame_count() {
        let mut cadence = Cadence::new(Duration::from_secs(1));
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        cadence.sent(start);
        for ms in [40, 540, 1040, 1540] {
            cadence.frame(at(ms));
        }
        let live = cadence.due(at(2040)).unwrap();
        assert_eq!(live.fps, Some(2.0));
        assert_eq!(live.latency_ms, Some(40));
        assert!(cadence.due(at(2041)).is_none());
        let idle = cadence.due(at(3040)).unwrap();
        assert_eq!(idle.fps, None);
        assert_eq!(idle.frames, 4);
        assert_eq!(idle.latency_ms, live.latency_ms);
        for ms in [4000, 4500, 5000, 5500] {
            cadence.frame(at(ms));
        }
        let resumed = cadence.due(at(5500)).unwrap();
        assert_eq!(resumed.fps, Some(2.0));
        assert_eq!(resumed.frames, 8);
        assert_eq!(resumed.latency_ms, live.latency_ms);
    }

    #[test]
    fn a_frame_published_is_visible_to_the_drive_report() {
        let start = Instant::now();
        let mut cadence = Cadence::new(Duration::from_secs(1));
        assert!(!cadence.seen_frame(), "nothing was drawn yet");
        cadence.frame(start);
        assert!(cadence.seen_frame());
    }
}
#[cfg(test)]
mod drive_tests {
    use super::{DriveAccess, DriveNotice, DriveReport};

    #[test]
    fn live_drive_access_follows_handshake_even_after_historical_success() {
        let mut drive = DriveReport::default();
        let grant = DriveAccess::ReadOnlyFolder;
        let mut history = 0;
        for (state, changed, expected) in [
            (None, false, None),
            (Some("wait-announce"), false, None),
            (Some("ready"), true, Some(grant)),
            (Some("ready"), false, Some(grant)),
            (Some("wait-announce"), true, None),
            (Some("wait-capabilities"), false, None),
            (Some("ready"), true, Some(grant)),
            (None, true, None),
        ] {
            assert_eq!(drive.update_access(state, grant), changed);
            assert_eq!(drive.live, expected);
            if matches!(drive.observe(true, state), Some(DriveNotice::Attached)) {
                history += 1;
            }
        }
        assert_eq!(history, 1);
    }
    #[test]
    fn nothing_is_said_when_no_folder_was_configured() {
        let mut drive = DriveReport::default();
        assert!(drive.observe(false, None).is_none());
        assert!(drive.observe(true, None).is_none(), "no channel, no claim");
    }
    #[test]
    fn an_unready_channel_is_named_once_after_the_first_frame() {
        let mut drive = DriveReport::default();
        // The channel is announced but the handshake is still running: a pane
        // without a picture yet must stay silent.
        assert!(drive.observe(false, Some("wait-capabilities")).is_none());
        assert!(matches!(
            drive.observe(true, Some("wait-capabilities")),
            Some(DriveNotice::Unconfirmed("wait-capabilities"))
        ));
        assert!(
            drive.observe(true, Some("wait-capabilities")).is_none(),
            "the same state is not repeated every frame"
        );
    }
    #[test]
    fn a_ready_channel_is_announced_once_and_never_twice() {
        let mut drive = DriveReport::default();
        assert!(matches!(
            drive.observe(false, Some("ready")),
            Some(DriveNotice::Attached)
        ));
        assert!(drive.observe(true, Some("ready")).is_none());
        assert!(
            drive.observe(true, Some("wait-announce")).is_none(),
            "an already attached drive is not re-announced as unconfirmed"
        );
    }
    #[test]
    fn a_late_handshake_is_still_reported_as_attached() {
        let mut drive = DriveReport::default();
        assert!(matches!(
            drive.observe(true, Some("wait-announce")),
            Some(DriveNotice::Unconfirmed("wait-announce"))
        ));
        assert!(matches!(
            drive.observe(true, Some("ready")),
            Some(DriveNotice::Attached)
        ));
    }
}
#[cfg(test)]
mod admission_tests {
    use super::{Admission, RDP_SHARE_DOS_NAME, admit};
    use std::fs;
    use std::path::{Path, PathBuf};

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ptsr-admit-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_profile_without_consent_logs_in_without_a_disk() {
        // Default denial is about the disk, not about the login: no grant means the
        // session is allowed and simply offers no drive channel.
        assert!(matches!(
            admit(None, RDP_SHARE_DOS_NAME),
            Admission::Login { share: None }
        ));
    }

    #[test]
    fn a_granted_folder_that_still_exists_is_offered() {
        let dir = scratch("present");
        let canonical = fs::canonicalize(&dir).unwrap();
        match admit(Some(dir.clone()), RDP_SHARE_DOS_NAME) {
            Admission::Login { share: Some(drive) } => {
                assert_eq!(
                    drive.root(),
                    canonical.as_path(),
                    "the session redirects its own folder"
                );
            }
            _ => panic!("an existing folder must be offered, got a refusal"),
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_granted_folder_that_disappeared_refuses_the_login() {
        let dir = scratch("gone");
        fs::remove_dir_all(&dir).unwrap();
        assert!(!Path::new(&dir).exists());
        match admit(Some(dir), RDP_SHARE_DOS_NAME) {
            Admission::Refuse(_) => {}
            Admission::Login { .. } => {
                panic!("a vanished folder must refuse instead of quietly dropping the disk")
            }
        }
    }

    #[test]
    fn a_grant_that_points_at_a_file_refuses_the_login() {
        let dir = scratch("file");
        let file = dir.join("not-a-folder.txt");
        fs::write(&file, b"x").unwrap();
        assert!(matches!(
            admit(Some(file), RDP_SHARE_DOS_NAME),
            Admission::Refuse(_)
        ));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_refusal_is_what_a_silent_degrade_would_hide() {
        // Control for the two tests above: a variant that drops the disk instead of
        // refusing answers `Login { share: None }` for the very same vanished
        // folder, so the assertions above really do separate the two behaviours.
        fn silent(granted: Option<std::path::PathBuf>, dos_name: &str) -> Admission {
            match granted.and_then(|root| ptsr_rdp::session::rdpdr::Drive::new(root, dos_name).ok())
            {
                Some(share) => Admission::Login { share: Some(share) },
                None => Admission::Login { share: None },
            }
        }
        let dir = scratch("control");
        fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(
            silent(Some(dir.clone()), RDP_SHARE_DOS_NAME),
            Admission::Login { share: None }
        ));
        assert!(matches!(
            admit(Some(dir), RDP_SHARE_DOS_NAME),
            Admission::Refuse(_)
        ));
    }
}
#[cfg(test)]
mod entry_tests {
    //! The refusal belongs to the login itself, not to a helper tested beside it:
    //! these tests drive `session()` exactly as a pane does, with a real store, a
    //! real recorded grant and a real listening socket, and count the connections
    //! a server would actually see. The server side is the only synthetic part.
    use super::{Policy, session};
    use crate::routing::{Bus, Lane, Op, SharedStore};
    use ptsr_model::{Event, Language, PasswordChange, ProfileDraft, ProfileMeta, Protocol};
    use ptsr_profiles::Store;
    use std::{
        fs,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
            mpsc::sync_channel,
        },
        time::Duration,
    };
    use tokio::sync::{mpsc, watch};

    struct Stand {
        // The store keeps its files here; dropping the handle would leave the
        // grant unreadable in the middle of the login.
        _home: tempfile::TempDir,
        store: SharedStore,
        profile: ProfileMeta,
        attempts: Arc<AtomicUsize>,
        server: tokio::task::JoinHandle<()>,
    }

    impl Stand {
        /// A saved RDP profile with an explicit grant, a listener on its real port
        /// and a counter of the connections that reached that listener.
        async fn open(folder_kept: bool) -> Self {
            let home = tempfile::Builder::new()
                .prefix("ptsr-entry-")
                .tempdir()
                .unwrap();
            let chosen = home.path().join("chosen");
            fs::create_dir(&chosen).unwrap();
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let port = listener.local_addr().unwrap().port();
            let mut store = Store::open(home.path()).unwrap();
            let draft = ProfileDraft {
                icon: None,
                resolution: Default::default(),
                rdp_options: Default::default(),
                gateway: None,
                tags: Vec::new(),
                id: None,
                name: "Рабочий стол".into(),
                folder: "Сеансы".into(),
                protocol: Protocol::Rdp,
                host: "127.0.0.1".into(),
                port,
                username: "user".into(),
            };
            let profile = store.save_profile(draft, PasswordChange::Clear).unwrap();
            store.set_rdp_share(&profile.id, &chosen).unwrap();
            if !folder_kept {
                fs::remove_dir_all(&chosen).unwrap();
            }
            let attempts = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&attempts);
            let server = tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    counter.fetch_add(1, Ordering::SeqCst);
                    // Dropping it at once is what any other server would do; the
                    // test only needs the arrival counted.
                    drop(stream);
                }
            });
            Self {
                _home: home,
                store: Arc::new(Mutex::new(store)),
                profile,
                attempts,
                server,
            }
        }

        /// One attempt through the production entry point. `None` means the login
        /// never answered inside the bound, which is only expected when it really
        /// did reach the socket and waited for a server that stays silent.
        async fn attempt(&self) -> Option<Result<(), String>> {
            self.attempt_with(None).await
        }

        async fn attempt_with(
            &self,
            grant: Option<crate::LoginGrant>,
        ) -> Option<Result<(), String>> {
            let (halt, _stop) = watch::channel(false);
            let (bus, events) = sync_channel::<Event>(64);
            let lane = Lane {
                id: 1,
                lang: Language::Ru,
                bus: Bus(bus),
                stop: halt.subscribe(),
                gate: Arc::new(Mutex::new(None)),
                connected_at: Arc::default(),
                ready: Arc::new(AtomicBool::new(false)),
            };
            let (_input, inbox) = mpsc::channel::<Op>(4);
            let mut login = super::Login::new(
                &self.store.lock().unwrap(),
                self.profile.clone(),
                Arc::default(),
            )
            .unwrap();
            let mut policy = Policy::default();
            let silent: crate::PcmFactory = Arc::new(|_, _| None);
            let answer = tokio::time::timeout(
                Duration::from_secs(5),
                session(
                    &lane,
                    Arc::clone(&self.store),
                    &mut login,
                    Arc::new(Mutex::new(inbox)),
                    &mut policy,
                    &silent,
                    grant,
                ),
            )
            .await;
            drop(events);
            answer
                .ok()
                .map(|result| result.map(|_| ()).map_err(|e| e.to_string()))
        }

        fn arrivals(&self) -> usize {
            self.attempts.load(Ordering::SeqCst)
        }
    }

    impl Drop for Stand {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    #[tokio::test]
    async fn drive_retry_keeps_every_restriction_until_a_new_explicit_login() {
        use super::{DriveAccess::*, Login};
        let stand = Stand::open(true).await;
        let mut store = stand.store.lock().unwrap();
        let id = &stand.profile.id;
        let root = stand._home.path().join("chosen").canonicalize().unwrap();
        let fresh = |s: &Store| Login::new(s, stand.profile.clone(), Arc::default()).unwrap();
        let mut pane = fresh(&store);
        assert_eq!(pane.disk, Some((root.clone(), WritableFolder)));
        store.set_rdp_read_only_folder(id, &root).unwrap();
        pane.refresh(&store).unwrap();
        assert_eq!(pane.disk, Some((root.clone(), ReadOnlyFolder)));
        store.set_rdp_share(id, &root).unwrap();
        pane.refresh(&store).unwrap();
        assert_eq!(pane.disk, Some((root.clone(), ReadOnlyFolder)));
        let mut replacement = fresh(&store);
        assert_eq!(replacement.disk, Some((root.clone(), WritableFolder)));
        let other = stand._home.path().join("other");
        fs::create_dir(&other).unwrap();
        store.set_rdp_share(id, &other).unwrap();
        pane.refresh(&store).unwrap();
        assert!(pane.disk.is_none());
        store.clear_rdp_share(id).unwrap();
        replacement.refresh(&store).unwrap();
        let mut empty = fresh(&store);
        store.set_rdp_share(id, &root).unwrap();
        for login in [&mut pane, &mut replacement, &mut empty] {
            login.refresh(&store).unwrap();
            assert!(login.disk.is_none());
        }
        let mut directory = fresh(&store);
        fs::remove_dir(&root).unwrap();
        fs::write(&root, b"one").unwrap();
        store.set_rdp_file(id, &root).unwrap();
        directory.refresh(&store).unwrap();
        assert!(directory.disk.is_none());
        let mut file = fresh(&store);
        file.refresh(&store).unwrap();
        assert_eq!(file.disk, Some((root.clone(), SingleFile)));
        fs::remove_file(&root).unwrap();
        fs::create_dir(&root).unwrap();
        store.set_rdp_read_only_folder(id, &root).unwrap();
        file.refresh(&store).unwrap();
        assert!(file.disk.is_none());
    }

    #[tokio::test]
    async fn clipboard_retry_can_only_narrow_the_previous_login() {
        use ptsr_model::rdp::clipboard::Policy as Clip;
        let stand = Stand::open(true).await;
        let mut store = stand.store.lock().unwrap();
        let mut pane = stand.profile.clone();
        let mut draft = ProfileDraft {
            id: Some(pane.id.clone()),
            protocol: pane.protocol,
            host: pane.host.clone(),
            username: pane.username.clone(),
            port: pane.port,
            name: pane.name.clone(),
            folder: pane.folder.clone(),
            icon: None,
            tags: Vec::new(),
            gateway: None,
            resolution: pane.resolution,
            rdp_options: pane.rdp_options,
        };
        let both = Clip {
            to_local: true,
            to_remote: true,
        };
        let inbound = Clip {
            to_local: true,
            to_remote: false,
        };
        let outbound = Clip {
            to_local: false,
            to_remote: true,
        };
        pane.rdp_options.clipboard = both;
        for (saved, expected) in [
            (inbound, inbound),
            (outbound, Clip::default()),
            (both, Clip::default()),
        ] {
            draft.rdp_options.clipboard = saved;
            let mut fresh = store
                .save_profile(draft.clone(), PasswordChange::Keep)
                .unwrap();
            super::refresh_login(&store, &mut pane).unwrap();
            assert_eq!(pane.rdp_options.clipboard, expected);
            super::refresh_login(&store, &mut fresh).unwrap();
            assert_eq!(fresh.rdp_options.clipboard, saved);
        }
        pane.username.push('x');
        assert!(super::refresh_login(&store, &mut pane).is_err());
    }

    #[tokio::test]
    async fn a_vanished_folder_refuses_before_the_first_socket_byte() {
        let stand = Stand::open(false).await;
        let answer = stand
            .attempt()
            .await
            .expect("a refusal must not wait for a socket");
        let error = answer.expect_err("a vanished folder must refuse the login");
        assert!(
            error.contains("недоступен"),
            "the login refused for another reason: {error}"
        );
        // Give a connect that should never happen the time to arrive anyway.
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(
            stand.arrivals(),
            0,
            "the login opened a socket for a folder it had already refused"
        );
    }

    #[tokio::test]
    async fn print_once_respects_the_saved_folder_grant() {
        for kept in [true, false] {
            let stand = Stand::open(kept).await;
            let (tx, rx) = sync_channel(1);
            let printer = crate::LoginGrant::Printer(Box::new(crate::PrintOnce(Some(tx))));
            let result = stand.attempt_with(Some(printer)).await;
            if !kept {
                let error = result.unwrap().unwrap_err();
                assert!(error.contains("недоступен"), "{error}");
            }
            assert_eq!(stand.arrivals(), usize::from(kept), "kept={kept}");
            assert!(rx.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn a_login_that_may_proceed_really_reaches_the_server() {
        // The counter above is only evidence if the same harness sees a connection
        // when the folder is still there: the grant is read, the drive is built and
        // the first byte leaves. Anything the silent server answers later is not
        // this test's subject.
        let stand = Stand::open(true).await;
        let _ = stand.attempt().await;
        assert_eq!(
            stand.arrivals(),
            1,
            "a permitted login must dial exactly once through the same entry point"
        );
    }
}
