//! Progress-34 stand: the RDP worker itself must reconnect after the server drops
//! the link, without the driver issuing a second Connect.
//!
//! Driven by `artifacts/audit-team-20261212/runs/stand/reconnect_stand.py`, which
//! owns the disposable FreeRDP peer and a loopback relay, drops the relay once the
//! first session has taken a keystroke, and then checks the peer's own log: two
//! logins, one keystroke per session, and no replay of the keystroke that was
//! typed while the link was down.
//!
//! The test reads the relay port from stdin and never contacts anything but that
//! loopback port. Username and password are synthetic.

use ptsr_app::start;
use ptsr_model::{
    Command, Event, PaneId, PasswordChange, ProfileDraft, Protocol, SecretText, Stage, rdp::Input,
    rdp::Screen,
};
use std::{
    io::{self, BufRead},
    time::{Duration, Instant},
};

const PANE: PaneId = 1;
/// A = 0x1E, S = 0x1F, F10 = 0x44: distinct codes so the peer log shows which
/// session received which keystroke.
const FIRST_KEY: u8 = 30;
const SECOND_KEY: u8 = 31;
const STALE_KEY: u8 = 44;

fn draft(port: u16, username: &str) -> ProfileDraft {
    ProfileDraft {
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        id: None,
        name: "Переподключение – QA".into(),
        folder: "Тест/Локальный".into(),
        protocol: Protocol::Rdp,
        host: "localhost".into(),
        port,
        username: username.to_owned(),
        tags: Vec::new(),
    }
}

fn key(code: u8) -> Input {
    Input::Key {
        code,
        extended: false,
        down: true,
    }
}

#[test]
#[ignore = "requires the isolated FreeRDP peer, its loopback relay and stdin from the stand"]
fn the_worker_reconnects_by_itself_and_never_replays_stale_input() {
    let mut lines = io::stdin().lock().lines();
    let mut field = || {
        lines
            .next()
            .expect("fixture field")
            .expect("fixture input")
            .trim()
            .to_owned()
    };
    let port: u16 = field().parse().expect("relay port is a number");
    let username = field();
    let secret = field();
    assert!(port > 1024, "never use a well-known port");

    let home = tempfile::tempdir().expect("temp home");
    let (tx, rx, backend) = start(home.path()).expect("controller");

    let snapshot = loop {
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Event::Snapshot(s)) => break s,
            Ok(_) => continue,
            Err(e) => panic!("no snapshot: {e}"),
        }
    };
    assert!(snapshot.profiles.is_empty(), "a fresh store is empty");

    tx.send(Command::SaveProfile {
        draft: draft(port, &username),
        password: PasswordChange::Clear,
    })
    .expect("save profile");
    // The save is applied by the controller thread, so wait for the snapshot
    // that carries the assigned profile id.
    let saved = loop {
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Event::Snapshot(s)) if !s.profiles.is_empty() => break s,
            Ok(_) => continue,
            Err(e) => panic!("no snapshot after saving the profile: {e}"),
        }
    };
    let target = saved.profiles.first().expect("saved profile").clone();
    assert_eq!(target.protocol, Protocol::Rdp);
    assert_eq!(target.port, port);

    // The only Connect of this test. Everything after it must come from the worker.
    tx.send(Command::ConnectChecked {
        pane: PANE,
        target,
        cols: 80,
        rows: 24,
    })
    .expect("connect");

    let mut logins = 0u32;
    let mut announced = 0u32;
    let mut discarded_notices = 0u32;
    let mut prompts = 0u32;
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline {
        let event = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(event) => event,
            Err(_) => break,
        };
        match event {
            Event::Trust {
                pane, fingerprint, ..
            } => {
                assert_eq!(pane, PANE);
                tx.send(Command::AnswerTrust {
                    pane,
                    fingerprint,
                    accept: true,
                })
                .expect("trust");
            }
            Event::Password { pane, label } => {
                assert_eq!(pane, PANE);
                assert!(
                    !label.contains(&secret),
                    "the prompt must not echo a secret"
                );
                prompts += 1;
                tx.send(Command::AnswerPassword {
                    pane,
                    answer: SecretText::new(secret.clone()),
                })
                .expect("password");
            }
            Event::State {
                pane: PANE,
                stage: Stage::Connecting,
                message,
            } => {
                if message.contains("Переподключение") || message.contains("Reconnect")
                {
                    announced += 1;
                    // Typed while no session exists: the worker must drop it and
                    // say so, never replay it into the next login.
                    tx.send(Command::RdpInput {
                        pane: PANE,
                        events: vec![key(STALE_KEY)],
                    })
                    .expect("stale input");
                } else if message.contains("отброшен") || message.contains("discarded") {
                    discarded_notices += 1;
                }
            }
            Event::State {
                pane: PANE,
                stage: Stage::Connected,
                ..
            } => {
                logins += 1;
                let code = match logins {
                    1 => FIRST_KEY,
                    2 => SECOND_KEY,
                    other => panic!("unexpected third login ({other})"),
                };
                tx.send(Command::RdpInput {
                    pane: PANE,
                    events: vec![key(code)],
                })
                .expect("input");
                if logins == 2 {
                    // Give the peer time to print the second keystroke before the
                    // pane is closed; the stand checks the peer log, not this text.
                    std::thread::sleep(Duration::from_secs(2));
                    break;
                }
            }
            Event::State {
                pane: PANE,
                stage: Stage::Failed,
                message,
            } => panic!("session failed instead of reconnecting: {message}"),
            _ => {}
        }
    }

    assert_eq!(
        logins, 2,
        "the worker must reach the desktop twice on its own"
    );
    assert_eq!(announced, 1, "exactly one announced automatic reconnect");
    assert_eq!(
        prompts, 2,
        "each fresh login asks for the credential again; nothing is reused"
    );
    assert_eq!(
        discarded_notices, 1,
        "the keystroke typed during the pause is reported as discarded"
    );

    tx.send(Command::Close(PANE)).expect("close");
    let closed = Instant::now() + Duration::from_secs(10);
    while Instant::now() < closed {
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Event::State {
                pane: PANE,
                stage: Stage::Closed,
                ..
            }) => break,
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    drop(tx);
    drop(rx);
    backend.join().expect("controller stopped cleanly");
}

