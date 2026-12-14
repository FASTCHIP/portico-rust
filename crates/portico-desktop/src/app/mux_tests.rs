use super::tests::{click_at, fixture, frame, inspect};
use super::*;
use portico_model::mux::{Engine, Inventory, Package, Reply, Request, Target};
fn click(app: &mut PorticoApp, ctx: &egui::Context, at: f64, needle: &str) {
    let positions = inspect(&frame(app, ctx, at, vec![])).0;
    let (_, pos) = positions
        .iter()
        .find(|(t, _)| t == needle)
        .unwrap_or_else(|| {
            panic!(
                "missing {needle}: {:?}",
                positions.iter().map(|(t, _)| t).collect::<Vec<_>>()
            )
        });
    click_at(app, ctx, at + 0.12, *pos);
}
fn live() -> (
    PorticoApp,
    egui::Context,
    PaneId,
    std::sync::mpsc::Receiver<Command>,
    std::sync::mpsc::Sender<Event>,
) {
    let (mut app, _tx, rx) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.pick_profile("ssh-1", true);
    let pane = app.ws.active.unwrap();
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    app.ws.event(Event::Mux {
        pane,
        epoch: 77,
        reply: Reply::Ready,
    });
    // The test fixture owns this sender for the entire frame sequence.

    frame(&mut app, &ctx, 0.2, vec![]);
    rx.try_iter().for_each(drop);
    (app, ctx, pane, rx, _tx)
}
#[test]
fn mux_toolbar_lists_both_engines_and_prefers_tmux() {
    let (mut a, c, pane, rx, _tx) = live();
    click(&mut a, &c, 0.4, "Фоновые сеансы");
    assert!(
        rx.try_iter()
            .any(|q| matches!(q,Command::Mux{pane:p,epoch:77,request:Request::Refresh}if p==pane))
    );
    a.ws.event(Event::Mux {
        pane,
        epoch: 77,
        reply: Reply::Inventory(Inventory {
            engines: vec![Engine::Screen, Engine::Tmux],
            rows: vec![Target {
                engine: Engine::Screen,
                id: "31.archive".into(),
                label: "archive".into(),
                occupied: false,
                created: 0,
            }],
            ..Default::default()
        }),
    });
    let labels = inspect(&frame(&mut a, &c, 0.8, vec![])).0;
    assert!(labels.iter().any(|(s, _)| s == "screen · archive"));
    click(&mut a, &c, 1.0, "Создать");
    assert!(rx.try_iter().any(|cmd| matches!(
        cmd,
        Command::Mux {
            request: Request::Create {
                engine: Engine::Tmux,
                ..
            },
            ..
        }
    )));
    a.ws.event(Event::Mux {
        pane,
        epoch: 77,
        reply: Reply::Opened {
            token: 1,
            label: "tmux · job-1".into(),
            readonly: false,
            installer: false,
        },
    });
    click(&mut a, &c, 1.4, "Открепить");
    assert!(rx.try_iter().any(|cmd| matches!(
        cmd,
        Command::Mux {
            request: Request::Detach,
            ..
        }
    )));
}
#[test]
fn mux_requires_confirmation_and_cancel_sends_nothing() {
    let (mut a, c, pane, rx, _tx) = live();
    click(&mut a, &c, 0.4, "Фоновые сеансы");
    rx.try_iter().for_each(drop);
    a.ws.event(Event::Mux {
        pane,
        epoch: 77,
        reply: Reply::Inventory(Inventory {
            tools: true,
            package: Package::Apt,
            arch: "x86_64".into(),
            account: "demo".into(),
            ..Default::default()
        }),
    });
    frame(&mut a, &c, 0.65, vec![]);
    click(&mut a, &c, 0.8, "Установить tmux · APT");
    click(&mut a, &c, 1.1, "Отмена");
    assert!(
        !rx.try_iter()
            .any(|cmd| matches!(cmd, Command::Mux { .. } | Command::Input { .. }))
    );
    frame(&mut a, &c, 1.35, vec![]);
    click(&mut a, &c, 1.5, "Из Portico Tools");
    assert!(!rx.try_iter().any(|cmd| matches!(cmd, Command::Mux { .. })));
    click(&mut a, &c, 1.9, "Установить");
    assert!(rx.try_iter().any(|cmd| matches!(
        cmd,
        Command::Mux {
            request: Request::Deploy { .. },
            ..
        }
    )));
}
#[test]
fn mux_separate_vt_replies_stale_input_and_terminal_restoration() {
    let (mut a, _ctx, pane, rx, _tx) = live();
    let w = &mut a.ws;
    w.event(Event::Bytes {
        pane,
        bytes: b"primary".to_vec(),
    });
    w.event(Event::Mux {
        pane,
        epoch: 77,
        reply: Reply::Opened {
            token: 3,
            label: "test".into(),
            readonly: false,
            installer: false,
        },
    });
    rx.try_iter().for_each(drop);
    w.event(Event::Bytes {
        pane,
        bytes: b"-hidden\x1b[6n".to_vec(),
    });
    assert!(matches!(rx.try_recv(),Ok(Command::Input{pane:p,..})if p==pane));
    w.event(Event::Mux {
        pane,
        epoch: 77,
        reply: Reply::Output {
            token: 3,
            bytes: b"secondary\x1b[6n".to_vec(),
        },
    });
    assert!(matches!(
        rx.try_recv(),
        Ok(Command::Mux {
            epoch: 77,
            request: Request::Keys { token: 3, .. },
            ..
        })
    ));
    w.event(Event::Mux {
        pane,
        epoch: 76,
        reply: Reply::Output {
            token: 3,
            bytes: b"WRONG".to_vec(),
        },
    });
    assert_eq!(
        w.tab_mut(pane)
            .unwrap()
            .term_mut()
            .unwrap()
            .screen()
            .contents(),
        "secondary"
    );
    w.event(Event::Mux {
        pane,
        epoch: 77,
        reply: Reply::Closed {
            token: 3,
            code: None,
        },
    });
    assert_eq!(
        w.tab_mut(pane)
            .unwrap()
            .term_mut()
            .unwrap()
            .screen()
            .contents(),
        "primary-hidden"
    );
    w.event(Event::Mux {
        pane,
        epoch: 77,
        reply: Reply::Opened {
            token: 4,
            label: "observer".into(),
            readonly: true,
            installer: false,
        },
    });
    assert!(!w.send(Command::Input {
        pane,
        bytes: vec![13]
    }));
}
