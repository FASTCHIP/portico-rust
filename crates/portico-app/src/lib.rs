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
use portico_model::command_queue::{
    self, COMMAND_CAPACITY, CommandReceiver, CommandSender, Delivery, MAX_PANES,
    RDP_INPUT_CANCELLED,
};
use portico_model::{Command, Event, PaneId, ProfileMeta, Protocol, Stage};
use portico_profiles::Store;
use portico_terminal::TerminalSize;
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
        .thread_name("portico-io")
        .build()?;
    let thread = thread::Builder::new()
        .name("portico-controller".into())
        .spawn(move || {
            drive(
                rt,
                commands,
                bus,
                Arc::new(Mutex::new(store)),
                forwards,
                layout,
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
    match portico_model::pins::encode(rows) {
        Some(record) => Event::RdpPins(Some(record)),
        None => Event::RdpPinsTooLarge,
    }
}
struct Route {
    ssh: bool,
    graphical: bool,
    tx: aq::Sender<Op>,
    halt: watch::Sender<bool>,
    ready: Arc<AtomicBool>,
    gate: Gate,
    task: JoinHandle<()>,
}
enum Requested {
    Local,
    Saved(String),
    Confirmed(ProfileMeta),
    Interactive(ProfileMeta),
    Agent(ProfileMeta),
}
impl Requested {
    fn resolve(self, profiles: Vec<ProfileMeta>) -> Result<Option<ProfileMeta>> {
        match self {
            Self::Local => Ok(None),
            Self::Saved(id) => {
                Ok(Some(profiles.into_iter().find(|p| p.id == id).context(
                    "Подключение не найдено / Profile no longer exists",
                )?))
            }
            Self::Confirmed(target) | Self::Interactive(target) | Self::Agent(target) => Ok(Some(
                profiles
                    .into_iter()
                    .find(|p| p.same_destination(&target))
                    .context("Назначение профиля изменилось / Profile destination changed")?,
            )),
        }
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
}
fn drive(
    rt: Runtime,
    commands: CommandReceiver,
    bus: Bus,
    store: SharedStore,
    forwards: Option<String>,
    layout: Option<String>,
) -> Result<()> {
    let mut app = Controller {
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
            let root = store.rdp_share(&profile)?;
            Ok((root, error))
        });
        self.bus.send(match result {
            Ok((root, error)) => Event::RdpShare {
                request,
                profile,
                root,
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
        use portico_model::SshLogin;
        let login = match &profile {
            Requested::Interactive(_) => SshLogin::Interactive,
            Requested::Agent(_) => SshLogin::Agent,
            _ => SshLogin::Standard,
        };
        let meta = profile.resolve(snap.profiles)?;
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
        let task = rt.spawn(async move {
            let end = match meta {
                Some(p) if p.protocol == Protocol::Rdp => rdp::run(&lane, store, p, ops).await,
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
                    let record = if matches!(&result, Err(portico_profiles::Error::ChangedOnDisk)) {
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
                use portico_profiles::Error;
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
                use portico_profiles::Error;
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
                        reply: portico_model::mux::Reply::Error(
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
                passphrase,
            } => answer(&self.route(pane)?.gate, Reply::KeyFile { path, passphrase }),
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
                let (mut result, snap) = {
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
                        Command::DeleteProfile(id) => s.delete_profile(&id),
                        Command::AddFolder(f) => s.add_folder(&f),
                        Command::SetFolderTags { path, tags } => s.set_folder_tags(&path, &tags),
                        Command::RenameFolder { path, name } => s.rename_folder(&path, &name),
                        Command::DeleteFolder { path } => s.delete_folder(&path),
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
                        Command::DeleteAccount(id) => s.remove_account(&id),
                        Command::PromoteProfile { id, name } => {
                            s.promote_profile(&id, name).map(|_| ())
                        }
                        _ => unreachable!("session commands handled above"),
                    };
                    (op.map_err(anyhow::Error::from), s.snapshot())
                };
                // Reconcile optimistic UI settings with disk even if a save was refused.
                if let Err(e) = &result {
                    self.bus.send(Event::Notice(e.to_string()))?;
                    result = Ok(());
                }
                self.bus.send(Event::Snapshot(snap))?;
                result
            }
        }
    }
}
