use super::*;
use eframe::egui::{Modifiers, OutputCommand, RawInput, Vec2};
use ptsr_model::{Language, Theme};
thread_local! {static SAMPLE:std::cell::RefCell<Option<String>>=const{std::cell::RefCell::new(None)};}
pub(super) fn read_clipboard() -> Result<String, arboard::Error> {
    if let Some(s) = SAMPLE.with(|s| s.take()) {
        return Ok(s);
    }
    if std::env::var_os("PTSR_QA_MOUSE_CANARY").is_some() {
        return arboard::Clipboard::new().and_then(|mut c| c.get_text());
    }
    panic!("unexpected or duplicate clipboard read")
}
#[test]
fn right_click_delivers_exact_bytes_only_to_active_pane() {
    let mut h = Harness::new();
    let p = h.cell_at(0., 2.);
    let s = "вставка界";
    SAMPLE.with(|v| v.replace(Some(s.into())));
    h.frame(vec![Event::PointerMoved(p)], true);
    h.btn(p, PointerButton::Secondary, true, false, false);
    h.btn(p, PointerButton::Secondary, false, false, false);
    assert!(h.bytes.is_empty());
    h.btn(p, PointerButton::Secondary, true, false, true);
    h.btn(p, PointerButton::Secondary, false, false, true);
    assert_eq!(h.bytes, s.as_bytes());
    assert!(SAMPLE.with(|s| s.borrow().is_none()));
}

fn ssh_input(confirm_all_pastes: bool) -> SshInput<'static> {
    SshInput {
        language: Language::En,
        destination: "QA target",
        confirm_all_pastes,
    }
}

