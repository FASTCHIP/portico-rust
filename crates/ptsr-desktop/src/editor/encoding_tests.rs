//! Headless event tests of the encoding selector: the same controls a native
//! SFTP window shows, driven without a display.
use super::*;
use egui::{Context, Event, Modifiers, Pos2, RawInput, Rect, Vec2};
fn opened_cp1251() -> Editor {
    let mut ed = Editor::new(1, 7, "test.conf".into());
    ed.receive(
        EditorReply::Opened {
            text: SecretText::new("имя=1\r\n".into()),
            encoding: EditorEncoding::Cp1251,
        },
        Language::Ru,
    );
    ed
}
/// Draw one frame and collect every text label with its rectangle.
fn draw(ctx: &Context, ed: &mut Editor) -> Vec<(String, egui::Rect)> {
    let out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(840., 700.))),
            ..Default::default()
        },
        |ui| {
            let writing = ed.remote_saving;
            let result = ed.controls(ui, Language::Ru, true, writing, false, true);
            assert!(matches!(result, Action::Stay), "the frame asked for I/O");
        },
    );
    fn add(s: &egui::Shape, labels: &mut Vec<(String, egui::Rect)>) {
        match s {
            egui::Shape::Vec(items) => {
                for s in items {
                    add(s, labels)
                }
            }
            egui::Shape::Text(t) => labels.push((
                t.galley.job.text.clone(),
                t.galley.rect.translate(t.pos.to_vec2()),
            )),
            _ => {}
        }
    }
    let mut labels = Vec::new();
    for shape in out.shapes {
        add(&shape.shape, &mut labels);
    }
    labels
}
/// Click the centre of a label that the previous frame painted.
fn click_label(ctx: &Context, ed: &mut Editor, text: &str) {
    let labels = draw(ctx, ed);
    let pos = labels
        .iter()
        .find(|(s, _)| s == text)
        .unwrap_or_else(|| panic!("missing label {text}"))
        .1
        .center();
    let _ = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(840., 700.))),
            events: vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
                Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                },
            ],
            ..Default::default()
        },
        |ui| {
            let writing = ed.remote_saving;
            ed.controls(ui, Language::Ru, true, writing, false, true);
        },
    );
}
#[test]
fn local_copy_worker_exit_keeps_the_draft_and_target_encoding() {
    let ctx = Context::default();
    let mut ed = opened_cp1251();
    click_label(&ctx, &mut ed, "UTF-8");
    ed.dirty = true;
    let (tx, rx) = std::sync::mpsc::channel();
    ed.writing = Some(rx);
    drop(tx);
    for _ in 0..2 {
        let _ = ctx.run_ui(Default::default(), |_| {
            assert!(matches!(ed.show(&ctx, Language::En, false), Action::Stay));
        });
        assert!(ed.writing.is_none() && ed.dirty && !ed.remote_saving);
        assert_eq!(ed.save_encoding(), EditorEncoding::Utf8);
        assert_eq!(ed.opened_encoding, EditorEncoding::Cp1251);
        assert_eq!(ed.store_notice, "Local copy was not saved.");
    }
    assert!(
        draw(&ctx, &mut ed)
            .iter()
            .any(|(s, _)| s == "Local copy was not saved.")
    );
}

#[test]
fn checked_during_save_cannot_unlock_or_finish_the_transcode() {
    for stale in [false, true] {
        let ctx = Context::default();
        let mut ed = opened_cp1251();
        click_label(&ctx, &mut ed, "UTF-8");
        ed.draft.as_mut().unwrap().body.push('!');
        ed.draft_changed();
        click_label(&ctx, &mut ed, "Записать на сервер");
        assert!(ed.pending && ed.remote_saving && ed.dirty);
        ed.check_stale = stale;
        let path = PathBuf::from("draft");
        ed.receive(
            EditorReply::RecoveryReady { path: path.clone() },
            Language::Ru,
        );
        for unchanged in [true, false] {
            ed.receive(
                EditorReply::Checked {
                    unchanged,
                    conflict: None,
                },
                Language::Ru,
            );
            assert!(ed.pending && ed.remote_saving && ed.dirty);
            assert_eq!(ed.recovery.as_ref(), Some(&path));
            assert_eq!(ed.opened_encoding, EditorEncoding::Cp1251);
            assert_eq!(ed.save_encoding(), EditorEncoding::Utf8);
            assert!(ed.notice.is_empty());
        }
        ed.receive(
            EditorReply::Saved {
                bytes: 10,
                retained: false,
            },
            Language::Ru,
        );
        assert!(!ed.pending && !ed.dirty && !ed.remote_saving && !ed.check_stale);
        assert!(ed.recovery.is_none());
        assert_eq!(ed.opened_encoding, EditorEncoding::Utf8);
    }
}

