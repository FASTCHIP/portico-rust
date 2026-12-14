#![cfg(feature = "desktop-session")]
//! Стенд обмена `cliprdr` между **двумя процессами** операционной системы.
//!
//! Оба конца — независимые [`Channel`] в разных процессах, соединённые TCP
//! через `localhost`. Дочерний процесс — это тот же тестовый бинарь, запущенный
//! с переменной окружения и фильтром по имени теста; обычный прогон `cargo test`
//! этот тест-близнец пропускает мгновенно. Общего состояния между концами нет:
//! ни `Arc`, ни статики, ни файлов — только байты сокета.
//!
//! Это всё ещё не живой сервер RDP: партнёр написан нами. Стенд доказывает
//! обмен PDU через границу процесса, но не совместимость с чужим сервером.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use portico_model::rdp::clipboard::{
    CAPS_VERSION_1, CapSet, Channel, MSG_FORMAT_DATA_REQUEST, MSG_FORMAT_LIST, Policy,
    capabilities, format_data_request, format_list, monitor_ready,
};

const PEER_ADDR: &str = "PORTICO_CLIP_PEER_ADDR";
const PEER_MODE: &str = "PORTICO_CLIP_PEER_MODE";
const PEER_TEST: &str = "peer_process_acts_as_the_remote_end";

const PARENT_TEXT: &str = "текст из Portico\nвторая строка";
const REMOTE_TEXT: &str = "ответ удалённой стороны";

const HEADER: usize = 8;
const MAX_PDU: usize = 1 << 20;

fn both() -> Policy {
    Policy {
        to_remote: true,
        to_local: true,
    }
}

/// Потоковый разбор кадров без потери частично прочитанного.
///
/// `read_exact` по таймауту уже съеденные байты не возвращает, поэтому здесь
/// накапливающий буфер: таймаут — это «данных пока нет», а не сброс кадра.
#[derive(Default)]
struct Frames {
    buf: Vec<u8>,
    closed: bool,
}

impl Frames {
    /// Один кадр, если он пришёл целиком. `None` — данных пока нет.
    fn next(&mut self, io: &mut TcpStream) -> io::Result<Option<Vec<u8>>> {
        let mut chunk = [0u8; 4096];
        while !self.closed {
            match io.read(&mut chunk) {
                // Закрытие не отменяет уже принятые байты: сначала отдаём
                // накопленные кадры, и только потом сообщаем об EOF.
                Ok(0) => self.closed = true,
                Ok(n) => {
                    self.buf.extend_from_slice(&chunk[..n]);
                    if n < chunk.len() {
                        break;
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => break,
                Err(e) => return Err(e),
            }
        }
        if self.buf.len() < HEADER {
            if self.closed {
                return Err(ErrorKind::UnexpectedEof.into());
            }
            return Ok(None);
        }
        let len = u32::from_le_bytes([self.buf[4], self.buf[5], self.buf[6], self.buf[7]]) as usize;
        if len > MAX_PDU {
            return Err(ErrorKind::InvalidData.into());
        }
        if self.buf.len() < HEADER + len {
            if self.closed {
                // Кадр оборван закрытием: это не «данных пока нет».
                return Err(ErrorKind::UnexpectedEof.into());
            }
            return Ok(None);
        }
        let pdu = self.buf[..HEADER + len].to_vec();
        self.buf.drain(..HEADER + len);
        Ok(Some(pdu))
    }
}

fn msg_type(pdu: &[u8]) -> u16 {
    u16::from_le_bytes([pdu[0], pdu[1]])
}

fn write_pdu(io: &mut TcpStream, pdu: &[u8]) -> io::Result<()> {
    io.write_all(pdu)?;
    io.flush()
}

/// Клиент после подключения не отправляет ничего: инициатор — сервер
/// (MS-RDPECLIP §1.3.2.1). Возвращает, ушло ли объявление формата.
fn begin(io: &mut TcpStream, ch: &mut Channel) -> io::Result<bool> {
    let pdus = ch.start();
    let announced = pdus.iter().any(|pdu| msg_type(pdu) == MSG_FORMAT_LIST);
    for pdu in pdus {
        write_pdu(io, &pdu)?;
    }
    Ok(announced)
}

/// Серверная сторона стенда: свои возможности, Monitor Ready и, если текст уже
/// предложен, объявление формата. Только эти PDU открывают обмен.
fn open_as_server(io: &mut TcpStream, has_text: bool) -> io::Result<()> {
    write_pdu(io, &capabilities(&[CapSet::general(CAPS_VERSION_1, 0)]))?;
    write_pdu(io, &monitor_ready())?;
    if has_text {
        write_pdu(io, &format_list(&[13]))?;
    }
    Ok(())
}

fn answer(io: &mut TcpStream, replies: Vec<Vec<u8>>) -> io::Result<usize> {
    let n = replies.len();
    for pdu in replies {
        write_pdu(io, &pdu)?;
    }
    Ok(n)
}

struct Peer(Option<Child>);

impl Peer {
    fn spawn(addr: &str, mode: &str) -> Self {
        let exe = std::env::current_exe().expect("current test executable");
        let child = Command::new(exe)
            .args(["--exact", PEER_TEST, "--nocapture", "--test-threads=1"])
            .env(PEER_ADDR, addr)
            .env(PEER_MODE, mode)
            // Файлов ребёнок не пишет: только сокет.
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("peer process");
        // Второй конец — действительно другой процесс, а не копия нашего.
        assert_ne!(
            child.id(),
            std::process::id(),
            "партнёр обязан быть отдельным процессом"
        );
        Self(Some(child))
    }

    fn finish(mut self) {
        let child = self.0.take().expect("child");
        let out = child.wait_with_output().expect("peer exit");
        assert!(
            out.status.success(),
            "дочерний процесс упал: {:?}\nstdout:\n{}\nstderr:\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn accept(listener: &TcpListener) -> TcpStream {
    listener.set_nonblocking(true).expect("nonblocking");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).expect("blocking");
                stream.set_nodelay(true).expect("nodelay");
                stream
                    .set_read_timeout(Some(Duration::from_millis(50)))
                    .expect("timeout");
                return stream;
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "дочерний процесс не подключился");
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("accept: {e}"),
        }
    }
}