struct Harness {
    copy_on_select: bool,
    ssh: Option<SshInput<'static>>,
    ctx: egui::Context,
    t: Terminal,
    time: f64,
    rect: Rect,
    cell: Vec2,
    geometry: (u16, u16),
    btn_positions: Vec<(String, Pos2)>,
    bytes: Vec<u8>,
}
impl Harness {
    fn new() -> Self {
        let mut h = Self {
            copy_on_select: true,
            ssh: Some(ssh_input(false)),
            ctx: Default::default(),
            t: Terminal::new(30, 8, 500),
            time: 0.,
            rect: Rect::NOTHING,
            cell: Vec2::ZERO,
            geometry: (0, 0),
            btn_positions: vec![],
            bytes: vec![],
        };
        h.frame(vec![], true);
        h.t.process("abЯ界z\r\nnext".as_bytes());
        h.frame(vec![], true);
        h
    }
    fn cell_at(&self, r: f32, c: f32) -> Pos2 {
        self.rect.min + Vec2::new(4. + (c + 0.5) * self.cell.x, 4. + (r + 0.5) * self.cell.y)
    }
    fn frame(&mut self, events: Vec<Event>, active: bool) -> Vec<String> {
        self.time += 0.1;
        let out = self.ctx.run_ui(
            RawInput {
                time: Some(self.time),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(600., 260.))),
                events,
                ..Default::default()
            },
            |ui| {
                self.rect = ui.available_rect_before_wrap();
                let f = egui::FontId::monospace(self.t.mouse.size(14).into());
                self.cell = ui
                    .fonts_mut(|fonts| Vec2::new(fonts.glyph_width(&f, 'M'), fonts.row_height(&f)));
                let a = self.t.show(
                    ui,
                    Theme::Dark.palette(),
                    ptsr_terminal::style::Appearance {
                        font_size: 14,
                        copy_on_select: self.copy_on_select,
                        ..Default::default()
                    },
                    self.ssh,
                    active,
                    false,
                );
                self.geometry = a.geometry;
                self.bytes.extend(a.input);
            },
        );
        self.btn_positions.clear();
        for sh in &out.shapes {
            if let egui::Shape::Text(t) = &sh.shape {
                self.btn_positions.push((
                    t.galley.job.text.clone(),
                    t.pos + t.galley.rect.center().to_vec2(),
                ));
            }
        }
        out.platform_output
            .commands
            .into_iter()
            .filter_map(|c| {
                if let OutputCommand::CopyText(s) = c {
                    Some(s)
                } else {
                    None
                }
            })
            .collect()
    }
    fn btn(
        &mut self,
        pos: Pos2,
        b: PointerButton,
        pressed: bool,
        shift: bool,
        active: bool,
    ) -> Vec<String> {
        self.frame(
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: b,
                    pressed,
                    modifiers: if shift {
                        Modifiers::SHIFT
                    } else {
                        Modifiers::NONE
                    },
                },
            ],
            active,
        )
    }
}
#[test]
fn shift_reverse_drag_copies_visible_unicode_cells_without_pty_bytes() {
    let mut h = Harness::new();
    let a = h.cell_at(0., 2.);
    let b = h.cell_at(0., 4.);
    h.frame(vec![Event::PointerMoved(b)], true);
    h.btn(b, PointerButton::Primary, true, true, true);
    h.frame(vec![Event::PointerMoved(a)], true);
    assert_eq!(h.btn(a, PointerButton::Primary, false, true, true), ["Я界"]);
    assert!(h.bytes.is_empty());
}
#[test]
fn copy_disabled_keeps_selection_without_clipboard_output() {
    let mut h = Harness::new();
    h.copy_on_select = false;
    let a = h.cell_at(0., 2.);
    let b = h.cell_at(0., 4.);
    h.btn(b, PointerButton::Primary, true, true, true);
    h.frame(vec![Event::PointerMoved(a)], true);
    assert!(
        h.btn(a, PointerButton::Primary, false, true, true)
            .is_empty()
    );
    assert_eq!(h.t.mouse.copy_range(&h.t).as_deref(), Some("Я界"));
}
#[test]
fn ctrl_wheel_changes_grid_not_ui_zoom_or_other_terminal() {
    let mut h = Harness::new();
    let other = Harness::new();
    let g = h.geometry;
    let z = h.ctx.zoom_factor();
    let pt = h.cell_at(0., 2.);
    h.frame(vec![Event::PointerMoved(pt)], true);
    let wheel = |d| Event::MouseWheel {
        unit: MouseWheelUnit::Line,
        delta: Vec2::new(0., d),
        modifiers: Modifiers::CTRL,
        phase: egui::TouchPhase::Move,
    };
    h.frame(vec![wheel(2.)], true);
    h.frame(vec![], true);
    assert_eq!(h.t.mouse.size(14), 16);
    assert!(h.geometry.0 < g.0 && h.geometry.1 < g.1);
    assert_eq!(other.geometry, g);
    assert_eq!(h.ctx.zoom_factor(), z);
    h.frame(vec![wheel(-2.)], true);
    h.frame(vec![], true);
    assert_eq!(g, h.geometry);
    assert!(h.bytes.is_empty());
}
#[test]
fn multiline_cancel_then_confirm_does_not_send_keyboard_events() {
    let mut h = Harness::new();
    let pt = h.cell_at(0., 2.);
    let text = "echo 1\necho 2\n";
    h.t.process(b"\x1b[?2004h");
    for button in ["Cancel", "Paste text"] {
        SAMPLE.with(|s| s.replace(Some(text.into())));
        h.frame(vec![Event::PointerMoved(pt)], true);
        h.btn(pt, PointerButton::Secondary, true, false, true);
        h.btn(pt, PointerButton::Secondary, false, false, true);
        assert!(h.t.mouse.pending.is_some());
        h.frame(vec![], true);
        h.frame(vec![Event::Text("must-not-leak".into())], true);
        assert!(h.bytes.is_empty());
        let at = h.btn_positions.iter().find(|(t, _)| t == button).unwrap().1;
        h.frame(vec![Event::PointerMoved(at)], true);
        h.btn(at, PointerButton::Primary, true, false, true);
        h.btn(at, PointerButton::Primary, false, false, true);
        h.frame(vec![], true);
        assert!(h.t.mouse.pending.is_none());
    }
    assert_eq!(h.bytes, b"\x1b[200~echo 1\necho 2\n\x1b[201~");
}
#[test]
fn paste_boundaries_control_and_confirmation_are_local() {
    let mut m = SshMouse::default();
    let mut out = vec![];
    m.paste("test".into(), true, ssh_input(false), &mut out);
    assert_eq!(out, b"\x1b[200~test\x1b[201~");
    out.clear();
    m.paste("one\r\ntwo".into(), false, ssh_input(false), &mut out);
    assert!(out.is_empty() && m.pending.is_some());
    m.deactivate();
    assert!(m.pending.is_none());
    m.paste("\x1b[201~bad".into(), true, ssh_input(false), &mut out);
    assert!(m.notice.is_some() && out.is_empty());
}
#[test]
#[ignore = "requires qa/windows-private-mouse-clipboard.py"]
fn right_click_reads_only_private_native_clipboard() {
    let expected =
        std::env::var("PTSR_QA_MOUSE_CANARY").expect("private window-station runner only");
    let mut h = Harness::new();
    let p = h.cell_at(1., 1.);
    h.frame(vec![Event::PointerMoved(p)], true);
    h.btn(p, PointerButton::Secondary, true, false, false);
    h.btn(p, PointerButton::Secondary, false, false, false);
    assert!(h.bytes.is_empty());
    h.btn(p, PointerButton::Secondary, true, false, true);
    h.btn(p, PointerButton::Secondary, false, false, true);
    assert!(
        h.bytes == expected.as_bytes(),
        "paste did not deliver the expected one-shot bytes"
    );
}

