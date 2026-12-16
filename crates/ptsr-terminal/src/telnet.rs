//! Human-operated Telnet. This plaintext transport has no credential source, shell automation or implicit login.
use crate::TerminalSize;
use anyhow::{Context, Result, bail};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::mpsc,
    task::JoinHandle,
    time::{Duration, Instant, sleep_until, timeout},
};
const IAC: u8 = 255;
const DONT: u8 = 254;
const DO: u8 = 253;
const WONT: u8 = 252;
const WILL: u8 = 251;
const SB: u8 = 250;
const SE: u8 = 240;
const TTYPE: u8 = 24;
const NAWS: u8 = 31;
const ECHO: u8 = 1;
const SGA: u8 = 3;
const OFFER: [u8; 9] = [IAC, WILL, TTYPE, IAC, WILL, NAWS, IAC, DO, SGA];
const IO_BOUND: Duration = Duration::from_secs(10);
#[derive(Copy, Clone, PartialEq, Eq)]
enum State {
    Text,
    Iac,
    Option(u8),
    Sub,
    SubIac,
}
struct Codec {
    state: State,
    sub: Vec<u8>,
    naws: bool,
    ttype: bool,
    remote_echo: bool,
    remote_sga: bool,
    offered_naws: bool,
    offered_ttype: bool,
    offered_sga: bool,
    size: TerminalSize,
    after_cr: bool,
}
impl Codec {
    fn new(size: TerminalSize) -> Self {
        Self {
            state: State::Text,
            sub: Vec::new(),
            naws: false,
            ttype: false,
            remote_echo: false,
            remote_sga: false,
            offered_naws: true,
            offered_ttype: true,
            offered_sga: true,
            size,
            after_cr: false,
        }
    }
    fn partial(&self) -> bool {
        self.state != State::Text
    }
    fn window(&self, out: &mut Vec<u8>) {
        out.extend([IAC, SB, NAWS]);
        for b in self
            .size
            .cols()
            .to_be_bytes()
            .into_iter()
            .chain(self.size.rows().to_be_bytes())
        {
            out.push(b);
            if b == IAC {
                out.push(IAC);
            }
        }
        out.extend([IAC, SE]);
    }
    fn negotiate(&mut self, cmd: u8, opt: u8, out: &mut Vec<u8>) {
        match (cmd, opt) {
            (DO, NAWS) => {
                if !self.naws {
                    if !self.offered_naws {
                        out.extend([IAC, WILL, NAWS]);
                    }
                    self.naws = true;
                    self.window(out);
                }
                self.offered_naws = false;
            }
            (DO, TTYPE) => {
                if !self.ttype && !self.offered_ttype {
                    out.extend([IAC, WILL, TTYPE]);
                }
                self.ttype = true;
                self.offered_ttype = false;
            }
            (DONT, NAWS) => {
                if self.naws {
                    out.extend([IAC, WONT, NAWS]);
                }
                self.naws = false;
                self.offered_naws = false;
            }
            (DONT, TTYPE) => {
                if self.ttype {
                    out.extend([IAC, WONT, TTYPE]);
                }
                self.ttype = false;
                self.offered_ttype = false;
            }
            (WILL, ECHO) => {
                if !self.remote_echo {
                    out.extend([IAC, DO, ECHO]);
                }
                self.remote_echo = true;
            }
            (WILL, SGA) => {
                if !self.remote_sga && !self.offered_sga {
                    out.extend([IAC, DO, SGA]);
                }
                self.remote_sga = true;
                self.offered_sga = false;
            }
            (WONT, ECHO) => self.remote_echo = false,
            (WONT, SGA) => {
                self.remote_sga = false;
                self.offered_sga = false;
            }
            (DO, other) => out.extend([IAC, WONT, other]),
            (WILL, other) => out.extend([IAC, DONT, other]),
            _ => (),
        }
    }
    fn parse(&mut self, chunk: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
        let mut text = Vec::new();
        let mut reply = Vec::new();
        for &b in chunk {
            match self.state {
                State::Text if b == IAC => self.state = State::Iac,
                State::Text => text.push(b),
                State::Iac => match b {
                    IAC => {
                        text.push(IAC);
                        self.state = State::Text;
                    }
                    DO | DONT | WILL | WONT => self.state = State::Option(b),
                    SB => {
                        self.sub.clear();
                        self.state = State::Sub;
                    }
                    _ => self.state = State::Text,
                },
                State::Option(cmd) => {
                    self.negotiate(cmd, b, &mut reply);
                    self.state = State::Text;
                }
                State::Sub if b == IAC => self.state = State::SubIac,
                State::Sub => self.sub.push(b),
                State::SubIac if b == IAC => {
                    self.sub.push(IAC);
                    self.state = State::Sub;
                }
                State::SubIac if b == SE => {
                    if self.ttype && self.sub == [TTYPE, 1] {
                        reply.extend_from_slice(b"\xff\xfa\x18\x00xterm-256color\xff\xf0");
                    }
                    self.sub.clear();
                    self.state = State::Text;
                }
                State::SubIac => bail!("invalid Telnet subnegotiation"),
            }
            if self.sub.len() > 16384 {
                bail!("Telnet option exceeds size limit");
            }
        }
        Ok((text, reply))
    }
    fn wire_input(&mut self, data: &[u8]) -> Vec<u8> {
        let mut wire = Vec::with_capacity(data.len());
        for &b in data {
            if self.after_cr && b == b'\n' {
                self.after_cr = false;
                continue;
            }
            self.after_cr = false;
            match b {
                IAC => wire.extend([IAC, IAC]),
                b'\r' => {
                    wire.extend(b"\r\n");
                    self.after_cr = true;
                }
                _ => wire.push(b),
            }
        }
        wire
    }
}
/// Terminal output is never written to logs or parsed for passwords.
pub enum TelnetEvent {
    Data(Vec<u8>),
    Closed,
    Error(String),
}
impl std::fmt::Debug for TelnetEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Data(_) => "Data",
            Self::Closed => "Closed",
            Self::Error(_) => "Error",
        })
    }
}
enum Op {
    Input(Vec<u8>),
    Resize(TerminalSize),
}
pub struct TelnetSession {
    tx: mpsc::Sender<Op>,
    rx: mpsc::Receiver<TelnetEvent>,
    task: Option<JoinHandle<()>>,
}
impl TelnetSession {
    pub async fn connect(host: &str, port: u16, size: TerminalSize) -> Result<Self> {
        if host.is_empty()
            || host.len() > 255
            || port == 0
            || !host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".-_:[]".contains(&c))
        {
            bail!("invalid Telnet endpoint");
        }
        let host = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host);
        let mut stream = timeout(IO_BOUND, TcpStream::connect((host, port)))
            .await
            .context("Telnet connect timeout")??;
        timeout(IO_BOUND, stream.write_all(&OFFER)).await??;
        let (tx, ops) = mpsc::channel(16);
        let (events, rx) = mpsc::channel(32);
        let task = tokio::spawn(async move {
            let end = worker(stream, ops, &events, size).await;
            let event = match end {
                Ok(()) => TelnetEvent::Closed,
                Err(e) => TelnetEvent::Error(e.to_string()),
            };
            let _ = events.send(event).await;
        });
        Ok(Self {
            tx,
            rx,
            task: Some(task),
        })
    }
    pub async fn input(&self, bytes: Vec<u8>) -> Result<()> {
        if bytes.len() > 1024 * 1024 {
            bail!("Telnet input too large");
        }
        self.tx
            .send(Op::Input(bytes))
            .await
            .map_err(|_| anyhow::anyhow!("Telnet closed"))
    }
    pub async fn resize(&self, size: TerminalSize) -> Result<()> {
        self.tx
            .send(Op::Resize(size))
            .await
            .map_err(|_| anyhow::anyhow!("Telnet closed"))
    }
    pub async fn recv(&mut self) -> Option<TelnetEvent> {
        self.rx.recv().await
    }
    pub async fn close(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
        self.rx.close();
    }
}
impl Drop for TelnetSession {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}
async fn worker(
    mut stream: TcpStream,
    mut ops: mpsc::Receiver<Op>,
    events: &mpsc::Sender<TelnetEvent>,
    size: TerminalSize,
) -> Result<()> {
    let mut codec = Codec::new(size);
    let mut buf = [0; 8192];
    let mut fragment: Option<Instant> = None;
    loop {
        let wire = tokio::select! {
          n=stream.read(&mut buf)=>{let n=n?;if n==0{if codec.partial(){bail!("truncated Telnet option");}break;}let (text,reply)=codec.parse(&buf[..n])?;if codec.partial(){fragment.get_or_insert_with(Instant::now);}else{fragment=None;}
           if !text.is_empty() && events.send(TelnetEvent::Data(text)).await.is_err(){break;} reply},
          op=ops.recv()=>match op{Some(Op::Input(d))=>codec.wire_input(&d),Some(Op::Resize(size))=>{codec.size=size;let mut wire=Vec::new();if codec.naws{codec.window(&mut wire);}wire},None=>break},
          _=sleep_until(fragment.unwrap_or_else(Instant::now)+IO_BOUND),if fragment.is_some()=>bail!("Telnet option timed out"),
        };
        if !wire.is_empty() {
            timeout(IO_BOUND, stream.write_all(&wire))
                .await
                .context("Telnet write timeout")??;
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fragmented_ttype_gated_by_negotiation_and_suboption_is_bounded() {
        let mut codec = Codec::new(TerminalSize::new(80, 24).unwrap());
        for &b in &[IAC, SB, TTYPE, 1, IAC, SE] {
            assert!(codec.parse(&[b]).unwrap().1.is_empty());
        }
        codec.parse(&[IAC, DO, TTYPE]).unwrap();
        let mut reply = Vec::new();
        for &b in &[IAC, SB, TTYPE, 1, IAC, SE] {
            reply.extend(codec.parse(&[b]).unwrap().1);
        }
        assert_eq!(&reply, b"\xff\xfa\x18\x00xterm-256color\xff\xf0");
        codec.parse(&[IAC, SB, 42]).unwrap();
        assert!(codec.parse(&vec![1; 16384]).is_err());
    }
    #[test]
    fn manual_line_endings_and_iac_are_encoded_streamingly() {
        let mut c = Codec::new(TerminalSize::new(80, 24).unwrap());
        assert_eq!(c.wire_input(b"a\r"), b"a\r\n");
        assert_eq!(c.wire_input(b"\n\xffb"), b"\xff\xffb");
    }
}
