#![cfg(feature = "desktop-session")]
//! Стенд обмена `cliprdr` на двух концах через настоящий loopback-сокет.
//!
//! Оба конца — независимые [`Channel`] и независимые TCP-сокеты `127.0.0.1:0`.
//! Никакого общего состояния: байты действительно проходят через ядро.
//! Отправка идёт по одному байту, приём — кусками до 4 байт, поэтому
//! сборка PDU проверяется на настоящих частичных чтениях. Рамка потока
//! (8-байтовый заголовок `msgType u16 | msgFlags u16 | dataLen u32`) живёт
//! только в этом тесте: в продукте её нет.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use portico_model::rdp::clipboard::{
    CAPS_VERSION_1, CapSet, Channel, Policy, capabilities, format_data_request, format_list,
    format_list_response, monitor_ready,
};

const HEADER: usize = 8;
const MAX_PDU: usize = 65536;

struct End {
    io: TcpStream,
    channel: Channel,
    out: VecDeque<Vec<u8>>,
    inbox: Vec<u8>,
    written: usize,
    received: usize,
    poisoned: bool,
}

impl End {
    fn send(&mut self, pdu: Vec<u8>) {
        self.out.push_back(pdu);
    }

    /// Отправка по одному байту: частичная запись обязана собираться на той стороне.
    fn flush(&mut self) -> usize {
        let mut bytes = 0;
        while let Some(pdu) = self.out.pop_front() {
            for byte in pdu {
                self.io.write_all(&[byte]).expect("loopback write");
                bytes += 1;
            }
        }
        self.io.flush().expect("loopback flush");
        self.written += bytes;
        bytes
    }

    /// Чтение всего, что уже пришло, кусками не больше 4 байт.
    fn fill(&mut self) -> usize {
        let mut total = 0;
        let mut buf = [0u8; 4];
        loop {
            match self.io.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    self.inbox.extend_from_slice(&buf[..n]);
                    total += n;
                }
                Err(_) => break,
            }
        }
        self.received += total;
        total
    }

    /// Вынимает ровно один полный PDU или ничего.
    fn take_pdu(&mut self) -> Option<Vec<u8>> {
        if self.poisoned {
            return None;
        }
        if self.inbox.len() < HEADER {
            return None;
        }
        let len = u32::from_le_bytes([self.inbox[4], self.inbox[5], self.inbox[6], self.inbox[7]])
            as usize;
        if len > MAX_PDU {
            // Недопустимая длина: поток отравлен, паники быть не должно.
            self.poisoned = true;
            self.inbox.clear();
            return None;
        }
        if self.inbox.len() < HEADER + len {
            return None;
        }
        let pdu = self.inbox[..HEADER + len].to_vec();
        self.inbox.drain(..HEADER + len);
        Some(pdu)
    }

    fn pump(&mut self) -> usize {
        let mut handled = 0;
        while let Some(pdu) = self.take_pdu() {
            for reply in self.channel.on_message(&pdu) {
                self.out.push_back(reply);
            }
            handled += 1;
        }
        handled
    }
}

fn pair() -> (End, End) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback");
    let addr = listener.local_addr().expect("addr");
    let client = TcpStream::connect(addr).expect("connect loopback");
    let (server, _) = listener.accept().expect("accept loopback");
    let mut ends = Vec::new();
    for (io, channel) in [
        (
            client,
            Channel::new(Policy {
                to_remote: true,
                to_local: true,
            }),
        ),
        (
            server,
            Channel::new(Policy {
                to_remote: true,
                to_local: true,
            }),
        ),
    ] {
        io.set_read_timeout(Some(Duration::from_millis(40)))
            .expect("timeout");
        io.set_nodelay(true).expect("nodelay");
        ends.push(End {
            io,
            channel,
            out: VecDeque::new(),
            inbox: Vec::new(),
            written: 0,
            received: 0,
            poisoned: false,
        });
    }
    let b = ends.pop().expect("second end");
    let a = ends.pop().expect("first end");
    (a, b)
}

/// Крутит обмен, пока обе стороны не замолчат. Возвращает число принятых PDU.
fn run_until_quiet(a: &mut End, b: &mut End, max_rounds: usize) -> usize {
    let mut total = 0;
    for _ in 0..max_rounds {
        let wrote = a.flush() + b.flush();
        let _ = a.fill();
        let _ = b.fill();
        let handled = a.pump() + b.pump();
        total += handled;
        if handled == 0 && wrote == 0 && a.out.is_empty() && b.out.is_empty() {
            return total;
        }
        if handled > 0 && total > 64 {
            panic!("обмен не сходится: {total} PDU за {max_rounds} раундов");
        }
    }
    panic!("обмен не успокоился за {max_rounds} раундов: {total} PDU");
}

