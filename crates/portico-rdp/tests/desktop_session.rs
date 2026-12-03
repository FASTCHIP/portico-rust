#![cfg(feature = "desktop-session")]
//! Explicitly invoked only by the disposable loopback FreeRDP fixture runner.
use std::io::{self, BufRead};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::time::{Duration, Instant};

use portico_model::SecretText;
use portico_model::rdp::{Button, Input, Screen};
use portico_rdp::peer;
use portico_rdp::session::{Desktop, Failure, Step};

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
