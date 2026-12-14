//! Real eframe window, isolated in-memory Command/Event fixture. No sockets or persistence.
use portico_model::{Command, Entry, Event, ProfileMeta, Protocol, Settings, Snapshot, Stage};
use std::{io::Write, sync::mpsc::channel};

fn evidence(args: std::fmt::Arguments<'_>) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{args}");
    let _ = out.flush();
}

fn main() -> eframe::Result<()> {
    evidence(format_args!("fixture ready"));
    let (commands, rx) = channel();
    let (events, incoming) = channel();
    events
        .send(Event::Snapshot(Snapshot {
            settings: Settings::default(),
            profiles: vec![
                ProfileMeta {
                    icon: None,
                    resolution: Default::default(),
                    rdp_options: Default::default(),
                    gateway: None,
                    id: "qa-ssh".into(),
                    name: "Smoke SSH target".into(),
                    folder: "Fixture".into(),
                    protocol: Protocol::Ssh,
                    host: "ssh.invalid".into(),
                    port: 22,
                    username: "qa".into(),
                    has_password: false,
                    tags: Vec::new(),
                },
                ProfileMeta {
                    icon: None,
                    resolution: Default::default(),
                    rdp_options: Default::default(),
                    gateway: None,
                    id: "qa-telnet".into(),
                    name: "Smoke Telnet target".into(),
                    folder: "Fixture".into(),
                    protocol: Protocol::Telnet,
                    host: "telnet.invalid".into(),
                    port: 23,
                    username: "fixture-not-sent".into(),
                    has_password: true,
                    tags: Vec::new(),
                },
            ],
            ..Snapshot::default()
        }))
        .expect("initial fixture");
    std::thread::spawn(move || {
        for command in rx {
            match command {
                Command::SaveSettings(s) => {
                    evidence(format_args!("settings {:?} {:?}", s.language, s.theme))
                }
                Command::ConnectChecked { pane, target, .. } => {
                    evidence(format_args!("connect {} pane={pane}", target.id));
                    let _ = events.send(Event::State {
                        pane,
                        stage: Stage::Connected,
                        message: String::new(),
                    });
                    let _ = events.send(Event::Bytes {
                        pane,
                        bytes: b"Isolated GUI fixture\r\n$ ".to_vec(),
                    });
                }
                Command::ListDir {
                    pane,
                    request,
                    path,
                } => {
                    evidence(format_args!(
                        "list pane={pane} request={request} path={path}"
                    ));
                    let _ = events.send(Event::Directory {
                        pane,
                        request,
                        path: "/fixture".into(),
                        entries: vec![Entry {
                            name: "fixture.txt".into(),
                            is_dir: false,
                            size: None,
                            mode: None,
                        }],
                    });
                }
                Command::OpenLocal { pane, .. } => {
                    evidence(format_args!("local pane={pane}"));
                    let _ = events.send(Event::State {
                        pane,
                        stage: Stage::Connected,
                        message: String::new(),
                    });
                }
                Command::Upload { pane, .. } => evidence(format_args!("upload pane={pane}")),
                Command::Download { pane, .. } => evidence(format_args!("download pane={pane}")),
                _ => {}
            }
        }
    });
    // Real eframe/Glow/Winit surface. The wrapper only supports fixture readback;
    // the same PorticoApp processes actual Winit mouse/keyboard events.
    let app = portico_desktop::PorticoApp::new(commands, incoming);
    eframe::run_native(
        "Portico",
        eframe::NativeOptions {
            viewport: eframe::egui::ViewportBuilder::default()
                .with_inner_size([1120.0, 720.0])
                .with_min_inner_size([650.0, 420.0]),
            renderer: eframe::Renderer::Glow,
            ..Default::default()
        },
        Box::new(move |_| Ok(Box::new(Smoke(app)))),
    )
}

struct Smoke(portico_desktop::PorticoApp);
impl eframe::App for Smoke {
    fn ui(&mut self, ui: &mut eframe::egui::Ui, frame: &mut eframe::Frame) {
        use eframe::egui::{Event, UserData, ViewportCommand};
        if std::fs::remove_file("capture.request").is_ok() {
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::Screenshot(UserData::default()));
        }
        ui.input(|input| {
            for event in &input.events {
                if let Event::PointerButton { pos, pressed, .. } = event {
                    evidence(format_args!(
                        "native pointer x={} y={} pressed={pressed} focused={}",
                        pos.x, pos.y, input.focused
                    ));
                }
                if matches!(event, Event::PointerMoved(_) | Event::PointerGone) {
                    evidence(format_args!("native pointer transition {event:?}"));
                }
                if let Event::Screenshot { image, .. } = event {
                    let mut pixels =
                        format!("P6\n{} {}\n255\n", image.width(), image.height()).into_bytes();
                    for color in &image.pixels {
                        pixels.extend([color.r(), color.g(), color.b()]);
                    }
                    std::fs::write("capture.tmp", pixels).expect("fixture framebuffer");
                    std::fs::rename("capture.tmp", "capture.ppm")
                        .expect("publish fixture framebuffer");
                }
            }
        });
        self.0.ui(ui, frame);
    }
}
