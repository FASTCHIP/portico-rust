//! Session-lifetime binding between the desktop commands, protected store and SSH transport.
use crate::routing::{Expected, FileOp, Lane, Op, Reply, SharedStore, cancelled, guard};
use crate::socks_lane;
mod mux;
use anyhow::{Context, Result, anyhow, bail};
use portico_model::{
    Entry, Event, PaneId, ProfileMeta, Protocol, SecretText, Stage, TransferKind, TransferState,
};
use portico_model::{JumpStep, SshLogin};
use portico_profiles::Store;
use portico_ssh::{
    Credential, Endpoint, Error, InteractiveRequest, Outcome, ProgressTracker, Pty, PtyEvent,
    ReconnectPolicy, Session, Supervisor, TransferGate, TransferLimits, TransferSession,
    connect_verified, probe_host_key, validate_basename,
};
use portico_terminal::TerminalSize;
use std::{
    collections::VecDeque,
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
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
        AgentUnavailable => lane.text(
            "Локальный SSH-агент недоступен или отказал в подписи.",
            "The local SSH agent is unavailable or refused to sign."
        ),
        AgentIdentityRequired => lane.text(
            "Для входа нужен ровно один ключ в SSH-агенте, без сертификата.",
            "The SSH agent must offer exactly one key without a certificate."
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
            "Объект на сервере изменился или имеет другой тип. Операция отменена.",
            "The entry changed or has another type. Nothing was changed."
        ),
        InvalidMode => lane.text(
            "Недопустимый режим: нужны три восьмеричные цифры 000–777; специальные биты и смена типа не принимаются.",
            "Invalid mode: three octal digits 000–777; special bits and a type change are refused."
        ),
        ModeUnconfirmed => lane.text(
            "Сервер не подтвердил новые права. Сверьте режим перед повтором.",
            "The server did not confirm the new permissions. Check the mode before retrying."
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
        NotText => lane.text(
            "В тексте есть управляющий символ; редактор такой текст не сохраняет.",
            "The text contains a control character; the editor does not save such text."
        ),
        Unencodable => lane.text(
            "В тексте есть символ, которого нет в Windows-1251. Файл не изменён; выберите UTF-8.",
            "The text has a character windows-1251 cannot store. The file was not changed; choose UTF-8."
        ),
        InvalidBasename | InvalidRemotePath | NotAFile => lane.text(
            "Недопустимый путь или имя файла.",
            "Invalid file name or path."
        ),
        Limit(_) => lane.text("Превышено ограничение ресурса.", "Resource limit exceeded."),
        PublishUnconfirmed(_) => lane.text(
            "Сервер не подтвердил переименование. Сверьте каталог перед повтором.",
            "Publication was not confirmed. Check the directory before retrying."
        ),
        Cleanup { operation, .. } => {
            // Preserve the localized cause, not raw server text. A failed
            // close followed by a failed remove needs just one warning.
            let mut cause = *operation;
            while let Cleanup { operation, .. } = cause {
                cause = *operation;
            }
            let warning = lane.text(
                "Не удалось подтвердить очистку временного файла.",
                "Staging file cleanup could not be confirmed.",
            );
            format!("{} {warning}", from_ssh(lane, cause))
        }
        Key(_) => lane.text(
                    "Не удалось прочитать выбранный ключ.",
                    "The selected SSH key could not be decoded."
                ),
                KeyFingerprintMismatch => lane.text(
                    "Выбранный ключ не совпадает с записью в списке ключей. Вход остановлен.",
                    "The chosen key does not match its key-list entry. Login stopped."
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
/// A folder the comparison may read: absolute, on this user's own drive, and
/// never a UNC path or a device namespace. Mirrors the file rule above.
fn user_local_folder(path: &Path) -> bool {
    user_local_file(path)
}

/// What to do with the key the stored list offers for a login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AutoKey {
    /// The file decodes without a passphrase and holds exactly the recorded key.
    Use,
    /// The file no longer holds the key the list recorded.
    Refuse,
    /// Nothing can be used automatically; the ordinary prompt comes next.
    Prompt,
}

/// The key the stored list offers: its explicit default, or the only entry.
///
/// A stored record that does not parse offers nothing: a damaged list must not
/// choose a credential. Nothing here opens a file or reads key material.
fn offered_key(store: &Store) -> Option<portico_model::keys::KeyEntry> {
    let list = portico_model::keys::KeyList::parse(&store.keys()?).ok()?;
    let id = match list.chosen() {
        portico_model::keys::Offer::Default(id) | portico_model::keys::Offer::OnlyOne(id) => id,
        portico_model::keys::Offer::None => return None,
    };
    list.get(id).cloned()
}

/// The rule that keeps a stale key file from being used silently: use it only
/// when it decodes and matches the recorded fingerprint; refuse when the same
/// path now holds another key; otherwise let the prompt handle it.
fn auto_key(entry: &portico_model::keys::KeyEntry, probe: &portico_ssh::KeyFileProbe) -> AutoKey {
    match probe {
        portico_ssh::KeyFileProbe::Usable(fingerprint)
            if portico_ssh::normalize_fingerprint(fingerprint)
                == portico_ssh::normalize_fingerprint(&entry.fingerprint) =>
        {
            AutoKey::Use
        }
        portico_ssh::KeyFileProbe::Usable(_) => AutoKey::Refuse,
        portico_ssh::KeyFileProbe::NeedsPassphrase | portico_ssh::KeyFileProbe::Unusable => {
            AutoKey::Prompt
        }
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
    // The key the list already offers (an explicit default, or the only entry)
    // is used without another prompt, but only after its file is proven to
    // decode without a passphrase and to still hold the recorded key. A file
    // that needs a passphrase or cannot be read falls through to the ordinary
    // prompt, which can take both a path and a passphrase.
    let offered = {
        let s = guard(store)?;
        verified_identity(&s, p, fp)?;
        offered_key(&s)
    };
    if let Some(entry) = offered
        && user_local_file(Path::new(&entry.path))
    {
        match auto_key(
            &entry,
            &portico_ssh::probe_key_file(Path::new(&entry.path)).await,
        ) {
            AutoKey::Use => {
                return Ok(Credential::KeyFile {
                    path: entry.path.into(),
                    passphrase: None,
                    expected_fingerprint: Some(entry.fingerprint),
                });
            }
            AutoKey::Refuse => bail!(lane.text(
                "Файл выбранного ключа изменился. Вход остановлен.",
                "The chosen key file changed. Login stopped."
            )),
            AutoKey::Prompt => {}
        }
    }
    if *lane.stop.borrow() {
        bail!("Cancelled");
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
                // A file the human names at the prompt has no list entry to
                // compare against; only the key list path can supply one.
                expected_fingerprint: None,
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
    first: Option<&'a ProfileMeta>,
    gateway: &'a ProfileMeta,
    target: &'a ProfileMeta,
}
impl Journey<'_> {
    fn check(self, store: &Store) -> Result<()> {
        live_profile(store, self.target)?;
        live_profile(store, self.gateway)?;
        if let Some(first) = self.first {
            live_profile(store, first)?;
        }
        Ok(())
    }
    fn question(self, lane: &Lane, step: JumpStep, fp: Option<String>) -> (Expected, Event) {
        let label = |p: &ProfileMeta| format!("{}@{}:{}", p.username, p.host, p.port);
        let (from, to) = match (self.first, step) {
            (Some(first), JumpStep::GatewayKey | JumpStep::ContinueToGateway) => {
                (first, self.gateway)
            }
            _ => (self.gateway, self.target),
        };
        (
            Expected::Jump(step, fp.clone()),
            Event::Jump {
                pane: lane.id,
                step,
                gateway: label(from),
                target: label(to),
                fingerprint: fp,
            },
        )
    }
}
async fn authenticate(
    lane: &Lane,
    store: &SharedStore,
    p: &ProfileMeta,
    login: SshLogin,
) -> Result<Session> {
    let Some(g) = &p.gateway else {
        return authenticate_leg(lane, store, p, login, None, None).await;
    };
    let profiles = {
        let s = guard(store)?;
        live_profile(&s, p)?;
        s.snapshot().profiles
    };
    let resolve = |key: &portico_model::GatewayRef| {
        profiles.iter().find(|row| {
            row.id == key.id && row.protocol == Protocol::Ssh && row.has_password
                && portico_model::GatewayRef::from_profile(row).as_ref() == key
        }).context("Шлюз изменился или нет сохранённого пароля / Gateway changed or has no saved password")
    };
    let j = Journey {
        first: g.via.as_deref().map(resolve).transpose()?,
        gateway: resolve(g)?,
        target: p,
    };
    let mut route = None;
    for gateway in j.first.into_iter().chain([j.gateway]) {
        let session =
            authenticate_leg(lane, store, gateway, SshLogin::Standard, route, Some(j)).await?;
        let (step, next) = if gateway.id == j.gateway.id {
            (JumpStep::Continue, p)
        } else {
            (JumpStep::ContinueToGateway, j.gateway)
        };
        let ep = Endpoint::new(next.host.clone(), next.port)?;
        route = Some(portico_ssh::JumpRoute::new(session, ep)?);
        let (expected, event) = j.question(lane, step, None);
        let check = || {
            let s = guard(store)?;
            j.check(&s)?;
            Ok(s)
        };
        if !matches!(lane.ask_checked(expected, event, check).await?,
            Reply::Jump(answer, None, true) if answer == step
        ) {
            bail!(lane.text("Подключение отменено.", "Connection cancelled."));
        }
        drop(check()?);
        if *lane.stop.borrow() {
            bail!("Cancelled")
        }
    }
    let route = route.context("Missing SSH gateway")?;
    authenticate_leg(lane, store, p, login, Some(route), Some(j)).await
}
async fn authenticate_leg(
    lane: &Lane,
    store: &SharedStore,
    p: &ProfileMeta,
    login: SshLogin,
    mut route: Option<portico_ssh::JumpRoute>,
    journey: Option<Journey<'_>>,
) -> Result<Session> {
    let endpoint = Endpoint::new(p.host.clone(), p.port).map_err(|e| from_ssh(lane, e))?;
    let is_gateway = journey.is_some_and(|j| j.target.id != p.id);
    let check_route = |s: &Store| match journey {
        Some(j) => j.check(s),
        None => live_profile(s, p),
    };
    let known = {
        let s = guard(store)?;
        check_route(&s)?;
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
            if !is_gateway {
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
                let step = if !is_gateway {
                    JumpStep::TargetKey
                } else if route.is_some() {
                    JumpStep::SecondGatewayKey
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
    {
        let s = guard(store)?;
        check_route(&s)?;
    }
    if *lane.stop.borrow() {
        bail!("Cancelled");
    }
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
        check_route(&s)?;
        if known.is_some() {
            verified_identity(&s, p, &fp)?;
        } else {
            s.pin_ssh_key(&p.host, p.port, &fp)?;
        }
    }
    lane.publish(lane.state(Stage::Authenticating, String::new()))
        .await?;
    if login == SshLogin::Agent {
        let approved = || checked_pin(store, p, &fp).is_ok_and(|_store| !*lane.stop.borrow());
        let session = verified
            .authenticate_agent(&p.username, approved)
            .await
            .map_err(|e| from_ssh(lane, e))?;
        drop(checked_pin(store, p, &fp)?);
        return Ok(session);
    }
    if login == SshLogin::Interactive {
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
    gate: TransferGate,
    editor: &mut std::collections::BTreeMap<u64, portico_ssh::TextSnapshot>,
) -> Result<Event> {
    let pane = lane.id;
    match op {
        FileOp::Watch(_)
        | FileOp::Tunnel { .. }
        | FileOp::Socks(_)
        | FileOp::Pause(..)
        | FileOp::Cancel(_) => {
            bail!("Not an SFTP operation")
        }
        FileOp::OpenText { doc, path } => {
            if editor.contains_key(doc) || editor.len() >= portico_model::MAX_EDITOR_DOCUMENTS {
                bail!("Duplicate document or editor limit reached");
            }
            let snap = channel
                .open_text(path)
                .await
                .map_err(|e| match e {
                    // The size is checked from `stat` before any file handle is
                    // opened, so "limit" here means "nothing was read".
                    portico_ssh::Error::Limit(_) => anyhow!(lane.text(
                        "Файл больше лимита редактора (256 КиБ). Чтение не начато; файл на сервере не изменён.",
                        "The file exceeds the editor limit (256 KiB). No read started; the server file is unchanged."
                    )),
                    other => from_ssh(lane, other),
                })?;
            let text = portico_model::SecretText::new(snap.text().to_owned());
            let encoding = match snap.encoding() {
                portico_ssh::Encoding::Utf8 => portico_model::EditorEncoding::Utf8,
                portico_ssh::Encoding::Cp1251 => portico_model::EditorEncoding::Cp1251,
            };
            editor.insert(*doc, snap);
            Ok(Event::Editor {
                pane,
                doc: *doc,
                reply: portico_model::EditorReply::Opened { text, encoding },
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
        FileOp::SaveText {
            doc,
            text,
            encoding,
        } => {
            let snap = editor
                .get_mut(doc)
                .context("Editor document no longer open")?;
            let backup=guard(store)?.save_editor_recovery(text.expose().as_bytes()).map_err(|e|anyhow!(match e {
                portico_profiles::Error::Limit=>lane.text("Лимит черновиков (32). Закройте Portico, восстановите нужные копии из editor-recovery и удалите выбранные. Сервер не изменён.","Recovery directory full (32). Close Portico, recover needed drafts and delete selected copies. No server write started."),
                portico_profiles::Error::DraftTooLarge=>lane.text("Текст больше лимита редактора (256 КиБ). Запись на сервер не начата; разбейте файл.", "The text exceeds the editor limit (256 KiB). No server write started; split the file."),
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
                .save_text_as(
                    snap,
                    text.expose(),
                    match encoding {
                        portico_model::EditorEncoding::Utf8 => portico_ssh::Encoding::Utf8,
                        portico_model::EditorEncoding::Cp1251 => portico_ssh::Encoding::Cp1251,
                    },
                )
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
                    mode: e.mode,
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
                .upload_controlled(local, dir, name, gate)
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
                .download_controlled(
                    &format!("{}/{}", dir.trim_end_matches('/'), name),
                    dest_dir,
                    dest_name,
                    gate,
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
        FileOp::Chmod {
            dir,
            name,
            shown,
            requested,
        } => {
            let mode = channel
                .set_permissions(dir, name, *shown, *requested)
                .await
                .map_err(|e| from_ssh(lane, e))?;
            Ok(Event::ModeChanged {
                pane,
                dir: dir.clone(),
                name: name.clone(),
                mode,
            })
        }
        FileOp::Compare {
            request,
            path,
            local,
        } => {
            if !user_local_folder(local) {
                bail!(lane.text("Выберите локальную папку", "Choose a local folder"));
            }
            let listing = channel
                .read_dir(path)
                .await
                .map_err(|e| from_ssh(lane, e))?;
            let (names, mut skipped) = read_local_folder(local).map_err(|_| {
                anyhow!(lane.text(
                    "Локальная папка недоступна для сравнения",
                    "The local folder cannot be read for comparison"
                ))
            })?;
            let local_sides: Vec<portico_ssh::CompareSide<'_>> = names
                .iter()
                .map(|(name, kind, size, modified)| portico_ssh::CompareSide {
                    name,
                    kind: *kind,
                    size: *size,
                    modified: *modified,
                })
                .collect();
            let mut remote_sides = Vec::with_capacity(listing.entries.len());
            // Even a non-comparable entry occupies a name in the fresh sync listing.
            let mut occupied = portico_ssh::OccupiedNames::default();
            for e in &listing.entries {
                let kind = match e.mode.map(|m| m & 0o170000) {
                    Some(0o100000) => portico_ssh::TreeKind::File,
                    Some(0o040000) => portico_ssh::TreeKind::Dir,
                    // A link, a device, a socket, or a listing that carried no
                    // mode at all: not comparable as a file, so counted rather
                    // than guessed.
                    _ => {
                        occupied.record(&e.name);
                        skipped += 1;
                        continue;
                    }
                };
                remote_sides.push(portico_ssh::CompareSide {
                    name: &e.name,
                    kind,
                    // A directory has no byte size to compare; `None` keeps the
                    // pair `Unverifiable` instead of inventing a size conflict.
                    size: match kind {
                        portico_ssh::TreeKind::File => e.size,
                        portico_ssh::TreeKind::Dir => None,
                    },
                    modified: e.modified,
                });
            }
            let rows = portico_ssh::compare_dirs(&local_sides, &remote_sides).map_err(|clash| {
                let portico_ssh::CompareClash::Duplicate(name) = clash;
                anyhow!(
                    "{}: {name}",
                    lane.text(
                        "Неоднозначное совпадение имён без учёта регистра",
                        "Ambiguous case-insensitive name match"
                    )
                )
            })?;
            use portico_model::compare::Verdict;
            let lines = rows
                .iter()
                .map(|row| portico_model::compare::Line {
                    name: row.name.to_owned(),
                    verdict: if row.verdict == Verdict::OnlyLocal && occupied.contains(row.name) {
                        Verdict::Unverifiable
                    } else {
                        row.verdict
                    },
                    local_size: row.local.as_ref().and_then(|s| s.size),
                    remote_size: row.remote.as_ref().and_then(|s| s.size),
                })
                .collect();
            Ok(Event::Compared {
                pane,
                request: *request,
                path: listing.path,
                local: local.to_string_lossy().into_owned(),
                lines,
                skipped,
            })
        }
        FileOp::Sync {
            request,
            path,
            local,
            names,
        } => {
            if !user_local_folder(local) {
                bail!(lane.text("Выберите локальную папку", "Choose a local folder"));
            }
            // The confirmation was made against a snapshot. The server folder is
            // read again right before the first byte, so a name that appeared
            // since the comparison is refused instead of being overwritten.
            let listing = channel
                .read_dir(path)
                .await
                .map_err(|e| from_ssh(lane, e))?;
            // Listing and each upload yield control. Recheck the selected
            // directory before planning and again before using each step.
            let check_root = || {
                portico_ssh::check_sync_root(local).map_err(|_| {
                    anyhow!(lane.text(
                        "Локальная папка недоступна для синхронизации",
                        "The local folder is unavailable for sync"
                    ))
                })
            };
            check_root()?;
            let remote_names: Vec<String> =
                listing.entries.iter().map(|e| e.name.clone()).collect();
            let plan = portico_ssh::plan_sync(
                names,
                local,
                &remote_names,
                portico_ssh::SyncLimits::default(),
            );
            let mut report = portico_model::sync::Report {
                refused: plan.refused.len(),
                ..Default::default()
            };
            // Keep the canonical path for upload and the pane's refresh check.
            // Only strip a separator when appending a child name.
            let root = listing.path;
            for step in &plan.steps {
                check_root()?;
                // One gate per step. A publication leaves its gate in a
                // terminal phase, so reusing one gate for the whole run would
                // make the second step read the finished first one as a
                // cancellation. A lane-wide cancel still stops the run between
                // steps, and the drop guard of each step still tells its own
                // worker to stop.
                let step_gate = TransferGate::default();
                match step {
                    portico_model::sync::Step::File { name } => {
                        let written = channel
                            .upload_controlled(&local.join(name), &root, name, step_gate)
                            .await
                            .map_err(|e| from_ssh(lane, e))?;
                        report.files += 1;
                        report.bytes += written;
                    }
                    portico_model::sync::Step::Folder { name } => {
                        let tree = channel
                            .upload_new_folder(
                                local,
                                &root,
                                name,
                                portico_ssh::TreeLimits::default(),
                                step_gate,
                            )
                            .await
                            .map_err(|e| from_ssh(lane, e))?;
                        report.files += tree.files;
                        report.dirs += tree.dirs;
                        report.bytes += tree.bytes;
                    }
                }
            }
            Ok(Event::Synced {
                pane,
                request: *request,
                path: root,
                report,
                refused: plan.refused,
            })
        }
    }
}

/// Names, kinds, sizes and mtimes of one local folder level, plus how many
/// entries could not be read safely.
type LocalListing = (
    Vec<(String, portico_ssh::TreeKind, Option<u64>, Option<u32>)>,
    usize,
);

/// One level of the local folder, read without following links. A link, a
/// name that is not UTF-8, or an entry whose metadata vanished between
/// enumeration and the read is counted, not guessed: a comparison must never
/// treat a link as a file or invent a size. `Err` means the folder itself could
/// not be listed.
fn read_local_folder(dir: &Path) -> std::io::Result<LocalListing> {
    portico_ssh::check_sync_root(dir)?;
    let mut out = Vec::new();
    let mut skipped = 0;
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else {
            skipped += 1;
            continue;
        };
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            skipped += 1;
            continue;
        };
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            skipped += 1;
            continue;
        };
        let kind = match meta.file_type() {
            t if t.is_file() => portico_ssh::TreeKind::File,
            t if t.is_dir() => portico_ssh::TreeKind::Dir,
            _ => {
                skipped += 1;
                continue;
            }
        };
        let size = match kind {
            portico_ssh::TreeKind::File => Some(meta.len()),
            portico_ssh::TreeKind::Dir => None,
        };
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|d| u32::try_from(d.as_secs()).ok());
        out.push((name, kind, size, modified));
    }
    Ok((out, skipped))
}
/// Poll interval of the host strip: one immediate read, a short warm-up so the
/// CPU delta has a base, then the reference cadence.
const METRICS_WARMUP: Duration = Duration::from_millis(1000);
const METRICS_INTERVAL: Duration = Duration::from_secs(5);
/// One unresponsive server must not hold the pane's file channel open forever.
const METRICS_TIMEOUT: Duration = Duration::from_secs(8);
/// How long a session that has just lost its link may spend retiring its
/// channels. A dead transport answers nothing, so every close here is bounded:
/// the reconnect notice must not wait behind a timeout the user cannot see.
const CLOSE_GRACE: Duration = Duration::from_millis(500);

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
/// Accepted transfers of one lane. Eight active per pane: a ninth is refused
/// with a visible message instead of growing an unbounded backlog.
const MAX_ACTIVE_TRANSFERS: usize = 8;

enum TransferSignal {
    Cancel(u64),
    Pause(u64, bool),
}

fn next_transfer_id(counter: &AtomicU64) -> Option<u64> {
    let mut current = counter.load(Ordering::Relaxed);
    loop {
        let next = current.checked_add(1)?;
        match counter.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return Some(current),
            Err(now) => current = now,
        }
    }
}

/// One accepted upload or download waiting for or holding the pane's queue.
struct Pending {
    id: u64,
    kind: TransferKind,
    name: String,
    op: FileOp,
}
impl Pending {
    fn progress_event(&self, pane: PaneId, sample: portico_ssh::TransferSample) -> Event {
        Event::TransferProgress {
            pane,
            transfer: self.id,
            done: sample.done,
            total: sample.total,
            per_second: sample.per_second,
            eta_secs: sample.eta.map(|left| {
                left.as_secs()
                    .saturating_add(u64::from(left.subsec_nanos() != 0))
                    .max(1)
            }),
        }
    }
    fn state(&self, pane: PaneId, state: TransferState) -> Event {
        Event::TransferUpdate {
            pane,
            transfer: self.id,
            kind: self.kind,
            name: self.name.clone(),
            state,
        }
    }
}
/// Uploads and downloads are queued; every other file job keeps running in
/// order without an id, before the next waiting transfer.
fn transfer_of(op: &FileOp) -> Option<(TransferKind, String)> {
    match op {
        FileOp::Upload { local, .. } => Some((
            TransferKind::Upload,
            local
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned(),
        )),
        FileOp::Download { name, .. } => Some((TransferKind::Download, name.clone())),
        _ => None,
    }
}
/// Accepts one file job without touching the network. A transfer gets its id,
/// its slot and a `Queued` row right away — even while another transfer runs, so
/// the user can see it and cancel it. Anything else goes to the small-job list,
/// which runs before the next queued transfer.
async fn accept(
    lane: &Lane,
    op: FileOp,
    queue: &mut VecDeque<Pending>,
    ops: &mut VecDeque<FileOp>,
    active: &mut usize,
) -> bool {
    let Some((kind, name)) = transfer_of(&op) else {
        ops.push_back(op);
        return true;
    };
    // The count is of accepted transfers, not of the channel buffer: a job
    // still sitting in the channel must not extend the limit.
    if *active >= MAX_ACTIVE_TRANSFERS {
        return lane
            .publish(Event::Transfer {
                pane: lane.id,
                message: format!(
                    "{} ({MAX_ACTIVE_TRANSFERS})",
                    lane.text("Очередь передач заполнена", "The transfer queue is full")
                ),
            })
            .await
            .is_ok();
    }
    // The counter is refused, never wrapped: a reused id would let a late
    // cancel of an old transfer address a new one.
    // A reconnect starts a new worker on the same pane. A cancellation sent
    // to the old worker must never match a new operation.
    static NEXT_TRANSFER: AtomicU64 = AtomicU64::new(1);
    let Some(id) = next_transfer_id(&NEXT_TRANSFER) else {
        return lane
            .publish(Event::Transfer {
                pane: lane.id,
                message: lane
                    .text(
                        "Счётчик передач исчерпан. Перезапустите Portico.",
                        "The transfer counter is exhausted. Restart Portico.",
                    )
                    .to_string(),
            })
            .await
            .is_ok();
    };
    let pending = Pending { id, kind, name, op };
    *active += 1;
    if lane
        .publish(pending.state(lane.id, TransferState::Queued))
        .await
        .is_err()
    {
        return false;
    }
    #[cfg(windows)]
    if let FileOp::Download { local, .. } = &pending.op
        && lane
            .publish(Event::DownloadTarget {
                pane: lane.id,
                transfer: id,
                local: local.clone(),
            })
            .await
            .is_err()
    {
        return false;
    }
    queue.push_back(pending);
    true
}
/// Drops one queued transfer. No network is touched: a cancelled queued
/// transfer was never opened, so there is no stage to clean either.
///
/// Returns whether a slot was released. The limit counts accepted transfers,
/// so a cancelled one must give its slot back — otherwise eight cancelled
/// transfers would leave the pane claiming a full queue forever.
async fn cancel_queued(lane: &Lane, queue: &mut VecDeque<Pending>, id: u64) -> bool {
    let Some(pos) = queue.iter().position(|p| p.id == id) else {
        // Already running (handled by the running select), finished, or never
        // existed: a late cancel changes nothing and publishes nothing.
        return false;
    };
    let gone = queue.remove(pos).expect("position came from this queue");
    let _ = lane
        .publish(gone.state(lane.id, TransferState::Cancelled))
        .await;
    let _ = lane
        .publish(Event::Transfer {
            pane: lane.id,
            message: format!(
                // "before it started" and "while running" are different facts;
                // the first one touched nothing, the second one stopped a file
                // that may already have a private stage.
                "{}: {}",
                lane.text("Отменено до начала", "Cancelled before it started"),
                gone.name
            ),
        })
        .await;
    true
}
/// What the lane does after one transfer.
enum After {
    /// Finished, failed or cancelled: the queue moves on over the same channel.
    Continue,
    /// The lane itself is shutting down.
    Stop,
}
/// Runs one queued transfer to a final state. A cancel of the running id aborts
/// the operation itself; a cancel of another queued id is handled here without
/// waiting for this one.
#[allow(clippy::too_many_arguments)]
async fn run_transfer(
    store: &SharedStore,
    lane: &Lane,
    session: &Arc<Session>,
    channel: &mut Option<TransferSession>,
    editor: &mut std::collections::BTreeMap<u64, portico_ssh::TextSnapshot>,
    head: Pending,
    queue: &mut VecDeque<Pending>,
    ops: &mut VecDeque<FileOp>,
    active: &mut usize,
    signals: &mut mpsc::UnboundedReceiver<TransferSignal>,
    jobs: &mut mpsc::Receiver<FileOp>,
    quit: &mut watch::Receiver<bool>,
) -> After {
    if lane
        .publish(head.state(lane.id, TransferState::Running))
        .await
        .is_err()
    {
        return After::Stop;
    }
    let gate = TransferGate::default();
    // Subscribe before the first chunk so no sample can be missed.
    let mut progress = gate.progress();
    let mut tracker = ProgressTracker::new();
    let operation = async {
        if channel.is_none() {
            *channel = Some(
                session
                    .open_sftp(TransferLimits::default())
                    .await
                    .map_err(|e| from_ssh(lane, e))?,
            );
        }
        file_operation(
            store,
            lane,
            channel.as_mut().expect("opened above"),
            &head.op,
            gate.clone(),
            editor,
        )
        .await
    };
    let mut operation = std::pin::pin!(operation);
    loop {
        tokio::select! {biased;
            _=cancelled(quit)=>return After::Stop,
            // Prefer a ready result. The atomic gate also covers the interval
            // from dispatching a publish to receiving its acknowledgement.
            result=&mut operation=>{
                // A watch receiver coalesces updates. Completion may win the
                // select before the final offset or when the last chunk arrived
                // during pause. Flush the last sample *before* the final state.
                if result.is_ok() {
                    let latest = *progress.borrow_and_update();
                    if let Some(reported)=latest && let Some(sample)=tracker.finish(reported,std::time::Instant::now())
                        && lane.publish(head.progress_event(lane.id, sample)).await.is_err(){return After::Stop;}
                }
                let (state,event)=match result{
                    Ok(ok)=>(TransferState::Done,ok),
                    Err(err)=>{let terminal=if gate.unconfirmed(){TransferState::Unconfirmed}else{TransferState::Failed};(terminal,head.op.error(lane.id,err.to_string()))},
                };
                if lane.publish(head.state(lane.id,state)).await.is_err(){return After::Stop;}
                return tokio::select!{biased;_=cancelled(quit)=>After::Stop,sent=lane.publish(event)=>if sent.is_ok(){After::Continue}else{After::Stop}};
            }
            Some(signal)=signals.recv()=>{
                let id = match signal {
                    TransferSignal::Cancel(id)=>id,
                    TransferSignal::Pause(id,value)=>{
                        if id==head.id && gate.set_paused(value) {
                            // A pause is not transfer time: the tracker keeps
                            // the bytes, drops the pause from the rate.
                            let now=std::time::Instant::now();
                            if value {tracker.pause(now);} else {tracker.resume(now);}
                            let state=if value {TransferState::Paused} else {TransferState::Running};
                            if lane.publish(head.state(lane.id,state)).await.is_err(){return After::Stop;}
                        }
                        continue;
                    }
                };
                if id==head.id{
                    if !gate.try_cancel(){continue;}
                    // The transport can no longer publish. Keep the SFTP channel;
                    // it retires the dropped request before serving the next one.
                    let _=lane.publish(head.state(lane.id,TransferState::Cancelled)).await;
                    let _=lane.publish(Event::Transfer{pane:lane.id,message:format!("{}: {}",lane.text("Отменено","Cancelled"),head.name)}).await;
                    return After::Continue;
                }
                if cancel_queued(lane,queue,id).await{*active=active.saturating_sub(1);}
            }
            // One chunk report. The tracker decides whether the row may be
            // repainted, so a fast transfer cannot flood the pane.
            changed=progress.changed()=>{
                if changed.is_err(){continue;}
                let reported=*progress.borrow_and_update();
                let Some(reported)=reported else{continue;};
                if let Some(sample)=tracker.sample(reported.done,reported.total,std::time::Instant::now())
                    && lane.publish(head.progress_event(lane.id,sample)).await.is_err(){return After::Stop;}
            }
            // Transfers accepted during a transfer must be visible and
            // cancellable; jobs that do not need an id wait in `ops`.
            Some(op)=jobs.recv(), if ops.len()<8=>{
                if !accept(lane,op,queue,ops,active).await{return After::Stop;}
            }
        }
    }
}

async fn files(
    store: SharedStore,
    lane: Lane,
    session: Arc<Session>,
    mut jobs: mpsc::Receiver<FileOp>,
    mut signals: mpsc::UnboundedReceiver<TransferSignal>,
    mut quit: watch::Receiver<bool>,
    mut watched: watch::Receiver<bool>,
) {
    let mut channel = None;
    let mut editor = std::collections::BTreeMap::new();
    let mut monitored = *watched.borrow();
    let mut next = tokio::time::Instant::now();
    let mut first = true;
    let mut queue: VecDeque<Pending> = VecDeque::new();
    let mut active = 0usize;
    let mut ops: VecDeque<FileOp> = VecDeque::new();
    loop {
        // A completion and a queued cancellation may arrive on the same tick.
        // Drain pending cancel requests before promoting any waiting entry.
        if *quit.borrow() {
            break;
        }
        while let Ok(signal) = signals.try_recv() {
            let TransferSignal::Cancel(id) = signal else {
                continue;
            };
            if cancel_queued(&lane, &mut queue, id).await {
                active = active.saturating_sub(1);
            }
        }
        // Small jobs first: a listing that arrived during a transfer must not
        // wait behind every queued transfer.
        if let Some(op) = ops.pop_front() {
            if let FileOp::ForgetText(doc) = op {
                editor.remove(&doc);
                continue;
            }
            let result = tokio::select! {biased;_=cancelled(&mut quit)=>break,r=async{if channel.is_none(){channel=Some(session.open_sftp(TransferLimits::default()).await.map_err(|e|from_ssh(&lane,e))?);}file_operation(&store,&lane,channel.as_mut().expect("opened above"),&op,TransferGate::default(),&mut editor).await}=>r};
            let event = result.unwrap_or_else(|e| op.error(lane.id, e.to_string()));
            tokio::select! {biased;_=cancelled(&mut quit)=>break,sent=lane.publish(event)=>if sent.is_err(){break;}}
            continue;
        }
        // A transfer the user already confirmed runs before the next poll: the
        // queue is theirs, the metrics strip is ours.
        if let Some(head) = queue.pop_front() {
            let after = run_transfer(
                &store,
                &lane,
                &session,
                &mut channel,
                &mut editor,
                head,
                &mut queue,
                &mut ops,
                &mut active,
                &mut signals,
                &mut jobs,
                &mut quit,
            )
            .await;
            active = active.saturating_sub(1);
            if let After::Stop = after {
                break;
            }
            continue;
        }
        let deadline = monitored.then_some(next);
        tokio::select! {biased;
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
            id=signals.recv()=>match id{
                Some(TransferSignal::Pause(..))=>continue,
                Some(TransferSignal::Cancel(id))=>{if cancel_queued(&lane,&mut queue,id).await{active=active.saturating_sub(1);}continue;}
                None=>break,
            },
            job=jobs.recv()=>match job{
                Some(op)=>{if !accept(&lane,op,&mut queue,&mut ops,&mut active).await{break;}continue;}
                None=>break,
            },
            _=async{match deadline{Some(t)=>tokio::time::sleep_until(t).await,None=>std::future::pending().await}}=>{
                if !monitored{continue;}
                if !metrics_poll(&lane,&session,&mut channel,&watched).await{monitored=false;first=true;continue;}
                next=tokio::time::Instant::now()+if first{METRICS_WARMUP}else{METRICS_INTERVAL};first=false;
                continue;
            }
        }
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
    ops: &mut mpsc::Receiver<Op>,
    jobs: &mpsc::Sender<FileOp>,
    signals: &mpsc::UnboundedSender<TransferSignal>,
    metrics: &watch::Sender<bool>,
) -> Result<Option<String>> {
    let mut stop = lane.stop.clone();
    let mut exit = None;
    let mut tunnel = tokio::task::JoinSet::new();
    let mut socks: Option<socks_lane::Running> = None;
    let epoch = mux::epoch();
    let (mtx, mrx) = mpsc::channel(48);
    let mut background = std::pin::pin!(mux::serve(session, lane, epoch, mrx));
    let outcome=async{lane.connected().await?;
    loop {
        tokio::select! {biased;_=cancelled(&mut stop)=>break,
        finished=&mut background=>{finished?;break;},
        command=ops.recv()=>match command{
         Some(Op::Mux(generation,op))=>{
             if generation==epoch && mtx.try_send(op).is_err(){
                 lane.publish(Event::Mux{pane:lane.id,epoch,reply:portico_model::mux::Reply::Error(lane.text("Фоновый терминал занят","Background terminal busy"))}).await?;
             }
         },
         None=>break,Some(Op::Rdp(_)|Op::RdpResize{..})=>bail!("Incorrect input type"),Some(Op::Input(bytes))=>for part in bytes.chunks(64*1024){tokio::select!{biased;_=cancelled(&mut stop)=>return Ok(None),out=pty.write(part)=>out.map_err(|e|from_ssh(lane,e))?}},Some(Op::Resize(s))=>{pty.resize(net_size(s)).await.map_err(|e|from_ssh(lane,e))?;},Some(Op::File(FileOp::Watch(enable)))=>{metrics.send_replace(enable);},Some(Op::File(FileOp::Tunnel{remote_port,local_port}))=>tunnel_command(lane,session,&mut tunnel,remote_port,local_port).await?,Some(Op::File(FileOp::Socks(enable)))=>socks_command(lane,session,&mut socks,enable).await?,
         Some(Op::File(FileOp::Cancel(id)))=>{let _=signals.send(TransferSignal::Cancel(id));},
         Some(Op::File(FileOp::Pause(id,value)))=>{let _=signals.send(TransferSignal::Pause(id,value));},
         Some(Op::File(op))=>if let Err(err)=jobs.try_send(op){let op=err.into_inner();lane.publish(op.error(lane.id,lane.text("Очередь SFTP занята","SFTP queue is busy"))).await?;}},
        event=pty.read()=>match event{PtyEvent::Output(bytes)|PtyEvent::Extended{bytes,..}=>lane.publish(Event::Bytes{pane:lane.id,bytes}).await?,PtyEvent::ExitStatus(s)=>exit=Some(s),PtyEvent::Eof|PtyEvent::Closed=>break}
        }
    }
    Ok(exit
        .map(|s| format!("{}: {s}", lane.text("Код выхода", "Exit code"))))}.await;
    tunnel.shutdown().await;
    if let Some(running) = socks.take() {
        running.stop().await;
    }
    outcome
}
/// One complete login: host key check, credential request and PTY. The
/// automatic reconnect calls exactly this, so a retry can never skip the pin
/// check, a key approval or an interactive question — it asks again instead.
async fn connect_session(
    lane: &Lane,
    store: &SharedStore,
    p: &ProfileMeta,
    login: SshLogin,
    size: TerminalSize,
) -> Result<(Arc<Session>, Pty)> {
    let mut stop = lane.stop.clone();
    let session = tokio::select! {
        biased;
        _ = cancelled(&mut stop) => bail!("Cancelled"),
        session = authenticate(lane, store, p, login) => Arc::new(session?),
    };
    let pty = session
        .open_pty("xterm-256color", net_size(size))
        .await
        .map_err(|e| from_ssh(lane, e))?;
    Ok((session, pty))
}

/// Runs one established session until its shell ends.
///
/// `Ok(Some(text))` — the server sent an exit status: the shell ended and
/// nothing is retried. `Ok(None)` — the channel closed without one, i.e. the
/// link was lost and the caller may reconnect.
async fn session_loop(
    session: &Arc<Session>,
    lane: &Lane,
    pty: &mut Pty,
    ops: &mut mpsc::Receiver<Op>,
    store: &SharedStore,
) -> Result<Option<String>> {
    let (tx, rx) = mpsc::channel(8);
    let (signals, cancel_rx) = mpsc::unbounded_channel::<TransferSignal>();
    let (file_stop, file_quit) = watch::channel(false);
    let (metrics, metrics_watch) = watch::channel(false);
    let mut worker = tokio::spawn(files(
        store.clone(),
        lane.clone(),
        session.clone(),
        rx,
        cancel_rx,
        file_quit,
        metrics_watch,
    ));
    let end = terminal_loop(session, lane, pty, ops, &tx, &signals, &metrics).await;
    lane.ready.store(false, Ordering::Release);
    metrics.send_replace(false);
    file_stop.send_replace(true);
    drop(tx);
    // A dead link cannot retire its SFTP channel promptly: the close waits for
    // a transport timeout. Waiting for it here would keep the pane silent for
    // seconds after the loss, before any reconnect notice. The channel belongs
    // to a session that is already gone, so give the worker a short grace and
    // drop it; an unfinished stage file stays behind for the engine's own
    // cleanup instead of blocking the user.
    if tokio::time::timeout(CLOSE_GRACE, &mut worker)
        .await
        .is_err()
    {
        worker.abort();
        let _ = worker.await;
    }
    if !*lane.stop.borrow() {
        lane.publish(Event::TransferChannelClosed(lane.id)).await?;
    }
    end
}

/// Reconnects a session that was lost after it had been established.
///
/// The policy is bounded and every wait is reported to the pane before it
/// starts, so the user sees the attempt count and the delay instead of a dead
/// tab. Cancellation comes from the lane's own stop token: dropping the future
/// aborts an attempt in flight, including its half-open connection.
async fn reconnect(
    lane: &Lane,
    store: &SharedStore,
    p: &ProfileMeta,
    login: SshLogin,
    size: TerminalSize,
    stop: &mut watch::Receiver<bool>,
) -> Result<Option<(Arc<Session>, Pty)>> {
    let policy = ReconnectPolicy::default();
    let mut supervisor = Supervisor::new(policy);
    let last = Arc::new(Mutex::new(None::<String>));
    let notice = lane.clone();
    let mut report = move |attempt: u32, delay: Duration| {
        let message = format!(
            "{} {attempt}/{} · {:.1}s",
            notice.text(
                "Соединение потеряно. Переподключение",
                "Connection lost. Reconnecting"
            ),
            policy.max_attempts,
            delay.as_secs_f64()
        );
        // The window may already be gone; that is not a session error.
        let _ = notice.bus.send(notice.state(Stage::Connecting, message));
    };
    let slot = last.clone();
    let mut connect = || {
        let (lane, store, p, slot) = (lane.clone(), store.clone(), p.clone(), slot.clone());
        async move {
            let result = connect_session(&lane, &store, &p, login, size).await;
            if let Err(error) = &result
                && let Ok(mut held) = slot.lock()
            {
                *held = Some(format!("{error:#}"));
            }
            result
        }
    };
    let outcome = tokio::select! {
        biased;
        _ = cancelled(stop) => return Ok(None),
        outcome = supervisor.run(&mut connect, &mut report) => outcome,
    };
    match outcome {
        Outcome::Connected(pair) => Ok(Some(pair)),
        Outcome::Cancelled => Ok(None),
        Outcome::Exhausted => {
            let why = last
                .lock()
                .ok()
                .and_then(|held| held.clone())
                .unwrap_or_default();
            bail!(format!(
                "{} {why}",
                lane.text(
                    "Не удалось восстановить соединение.",
                    "Could not restore the connection."
                )
            ))
        }
    }
}

pub(crate) async fn run(
    lane: &Lane,
    store: SharedStore,
    p: ProfileMeta,
    login: SshLogin,
    size: TerminalSize,
    mut ops: mpsc::Receiver<Op>,
) -> Result<String> {
    let mut stop = lane.stop.clone();
    let mut first = true;
    loop {
        let (session, mut pty) = if first {
            tokio::select! {
                biased;
                _ = cancelled(&mut stop) => return Ok(String::new()),
                pair = connect_session(lane, &store, &p, login, size) => pair?,
            }
        } else {
            match reconnect(lane, &store, &p, login, size, &mut stop).await? {
                Some(pair) => pair,
                None => return Ok(String::new()),
            }
        };
        first = false;
        let end = session_loop(&session, lane, &mut pty, &mut ops, &store).await;
        // Same budget as the SFTP worker: closing a channel over a link that is
        // already gone only waits for a transport timeout, and the reconnect
        // notice must not sit behind it.
        let _ = tokio::time::timeout(CLOSE_GRACE, pty.close()).await;
        if let Ok(done) = Arc::try_unwrap(session) {
            let _ = tokio::time::timeout(CLOSE_GRACE, done.close()).await;
        }
        match end {
            // A reported exit status is a finished shell, not a lost link.
            Ok(Some(text)) => return Ok(text),
            Ok(None) => {}
            Err(error) => return Err(error),
        }
        if *lane.stop.borrow() {
            return Ok(String::new());
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cleanup_keeps_the_localized_cause_without_exposing_peer_details() {
        use portico_model::Language;
        for lang in [Language::Ru, Language::En] {
            let lane = Lane {
                id: 1,
                lang,
                bus: crate::routing::Bus(std::sync::mpsc::sync_channel(1).0),
                stop: watch::channel(false).1,
                gate: Arc::new(Mutex::new(None)),
                ready: Arc::default(),
                connected_at: Arc::default(),
            };
            for cause in [
                Error::Conflict,
                Error::Cancelled,
                Error::Timeout("peer detail"),
            ] {
                let warning = lane.text(
                    "Не удалось подтвердить очистку временного файла.",
                    "Staging file cleanup could not be confirmed.",
                );
                let expected = match cause {
                    Error::Conflict => from_ssh(&lane, Error::Conflict),
                    Error::Cancelled => from_ssh(&lane, Error::Cancelled),
                    _ => from_ssh(&lane, Error::Timeout("other")),
                };
                let with_cleanup = |cause| Error::Cleanup {
                    operation: Box::new(cause),
                    cleanup: Box::new(Error::Timeout("private detail")),
                };
                let nested = matches!(cause, Error::Timeout(_));
                let err = with_cleanup(cause);
                let err = if nested { with_cleanup(err) } else { err };
                assert_eq!(
                    from_ssh(&lane, err).to_string(),
                    format!("{expected} {warning}")
                );
            }
        }
    }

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

    #[test]
    fn auto_key_uses_only_a_matching_unencrypted_file() {
        let entry = portico_model::keys::KeyEntry {
            id: 1,
            label: "work".into(),
            algorithm: portico_model::keys::Algorithm::Ed25519,
            fingerprint: "e2zq7NBcN4pFMjFGGOlQd0FgF0GFA0GF0AEB0D0B0AX".into(),
            comment: String::new(),
            path: "/home/user/.ssh/id_ed25519".into(),
        };
        assert_eq!(
            auto_key(
                &entry,
                &portico_ssh::KeyFileProbe::Usable(
                    "e2zq7NBcN4pFMjFGGOlQd0FgF0GFA0GF0AEB0D0B0AX".into()
                )
            ),
            AutoKey::Use
        );
        // The transport reports the OpenSSH spelling; the list stores the bare
        // one, so both must compare equal.
        assert_eq!(
            auto_key(
                &entry,
                &portico_ssh::KeyFileProbe::Usable(
                    "SHA256:e2zq7NBcN4pFMjFGGOlQd0FgF0GFA0GF0AEB0D0B0AX=".into()
                )
            ),
            AutoKey::Use
        );
        assert_eq!(
            auto_key(
                &entry,
                &portico_ssh::KeyFileProbe::Usable(
                    "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into()
                )
            ),
            AutoKey::Refuse,
            "a replaced key file must stop the login, not be used silently"
        );
        assert_eq!(
            auto_key(&entry, &portico_ssh::KeyFileProbe::NeedsPassphrase),
            AutoKey::Prompt,
            "an encrypted key falls back to the prompt that can take a passphrase"
        );
        assert_eq!(
            auto_key(&entry, &portico_ssh::KeyFileProbe::Unusable),
            AutoKey::Prompt
        );
    }

    #[test]
    fn offered_key_reads_the_default_from_a_stored_record() {
        let dir = std::env::temp_dir().join(format!(
            "portico-keys-offer-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = portico_profiles::Store::open(&dir).unwrap();
        assert!(offered_key(&store).is_none(), "no record offers nothing");
        store
                    .save_keys(
                        "portico-keys;1\nE\t1\ted25519\te2zq7NBcN4pFMjFGGOlQd0FgF0GFA0GF0AEB0D0B0AX\twork\t\thome-relative\n",
                    )
                    .unwrap_err();
        store
                    .save_keys(
                        "portico-keys;1\nE\t1\ted25519\te2zq7NBcN4pFMjFGGOlQd0FgF0GFA0GF0AEB0D0B0AX\twork\t\t/home/user/.ssh/id_ed25519\n",
                    )
                    .unwrap();
        assert_eq!(
            offered_key(&store).map(|e| e.id),
            Some(1),
            "the only entry is offered"
        );
        store
                    .save_keys(
                        "portico-keys;1\nE\t1\ted25519\te2zq7NBcN4pFMjFGGOlQd0FgF0GFA0GF0AEB0D0B0AX\twork\t\t/home/user/.ssh/id_ed25519\nE\t2\ted25519\tAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\tother\t\t/home/user/.ssh/other\n",
                    )
                    .unwrap();
        assert!(
            offered_key(&store).is_none(),
            "two keys without a default must ask, never guess"
        );
        store
                    .save_keys(
                        "portico-keys;1\nE\t1\ted25519\te2zq7NBcN4pFMjFGGOlQd0FgF0GFA0GF0AEB0D0B0AX\twork\t\t/home/user/.ssh/id_ed25519\nE\t2\ted25519\tAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\tother\t\t/home/user/.ssh/other\nD\t2\n",
                    )
                    .unwrap();
        assert_eq!(offered_key(&store).map(|e| e.id), Some(2));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
