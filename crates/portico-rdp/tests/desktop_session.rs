#![cfg(feature = "desktop-session")]
//! Explicitly invoked only by the disposable loopback FreeRDP fixture runner.
use std::io::{self, BufRead};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::time::{Duration, Instant};

use portico_model::SecretText;
use portico_model::rdp::clipboard::Policy;
use portico_model::rdp::{Button, Input, Options, Screen};
use portico_rdp::peer;
use portico_rdp::session::rdpdr::Drive;
use portico_rdp::session::{ClipboardSend, Desktop, Failure, Step};

#[test]
#[ignore = "requires the isolated FreeRDP peer and stdin from the worker transport runner"]
fn production_desktop_against_disposable_freerdp() {
    // The test runner supplies ephemeral credentials on stdin, not in flags or env.
    let mut lines = io::stdin().lock().lines();
    let mut field = || lines.next().expect("fixture field").expect("fixture input");
    let port: u16 = field().parse().expect("fixture port");
    let pin = field();
    let username = field();
    let secret = SecretText::new(field());
    let good = match field().as_str() {
        "good" => true,
        "wrong" => false,
        _ => panic!("fixture mode"),
    };
    assert!(port > 1024);
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let socket = TcpStream::connect_timeout(&addr.into(), Duration::from_secs(3)).unwrap();
    let trusted = peer::inspect(socket, "localhost".into(), Some(pin.clone()))
        .unwrap()
        .approve(&pin)
        .unwrap();
    let desktop = Desktop::login(trusted, &username, secret);
    if !good {
        assert!(matches!(desktop, Err(Failure::Credssp)));
        return;
    }
    let mut desktop = desktop.unwrap();
    let screen = Screen::default();
    assert_eq!(desktop.size(), (1024, 768));
    await_frame(&mut desktop, &screen, 153);
    desktop
        .input(&[
            Input::Key {
                code: 30,
                extended: false,
                down: true,
            },
            Input::Key {
                code: 30,
                extended: false,
                down: false,
            },
            Input::Button {
                which: Button::Left,
                down: true,
                x: 37,
                y: 45,
            },
            Input::Button {
                which: Button::Left,
                down: false,
                x: 37,
                y: 45,
            },
            Input::Wheel {
                horizontal: false,
                delta: 120,
                x: 37,
                y: 45,
            },
        ])
        .unwrap();
    await_frame(&mut desktop, &screen, 152);
    desktop
        .input(&[Input::Wheel {
            horizontal: false,
            delta: -120,
            x: 37,
            y: 45,
        }])
        .unwrap();
    await_frame(&mut desktop, &screen, 153);
}

#[test]
#[ignore = "requires the isolated FreeRDP resize peer and stdin from the worker transport runner"]
fn desktop_takes_the_new_size_after_the_server_reactivates() {
    // Third subitem of 7.2: a SERVER-initiated size change. The peer changes its
    // desktop settings and calls update->DesktopResize (FreeRDP's public entry into
    // rdp_server_reactivate): Deactivate All, then Demand Active carrying the new
    // sizes. The client must answer, rebuild its session and accept a frame of the
    // new size — not merely re-assert its own byte layout.
    let mut lines = io::stdin().lock().lines();
    let mut field = || lines.next().expect("fixture field").expect("fixture input");
    let port: u16 = field().parse().expect("fixture port");
    let pin = field();
    let username = field();
    let secret = SecretText::new(field());
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let socket = TcpStream::connect_timeout(&addr.into(), Duration::from_secs(3)).unwrap();
    let trusted = peer::inspect(socket, "localhost".into(), Some(pin.clone()))
        .unwrap()
        .approve(&pin)
        .unwrap();
    let mut desktop = Desktop::login(trusted, &username, secret).unwrap();
    let screen = Screen::default();
    assert_eq!(desktop.size(), (1024, 768));
    await_frame(&mut desktop, &screen, 153);
    // The peer fires the resize ~1.5 s after activation and repaints ~1.2 s later.
    // FreeRDP calls Activate again after the reactivation, so the first frame of the
    // new session is the peer's ordinary tile, not the repaint: wait for the uniform
    // repaint, and require every frame from the moment of the new size to carry it.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut resized = false;
    let mut new_size_frames = 0;
    while Instant::now() < deadline && !resized {
        match desktop.advance(&screen).unwrap() {
            Step::Closed => panic!("disposable peer closed before the resize completed"),
            Step::Idle => (),
            Step::Updated => {
                let frame = screen.take().unwrap();
                assert_eq!((frame.width, frame.height), desktop.size());
                if desktop.size() == (640, 480) {
                    new_size_frames += 1;
                    // The peer repaints the whole new desktop in one uniform colour.
                    let last = 4 * (479 * 640 + 639);
                    if frame.rgba[..4] == [200, 100, 50, 255]
                        && frame.rgba[last..last + 4] == [200, 100, 50, 255]
                    {
                        resized = true;
                    }
                }
            }
        }
    }
    assert!(resized, "the session never took the new size");
    assert!(
        new_size_frames >= 2,
        "the new size must survive more than the reactivation repaint"
    );
    assert_eq!(desktop.size(), (640, 480));
}

