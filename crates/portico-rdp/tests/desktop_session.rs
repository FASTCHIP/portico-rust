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

fn await_frame(desktop: &mut Desktop, screen: &Screen, red: u8) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match desktop.advance(screen).unwrap() {
            Step::Idle => (),
            Step::Closed => panic!("disposable peer closed before the expected frame"),
            Step::Updated => {
                let frame = screen.take().unwrap();
                assert_eq!((frame.width, frame.height), (1024, 768));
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
