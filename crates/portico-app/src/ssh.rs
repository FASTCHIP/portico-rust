//! Session-lifetime binding between the desktop commands, protected store and SSH transport.
use crate::routing::{Expected, FileOp, Lane, Op, Reply, SharedStore, cancelled, guard};
use crate::socks_lane;
use anyhow::{Context, Result, anyhow, bail};
use portico_model::JumpStep;
use portico_model::{Entry, Event, ProfileMeta, Protocol, SecretText, Stage};
use portico_profiles::Store;
use portico_ssh::{
    Credential, Endpoint, Error, InteractiveRequest, Pty, PtyEvent, Session, TransferLimits,
    TransferSession, connect_verified, probe_host_key, validate_basename,
};
use portico_terminal::TerminalSize;
use std::{
    path::Path,
    sync::{
        Arc, MutexGuard, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, watch};

fn from_ssh(lane: &Lane, e: Error) -> anyhow::Error {
    use Error::*;
    anyhow!(match e {
        HostKeyMismatch { .. } | WrongPinEndpoint { .. } => lane.text(
            "Ключ SSH-сервера изменился. Вход запрещён.",
            "SSH host key changed; login refused."
        ),
        AuthenticationRejected => lane.text(
            "Сервер отклонил учётные данные.",
            "The server rejected the selected credential."
        ),
        Timeout(_) => lane.text(
            "Истекло время ожидания сервера.",
            "The server operation timed out."
        ),
        EntryChanged => lane.text(
            "Объект на сервере изменился или имеет другой тип. Удаление отменено.",
            "The entry changed or has another type. Nothing was deleted."
        ),
        DestinationExists => lane.text(
            "Файл назначения уже существует; он не изменён.",
            "Destination already exists; it was not changed."
        ),
        Conflict | MissingSource => lane.text(
            "Конфликт: файл изменён или удалён. Оригинал не перезаписан.",
            "Conflict: source changed or was deleted. Original not overwritten."
        ),
        ReplaceUnsupported => lane.text(
            "Сервер не поддерживает атомарную замену. Оригинал не изменён.",
            "Server does not support atomic replacement. Original unchanged."
        ),
        NotReplaceable | StageNotPrivate | StageUnconfirmed => lane.text(
            "Не удалось подтвердить содержимое, владельца или права. Оригинал не изменён.",
            "Could not verify contents, owner or permissions. Original unchanged."
        ),
        NotText => lane.text("Файл не является текстом UTF-8.", "File is not UTF-8 text."),
        InvalidBasename | InvalidRemotePath | NotAFile => lane.text(
            "Недопустимый путь или имя файла.",
            "Invalid file name or path."
        ),
        Limit(_) => lane.text("Превышено ограничение ресурса.", "Resource limit exceeded."),
        PublishUnconfirmed(_) => lane.text(
            "Сервер не подтвердил переименование. Сверьте каталог перед повтором.",
            "Publication was not confirmed. Check the directory before retrying."
        ),
        Cleanup { .. } => lane.text(
            "Не удалось подтвердить очистку временного файла.",
            "Staging file cleanup could not be confirmed."
        ),
        Key(_) => lane.text(
            "Не удалось прочитать выбранный ключ.",
            "The selected SSH key could not be decoded."
        ),
        Cancelled => lane.text("Отменено.", "Cancelled."),
        _ => lane.text(
            "Не удалось выполнить операцию SSH/SFTP.",
            "The SSH/SFTP operation failed."
        ),
    })
}
fn live_profile(store: &Store, p: &ProfileMeta) -> Result<()> {
    if !store.snapshot().profiles.iter().any(|v| {
        v.gateway == p.gateway
            && v.id == p.id
            && v.host == p.host
            && v.port == p.port
            && v.username == p.username
            && v.protocol == Protocol::Ssh
    }) {
        bail!("Назначение подключения изменилось / Profile identity changed");
    }
    Ok(())
}
fn verified_identity(store: &Store, p: &ProfileMeta, fp: &str) -> Result<()> {
    live_profile(store, p)?;
    if store.ssh_pin(&p.host, p.port)? != Some(fp) {
        bail!("Доверие к серверу изменилось / Host trust changed");
    }
    Ok(())
}
fn user_local_file(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)|Prefix::VerbatimDisk(_)))
            && path.is_absolute()
    }
    #[cfg(not(windows))]
    {
        path.is_absolute()
    }
}
async fn credentials(
    lane: &Lane,
    store: &SharedStore,
    p: &ProfileMeta,
    fp: &str,
) -> Result<Credential> {
    if *lane.stop.borrow() {
        bail!("Cancelled");
    }
    let saved = {
        let s = guard(store)?;
        verified_identity(&s, p, fp)?;
        s.with_transport_password(&p.id, Protocol::Ssh, &p.host, p.port, &p.username, |pw| {
            pw.map(Credential::password)
        })?
    };
    if *lane.stop.borrow() {
        bail!("Cancelled");
    }
    if let Some(c) = saved {
        return Ok(c);
    }
    let input = lane
        .ask(
            Expected::Credential,
            Event::Password {
                pane: lane.id,
                label: format!("{}@{}:{}", p.username, p.host, p.port),
            },
        )
        .await?;
    {
        let s = guard(store)?;
        verified_identity(&s, p, fp)?;
    }
    if *lane.stop.borrow() {
        bail!("Cancelled");
    }
    match input {
        Reply::Password(secret)
            if !secret.expose().is_empty() && secret.expose().len() <= 64 * 1024 =>
        {
            Ok(Credential::Password(secret.into_zeroizing()))
        }
        Reply::KeyFile { path, passphrase }
            if user_local_file(&path)
                && passphrase
                    .as_ref()
                    .is_none_or(|s| s.expose().len() <= 64 * 1024) =>
        {
            Ok(Credential::KeyFile {
                path,
                passphrase: passphrase.map(|s| s.into_zeroizing()),
            })
        }
        _ => bail!(lane.text(
            "Неверный ответ на запрос учётных данных",
            "Invalid response to credential request"
        )),
    }
}
fn checked_pin<'a>(
    store: &'a SharedStore,
    p: &ProfileMeta,
    fp: &str,
) -> Result<MutexGuard<'a, Store>> {
    let s = guard(store)?;
    verified_identity(&s, p, fp)?;
    Ok(s)
}