/// Родитель: предлагает текст, принимает ответный, проверяет запрос вставки.
#[test]
fn two_processes_exchange_text_in_both_directions() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback");
    let addr = listener.local_addr().expect("addr").to_string();
    let peer = Peer::spawn(&addr, "both");
    let mut io = accept(&listener);
    let mut frames = Frames::default();

    let mut ch = Channel::new(both());
    ch.offer(PARENT_TEXT).expect("offer");
    let mut announced_own = begin(&mut io, &mut ch).expect("begin");

    let mut requests = 0usize;
    let mut requested = false;
    let mut incoming = None;
    let deadline = Instant::now() + Duration::from_secs(20);
    while (incoming.is_none() || requests == 0) && Instant::now() < deadline {
        match frames.next(&mut io) {
            Ok(Some(pdu)) => {
                if msg_type(&pdu) == MSG_FORMAT_DATA_REQUEST {
                    requests += 1;
                }
                let replies = ch.on_message(&pdu);
                answer(&mut io, replies).expect("answer");
            }
            Ok(None) => {}
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => break,
            Err(e) => panic!("read: {e}"),
        }
        // Свой запрос: забрать текст партнёра так же, как это делает продукт.
        if !requested && let Ok(request) = ch.request_text() {
            write_pdu(&mut io, &request).expect("request");
            requested = true;
        }
        // Партнёр прислал свой текст: объявляем собственный один раз.
        if ch.ready() && !announced_own {
            let announced = ch.announce();
            if !announced.is_empty() {
                answer(&mut io, announced).expect("announce");
                announced_own = true;
            }
        }
        if let Some(text) = ch.take_incoming() {
            incoming = Some(text);
        }
    }

    assert_eq!(incoming.as_deref(), Some(REMOTE_TEXT), "текст партнёра");
    assert!(requests >= 1, "партнёр должен был запросить наш текст");
    assert_eq!(ch.take_incoming(), None, "текст отдаётся один раз");

    // Лишних PDU нет: после обмена партнёр молчит, подтверждений не размножаем.
    let quiet = Instant::now() + Duration::from_millis(600);
    while Instant::now() < quiet {
        match frames.next(&mut io) {
            Ok(Some(pdu)) => {
                let replies = ch.on_message(&pdu);
                assert!(
                    replies.is_empty(),
                    "после обмена канал не должен отвечать: {replies:?}"
                );
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => break,
            Err(e) => panic!("read: {e}"),
        }
    }

    // Свою сторону закрываем первыми: партнёр дочитывает поток до EOF и
    // выходит штатно — без RST, который потерял бы уже отправленные байты.
    drop(io);
    peer.finish();
}