#[test]
fn audit_ssh_clipboard_preview_limits_and_escapes() {
    assert_eq!(line_count("a\r\nb\rc\n"), 4);
    assert_eq!(line_count(""), 0);
    assert_eq!(preview(&"界".repeat(200)).chars().count(), 161);
    assert!(!preview("a\u{202e}\tb").contains(['\u{202e}', '\t']));
}
fn focused_ssh() -> Harness {
    let mut h = Harness::new();
    let pt = h.cell_at(0., 2.);
    h.frame(vec![Event::PointerMoved(pt)], true);
    h.btn(pt, PointerButton::Primary, true, false, true);
    h.btn(pt, PointerButton::Primary, false, false, true);
    h
}
#[test]
fn ssh_paste_policy_never_relaxes_mandatory_checks() {
    for strict in [false, true] {
        let mut mouse = SshMouse::default();
        let mut bytes = vec![];
        for text in ["a\rb", "a\nb", "a\tb"] {
            mouse.paste(text.into(), false, ssh_input(strict), &mut bytes);
            assert!(mouse.pending.take().unwrap().special && bytes.is_empty());
        }
        for text in ["a\x07".into(), "x".repeat(MAX + 1)] {
            mouse.paste(text, true, ssh_input(strict), &mut bytes);
            assert!(mouse.notice.take().is_some() && mouse.pending.is_none() && bytes.is_empty());
        }
    }
}