async fn interactive_answers(
    lane: &Lane,
    store: &SharedStore,
    p: &ProfileMeta,
    fp: &str,
    request: InteractiveRequest,
) -> Result<Vec<SecretText>> {
    // Never give simultaneous panes interchangeable round identifiers.
    static NEXT_ROUND: AtomicU64 = AtomicU64::new(1);
    let mut round = NEXT_ROUND.load(Ordering::Relaxed);
    loop {
        let next = round
            .checked_add(1)
            .context("Interactive round limit reached")?;
        match NEXT_ROUND.compare_exchange_weak(round, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(current) => round = current,
        }
    }
    let pane = lane.id;
    let fields: Vec<_> = request
        .fields
        .into_iter()
        .map(|field| field.label)
        .collect();
    let reply = lane
        .ask_checked(
            Expected::Interactive {
                pane,
                round,
                count: fields.len(),
            },
            Event::Interactive {
                pane,
                round,
                title: request.title,
                instructions: request.instructions,
                fields,
            },
            || checked_pin(store, p, fp),
        )
        .await?;
    match reply {
        Reply::Interactive { answers, .. } => Ok(answers),
        _ => bail!("Invalid interactive response"),
    }
}

#[derive(Clone, Copy)]
struct Journey<'a> {
    gateway: &'a ProfileMeta,
    target: &'a ProfileMeta,
}
impl Journey<'_> {
    fn question(self, lane: &Lane, step: JumpStep, fp: Option<String>) -> (Expected, Event) {
        let label = |p: &ProfileMeta| format!("{}@{}:{}", p.username, p.host, p.port);
        (
            Expected::Jump(step, fp.clone()),
            Event::Jump {
                pane: lane.id,
                step,
                gateway: label(self.gateway),
                target: label(self.target),
                fingerprint: fp,
            },
        )
    }
}
async fn authenticate(
    lane: &Lane,
    store: &SharedStore,
    p: &ProfileMeta,
    interactive: bool,
) -> Result<Session> {
    let Some(g) = &p.gateway else {
        return authenticate_leg(lane, store, p, interactive, None, None).await;
    };
    let gateway = {
        let s = guard(store)?;
        live_profile(&s, p)?;
        s.snapshot().profiles.into_iter().find(|row| row.protocol==Protocol::Ssh && row.gateway.is_none() && portico_model::GatewayRef::from_profile(row)==*g && row.has_password).context("Шлюз изменился или нет сохранённого пароля / Gateway changed or has no saved password")?
    };
    let j = Journey {
        gateway: &gateway,
        target: p,
    };
    let outer = authenticate_leg(lane, store, &gateway, false, None, Some(j)).await?;
    let ep = Endpoint::new(p.host.clone(), p.port)?;
    let route = portico_ssh::JumpRoute::new(outer, ep)?;
    let (expected, event) = j.question(lane, JumpStep::Continue, None);
    let check = || {
        let s = guard(store)?;
        live_profile(&s, p)?;
        live_profile(&s, &gateway)?;
        Ok(s)
    };
    if !matches!(
        lane.ask_checked(expected, event, check).await?,
        Reply::Jump(JumpStep::Continue, None, true)
    ) {
        bail!(lane.text("Подключение отменено.", "Connection cancelled."));
    }
    drop(check()?);
    if *lane.stop.borrow() {
        bail!("Cancelled")
    };
    authenticate_leg(lane, store, p, interactive, Some(route), Some(j)).await
}
async fn authenticate_leg(
    lane: &Lane,
    store: &SharedStore,
    p: &ProfileMeta,
    interactive: bool,
    mut route: Option<portico_ssh::JumpRoute>,
    journey: Option<Journey<'_>>,
) -> Result<Session> {
    let endpoint = Endpoint::new(p.host.clone(), p.port).map_err(|e| from_ssh(lane, e))?;
    let known = {
        let s = guard(store)?;
        live_profile(&s, p)?;
        s.ssh_pin(&p.host, p.port)?.map(str::to_owned)
    };
    let (_keep, mut cancel) = tokio::sync::oneshot::channel(); // lane cancellation drops this entire future, including its owned gateway
    let observed = if let Some(r) = route.take() {
        let (r, observed) = r.probe(&mut cancel).await.map_err(|e| from_ssh(lane, e))?;
        route = Some(r);
        observed
    } else {
        probe_host_key(&endpoint)
            .await
            .map_err(|e| from_ssh(lane, e))?
    };
    let fp = observed.fingerprint();
    match known.as_deref() {
        Some(prior) if prior != fp && journey.is_some() => bail!(
            "{} · {}:{}",
            if route.is_some() {
                lane.text(
                    "Ключ конечного сервера SSH изменился; вход запрещён",
                    "Target SSH host key changed; login refused",
                )
            } else {
                lane.text(
                    "Ключ SSH-шлюза изменился; вход запрещён",
                    "Gateway SSH host key changed; login refused",
                )
            },
            p.host,
            p.port
        ),
        Some(prior) if prior != fp => bail!(lane.text(
            "Ключ SSH-сервера изменился. Пароль не запрашивался.",
            "SSH host key changed. No credential was requested."
        )),
        Some(_) => (),
        None => {
            let (expected, event) = if let Some(j) = journey {
                let step = if route.is_some() {
                    JumpStep::TargetKey
                } else {
                    JumpStep::GatewayKey
                };
                j.question(lane, step, Some(fp.clone()))
            } else {
                (
                    Expected::Trust(fp.clone()),
                    Event::Trust {
                        name_mismatch: false,
                        pane: lane.id,
                        host: p.host.clone(),
                        port: p.port,
                        fingerprint: fp.clone(),
                    },
                )
            };
            let reply = lane
                .ask_checked(expected, event, || {
                    let s = guard(store)?;
                    live_profile(&s, p)?;
                    if s.ssh_pin(&p.host, p.port)?.is_some_and(|prior| prior != fp) {
                        bail!("Доверие к серверу изменилось / Host trust changed");
                    }
                    Ok(s)
                })
                .await?;
            if !matches!(
                reply,
                Reply::Trust { accept: true, .. } | Reply::Jump(_, _, true)
            ) {
                bail!(lane.text(
                    "Ключ не принят; подключение остановлено.",
                    "Host key not accepted; connection stopped."
                ));
            }
        }
    }
    // Verify the live key again before recording the human decision or consulting credentials.
    let pin = observed.approve();
    let is_gateway = journey.is_some() && route.is_none();
    let verified = match route {
        Some(r) => r.connect(&pin, &mut cancel).await,
        None => connect_verified(&endpoint, &pin).await,
    }
    .map_err(|e| from_ssh(lane, e))?;
    {
        let mut s = guard(store)?;
        let stopped = lane.stop.borrow();
        if *stopped {
            bail!("Cancelled");
        }
        live_profile(&s, p)?;
        if let Some(j) = journey {
            live_profile(&s, j.target)?;
            live_profile(&s, j.gateway)?;
        }
        if known.is_some() {
            verified_identity(&s, p, &fp)?;
        } else {
            s.pin_ssh_key(&p.host, p.port, &fp)?;
        }
    }
    lane.publish(lane.state(Stage::Authenticating, String::new()))
        .await?;
    if interactive {
        drop(checked_pin(store, p, &fp)?);
        if *lane.stop.borrow() {
            bail!("Cancelled");
        }
        let provider_error = OnceLock::new();
        let result = verified
            .authenticate_interactive(&p.username, |request| {
                let (fp, provider_error) = (&fp, &provider_error);
                async move {
                    interactive_answers(lane, store, p, fp, request)
                        .await
                        .and_then(|answers| {
                            let answers = answers
                                .into_iter()
                                .map(SecretText::into_zeroizing)
                                .collect();
                            let _verified = checked_pin(store, p, fp)?;
                            let stopped = lane.stop.borrow();
                            if *stopped {
                                bail!("Cancelled");
                            }
                            Ok(answers)
                        })
                        .map_err(|error| {
                            let _ = provider_error.set(error);
                            Error::Cancelled
                        })
                }
            })
            .await
            .map_err(|e| {
                provider_error
                    .into_inner()
                    .unwrap_or_else(|| from_ssh(lane, e))
            })?;
        // A server can also accept without another challenge.
        drop(checked_pin(store, p, &fp)?);
        return Ok(result);
    }
    let mut provider_error = None;
    let result = verified
        .authenticate(&p.username, || async {
            let credential = if is_gateway {
                let j = journey.expect("gateway leg");
                let s = checked_pin(store, p, &fp).map_err(|_| Error::Cancelled)?;
                live_profile(&s, j.target).map_err(|_| Error::Cancelled)?;
                if *lane.stop.borrow() {
                    return Err(Error::Cancelled);
                }
                s.with_transport_password(
                    &p.id,
                    Protocol::Ssh,
                    &p.host,
                    p.port,
                    &p.username,
                    |pw| pw.map(Credential::password),
                )
                .map_err(anyhow::Error::from)
                .and_then(|pw| {
                    pw.context(
                        "Для шлюза нужен сохранённый пароль / Gateway needs a saved password",
                    )
                })
            } else {
                credentials(lane, store, p, &fp).await
            };
            credential.map_err(|e| {
                provider_error = Some(e);
                Error::Cancelled
            })
        })
        .await;
    result.map_err(|e| provider_error.unwrap_or_else(|| from_ssh(lane, e)))
}
/// Widen the transport's line ranges for the shared model. One place, so a
/// swapped side cannot hide in the glue.
fn conflict_blocks(blocks: &[portico_ssh::Block]) -> Vec<portico_model::ConflictBlock> {
    let range = |(start, end): (usize, usize)| (start as u32, end as u32);
    blocks
        .iter()
        .map(|b| portico_model::ConflictBlock {
            base: range(b.base),
            local: range(b.local),
            remote: range(b.remote),
        })
        .collect()
}
fn net_size(size: TerminalSize) -> portico_ssh::TerminalSize {
    portico_ssh::TerminalSize::cells(size.cols().into(), size.rows().into())
}
async fn file_operation(
    store: &SharedStore,
    lane: &Lane,
    channel: &mut TransferSession,
    op: &FileOp,
    editor: &mut std::collections::BTreeMap<u64, portico_ssh::TextSnapshot>,
) -> Result<Event> {
    let pane = lane.id;
    match op {
        FileOp::Watch(_) | FileOp::Tunnel { .. } | FileOp::Socks(_) => {
            bail!("Not an SFTP operation")
        }
        FileOp::OpenText { doc, path } => {
            if editor.contains_key(doc) || editor.len() >= portico_model::MAX_EDITOR_DOCUMENTS {
                bail!("Duplicate document or editor limit reached");
            }
            let snap = channel
                .open_text(path)
                .await
                .map_err(|e| from_ssh(lane, e))?;
            let text = portico_model::SecretText::new(snap.text().to_owned());
            editor.insert(*doc, snap);
            Ok(Event::Editor {
                pane,
                doc: *doc,
                reply: portico_model::EditorReply::Opened(text),
            })
        }
        FileOp::CheckText { doc, text } => {
            let snap = editor.get(doc).context("Editor document no longer open")?;
            let unchanged = channel
                .check_text(snap)
                .await
                .map_err(|e| from_ssh(lane, e))?
                == portico_ssh::SourceState::Unchanged;
            if unchanged {
                return Ok(Event::Editor {
                    pane,
                    doc: *doc,
                    reply: portico_model::EditorReply::Checked {
                        unchanged: true,
                        conflict: None,
                    },
                });
            }
            // The save is refused anyway; this extra read only shows the user
            // what the server holds, so a failure here still means "changed".
            let current = channel.reread(snap).await.map_err(|e| from_ssh(lane, e))?;
            let (blocks, truncated) =
                match portico_ssh::text_blocks(snap.text(), text.expose(), current.text()) {
                    Ok(blocks) => (conflict_blocks(&blocks), false),
                    Err(portico_ssh::MergeError::TooLarge) => (Vec::new(), true),
                };
            Ok(Event::Editor {
                pane,
                doc: *doc,
                reply: portico_model::EditorReply::Checked {
                    unchanged: false,
                    conflict: Some(Box::new(portico_model::ConflictView {
                        remote: portico_model::SecretText::new(current.text().to_owned()),
                        blocks,
                        truncated,
                    })),
                },
            })
        }
        FileOp::SaveText { doc, text } => {
            let snap = editor
                .get_mut(doc)
                .context("Editor document no longer open")?;
            let backup=guard(store)?.save_editor_recovery(text.expose().as_bytes()).map_err(|e|anyhow!(match e {
                portico_profiles::Error::Limit=>lane.text("Лимит черновиков (32). Закройте Portico, восстановите нужные копии из editor-recovery и удалите выбранные. Сервер не изменён.","Recovery directory full (32). Close Portico, recover needed drafts and delete selected copies. No server write started."),
                portico_profiles::Error::VaultUnavailable=>lane.text("Защита черновика недоступна. Сохраните локальную копию вручную. Запись на сервер не начата.","Protected recovery is unavailable. Save a local copy manually. No server write started."),
                _=>lane.text("Локальный черновик не создан. Проверьте папку editor-recovery. Запись на сервер не начата.","Local recovery copy not created. Check editor-recovery. No server write started.")}))?;
            lane.publish(Event::Editor {
                pane,
                doc: *doc,
                reply: portico_model::EditorReply::RecoveryReady {
                    path: backup.clone(),
                },
            })
            .await?;
            let bytes = channel
                .save_text(snap, text.expose())
                .await
                .map_err(|e| from_ssh(lane, e))?;
            Ok(Event::Editor {
                pane,
                doc: *doc,
                reply: portico_model::EditorReply::Saved {
                    bytes,
                    retained: std::fs::remove_file(backup).is_err(),
                },
            })
        }
        FileOp::ForgetText(_) => unreachable!("handled without network"),
        FileOp::List { request, path } => {
            let listing = channel
                .read_dir(path)
                .await
                .map_err(|e| from_ssh(lane, e))?;
            let entries = listing
                .entries
                .into_iter()
                .map(|e| Entry {
                    is_dir: e.is_dir(),
                    size: e.size,
                    name: e.name,
                })
                .collect();
            Ok(Event::Directory {
                pane,
                request: *request,
                path: listing.path,
                entries,
            })
        }
        FileOp::Upload { dir, local } => {
            if !user_local_file(local) {
                bail!(lane.text("Выберите локальный файл", "Choose a local file"));
            }
            let name = local
                .file_name()
                .and_then(|n| n.to_str())
                .context("Invalid local file name")?;
            let n = channel
                .upload(local, dir, name)
                .await
                .map_err(|e| from_ssh(lane, e))?;
            Ok(Event::Transfer {
                pane,
                message: format!(
                    "{}: {n} {}",
                    lane.text("Отправлено", "Uploaded"),
                    lane.text("байт", "bytes")
                ),
            })
        }
        FileOp::Download { dir, name, local } => {
            validate_basename(name).map_err(|e| from_ssh(lane, e))?;
            if !user_local_file(local) {
                bail!(lane.text(
                    "Выберите локальный путь назначения",
                    "Choose a local destination file"
                ));
            }
            let dest_dir = local.parent().context("Missing destination folder")?;
            let dest_name = local
                .file_name()
                .and_then(|s| s.to_str())
                .context("Invalid local file name")?;
            let n = channel
                .download(
                    &format!("{}/{}", dir.trim_end_matches('/'), name),
                    dest_dir,
                    dest_name,
                )
                .await
                .map_err(|e| from_ssh(lane, e))?;
            Ok(Event::Transfer {
                pane,
                message: format!(
                    "{}: {n} {}",
                    lane.text("Получено", "Downloaded"),
                    lane.text("байт", "bytes")
                ),
            })
        }
        FileOp::Delete { dir, name, is_dir } => {
            channel
                .remove(dir, name, *is_dir)
                .await
                .map_err(|e| from_ssh(lane, e))?;
            Ok(Event::Deleted {
                pane,
                dir: dir.clone(),
                name: name.clone(),
            })
        }
    }
}
/// Poll interval of the host strip: one immediate read, a short warm-up so the
/// CPU delta has a base, then the reference cadence.
const METRICS_WARMUP: Duration = Duration::from_millis(1000);
const METRICS_INTERVAL: Duration = Duration::from_secs(5);
/// One unresponsive server must not hold the pane's file channel open forever.
const METRICS_TIMEOUT: Duration = Duration::from_secs(8);

