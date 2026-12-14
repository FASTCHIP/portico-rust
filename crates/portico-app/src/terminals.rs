use crate::routing::{Lane, Op, cancelled};
use anyhow::{Context, Result, bail};
use portico_model::{Event, ProfileMeta, Stage};
use portico_terminal::{
    LocalPty, LocalShell, TerminalSize,
    telnet::{TelnetEvent, TelnetSession},
};
use std::{
    io::{Read, Write},
    path::PathBuf,
    sync::{atomic::Ordering, mpsc as sq},
    thread,
    time::Duration,
};
use tokio::sync::mpsc;

pub(crate) async fn local(
    lane: &Lane,
    size: TerminalSize,
    ops: mpsc::Receiver<Op>,
) -> Result<String> {
    let l = lane.clone();
    tokio::task::spawn_blocking(move || local_native(l, size, ops))
        .await
        .context("Local terminal task stopped")?
}
fn local_native(lane: Lane, size: TerminalSize, mut ops: mpsc::Receiver<Op>) -> Result<String> {
    if *lane.stop.borrow() {
        return Ok(String::new());
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir());
    let mut pty = LocalPty::open(LocalShell::PlatformDefault, size, home.as_deref())?;
    let mut r = pty.take_output()?;
    let mut w = pty.take_input_writer()?;
    let (wtx, wops) = sq::sync_channel::<Vec<u8>>(16);
    let (fault, ferr) = sq::channel();
    let writer = thread::Builder::new()
        .name("portico-local-input".into())
        .spawn(move || {
            while let Ok(data) = wops.recv() {
                if w.write_all(&data).and_then(|_| w.flush()).is_err() {
                    let _ = fault.send(());
                    break;
                }
            }
        })?;
    lane.ready.store(true, Ordering::Release);
    lane.bus
        .emit_blocking(lane.state(Stage::Connected, String::new()), &lane.stop)?;
    let view = lane.clone();
    let reader = thread::Builder::new()
        .name("portico-local-output".into())
        .spawn(move || {
            let mut buf = [0; 8192];
            loop {
                match r.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if view
                            .bus
                            .emit_blocking(
                                Event::Bytes {
                                    pane: view.id,
                                    bytes: buf[..n].to_vec(),
                                },
                                &view.stop,
                            )
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        })?;
    let end: Result<String> = (|| {
        loop {
            if *lane.stop.borrow() {
                break Ok(String::new());
            }
            if let Some(code) = pty.try_exit()? {
                break Ok(format!("{}: {code}", lane.text("Код выхода", "Exit code")));
            }
            if ferr.try_recv().is_ok() {
                bail!(lane.text(
                    "Не удалось записать в локальный терминал",
                    "Local terminal write failed"
                ));
            }
            for _ in 0..32 {
                match ops.try_recv() {
                    Ok(Op::Input(b)) => match wtx.try_send(b) {
                        Ok(()) => (),
                        Err(sq::TrySendError::Full(_)) => {
                            lane.bus.emit_blocking(
                                Event::Notice(lane.text(
                                    "Очередь ввода заполнена; ввод не отправлен.",
                                    "The input queue is full; input was not sent.",
                                )),
                                &lane.stop,
                            )?;
                        }
                        Err(sq::TrySendError::Disconnected(_)) => {
                            bail!("Terminal input disconnected")
                        }
                    },
                    Ok(Op::Rdp(_) | Op::RdpResize { .. } | Op::Mux(..)) => {
                        bail!("Incorrect input type")
                    }
                    Ok(Op::Resize(s)) => pty.resize(s)?,
                    Ok(Op::File(op)) => lane.bus.emit_blocking(
                        op.error(
                            lane.id,
                            lane.text(
                                "Локальная вкладка не использует SFTP.",
                                "Local tabs do not provide SFTP.",
                            ),
                        ),
                        &lane.stop,
                    )?,
                    Err(mpsc::error::TryRecvError::Disconnected) => return Ok(String::new()),
                    Err(mpsc::error::TryRecvError::Empty) => break,
                }
            }
            thread::sleep(Duration::from_millis(8));
        }
    })();
    lane.ready.store(false, Ordering::Release);
    drop(wtx);
    let closed = pty.close();
    drop(pty);
    let _ = writer.join();
    let _ = reader.join();
    closed?;
    end
}
pub(crate) async fn telnet(
    lane: &Lane,
    p: ProfileMeta,
    size: TerminalSize,
    mut ops: mpsc::Receiver<Op>,
) -> Result<String> {
    let mut stop = lane.stop.clone();
    let mut tel = tokio::select! {biased;_=cancelled(&mut stop)=>return Ok(String::new()),v=TelnetSession::connect(&p.host,p.port,size)=>v?};
    lane.connected().await?;
    let exit:Result<()>=async{loop{tokio::select!{biased;_=cancelled(&mut stop)=>break,cmd=ops.recv()=>match cmd{None=>break,Some(Op::Rdp(_)|Op::RdpResize{..}|Op::Mux(..))=>bail!("Incorrect input type"),Some(Op::Input(b))=>tel.input(b).await?,Some(Op::Resize(s))=>tel.resize(s).await?,Some(Op::File(op))=>lane.publish(op.error(lane.id,lane.text("Telnet не поддерживает SFTP","Telnet does not provide SFTP"))).await?},event=tel.recv()=>match event{Some(TelnetEvent::Data(bytes))=>lane.publish(Event::Bytes{pane:lane.id,bytes}).await?,Some(TelnetEvent::Error(_))=>bail!(lane.text("Соединение Telnet прервано","Telnet connection failed")),None|Some(TelnetEvent::Closed)=>break}}}Ok(())}.await;
    lane.ready.store(false, Ordering::Release);
    tel.close().await;
    exit?;
    Ok(String::new())
}