#[test]
fn ssh_paste_policy_handles_both_sources_and_preserves_typing_order() {
    let release = |pos, button| Event::PointerButton {
        pos,
        button,
        pressed: false,
        modifiers: Modifiers::NONE,
    };
    for secondary in [false, true] {
        for approve in [false, true] {
            let mut h = focused_ssh();
            h.ssh = Some(ssh_input(true));
            h.t.process(b"\x1b[?2004h");
            if secondary {
                let p = h.cell_at(0., 2.);
                SAMPLE.with(|s| s.replace(Some("plain".into())));
                h.btn(p, PointerButton::Secondary, true, false, true);
                h.frame(
                    vec![
                        Event::Text("a".into()),
                        release(p, PointerButton::Secondary),
                        Event::Paste("other".into()),
                    ],
                    true,
                );
                assert!(h.bytes.is_empty() && SAMPLE.with(|s| s.borrow().is_none()));
            } else {
                h.frame(
                    vec![
                        Event::Text("a".into()),
                        Event::Paste("plain".into()),
                        Event::Text("b".into()),
                    ],
                    true,
                );
                assert_eq!(h.bytes, b"a");
                h.bytes.clear();
            }
            let pending = h.t.mouse.pending.as_ref().unwrap();
            assert!(!pending.special && pending.lines == 1 && pending.text.as_str() == "plain");
            h.frame(vec![], true);
            h.frame(vec![], true);
            let button = if approve { "Paste text" } else { "Cancel" };
            let p = h.btn_positions.iter().find(|(t, _)| t == button).unwrap().1;
            h.frame(vec![Event::PointerMoved(p)], true);
            h.btn(p, PointerButton::Primary, true, false, true);
            assert!(h.bytes.is_empty());
            h.frame(
                vec![release(p, PointerButton::Primary), Event::Text("c".into())],
                true,
            );
            h.frame(vec![], true);
            assert!(!h.t.mouse.awaiting_confirmation());
            if approve {
                assert_eq!(h.bytes, b"\x1b[200~plain\x1b[201~");
            } else {
                assert!(h.bytes.is_empty());
            }
        }
    }
    let mut other = focused_ssh();
    other.ssh = None;
    other.frame(vec![Event::Paste("plain".into())], true);
    assert_eq!(other.bytes, b"plain");
}

#[test]
fn audit_keyboard_confirms_once_with_and_without_brackets() {
    for (mode, expected) in [
        (b"\x1b[?2004h", "\x1b[200~one\ntwo\x1b[201~"),
        (b"\x1b[?2004l", "one\ntwo"),
    ] {
        let mut h = focused_ssh();
        h.t.process(mode);
        h.frame(
            vec![
                Event::Paste("one\ntwo".into()),
                Event::Text("not-sent".into()),
            ],
            true,
        );
        assert!(h.bytes.is_empty() && h.t.mouse.pending.is_some());
        h.frame(vec![], true);
        h.frame(vec![Event::Text("not-sent".into())], true);
        assert!(h.bytes.is_empty());
        let at = h
            .btn_positions
            .iter()
            .find(|(t, _)| t == "Paste text")
            .unwrap()
            .1;
        h.frame(vec![Event::PointerMoved(at)], true);
        h.btn(at, PointerButton::Primary, true, false, true);
        h.btn(at, PointerButton::Primary, false, false, true);
        h.frame(vec![], true);
        assert!(h.t.mouse.pending.is_none());
        assert_eq!(h.bytes, expected.as_bytes());
    }
}
#[test]
fn audit_keyboard_blocks_controls_and_cancels_on_escape_or_deactivation() {
    for (text, reject) in [
        ("row\tcell", false),
        ("one\rtwo", false),
        ("bad\x07", true),
        ("\x1b[201~", true),
    ] {
        let mut h = focused_ssh();
        h.frame(
            vec![Event::Paste(text.into()), Event::Paste("not-sent".into())],
            true,
        );
        assert!(h.bytes.is_empty());
        assert_eq!(h.t.mouse.notice.is_some(), reject);
        assert_eq!(h.t.mouse.pending.is_some(), !reject);
        h.frame(vec![], true);
        h.frame(
            vec![Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                modifiers: Modifiers::NONE,
                pressed: true,
                repeat: false,
            }],
            true,
        );
        assert!(h.t.mouse.pending.is_none() && h.t.mouse.notice.is_none() && h.bytes.is_empty());
    }
    let mut h = focused_ssh();
    h.frame(vec![Event::Paste("one\ntwo".into())], true);
    assert!(h.t.mouse.pending.is_some());
    h.frame(vec![], false);
    assert!(h.t.mouse.pending.is_none() && h.bytes.is_empty());
    let mut h = focused_ssh();
    h.frame(vec![Event::Paste("одна строка".into())], true);
    assert_eq!(h.bytes, "одна строка".as_bytes());
}