#[test]
#[ignore = "requires the isolated FreeRDP resize peer and stdin from the worker transport runner"]
fn desktop_input_after_the_server_resizes_reaches_the_peer() {
    // Fourth subitem of 7.2: input across a reactivation. After Deactivate All the
    // server's session state is new, and a client that keeps sending on the old
    // token (or that never rebuilds the input encoder for the new desktop size)
    // loses keyboard and wheel silently — the picture still arrives, so nothing
    // looks broken. The peer answers a keyboard event and a wheel event EACH with
    // a full repaint in a colour it uses for nothing else: the frame is proof that
    // the event itself crossed the reactivated session.
    let mut lines = io::stdin().lock().lines();
    let mut field = || lines.next().expect("fixture field").expect("fixture input");
    let port: u16 = field().parse().expect("fixture port");
    let pin = field();
    let username = field();
    let secret = SecretText::new(field());
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let socket = TcpStream::connect_timeout(&addr.into(), Duration::from_secs(3)).unwrap();
    let trusted = peer::inspect(socket, "localhost".into(), Some(pin.clone()))
        .unwrap()
        .approve(&pin)
        .unwrap();
    let mut desktop = Desktop::login(trusted, &username, secret).unwrap();
    let screen = Screen::default();
    assert_eq!(desktop.size(), (1024, 768));
    await_frame(&mut desktop, &screen, 153);
    assert_eq!(
        wait_for_colour(&mut desktop, &screen, [200, 100, 50, 255], 25),
        (640, 480),
        "the resize must still complete before input is exercised"
    );
    for (down, label) in [(true, "key down"), (false, "key up")] {
        desktop
            .input(&[Input::Key {
                code: 30,
                extended: false,
                down,
            }])
            .unwrap_or_else(|_| panic!("{label} after a reactivation must be accepted"));
    }
    assert_eq!(
        wait_for_colour(&mut desktop, &screen, [10, 200, 60, 255], 10),
        (640, 480),
        "the keyboard event never reached the peer after the reactivation"
    );
    desktop
        .input(&[Input::Wheel {
            horizontal: false,
            delta: 120,
            x: 100,
            y: 100,
        }])
        .expect("wheel after a reactivation must be accepted");
    assert_eq!(
        wait_for_colour(&mut desktop, &screen, [240, 30, 120, 255], 10),
        (640, 480),
        "the wheel event never reached the peer after the reactivation"
    );
    assert_eq!(desktop.size(), (640, 480));
}

/// Pumps the session until a frame carries `rgba` in its top-left pixel, and
/// returns that frame's size. Fails loudly on close instead of timing out.
fn wait_for_colour(desktop: &mut Desktop, screen: &Screen, rgba: [u8; 4], secs: u64) -> (u16, u16) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        match desktop.advance(screen).expect("advance") {
            Step::Closed => panic!("disposable peer closed before the expected frame"),
            Step::Idle => std::thread::sleep(Duration::from_millis(5)),
            Step::Updated => {
                let frame = screen.take().unwrap();
                assert_eq!((frame.width, frame.height), desktop.size());
                if frame.rgba[..4] == rgba {
                    return (frame.width, frame.height);
                }
            }
        }
    }
    panic!("no frame with {rgba:?} arrived");
}