fn host_sample(s: portico_ssh::Sample) -> portico_model::HostSample {
    portico_model::HostSample {
        cpu: s.cpu,
        memory: s.memory.map(|m| portico_model::HostMemory {
            total: m.total,
            used: m.used,
        }),
        disk: s.disk.map(|d| portico_model::HostDisk {
            total: d.total,
            used: d.used,
            available: d.available,
            pct: d.pct,
        }),
        uptime: s.uptime,
        load: s.load,
        info: portico_model::HostInfo {
            os: s.info.os,
            model: s.info.model,
            cpus: s.info.cpus,
        },
    }
}

/// One read-only poll over the pane's existing SFTP channel: fixed `/proc`
/// files and, when the server offers it, `statvfs` for `/`. The UI cannot
/// choose paths, commands or accounts. Returns whether polling continues.
async fn metrics_poll(
    lane: &Lane,
    session: &Session,
    channel: &mut Option<TransferSession>,
    watched: &watch::Receiver<bool>,
) -> bool {
    let publish = |state| async move {
        if !*watched.borrow() {
            return false;
        }
        lane.publish(Event::Metrics {
            pane: lane.id,
            state,
        })
        .await
        .is_ok()
    };
    let poll = async {
        if channel.is_none() {
            *channel = Some(session.open_sftp(TransferLimits::default()).await?);
        }
        channel.as_mut().expect("opened above").metrics().await
    };
    let mut changes = watched.clone();
    let sample = match tokio::select! {biased;_=changes.changed()=>return false, result=tokio::time::timeout(METRICS_TIMEOUT,poll)=>result}
    {
        Ok(Ok(sample)) => sample,
        Ok(Err(_)) => {
            let _ = publish(portico_model::MetricsState::Sftp).await;
            return false;
        }
        Err(_) => {
            let _ = publish(portico_model::MetricsState::Timeout).await;
            return false;
        }
    };
    if !sample.has_counters() {
        let _ = publish(portico_model::MetricsState::Unavailable).await;
        return false;
    }
    publish(portico_model::MetricsState::Live(host_sample(sample))).await
}
async fn files(
    store: SharedStore,
    lane: Lane,
    session: Arc<Session>,
    mut jobs: mpsc::Receiver<FileOp>,
    mut quit: watch::Receiver<bool>,
    mut watched: watch::Receiver<bool>,
) {
    let mut channel = None;
    let mut editor = std::collections::BTreeMap::new();
    let mut monitored = *watched.borrow();
    let mut next = tokio::time::Instant::now();
    let mut first = true;
    loop {
        let deadline = monitored.then_some(next);
        let op = tokio::select! {biased;
            _=cancelled(&mut quit)=>break,
            changed=watched.changed()=>{
                if changed.is_err(){break;}
                if *watched.borrow(){
                    if !monitored{
                        monitored=true;first=true;next=tokio::time::Instant::now();
                        if lane.publish(Event::Metrics{pane:lane.id,state:portico_model::MetricsState::Opening}).await.is_err(){break;}
                    }
                }else{monitored=false;}
                continue;
            }
            job=jobs.recv()=>match job{Some(x)=>x,None=>break},
            _=async{match deadline{Some(t)=>tokio::time::sleep_until(t).await,None=>std::future::pending().await}}=>{
                if !monitored{continue;}
                if !metrics_poll(&lane,&session,&mut channel,&watched).await{monitored=false;first=true;continue;}
                next=tokio::time::Instant::now()+if first{METRICS_WARMUP}else{METRICS_INTERVAL};first=false;
                continue;
            }
        };
        if let FileOp::ForgetText(doc) = op {
            editor.remove(&doc);
            continue;
        }
        let result = tokio::select! {biased;_=cancelled(&mut quit)=>break,r=async{if channel.is_none(){channel=Some(session.open_sftp(TransferLimits::default()).await.map_err(|e|from_ssh(&lane,e))?);}file_operation(&store,&lane,channel.as_mut().expect("opened above"),&op,&mut editor).await}=>r};
        let event = result.unwrap_or_else(|e| op.error(lane.id, e.to_string()));
        tokio::select! {biased;_=cancelled(&mut quit)=>break,sent=lane.publish(event)=>if sent.is_err(){break;}}
    }
    if let Some(ch) = channel {
        let _ = tokio::time::timeout(Duration::from_secs(22), ch.close()).await;
    }
}
/// Binds the tunnel listener on loopback only: the requested port when the user
/// saved one, otherwise any free port.
async fn local_tunnel_listener(preferred: Option<u16>) -> std::io::Result<tokio::net::TcpListener> {
    tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, preferred.unwrap_or(0))).await
}