/// Выключенная политика у второго процесса: он принимает байты, но не отвечает.
#[test]
fn two_process_disabled_policy_answers_nothing() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback");
    let addr = listener.local_addr().expect("addr").to_string();
    let peer = Peer::spawn(&addr, "off");
    let mut io = accept(&listener);
    let mut frames = Frames::default();

    let mut ch = Channel::new(both());
    ch.offer(PARENT_TEXT).expect("offer");
    // Родитель — сервер: без его Monitor Ready партнёр вообще не проснётся.
    open_as_server(&mut io, true).expect("server open");

    let deadline = Instant::now() + Duration::from_millis(900);
    let mut received = 0usize;
    while Instant::now() < deadline {
        match frames.next(&mut io) {
            Ok(Some(pdu)) => {
                received += 1;
                let replies = ch.on_message(&pdu);
                assert!(replies.is_empty(), "выключенный партнёр молчит");
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => break,
            Err(e) => panic!("read: {e}"),
        }
    }

    assert_eq!(received, 0, "ни одного PDU от выключенного партнёра");
    assert!(
        ch.take_incoming().is_none(),
        "принимать нечего: направление выключено"
    );
    drop(io);
    peer.finish();
}

/// Тест-близнец: тело выполняется только в дочернем процессе.
#[test]
fn peer_process_acts_as_the_remote_end() {
    let Ok(addr) = std::env::var(PEER_ADDR) else {
        return; // Обычный прогон: дочерний процесс не нужен.
    };
    let mode = std::env::var(PEER_MODE).unwrap_or_default();
    let mut io = TcpStream::connect(addr.as_str()).expect("peer connect");
    io.set_nodelay(true).expect("nodelay");
    io.set_read_timeout(Some(Duration::from_millis(50)))
        .expect("timeout");
    let mut frames = Frames::default();

    if mode == "off" {
        let mut ch = Channel::new(Policy::default());
        assert!(ch.start().is_empty(), "выключенный канал молчит");
        // Родитель объявляет канал; выключенная сторона принимает байты, но не
        // отвечает ни одним PDU и ничего не объявляет сама.
        let deadline = Instant::now() + Duration::from_millis(700);
        let mut seen = 0usize;
        while Instant::now() < deadline {
            match frames.next(&mut io) {
                Ok(Some(pdu)) => {
                    seen += 1;
                    assert!(
                        ch.on_message(&pdu).is_empty(),
                        "выключенный канал не отвечает"
                    );
                    assert!(ch.announce().is_empty(), "выключенный канал не объявляет");
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => break,
                Err(e) => panic!("peer read: {e}"),
            }
        }
        assert!(seen >= 1, "родитель обязан был прислать Monitor Ready");
        assert!(
            seen <= 3,
            "кроме возможностей, Monitor Ready и Format List ничего быть не должно"
        );
        assert!(ch.take_incoming().is_none());
        return;
    }

    let mut ch = Channel::new(both());
    ch.offer(REMOTE_TEXT).expect("offer");
    // Дочерний процесс играет сервер: возможности и Monitor Ready первыми.
    open_as_server(&mut io, true).expect("server open");

    let mut requested = false;
    let mut saw_formats = false;
    let mut incoming = None;
    let deadline = Instant::now() + Duration::from_secs(20);
    // Выходим только по EOF от родителя: закрыть сокет с непрочитанными
    // байтами значило бы послать RST и потерять собственный ответ.
    while Instant::now() < deadline {
        match frames.next(&mut io) {
            Ok(Some(pdu)) => {
                if msg_type(&pdu) == MSG_FORMAT_LIST {
                    saw_formats = true;
                }
                let replies = ch.on_message(&pdu);
                answer(&mut io, replies).expect("answer");
            }
            Ok(None) => {}
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => break,
            Err(e) => panic!("peer read: {e}"),
        }
        // Сервер запрашивает текст клиента после его Format List.
        if !requested && saw_formats {
            write_pdu(&mut io, &format_data_request(13)).expect("request");
            requested = true;
        }
        if let Some(text) = ch.take_incoming() {
            incoming = Some(text);
        }
    }

    assert_eq!(
        incoming.as_deref(),
        Some(PARENT_TEXT),
        "текст родителя дошёл целиком"
    );
    assert_eq!(ch.take_incoming(), None, "текст отдаётся один раз");
}