/// Third subitem of S3: after the worker reconnects on its own, a size change that
/// the SERVER initiates must still land on the pane. Driven by
/// `runs/stand/reconnect_resize_stand.py`: the relay is cut once the first session
/// has taken a keystroke, the same disposable peer serves the second connection and
/// only then reactivates at 640x480, repainting the whole new desktop in one colour
/// (rgba 200,100,50) that exists for no other reason. The frame, not a log line, is
/// the evidence that the reconnected session took the new size.
#[test]
#[ignore = "requires the isolated FreeRDP reconnect-resize peer, its loopback relay and stdin from the stand"]
fn the_desktop_takes_the_new_size_after_an_automatic_reconnect() {
    reconnect_resize(Scenario::Server);
}

/// The peer offers Display Control but only resizes in response to our layout.
/// Its second screen gets a marker after fresh capabilities, then a full repaint.
#[test]
#[ignore = "requires an isolated loopback Display Control peer and relay"]
fn the_client_asks_for_the_new_size_after_an_automatic_reconnect() {
    reconnect_resize(Scenario::Ready);
}

#[test]
#[ignore = "requires a loopback peer gating Display Control on ordered input"]
fn late_display_sends_only_the_latest_layout() {
    reconnect_resize(Scenario::Late);
}

#[test]
#[ignore = "requires a loopback peer withholding capabilities until close"]
fn late_display_close_discards_the_layout() {
    reconnect_resize(Scenario::Cancel);
}

#[test]
#[ignore = "requires a loopback peer withholding capabilities until timeout"]
fn late_display_timeout_allows_a_fresh_request() {
    reconnect_resize(Scenario::Timeout);
}

#[derive(Clone, Copy, PartialEq)]
enum Scenario {
    Server,
    Ready,
    Late,
    Cancel,
    Timeout,
}