#[test]
#[ignore = "requires own loopback peer with DNS-only leaf and disposable credentials"]
fn ip_without_dns_requires_approval_before_nla() {
    let mut lines = io::stdin().lock().lines();
    let mut field = || lines.next().unwrap().unwrap();
    let port = field().parse::<u16>().unwrap();
    let fp = field();
    let user = field();
    let pw = SecretText::new(field());
    let mode = field();
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let result = peer::inspect_with_ip_warning(
        TcpStream::connect_timeout(&addr.into(), Duration::from_secs(3)).unwrap(),
        "127.0.0.1".into(),
        match mode.as_str() {
            "changed" => Some(format!("SHA256:{}", "0".repeat(64))),
            "known" => Some(fp.clone()),
            _ => None,
        },
        mode != "strict",
    );
    if mode == "changed" || mode == "strict" {
        let Err(portico_rdp::Error::CertificateRejected(e)) = result else {
            panic!("expected certificate rejection")
        };
        assert_eq!(
            peer::CertIssue::classify(&e),
            if mode == "strict" {
                peer::CertIssue::Name
            } else {
                peer::CertIssue::Changed
            }
        );
        return;
    }
    let c = result.unwrap();
    assert!(c.name_mismatch());
    assert_eq!(fp, c.fingerprint());
    if mode == "cancel" {
        drop(c);
        return;
    }
    let live = c.approve(&fp).unwrap();
    let mut desktop = Desktop::login(live, &user, pw).unwrap();
    await_frame(&mut desktop, &Screen::default(), 153);
}

#[test]
#[ignore = "requires private loopback options peer"]
fn production_desktop_options_against_freerdp() {
    use portico_model::rdp::{Depth, Options, Resolution};
    let mut lines = io::stdin().lock().lines();
    let mut field = || lines.next().unwrap().unwrap();
    let port = field().parse::<u16>().unwrap();
    let fp = field();
    let user = field();
    let pw = SecretText::new(field());
    let idx = field().parse::<usize>().unwrap();
    let mask = field().parse::<u8>().unwrap();
    let r = Resolution::ALL[idx % 5];
    let o = Options {
        depth: [Depth::Auto, Depth::Bpp16, Depth::Bpp24, Depth::Bpp32][idx % 4],
        wallpaper: mask & 1 == 0,
        dragging: mask & 2 == 0,
        animations: mask & 4 == 0,
        styles: mask & 8 == 0,
        smoothing: mask & 16 != 0,
        composition: mask & 32 != 0,
        ..Default::default()
    };
    let socket = TcpStream::connect_timeout(
        &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into(),
        Duration::from_secs(3),
    )
    .unwrap();
    let trusted = peer::inspect(socket, "localhost".into(), Some(fp.clone()))
        .unwrap()
        .approve(&fp)
        .unwrap();
    let mut d = Desktop::login_with_options(trusted, &user, pw, r, o).unwrap();
    assert_eq!(d.size(), r.size());
    await_frame(&mut d, &Screen::default(), 153);
}

/// Two full logins on one listener: the second one must repeat X.224, TLS and NLA
/// from scratch and deliver its own input. Nothing is resumed across the two.
#[test]
#[ignore = "requires the isolated FreeRDP peer and stdin from the worker transport runner"]
fn desktop_logs_in_again_after_the_link_ends() {
    let mut lines = io::stdin().lock().lines();
    let mut field = || lines.next().expect("fixture field").expect("fixture input");
    let port: u16 = field().parse().expect("fixture port");
    let pin = field();
    let username = field();
    let secret = field();
    assert!(port > 1024);
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let screen = Screen::default();
    for round in 0..2 {
        let socket = TcpStream::connect_timeout(&addr.into(), Duration::from_secs(5)).unwrap();
        let trusted = peer::inspect(socket, "localhost".into(), Some(pin.clone()))
            .unwrap()
            .approve(&pin)
            .unwrap();
        let mut desktop =
            Desktop::login(trusted, &username, SecretText::new(secret.clone())).unwrap();
        assert_eq!(desktop.size(), (1024, 768), "round {round}");
        await_frame(&mut desktop, &screen, 153);
        desktop
            .input(&[
                Input::Key {
                    code: 30,
                    extended: false,
                    down: true,
                },
                Input::Key {
                    code: 30,
                    extended: false,
                    down: false,
                },
            ])
            .unwrap();
        // Ending the link is the point of the round: the next login cannot reuse it.
        drop(desktop);
    }
}