async fn tunnel_command(
    lane: &Lane,
    session: &Arc<Session>,
    tunnel: &mut tokio::task::JoinSet<()>,
    port: Option<u16>,
    local: Option<u16>,
) -> Result<()> {
    let Some(port) = port else {
        tunnel.shutdown().await;
        return lane
            .publish(Event::TunnelStatus {
                pane: lane.id,
                ports: None,
            })
            .await;
    };
    if port == 0 || !tunnel.is_empty() {
        return lane
            .publish(Event::Transfer {
                pane: lane.id,
                message: lane.text(
                    "Проверьте порт и остановите предыдущий туннель",
                    "Check port and stop the existing tunnel first",
                ),
            })
            .await;
    }
    if local == Some(0) {
        return lane
            .publish(Event::Transfer {
                pane: lane.id,
                message: lane.text("Проверьте локальный порт", "Check the local port"),
            })
            .await;
    }
    // A requested loopback port is honoured or refused; silently moving to a
    // different port would make the saved rule point somewhere else.
    let Ok(sock) = local_tunnel_listener(local).await else {
        let message = match local {
            Some(local) => format!(
                "{}{local}{}",
                lane.text("Локальный порт занят: ", "Local port is already in use: "),
                lane.text(
                    ". Закройте программу, которая его слушает, или сохраните другое правило.",
                    ". Close the program listening there or save another rule."
                )
            ),
            None => lane
                .text(
                    "Не удалось открыть локальный порт",
                    "Could not open local port",
                )
                .to_string(),
        };
        return lane
            .publish(Event::Transfer {
                pane: lane.id,
                message,
            })
            .await;
    };
    let local = sock.local_addr()?.port();
    let session = session.clone();
    let owner = lane.clone();
    tunnel.spawn(async move {
        while let Ok((mut client, origin)) = sock.accept().await {
            if !origin.ip().is_loopback() {
                continue;
            }
            match session.loopback_stream(port, origin.port()).await {
                Ok(mut remote) => {
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut remote).await;
                }
                Err(_) => {
                    let _ = owner
                        .publish(Event::Transfer {
                            pane: owner.id,
                            message: owner.text(
                                "Туннель: сервер отклонил канал",
                                "Tunnel: server refused channel",
                            ),
                        })
                        .await;
                }
            }
        }
    });
    lane.publish(Event::TunnelStatus {
        pane: lane.id,
        ports: Some((local, port)),
    })
    .await
}
async fn socks_command(
    lane: &Lane,
    session: &Arc<Session>,
    socks: &mut Option<socks_lane::Running>,
    enable: bool,
) -> Result<()> {
    if enable {
        if socks.is_some() {
            return lane
                .publish(Event::Transfer {
                    pane: lane.id,
                    message: lane.text(
                        "SOCKS5-прокси уже запущен",
                        "The SOCKS5 proxy is already running",
                    ),
                })
                .await;
        }
        return match socks_lane::Running::start(session).await {
            Ok(running) => {
                let port = running.port();
                *socks = Some(running);
                lane.publish(Event::SocksStatus {
                    pane: lane.id,
                    port: Some(port),
                })
                .await
            }
            Err(_) => {
                lane.publish(Event::Transfer {
                    pane: lane.id,
                    message: lane.text(
                        "Не удалось открыть локальный порт SOCKS5",
                        "Could not open the local SOCKS5 port",
                    ),
                })
                .await
            }
        };
    }
    if let Some(running) = socks.take() {
        running.stop().await;
    }
    lane.publish(Event::SocksStatus {
        pane: lane.id,
        port: None,
    })
    .await
}
async fn terminal_loop(
    session: &Arc<Session>,
    lane: &Lane,
    pty: &mut Pty,
    mut ops: mpsc::Receiver<Op>,
    jobs: &mpsc::Sender<FileOp>,
    metrics: &watch::Sender<bool>,
) -> Result<String> {
    let mut stop = lane.stop.clone();
    let mut exit = None;
    let mut tunnel = tokio::task::JoinSet::new();
    let mut socks: Option<socks_lane::Running> = None;
    let outcome=async{lane.connected().await?;
    loop {
        tokio::select! {biased;_=cancelled(&mut stop)=>break,command=ops.recv()=>match command{
         None=>break,Some(Op::Rdp(_))=>bail!("Incorrect input type"),Some(Op::Input(bytes))=>for part in bytes.chunks(64*1024){tokio::select!{biased;_=cancelled(&mut stop)=>return Ok(String::new()),out=pty.write(part)=>out.map_err(|e|from_ssh(lane,e))?}},Some(Op::Resize(s))=>{pty.resize(net_size(s)).await.map_err(|e|from_ssh(lane,e))?;},Some(Op::File(FileOp::Watch(enable)))=>{metrics.send_replace(enable);},Some(Op::File(FileOp::Tunnel{remote_port,local_port}))=>tunnel_command(lane,session,&mut tunnel,remote_port,local_port).await?,Some(Op::File(FileOp::Socks(enable)))=>socks_command(lane,session,&mut socks,enable).await?,
         Some(Op::File(op))=>if let Err(err)=jobs.try_send(op){let op=err.into_inner();lane.publish(op.error(lane.id,lane.text("Очередь SFTP занята","SFTP queue is busy"))).await?;}},
        event=pty.read()=>match event{PtyEvent::Output(bytes)|PtyEvent::Extended{bytes,..}=>lane.publish(Event::Bytes{pane:lane.id,bytes}).await?,PtyEvent::ExitStatus(s)=>exit=Some(s),PtyEvent::Eof|PtyEvent::Closed=>break}
        }
    }
    Ok(exit
        .map(|s| format!("{}: {s}", lane.text("Код выхода", "Exit code")))
        .unwrap_or_default())}.await;
    tunnel.shutdown().await;
    if let Some(running) = socks.take() {
        running.stop().await;
    }
    outcome
}
pub(crate) async fn run(
    lane: &Lane,
    store: SharedStore,
    p: ProfileMeta,
    interactive: bool,
    size: TerminalSize,
    ops: mpsc::Receiver<Op>,
) -> Result<String> {
    let mut stop = lane.stop.clone();
    let session = tokio::select! {biased;_=cancelled(&mut stop)=>return Ok(String::new()),s=authenticate(lane,&store,&p,interactive)=>Arc::new(s?)};
    let mut pty = tokio::select! {biased;_=cancelled(&mut stop)=>return Ok(String::new()),s=session.open_pty("xterm-256color",net_size(size))=>s.map_err(|e|from_ssh(lane,e))?};
    let (tx, rx) = mpsc::channel(8);
    let (file_stop, file_quit) = watch::channel(false);
    let (metrics, metrics_watch) = watch::channel(false);
    let worker = tokio::spawn(files(
        store.clone(),
        lane.clone(),
        session.clone(),
        rx,
        file_quit,
        metrics_watch,
    ));
    let end = terminal_loop(&session, lane, &mut pty, ops, &tx, &metrics).await;
    lane.ready.store(false, Ordering::Release);
    metrics.send_replace(false);
    file_stop.send_replace(true);
    drop(tx);
    let _ = pty.close().await;
    let _ = worker.await;
    if let Ok(s) = Arc::try_unwrap(session) {
        let _ = s.close().await;
    }
    end
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conflict_blocks_keep_each_side_in_its_own_field() {
        let from_transport = [
            portico_ssh::Block {
                base: (1, 3),
                local: (2, 4),
                remote: (5, 6),
            },
            portico_ssh::Block {
                base: (9, 9),
                local: (7, 7),
                remote: (8, 10),
            },
        ];
        let got = conflict_blocks(&from_transport);
        assert_eq!(
            got,
            vec![
                portico_model::ConflictBlock {
                    base: (1, 3),
                    local: (2, 4),
                    remote: (5, 6)
                },
                portico_model::ConflictBlock {
                    base: (9, 9),
                    local: (7, 7),
                    remote: (8, 10)
                },
            ]
        );
        assert_eq!(got[0].local, (2, 4), "local must not swap with remote");
    }

    #[tokio::test]
    async fn requested_loopback_port_is_honoured_or_refused() {
        let first = local_tunnel_listener(Some(0)).await.expect("free port");
        let port = first.local_addr().expect("bound address").port();
        assert_ne!(port, 0, "the client asks the system for a free port");
        let a = first.local_addr().expect("bound address");
        assert!(a.ip().is_loopback(), "{a}");
        // The same port a second time: refused, not silently replaced.
        assert!(
            local_tunnel_listener(Some(port)).await.is_err(),
            "a busy loopback port must be refused"
        );
        // The saved rule's own port request is what gets bound when it is free.
        drop(first);
        let again = local_tunnel_listener(Some(port))
            .await
            .expect("the same port after release");
        assert_eq!(again.local_addr().expect("bound address").port(), port);
    }
}