#[test]
fn retained_copy_and_original_byte_count_survive_duplicate_save_reply() {
    let ctx = Context::default();
    let mut ed = opened_cp1251();
    click_label(&ctx, &mut ed, "UTF-8");
    ed.draft.as_mut().unwrap().body.push('!');
    ed.draft_changed();
    click_label(&ctx, &mut ed, "Записать на сервер");
    assert!(ed.pending && ed.remote_saving && ed.dirty);
    let path = PathBuf::from("draft");
    ed.receive(
        EditorReply::RecoveryReady { path: path.clone() },
        Language::Ru,
    );
    for (bytes, retained) in [(42, true), (99, false)] {
        ed.receive(EditorReply::Saved { bytes, retained }, Language::Ru);
        assert_eq!(ed.recovery.as_ref(), Some(&path));
        assert!(!ed.pending && !ed.remote_saving && !ed.dirty);
        assert_eq!(ed.opened_encoding, EditorEncoding::Utf8);
        let labels = draw(&ctx, &mut ed);
        assert!(labels.iter().any(|(s, _)| s == "Аварийная копия: draft"));
        assert!(
            labels
                .iter()
                .any(|(s, _)| s == "Записано на сервер: 42 байт")
        );
    }
}

#[test]
fn recovery_path_survives_interrupted_transcode() {
    let ctx = Context::default();
    let mut ed = opened_cp1251();
    click_label(&ctx, &mut ed, "UTF-8");
    ed.dirty = true;
    ed.pending = true;
    ed.remote_saving = true;
    let path = PathBuf::from("draft");
    ed.receive(
        EditorReply::RecoveryReady { path: path.clone() },
        Language::Ru,
    );
    assert_eq!(ed.recovery.as_ref(), Some(&path));
    assert!(ed.pending && ed.dirty && ed.remote_saving);
    for reply in [
        EditorReply::Failed("interrupted".into()),
        EditorReply::Saved {
            bytes: 42,
            retained: false,
        },
    ] {
        ed.receive(reply, Language::Ru);
        assert_eq!(ed.recovery.as_ref(), Some(&path));
        assert!(ed.dirty && !ed.pending && !ed.remote_saving);
        assert_eq!(ed.opened_encoding, EditorEncoding::Cp1251);
        assert_eq!(ed.save_encoding(), EditorEncoding::Utf8);
        assert_eq!(ed.notice, "interrupted");
        let labels = draw(&ctx, &mut ed);
        assert!(labels.iter().any(|(s, _)| s == "interrupted"));
        assert!(labels.iter().any(|(s, _)| s == "Аварийная копия: draft"));
    }
}

#[test]
fn failed_transcode_keeps_the_target_and_unlocks_the_selector() {
    let ctx = Context::default();
    let mut ed = opened_cp1251();
    click_label(&ctx, &mut ed, "UTF-8");
    assert_eq!(ed.save_encoding(), EditorEncoding::Utf8);
    ed.dirty = true;
    ed.pending = true;
    ed.remote_saving = true;
    click_label(&ctx, &mut ed, "Windows-1251");
    assert_eq!(ed.save_encoding(), EditorEncoding::Utf8);
    ed.receive(EditorReply::Failed("refused".into()), Language::Ru);
    assert!(ed.dirty && !ed.pending && !ed.remote_saving);
    assert_eq!(ed.opened_encoding, EditorEncoding::Cp1251);
    assert_eq!(ed.save_encoding(), EditorEncoding::Utf8);
    assert!(
        draw(&ctx, &mut ed)
            .iter()
            .any(|(s, _)| s == "Следующая запись перекодирует файл: Windows-1251 → UTF-8")
    );
    click_label(&ctx, &mut ed, "Windows-1251");
    assert_eq!(ed.save_encoding(), EditorEncoding::Cp1251);
}

#[test]
fn the_encoding_selector_shows_the_opened_encoding_and_switches_the_target() {
    let ctx = Context::default();
    let mut ed = opened_cp1251();
    assert_eq!(ed.save_encoding(), EditorEncoding::Cp1251);
    let labels = draw(&ctx, &mut ed);
    let seen: Vec<&str> = labels.iter().map(|(s, _)| s.as_str()).collect();
    assert!(seen.contains(&"Кодировка:"), "no encoding row: {seen:?}");
    assert!(
        seen.contains(&"Windows-1251") && seen.contains(&"UTF-8"),
        "both choices must be visible: {seen:?}"
    );
    assert!(
        !seen
            .iter()
            .any(|s| s.starts_with("Следующая запись перекодирует файл:")),
        "no transcode hint while the target equals the opened encoding"
    );
    // Choosing the other encoding changes only the target of the next write.
    click_label(&ctx, &mut ed, "UTF-8");
    assert_eq!(ed.save_encoding(), EditorEncoding::Utf8);
    assert_eq!(ed.opened_encoding, EditorEncoding::Cp1251);
    assert!(!ed.dirty, "a target choice is not a text edit");
    let labels = draw(&ctx, &mut ed);
    assert!(
        labels
            .iter()
            .any(|(s, _)| s == "Следующая запись перекодирует файл: Windows-1251 → UTF-8"),
        "the transcode must be stated before the write"
    );
    // A confirmed write makes the chosen encoding the one on the server, so the
    // hint disappears and the next save starts from UTF-8.
    ed.pending = true;
    ed.remote_saving = true;
    ed.receive(
        EditorReply::Saved {
            bytes: 12,
            retained: false,
        },
        Language::Ru,
    );
    assert_eq!(ed.opened_encoding, EditorEncoding::Utf8);
    assert_eq!(ed.save_encoding(), EditorEncoding::Utf8);
    let labels = draw(&ctx, &mut ed);
    assert!(
        !labels
            .iter()
            .any(|(s, _)| s.starts_with("Следующая запись перекодирует файл:")),
        "after a confirmed write the file is already transcoded"
    );
}