/// Текст в обе стороны против чужого сервера FreeRDP, а не против своей копии
/// канала: удалённая сторона сама объявляет CF_UNICODETEXT, отвечает на наш
/// запрос данных и запрашивает наш текст. Синтетика, изолированный loopback.
#[test]
#[ignore = "requires the isolated FreeRDP cliprdr peer and stdin from the worker transport runner"]
fn clipboard_text_crosses_both_directions_against_freerdp() {
    let mut lines = io::stdin().lock().lines();
    let mut field = || lines.next().expect("fixture field").expect("fixture input");
    let port: u16 = field().parse().expect("fixture port");
    let pin = field();
    let username = field();
    let secret = SecretText::new(field());
    assert!(port > 1024);
    let socket = TcpStream::connect_timeout(
        &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into(),
        Duration::from_secs(3),
    )
    .unwrap();
    let trusted = peer::inspect(socket, "localhost".into(), Some(pin.clone()))
        .unwrap()
        .approve(&pin)
        .unwrap();
    let options = Options {
        clipboard: Policy {
            to_remote: true,
            to_local: true,
        },
        ..Default::default()
    };
    let mut desktop =
        Desktop::login_with_options(trusted, &username, secret, Default::default(), options)
            .expect("login with the clipboard channel");
    assert!(desktop.clipboard_channel().is_some(), "cliprdr is declared");
    let screen = Screen::default();
    const LOCAL: &str = "local text from client";
    const REMOTE: &str = "remote text from peer";
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut offered = false;
    let mut received: Option<String> = None;
    while Instant::now() < deadline {
        match desktop.advance(&screen).expect("advance") {
            Step::Closed => panic!("the FreeRDP peer closed before the exchange"),
            Step::Updated => {
                let _ = screen.take();
            }
            Step::Idle => (),
        }
        if !offered {
            match desktop.clipboard_offer(LOCAL) {
                ClipboardSend::Sent | ClipboardSend::Queued => offered = true,
                ClipboardSend::Refused(_) | ClipboardSend::Unavailable => (),
            }
        }
        if received.is_none() {
            received = desktop.clipboard_text();
        }
        if offered && received.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(offered, "the local text was never offered to the peer");
    assert_eq!(
        received.as_deref(),
        Some(REMOTE),
        "text requested from the FreeRDP peer"
    );
}

/// Отказ по политике на том же чужом сервере: канал объявлен, текст «из
/// удалённого» принимается, а свой не уходит никогда — сервер получает
/// `CB_RESPONSE_FAIL` и ни одного байта данных.
#[test]
#[ignore = "requires the isolated FreeRDP cliprdr peer and stdin from the worker transport runner"]
fn clipboard_policy_refusal_keeps_remote_text_and_stops_local_against_freerdp() {
    let mut lines = io::stdin().lock().lines();
    let mut field = || lines.next().expect("fixture field").expect("fixture input");
    let port: u16 = field().parse().expect("fixture port");
    let pin = field();
    let username = field();
    let secret = SecretText::new(field());
    let socket = TcpStream::connect_timeout(
        &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into(),
        Duration::from_secs(3),
    )
    .unwrap();
    let trusted = peer::inspect(socket, "localhost".into(), Some(pin.clone()))
        .unwrap()
        .approve(&pin)
        .unwrap();
    // Локальный→удалённый запрещён, удалённый→локальный разрешён: канал при этом
    // объявляется, и один и тот же сеанс обязан принять текст и отказать в своём.
    let options = Options {
        clipboard: Policy {
            to_remote: false,
            to_local: true,
        },
        ..Default::default()
    };
    let mut desktop =
        Desktop::login_with_options(trusted, &username, secret, Default::default(), options)
            .expect("login with the clipboard channel");
    assert!(
        desktop.clipboard_channel().is_some(),
        "a half-open policy still declares cliprdr"
    );
    const LOCAL: &str = "local text from client";
    const REMOTE: &str = "remote text from peer";
    let refused = matches!(
        desktop.clipboard_offer(LOCAL),
        ClipboardSend::Refused(portico_model::rdp::clipboard::Refusal::DirectionOff)
    );
    assert!(refused, "the forbidden direction must refuse the offer");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut received: Option<String> = None;
    while Instant::now() < deadline && received.is_none() {
        match desktop.advance(&Screen::default()).expect("advance") {
            Step::Closed => panic!("the FreeRDP peer closed before the exchange"),
            Step::Updated | Step::Idle => (),
        }
        received = desktop.clipboard_text();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        received.as_deref(),
        Some(REMOTE),
        "the allowed direction still carries the peer's text"
    );
    // Отказ обязан быть ответом, а не молчанием: сервер ждёт наш ответ на запрос.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match desktop.advance(&Screen::default()).expect("advance") {
            Step::Closed => break,
            Step::Updated | Step::Idle => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// Политика выключена целиком: канала нет вовсе, и сервер не получает от нас ни
/// одного байта канала — но сеанс при этом полноценный, а не сломанный.
#[test]
#[ignore = "requires the isolated FreeRDP cliprdr peer and stdin from the worker transport runner"]
fn clipboard_policy_off_declares_no_channel_against_freerdp() {
    let mut lines = io::stdin().lock().lines();
    let mut field = || lines.next().expect("fixture field").expect("fixture input");
    let port: u16 = field().parse().expect("fixture port");
    let pin = field();
    let username = field();
    let secret = SecretText::new(field());
    let socket = TcpStream::connect_timeout(
        &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into(),
        Duration::from_secs(3),
    )
    .unwrap();
    let trusted = peer::inspect(socket, "localhost".into(), Some(pin.clone()))
        .unwrap()
        .approve(&pin)
        .unwrap();
    let options = Options {
        clipboard: Policy::default(),
        ..Default::default()
    };
    let mut desktop =
        Desktop::login_with_options(trusted, &username, secret, Default::default(), options)
            .expect("login without the clipboard channel");
    assert!(
        desktop.clipboard_channel().is_none(),
        "a disabled policy must not declare cliprdr"
    );
    assert!(matches!(
        desktop.clipboard_offer("local text from client"),
        ClipboardSend::Unavailable
    ));
    let screen = Screen::default();
    let deadline = Instant::now() + Duration::from_millis(600);
    let mut frames = 0;
    while Instant::now() < deadline {
        match desktop.advance(&screen).expect("advance") {
            Step::Closed => panic!("the FreeRDP peer closed an explicitly channel-free session"),
            Step::Updated => {
                frames += 1;
                let _ = screen.take();
            }
            Step::Idle => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    assert!(
        frames > 0,
        "the session must still render without the channel"
    );
}

fn await_frame(desktop: &mut Desktop, screen: &Screen, red: u8) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match desktop.advance(screen).unwrap() {
            Step::Idle => (),
            Step::Closed => panic!("disposable peer closed before the expected frame"),
            Step::Updated => {
                let frame = screen.take().unwrap();
                assert_eq!((frame.width, frame.height), desktop.size());
                let offset = 4 * (6 * usize::from(frame.width) + 6);
                assert_eq!(&frame.rgba[..4], &[red, 85, 51, 255]);
                assert_eq!(&frame.rgba[offset..offset + 4], &[red + 1, 86, 51, 255]);
                let untouched = 4 * (100 * usize::from(frame.width) + 100);
                assert_eq!(&frame.rgba[untouched..untouched + 4], &[0, 0, 0, 255]);
                return;
            }
        }
    }
    panic!("disposable peer did not produce the expected frame");
}

#[test]
#[ignore = "requires the isolated FreeRDP rdpdr peer and stdin from the worker transport runner"]
fn redirected_drive_serves_peer_reads_and_writes_against_freerdp() {
    // The runner supplies the disposable drive root and the volume name on stdin.
    let mut lines = io::stdin().lock().lines();
    let mut field = || lines.next().expect("fixture field").expect("fixture input");
    let port: u16 = field().parse().expect("fixture port");
    let pin = field();
    let username = field();
    let secret = SecretText::new(field());
    let root = field();
    let dos_name = field();
    assert!(port > 1024);
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let socket = TcpStream::connect_timeout(&addr.into(), Duration::from_secs(3)).unwrap();
    let trusted = peer::inspect(socket, "localhost".into(), Some(pin.clone()))
        .unwrap()
        .approve(&pin)
        .unwrap();
    let drive = Drive::new(root, &dos_name).expect("disposable drive root");
    let mut desktop = Desktop::login_with_share(
        trusted,
        &username,
        secret,
        Default::default(),
        Options::default(),
        Some(drive),
    )
    .expect("session with a redirected drive");
    assert_eq!(desktop.size(), (1024, 768));
    let screen = Screen::default();
    let deadline = Instant::now() + Duration::from_secs(40);
    let (mut frames, mut ready) = (0u32, false);
    while Instant::now() < deadline {
        match desktop.advance(&screen) {
            Ok(Step::Idle) => (),
            Ok(Step::Updated) => {
                screen.take();
                frames += 1;
            }
            // The peer closes the socket after its last check; that ends the session.
            Ok(Step::Closed) => break,
            Err(failure) => {
                eprintln!("session ended: {failure:?}");
                break;
            }
        }
        ready |= desktop.drive_ready();
    }
    assert!(
        frames > 0,
        "the session must still render with the drive channel"
    );
    assert!(ready, "the redirected drive must finish its handshake");
}
