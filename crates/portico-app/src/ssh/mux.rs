//! A secondary PTY per verified SSH transport. Dropping this future closes
//! only our client; no kill, forced detach, keystroke replay or shell injection.
use super::{AtomicU64, Event, Lane, Ordering, Pty, PtyEvent, Result, Session, mpsc};
use portico_model::mux::{Reply, Request};
use portico_ssh::TerminalSize;
static EPOCH: AtomicU64 = AtomicU64::new(1);
pub(super) fn epoch() -> u64 {
    EPOCH.fetch_add(1, Ordering::Relaxed)
}
struct Active {
    pty: Pty,
    token: u64,
    readonly: bool,
    installer: bool,
    code: Option<u32>,
}
struct Channel<'a> {
    session: &'a Session,
    lane: &'a Lane,
    epoch: u64,
    active: Option<Active>,
    size: TerminalSize,
    next: u64,
}
impl Channel<'_> {
    async fn send(&self, reply: Reply) -> Result<()> {
        self.lane
            .publish(Event::Mux {
                pane: self.lane.id,
                epoch: self.epoch,
                reply,
            })
            .await
    }
    async fn refresh(&self) -> Result<()> {
        let inventory = self.session.mux_inventory().await?;
        self.send(Reply::Inventory(inventory)).await
    }
    async fn retire(&mut self) -> Result<()> {
        if let Some(active) = self.active.take() {
            let status = active.pty.close().await;
            self.send(Reply::Closed {
                token: active.token,
                code: active.code,
            })
            .await?;
            if active.code.is_none() {
                status?;
            }
        }
        Ok(())
    }
    async fn act(&mut self, op: Request) -> Result<()> {
        match op {
            Request::Refresh => return self.refresh().await,
            Request::Detach => {
                if self.active.as_ref().is_some_and(|a| a.installer) {
                    anyhow::bail!("finish installation first");
                }
                self.retire().await?;
                return self.refresh().await;
            }
            Request::Keys { token, bytes } => {
                if let Some(a) = self
                    .active
                    .as_ref()
                    .filter(|a| a.token == token && !a.readonly)
                {
                    for part in bytes.chunks(65536) {
                        a.pty.write(part).await?;
                    }
                }
                return Ok(());
            }
            Request::Resize { token, cols, rows } => {
                if let Some(a) = self.active.as_ref().filter(|a| a.token == token) {
                    self.size = TerminalSize::cells(cols.into(), rows.into());
                    a.pty.resize(self.size).await?;
                }
                return Ok(());
            }
            Request::Deploy { arch } => {
                if self.active.is_some() {
                    anyhow::bail!("detach before install");
                }
                self.session.deploy_mux_tools(&arch).await?;
                return self.refresh().await;
            }
            _ => {}
        }
        if self.active.as_ref().is_some_and(|a| a.installer) {
            anyhow::bail!("installation active");
        }
        self.retire().await?;
        let (pty, label, readonly, installer) = match op {
            Request::Attach(target) => {
                let p = self.session.mux_attach(&target, self.size).await?;
                (
                    p,
                    format!("{} · {}", target.engine.label(), target.label),
                    target.occupied,
                    false,
                )
            }
            Request::Create { engine, name } => {
                let p = self.session.mux_create(engine, &name, self.size).await?;
                (p, format!("{} · {name}", engine.label()), false, false)
            }
            Request::Install {
                engine,
                package,
                root,
            } => {
                let p = self
                    .session
                    .mux_install(engine, package, root, self.size)
                    .await?;
                (p, format!("Install · {}", engine.label()), false, true)
            }
            _ => unreachable!(),
        };
        let token = self.next;
        self.next = self
            .next
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("session limit"))?;
        self.active = Some(Active {
            pty,
            token,
            readonly,
            installer,
            code: None,
        });
        self.send(Reply::Opened {
            token,
            label,
            readonly,
            installer,
        })
        .await
    }
    async fn output(&mut self, event: PtyEvent) -> Result<()> {
        let Some(active) = &mut self.active else {
            return Ok(());
        };
        let token = active.token;
        match event {
            PtyEvent::Output(bytes) | PtyEvent::Extended { bytes, .. } => {
                self.send(Reply::Output { token, bytes }).await
            }
            PtyEvent::ExitStatus(code) => {
                active.code = Some(code);
                Ok(())
            }
            PtyEvent::Eof => Ok(()),
            PtyEvent::Closed => {
                let _ = self.retire().await;
                self.refresh().await
            }
        }
    }
}
pub(super) async fn serve(
    session: &Session,
    lane: &Lane,
    epoch: u64,
    mut rx: mpsc::Receiver<Request>,
) -> Result<()> {
    let mut state = Channel {
        session,
        lane,
        epoch,
        active: None,
        size: TerminalSize::cells(80, 24),
        next: 1,
    };
    state.send(Reply::Ready).await?;
    loop {
        let outcome = tokio::select! {
            request=rx.recv()=>match request{None=>return Ok(()),Some(op)=>state.act(op).await},
            ev=async{match state.active.as_mut(){Some(active)=>active.pty.read().await,None=>std::future::pending().await}}=>state.output(ev).await,
        };
        if let Err(error) = outcome {
            let message=match error.downcast_ref::<portico_ssh::Error>(){
                Some(portico_ssh::Error::EntryChanged)=>lane.text("Состояние изменилось. Обновите список.","State changed. Refresh the list."),
                Some(portico_ssh::Error::StageUnconfirmed|portico_ssh::Error::StageNotPrivate)=>lane.text("Portico Tools: не прошла проверка подписи, данных или прав.","Portico Tools: signature, bytes or permissions failed verification."),
                Some(portico_ssh::Error::DestinationExists)=>lane.text("Каталог Portico Tools уже существует, замена запрещена.","Portico Tools exists; refusing to overwrite."),
                _=>lane.text("Не удалось выполнить операцию. Проверьте доступ к SSH-каналам, права и обновите список.","Operation failed. Check SSH channels and permissions, then refresh."),
            };
            state.send(Reply::Error(message)).await?;
        }
    }
}
