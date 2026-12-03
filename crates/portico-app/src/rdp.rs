//! Own exactly one graphical pane and one TCP connection throughout trust, login and display.
use crate::routing::{Expected, Lane, Op, Reply, SharedStore, cancelled, guard};
use anyhow::{Result, anyhow, bail};
use portico_model::{Event, ProfileMeta, Protocol, SecretText, Stage, rdp::Screen};
use portico_profiles::Store;
use portico_rdp::{
    peer,
    session::{Desktop, Failure, Step},
};
use std::{
    net::{Shutdown, TcpStream},
    time::Duration,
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
fn identity(store: &Store, p: &ProfileMeta) -> Result<()> {
    if p.protocol != Protocol::Rdp
        || !store
            .snapshot()
            .profiles
            .iter()
            .any(|row| row.same_destination(p))
    {
        bail!("Назначение RDP изменилось / RDP destination changed")
    }
    Ok(())
}
fn trusted(store: &Store, p: &ProfileMeta, fp: &str) -> Result<()> {
    identity(store, p)?;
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
async fn credential(lane: &Lane, s: &SharedStore, p: &ProfileMeta, fp: &str) -> Result<SecretText> {
    alive(lane)?;
    let stored = {
        let store = guard(s)?;
        trusted(&store, p, fp)?;
        alive(lane)?;
        store.with_transport_password(&p.id, Protocol::Rdp, &p.host, p.port, &p.username, |v| {
            v.map(|pw| SecretText::new(pw.to_owned()))
        })?
    };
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
        trusted(&store, p, fp)?;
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
pub(crate) async fn run(
    lane: &Lane,
    store: SharedStore,
    p: ProfileMeta,
    mut ops: mpsc::Receiver<Op>,
) -> Result<String> {
    if p.username.trim().is_empty() {
        bail!(lane.text(
            "Укажите пользователя в профиле RDP.",
            "Set a username in the RDP profile."
        ));
    }
    let prior = {
        let s = guard(&store)?;
        identity(&s, &p)?;
        s.rdp_pin(&p.host, p.port)?.map(str::to_owned)
    };
    let mut stop = lane.stop.clone();
    let opened = tokio::select! {biased;_=cancelled(&mut stop)=>bail!("Closed"),result=timeout(Duration::from_secs(8),tokio::net::TcpStream::connect((p.host.as_str(),p.port)))=>result};
    let stream = opened
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| {
            anyhow!(lane.text(
                "Не удалось соединиться с RDP-сервером.",
                "Could not connect to the RDP server."
            ))
        })?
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
        use portico_rdp::Error::*;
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
        identity(&s, &p)?;
        alive(lane)?;
        s.pin_rdp_leaf(&p.host, p.port, &fp)?;
    }
    lane.publish(lane.state(Stage::Authenticating, String::new()))
        .await?;
    let secret = credential(lane, &store, &p, &fp).await?;
    let user = p.username;
    let cancel = lane.stop.clone();
    let login = task::spawn_blocking(move || {
        if *cancel.borrow() {
            return Err(Failure::Transport);
        }
        Desktop::login_with_options(verified, &user, secret, p.resolution, p.rdp_options)
    });
    let mut desktop = bounded(lane, &socket, login, Duration::from_secs(25))
        .await?
        .map_err(|e| failure(lane, e))?;
    alive(lane)?;
    let screen = Screen::default();
    lane.connected().await?;
    lane.publish(Event::RdpScreen {
        pane: lane.id,
        screen: screen.clone(),
    })
    .await?;
    let own = lane.clone();
    let mut active = task::spawn_blocking(move || -> Result<()> {
        loop {
            if *own.stop.borrow() {
                return Ok(());
            }
            for _ in 0..8 {
                match ops.try_recv() {
                    Ok(Op::Rdp(events)) => desktop.input(&events).map_err(|e| failure(&own, e))?,
                    Ok(_) => bail!("Incorrect RDP input type"),
                    Err(mpsc::error::TryRecvError::Disconnected) => return Ok(()),
                    Err(mpsc::error::TryRecvError::Empty) => break,
                }
            }
            match desktop.advance(&screen).map_err(|e| failure(&own, e))? {
                Step::Closed => return Ok(()),
                Step::Idle | Step::Updated => {}
            }
        }
    });
    tokio::select! {biased;_=cancelled(&mut stop)=>{socket.interrupt();let _=active.await;},out=&mut active=>{out.map_err(|_|anyhow!("RDP worker stopped"))??;}}
    Ok(lane.text("Соединение RDP закрыто.", "RDP connection closed."))
}