// A marker is a reply to the preceding input, not a local sleep or a send count.
fn marker(screen: &Screen, red: u8) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "missing peer marker {red}");
        if let Some(frame) = screen.take() {
            assert_eq!((frame.width, frame.height), (1024, 768));
            if frame.rgba[..4] == [red, 85, 51, 255] {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn reconnect_resize(scenario: Scenario) {
    let client_request = scenario != Scenario::Server;
    let mut lines = io::stdin().lock().lines();
    let mut field = || {
        lines
            .next()
            .expect("fixture field")
            .expect("fixture input")
            .trim()
            .to_owned()
    };
    let port: u16 = field().parse().expect("relay port is a number");
    let username = field();
    let secret = field();
    assert!(port > 1024, "never use a well-known port");

    let home = tempfile::tempdir().expect("temp home");
    let (tx, rx, backend) = start(home.path()).expect("controller");

    let snapshot = loop {
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Event::Snapshot(s)) => break s,
            Ok(_) => continue,
            Err(e) => panic!("no snapshot: {e}"),
        }
    };
    assert!(snapshot.profiles.is_empty(), "a fresh store is empty");

    tx.send(Command::SaveProfile {
        draft: draft(port, &username),
        password: PasswordChange::Clear,
    })
    .expect("save profile");
    let saved = loop {
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Event::Snapshot(s)) if !s.profiles.is_empty() => break s,
            Ok(_) => continue,
            Err(e) => panic!("no snapshot after saving the profile: {e}"),
        }
    };
    let target = saved.profiles.first().expect("saved profile").clone();
    assert_eq!(target.port, port);

    // Only the cancellation control explicitly opens a new pane after Close.
    // The second connection must always come from the worker itself.
    let connect = |pane| {
        tx.send(Command::ConnectChecked {
            pane,
            target: target.clone(),
            cols: 80,
            rows: 24,
        })
        .expect("connect");
    };
    connect(PANE);

    let mut screens: Vec<Screen> = Vec::new();
    let mut logins = 0u32;
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline && (logins < 2 || screens.len() < 2) {
        let event = match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(event) => event,
            Err(_) => continue,
        };
        match event {
            Event::Trust {
                pane, fingerprint, ..
            } => {
                assert_eq!(pane, PANE);
                tx.send(Command::AnswerTrust {
                    pane,
                    fingerprint,
                    accept: true,
                })
                .expect("trust");
            }
            Event::Password { pane, label } => {
                assert_eq!(pane, PANE);
                assert!(
                    !label.contains(&secret),
                    "the prompt must not echo a secret"
                );
                tx.send(Command::AnswerPassword {
                    pane,
                    answer: SecretText::new(secret.clone()),
                })
                .expect("password");
            }
            Event::RdpScreen { pane, screen } => {
                assert_eq!(pane, PANE);
                screens.push(screen);
            }
            Event::State {
                pane: PANE,
                stage: Stage::Connected,
                ..
            } => {
                logins += 1;
                if logins == 1 {
                    tx.send(Command::RdpInput {
                        pane: PANE,
                        events: vec![key(FIRST_KEY)],
                    })
                    .expect("first input");
                }
            }
            Event::State {
                pane: PANE,
                stage: Stage::Failed,
                message,
            } => panic!("session failed instead of reconnecting: {message}"),
            _ => {}
        }
    }
    assert_eq!(
        logins, 2,
        "the worker must reach the desktop twice on its own"
    );
    assert_eq!(screens.len(), 2, "one screen per connection");
    let live = screens.last().expect("live screen").clone();
    let resize = |width, height| {
        tx.send(Command::RdpResize {
            pane: PANE,
            width,
            height,
        })
        .expect("resize");
    };
    let barrier = |pane, code| {
        tx.send(Command::RdpInput {
            pane,
            events: vec![key(code)],
        })
        .expect("ordered input");
    };
    if scenario == Scenario::Ready {
        marker(&live, 154);
        eprintln!("QA_CLIENT second screen 1024x768; requesting 640x480 once");
        resize(640, 480);
    } else if client_request {
        marker(&live, 154);
        let started = Instant::now();
        resize(800, 600);
        barrier(PANE, SECOND_KEY);
        marker(&live, 155);
        // Two real planner decisions are separated by a five-second cooldown.
        let second = started + Duration::from_millis(5100);
        std::thread::sleep(second.saturating_duration_since(Instant::now()));
        let last = if scenario == Scenario::Timeout {
            (720, 540)
        } else {
            (640, 480)
        };
        resize(last.0, last.1);
        eprintln!("QA_CLIENT before caps 800x600 then {}x{}", last.0, last.1);
        barrier(PANE, 32);
        if scenario != Scenario::Late {
            marker(&live, 156);
        }
        if scenario == Scenario::Cancel {
            tx.send(Command::Close(PANE)).expect("close while pending");
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match rx
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .expect("close acknowledgement")
                {
                    Event::State {
                        pane: PANE,
                        stage: Stage::Closed,
                        ..
                    } => break,
                    Event::State { pane: PANE, .. }
                    | Event::RdpScreen { .. }
                    | Event::RdpMessage { .. } => panic!("unexpected session event before Close"),
                    _ => {}
                }
            }
            eprintln!("QA_CLIENT closed before caps");
            // Keep the controller and listener alive past the first retry slot.
            let quiet = Instant::now() + Duration::from_secs(2);
            while Instant::now() < quiet {
                if let Ok(
                    Event::State { pane: PANE, .. }
                    | Event::RdpScreen { .. }
                    | Event::Password { .. },
                ) = rx.recv_timeout(quiet.saturating_duration_since(Instant::now()))
                {
                    panic!("a closed pane must not reconnect");
                }
            }
            const FRESH: PaneId = 2;
            connect(FRESH);
            let deadline = Instant::now() + Duration::from_secs(12);
            let fresh = loop {
                match rx
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .expect("new pane")
                {
                    Event::Password { pane: FRESH, .. } => tx
                        .send(Command::AnswerPassword {
                            pane: FRESH,
                            answer: SecretText::new(secret.clone()),
                        })
                        .expect("fresh login"),
                    Event::RdpScreen {
                        pane: FRESH,
                        screen,
                    } => break screen,
                    Event::State { pane: PANE, .. }
                    | Event::RdpScreen { .. }
                    | Event::Trust { .. } => panic!("unexpected reconnect or trust prompt"),
                    _ => {}
                }
            };
            marker(&fresh, 157);
            barrier(FRESH, 33);
            marker(&fresh, 158);
            eprintln!("QA_CLIENT fresh pane after caps 1024x768");
            tx.send(Command::Close(FRESH)).expect("close new pane");
            drop(tx);
            drop(rx);
            backend.join().expect("controller stopped cleanly");
            return;
        }
        if scenario == Scenario::Timeout {
            let deadline = started + Duration::from_secs(13);
            loop {
                match rx
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .expect("bounded resize wait")
                {
                    Event::RdpMessage {
                        pane: PANE,
                        message,
                    } if message.contains("Display Control") => break,
                    Event::State { pane: PANE, .. } | Event::RdpScreen { .. } => {
                        panic!("lost second session")
                    }
                    _ => {}
                }
            }
            assert!(started.elapsed() >= Duration::from_secs(10));
            eprintln!("QA_CLIENT timeout {} ms", started.elapsed().as_millis());
            barrier(PANE, 34);
            marker(&live, 157);
            resize(640, 480);
        }
    }

    // A reallocated buffer or a partially repainted desktop is not success.
    let mut new_size_frames = 0u32;
    let mut uniform = false;
    let deadline = Instant::now() + Duration::from_secs(if client_request { 10 } else { 30 });
    while Instant::now() < deadline && !(new_size_frames >= 2 && uniform) {
        for event in rx.try_iter() {
            match event {
                Event::State {
                    pane: PANE,
                    stage: Stage::Failed | Stage::Closed | Stage::Connected,
                    ..
                }
                | Event::RdpScreen { pane: PANE, .. } => panic!("lost second session"),
                _ => {}
            }
        }
        match live.take() {
            Some(frame) => {
                if (frame.width, frame.height) == (640, 480) {
                    new_size_frames += 1;
                    assert_eq!(frame.rgba.len(), 640 * 480 * 4);
                    let (pixels, tail) = frame.rgba.as_chunks::<4>();
                    assert!(tail.is_empty());
                    uniform = pixels.iter().all(|p| *p == [200, 100, 50, 255]);
                }
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    eprintln!("QA_CLIENT 640x480 frames={new_size_frames} full_repaint={uniform}");
    assert!(
        uniform,
        "the reconnected session never took the new size the server sent"
    );
    assert!(
        new_size_frames >= 2,
        "the new size must survive more than the reactivation repaint"
    );

    tx.send(Command::Close(PANE)).expect("close");
    let closed = Instant::now() + Duration::from_secs(10);
    while Instant::now() < closed {
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Event::State {
                pane: PANE,
                stage: Stage::Closed,
                ..
            }) => break,
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    drop(tx);
    drop(rx);
    backend.join().expect("controller stopped cleanly");
}