#[test]
fn text_crosses_a_loopback_socket_and_arrives_exactly_once() {
    let (mut a, mut b) = pair();
    a.channel.offer("привет\r\nмир").expect("offer");
    // Сторона `a` играет сервер: по MS-RDPECLIP инициатор — сервер,
    // клиент Monitor Ready не отправляет. Затем `a` объявляет свой текст.
    a.send(capabilities(&[CapSet::general(CAPS_VERSION_1, 0)]));
    a.send(monitor_ready());
    run_until_quiet(&mut a, &mut b, 12);
    a.send(format_list(&[13]));
    run_until_quiet(&mut a, &mut b, 12);

    // Формат согласован по сети, а не по общему состоянию.
    let request = b.channel.request_text().expect("формат согласован");
    b.send(request);
    run_until_quiet(&mut a, &mut b, 12);

    assert_eq!(b.channel.take_incoming().as_deref(), Some("привет\nмир"));
    assert_eq!(b.channel.take_incoming(), None, "текст отдаётся один раз");
    assert!(!b.channel.awaiting_reply());

    // Клиент готов, возможности сервера записаны, а сам клиент Monitor Ready
    // не отправлял: иначе обмен замкнулся бы сам на себя.
    assert!(
        b.channel.ready(),
        "клиент готов после серверного Monitor Ready"
    );
    assert_eq!(
        a.channel.server_general().map(|(_, flags)| flags),
        Some(0),
        "возможности клиента дошли до серверной стороны"
    );
}

#[test]
fn disabled_policy_writes_no_byte_and_accepts_nothing() {
    let (mut a, mut b) = pair();
    b.channel.set_policy(Policy::default());
    a.channel.offer("текст").expect("offer");
    a.send(monitor_ready());
    a.send(format_list(&[13]));
    assert!(b.channel.start().is_empty(), "выключенный канал молчит");
    run_until_quiet(&mut a, &mut b, 8);

    assert_eq!(b.written, 0, "ни одного байта от выключенного канала");
    assert!(b.channel.take_incoming().is_none());
    assert!(a.channel.take_incoming().is_none());
    assert_eq!(
        b.channel.request_text().err().map(|r| r.describe()),
        Some("направление выключено".to_owned())
    );
}

#[test]
fn half_a_pdu_is_not_delivered_until_the_rest_arrives() {
    let (mut a, mut b) = pair();
    // Канал объявлен, но собственного Monitor Ready не отправляет:
    // входящие PDU обязаны обрабатываться по одному.
    b.channel.set_policy(Policy {
        to_remote: false,
        to_local: true,
    });

    let pdu = format_list(&[13]);
    let (first, second) = pdu.split_at(pdu.len() / 2);
    a.io.write_all(first).expect("half write");
    a.io.flush().expect("flush");

    assert_eq!(b.fill(), first.len());
    assert_eq!(b.pump(), 0, "неполный PDU не обрабатывается");
    assert!(b.out.is_empty());

    a.io.write_all(second).expect("rest write");
    a.io.flush().expect("flush");
    let _ = b.fill();
    assert_eq!(b.pump(), 1, "целый PDU обрабатывается один раз");
    assert_eq!(b.out.len(), 1);
    assert_eq!(b.out[0], format_list_response(true));
}

#[test]
fn two_pdus_in_one_write_are_both_handled_in_order() {
    let (mut a, mut b) = pair();
    b.channel.set_policy(Policy {
        to_remote: false,
        to_local: true,
    });

    let mut both = monitor_ready();
    both.extend_from_slice(&format_list(&[13]));
    a.io.write_all(&both).expect("coalesced write");
    a.io.flush().expect("flush");
    let _ = b.fill();
    assert_eq!(b.pump(), 2, "два PDU из одной записи");
    // Ответ на список форматов теперь несёт и запрос данных: без него текст
    // удалённой стороны не пришёл бы никогда (см. `request_text`).
    assert_eq!(b.out.len(), 3);
    // Ответ на Monitor Ready — собственные возможности клиента, а не его копия.
    assert_eq!(
        b.out[0],
        capabilities(&[CapSet::general(CAPS_VERSION_1, 0)]),
        "Monitor Ready не пересылается обратно"
    );
    assert_eq!(b.out[1], format_list_response(true));
    assert_eq!(b.out[2], format_data_request(13));
}

#[test]
fn impossible_data_len_poisons_the_stream_without_panic() {
    let (mut a, mut b) = pair();
    b.channel.set_policy(Policy {
        to_remote: false,
        to_local: true,
    });

    let mut header = vec![0x02, 0x00, 0x00, 0x00];
    header.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    a.io.write_all(&header).expect("bad header");
    a.io.flush().expect("flush");
    let _ = b.fill();
    assert_eq!(b.pump(), 0);
    assert!(b.poisoned);
    assert!(b.out.is_empty());
}
