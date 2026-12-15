//! Headless event tests drive the same editor controls as a native SFTP window.
use super::*;
use egui::{Context, Event, Key, Modifiers, Pos2, RawInput, Rect, Vec2};
fn opened(text: &str) -> Editor {
    let mut ed = Editor::new(1, 7, "test.conf".into());
    ed.receive(
        EditorReply::Opened {
            text: SecretText::new(text.to_owned()),
            encoding: EditorEncoding::Utf8,
        },
        Language::Ru,
    );
    ed
}
fn key(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        modifiers,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
    }
}
fn frame(ctx: &Context, ed: &mut Editor, events: Vec<Event>, w: f32) -> Vec<(String, egui::Rect)> {
    let out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(w, 700.))),
            events,
            ..Default::default()
        },
        |ui| {
            let writing = ed.remote_saving;
            let result = ed.controls(ui, Language::Ru, true, writing, false, true);
            assert!(
                matches!(result, Action::Stay),
                "search or replacement requested a server action"
            );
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
fn ctrl(ctx: &Context, ed: &mut Editor, k: Key) {
    search_press(ctx, ed, k, Modifiers::CTRL | Modifiers::COMMAND);
}
fn type_text(ctx: &Context, ed: &mut Editor, t: &str) {
    frame(ctx, ed, vec![Event::Text(t.into())], 840.);
}
fn click(ctx: &Context, ed: &mut Editor, tag: &str) {
    frame(ctx, ed, vec![], 840.);
    let pos = ed
        .search
        .buttons
        .iter()
        .find(|(t, _)| *t == tag)
        .expect("missing editor button")
        .1
        .center();
    for pressed in [true, false] {
        frame(
            ctx,
            ed,
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ],
            840.,
        );
    }
}
#[test]
fn search_fields_visible_without_shortcuts_at_minimum_and_default_width() {
    for w in [490., 840.] {
        let ctx = Context::default();
        let mut ed = opened("abc");
        frame(&ctx, &mut ed, vec![], w);
        let labels = frame(&ctx, &mut ed, vec![], w);
        for name in ["Поиск", "Замена", "Заменить", "Заменить всё"] {
            let rect = labels
                .iter()
                .find(|(t, _)| t == name)
                .unwrap_or_else(|| panic!("missing {name} at {w}"))
                .1;
            assert!(
                rect.left() >= 0. && rect.right() <= w && rect.top() >= 0. && rect.bottom() < 400.,
                "{name} out of view: {rect:?}"
            );
        }
        assert!(!ed.dirty);
    }
}
#[test]
fn selection_prefill_uses_the_same_character_limit_as_typing() {
    for (text, accepted) in [
        ("я".repeat(4096), true),
        ("😃".repeat(4096), true),
        ("я".repeat(4097), false),
        ("a".repeat(4097), false),
        ("я\nя".into(), false),
    ] {
        let ctx = Context::default();
        let mut ed = opened(&text);
        frame(&ctx, &mut ed, vec![], 840.);
        let body = egui::Id::new(("sftp-document-body", ed.pane, ed.doc));
        ctx.memory_mut(|m| m.request_focus(body));
        ctrl(&ctx, &mut ed, Key::A);
        let range = egui::TextEdit::load_state(&ctx, body)
            .unwrap()
            .cursor
            .char_range()
            .unwrap();
        assert_eq!(range.slice_str(&text), text);
        ctrl(&ctx, &mut ed, Key::F);
        assert_eq!(ed.search.hit(), accepted.then_some((0, text.len())));
        assert!(ctx.memory(|m| m.has_focus(body.with("find"))));
        assert!(!ed.dirty);
    }
}

#[test]
fn navigation_selects_cyrillic_in_real_text_edit_and_wraps() {
    let ctx = Context::default();
    let mut ed = opened("😃 Ёж\nраз два ёЖ\n");
    frame(&ctx, &mut ed, vec![], 840.);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "ёж");
    let text_id = egui::Id::new(("sftp-document-body", ed.pane, ed.doc));
    let selected = |doc: &Editor| {
        let r = egui::TextEdit::load_state(&ctx, text_id)
            .unwrap()
            .cursor
            .char_range()
            .expect("highlighted selection");
        r.slice_str(&doc.draft.as_ref().unwrap().body).to_owned()
    };
    assert_eq!(selected(&ed), "Ёж");
    let labels = frame(&ctx, &mut ed, vec![key(Key::Enter, Modifiers::NONE)], 840.);
    assert!(labels.iter().any(|(s, _)| s == "2/2"));
    assert_eq!(selected(&ed), "ёЖ");
    frame(&ctx, &mut ed, vec![key(Key::F3, Modifiers::NONE)], 840.);
    assert_eq!(selected(&ed), "Ёж");
    frame(&ctx, &mut ed, vec![key(Key::F3, Modifiers::SHIFT)], 840.);
    assert_eq!(selected(&ed), "ёЖ");
    assert!(!ed.dirty);
}

fn search_press(ctx: &Context, ed: &mut Editor, k: Key, mods: Modifiers) {
    let mut up = key(k, mods);
    frame(ctx, ed, vec![up.clone()], 840.);
    if let Event::Key { pressed, .. } = &mut up {
        *pressed = false;
    }
    frame(ctx, ed, vec![up], 840.);
}

#[test]
fn search_shortcuts_leave_modified_keys_in_the_document() {
    let command = Modifiers::CTRL | Modifiers::COMMAND;
    for k in [Key::F, Key::H] {
        let ctx = Context::default();
        let mut ed = opened("draft");
        let body = egui::Id::new(("sftp-document-body", ed.pane, ed.doc));
        frame(&ctx, &mut ed, vec![], 840.);
        ctx.memory_mut(|m| m.request_focus(body));
        for extra in [Modifiers::ALT, Modifiers::SHIFT] {
            search_press(&ctx, &mut ed, k, command | extra);
            assert!(ctx.memory(|m| m.has_focus(body)), "{k:?} {extra:?}");
            assert_eq!(
                ed.draft.as_ref().unwrap().body.as_str(),
                "draft",
                "{k:?} {extra:?}"
            );
            assert!(!ed.dirty, "{k:?} {extra:?}");
        }
        search_press(&ctx, &mut ed, k, command);
        let field = body.with(if k == Key::F { "find" } else { "replace" });
        assert!(ctx.memory(|m| m.has_focus(field)));
        assert!(!ed.dirty);
    }
}

#[test]
fn search_shortcuts_held_key_does_not_reselect_typed_text() {
    for k in [Key::F, Key::H] {
        let ctx = Context::default();
        let mut ed = opened("ab");
        frame(&ctx, &mut ed, vec![], 840.);
        let down = key(k, Modifiers::CTRL | Modifiers::COMMAND);
        frame(&ctx, &mut ed, vec![down.clone()], 840.);
        type_text(&ctx, &mut ed, "a");
        frame(&ctx, &mut ed, vec![down], 840.);
        type_text(&ctx, &mut ed, "b");
        search_press(
            &ctx,
            &mut ed,
            Key::H,
            Modifiers::CTRL | Modifiers::COMMAND | Modifiers::SHIFT,
        );
        if k == Key::F {
            assert_eq!(ed.search.hit(), Some((0, 2)));
        } else {
            ctrl(&ctx, &mut ed, Key::F);
            type_text(&ctx, &mut ed, "b");
            click(&ctx, &mut ed, "one");
            assert_eq!(ed.draft.as_ref().unwrap().body.as_str(), "aab");
        }
    }
}

#[test]
fn search_exact_navigation_ignores_alt_and_wraps_in_both_directions() {
    for k in [Key::F3, Key::Enter] {
        let ctx = Context::default();
        let mut ed = opened("A a A");
        frame(&ctx, &mut ed, vec![], 840.);
        ctrl(&ctx, &mut ed, Key::F);
        type_text(&ctx, &mut ed, "a");
        assert_eq!(ed.search.hit(), Some((0, 1)));
        for (mods, start) in [
            (Modifiers::ALT, 0),
            (Modifiers::ALT | Modifiers::SHIFT, 0),
            (Modifiers::SHIFT, 4),
            (Modifiers::NONE, 0),
            (Modifiers::NONE, 2),
        ] {
            search_press(&ctx, &mut ed, k, mods);
            assert_eq!(ed.search.hit(), Some((start, start + 1)), "{k:?} {mods:?}");
            assert!(!ed.dirty);
        }
    }
}

#[test]
fn search_click_wins_over_opposing_f3_and_mixed_keys_stay_put() {
    let ctx = Context::default();
    let mut ed = opened("a a a");
    frame(&ctx, &mut ed, vec![], 840.);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "a");
    for (arrow, mods, start) in [("↓", Modifiers::SHIFT, 2), ("↑", Modifiers::NONE, 0)] {
        let labels = frame(&ctx, &mut ed, vec![], 840.);
        let pos = labels.iter().find(|(t, _)| t == arrow).unwrap().1.center();
        for pressed in [true, false] {
            let mut events = vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ];
            if !pressed {
                events.push(key(Key::F3, mods));
            }
            frame(&ctx, &mut ed, events, 840.);
        }
        assert_eq!(ed.search.hit(), Some((start, start + 1)), "{arrow}");
    }
    for mods in [
        [Modifiers::NONE, Modifiers::SHIFT],
        [Modifiers::SHIFT, Modifiers::NONE],
    ] {
        frame(&ctx, &mut ed, mods.map(|m| key(Key::F3, m)).to_vec(), 840.);
        assert_eq!(ed.search.hit(), Some((0, 1)));
    }
    assert!(!ed.dirty);
    assert_eq!(ed.draft.as_ref().unwrap().body.as_str(), "a a a");
}

#[test]
fn search_click_skips_simultaneous_keyboard_replacement() {
    let ctx = Context::default();
    let mut ed = opened("a a a");
    frame(&ctx, &mut ed, vec![], 840.);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "a");
    ctrl(&ctx, &mut ed, Key::H);
    type_text(&ctx, &mut ed, "x");
    let labels = frame(&ctx, &mut ed, vec![], 840.);
    let pos = labels.iter().find(|(t, _)| t == "↓").unwrap().1.center();
    frame(&ctx, &mut ed, vec![Event::PointerMoved(pos)], 840.);
    let replace = egui::Id::new(("sftp-document-body", ed.pane, ed.doc)).with("replace");
    assert!(ctx.memory(|m| m.has_focus(replace)));
    let click = |pressed| Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    frame(
        &ctx,
        &mut ed,
        vec![key(Key::Enter, Modifiers::NONE), click(true), click(false)],
        840.,
    );
    assert_eq!(ed.draft.as_ref().unwrap().body.as_str(), "a a a");
    assert!(!ed.dirty);
    assert_eq!(ed.search.hit(), Some((2, 3)));
}

#[test]
fn search_focus_wins_over_replace_enter_in_either_order() {
    for k in [Key::F, Key::H, Key::Escape] {
        for reverse in [false, true] {
            let ctx = Context::default();
            let mut ed = opened("cat cat");
            frame(&ctx, &mut ed, vec![], 840.);
            ctrl(&ctx, &mut ed, Key::F);
            type_text(&ctx, &mut ed, "cat");
            ctrl(&ctx, &mut ed, Key::H);
            type_text(&ctx, &mut ed, "dog");
            let body = egui::Id::new(("sftp-document-body", ed.pane, ed.doc));
            assert!(ctx.memory(|m| m.has_focus(body.with("replace"))));
            let mut events = vec![
                key(
                    k,
                    if k == Key::Escape {
                        Modifiers::NONE
                    } else {
                        Modifiers::CTRL | Modifiers::COMMAND
                    },
                ),
                key(Key::Enter, Modifiers::NONE),
            ];
            if reverse {
                events.reverse();
            }
            frame(&ctx, &mut ed, events.clone(), 840.);
            for e in &mut events {
                if let Event::Key { pressed, .. } = e {
                    *pressed = false;
                }
            }
            frame(&ctx, &mut ed, events, 840.);
            let field = match k {
                Key::Escape => body,
                Key::F => body.with("find"),
                _ => body.with("replace"),
            };
            assert_eq!(
                ed.draft.as_ref().unwrap().body.as_str(),
                "cat cat",
                "{k:?} {reverse}"
            );
            assert_eq!(ctx.memory(|m| m.focused()), Some(field), "{k:?} {reverse}");
            assert!(!ed.dirty);
            ctrl(&ctx, &mut ed, Key::H);
            search_press(&ctx, &mut ed, Key::Enter, Modifiers::NONE);
            assert_eq!(ed.draft.as_ref().unwrap().body.as_str(), "dog cat");
            assert!(ed.dirty);
        }
    }
}

#[test]
fn search_exact_replacement_requires_a_fresh_plain_enter() {
    let ctx = Context::default();
    let mut ed = opened("a a a");
    frame(&ctx, &mut ed, vec![], 840.);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "a");
    ctrl(&ctx, &mut ed, Key::H);
    type_text(&ctx, &mut ed, "x");
    let replace = egui::Id::new(("sftp-document-body", ed.pane, ed.doc)).with("replace");
    assert!(ctx.memory(|m| m.has_focus(replace)));
    search_press(&ctx, &mut ed, Key::Enter, Modifiers::ALT);
    assert_eq!(ed.draft.as_ref().unwrap().body.as_str(), "a a a");
    assert!(!ed.dirty);
    search_press(&ctx, &mut ed, Key::Enter, Modifiers::SHIFT);
    assert_eq!(ed.search.hit(), Some((4, 5)));
    assert!(!ed.dirty);
    for _ in 0..2 {
        assert!(ctx.memory(|m| m.has_focus(replace)));
        frame(&ctx, &mut ed, vec![key(Key::Enter, Modifiers::NONE)], 840.);
        assert_eq!(ed.draft.as_ref().unwrap().body.as_str(), "a a x");
        assert!(ed.dirty);
    }
}

#[test]
fn late_check_does_not_apply_old_ranges_to_equal_length_edits() {
    for action in ["type", "one", "all", "undo"] {
        let ctx = Context::default();
        let mut ed = opened("cat");
        frame(&ctx, &mut ed, vec![], 840.);
        if action == "type" {
            let body = egui::Id::new(("sftp-document-body", ed.pane, ed.doc));
            ctx.memory_mut(|m| m.request_focus(body));
            ctrl(&ctx, &mut ed, Key::A);
            ed.pending = true;
            type_text(&ctx, &mut ed, "dog");
        } else {
            ctrl(&ctx, &mut ed, Key::F);
            type_text(&ctx, &mut ed, "cat");
            ctrl(&ctx, &mut ed, Key::H);
            type_text(&ctx, &mut ed, "dog");
            click(&ctx, &mut ed, "all");
            assert_eq!(ed.body().unwrap().expose(), "dog");
            ed.pending = true;
            // Replacements are disabled and their undo is hidden during a check.
            if action == "undo" {
                frame(&ctx, &mut ed, vec![], 840.);
                assert!(!ed.search.buttons.iter().any(|(name, _)| *name == "undo"));
            } else {
                ctrl(&ctx, &mut ed, Key::F);
                ctrl(&ctx, &mut ed, Key::A);
                type_text(&ctx, &mut ed, "dog");
                ctrl(&ctx, &mut ed, Key::H);
                ctrl(&ctx, &mut ed, Key::A);
                type_text(&ctx, &mut ed, "cat");
                click(&ctx, &mut ed, action);
            }
        }
        let expected = "dog";
        assert_eq!(ed.body().unwrap().expose(), expected);
        let reply = || EditorReply::Checked {
            unchanged: false,
            conflict: Some(Box::new(portico_model::ConflictView {
                remote: SecretText::new("fox".into()),
                truncated: false,
                blocks: vec![portico_model::ConflictBlock {
                    base: (0, 1),
                    local: (0, 1),
                    remote: (0, 1),
                }],
            })),
        };
        ed.receive(reply(), Language::Ru);
        assert!(!ed.pending && ed.dirty, "{action}");
        if action == "type" {
            assert!(ed.merge.is_none());
            assert!(
                frame(&ctx, &mut ed, vec![], 840.)
                    .iter()
                    .any(|(s, _)| s.contains("повторите проверку"))
            );
            ed.pending = true;
            ed.receive(reply(), Language::Ru);
        }
        assert_eq!(ed.merge.as_ref().unwrap().local_lines(0), [expected]);
    }
}

#[test]
fn toolbar_edits_only_one_draft_and_undo_preserves_bom_and_crlf() {
    let ctx = Context::default();
    let mut ed = opened("\u{feff}Кот кот\r\nкот\r\n");
    frame(&ctx, &mut ed, vec![], 840.);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "кот");
    ctrl(&ctx, &mut ed, Key::H);
    type_text(&ctx, &mut ed, "пёс");
    click(&ctx, &mut ed, "one");
    assert_eq!(ed.body().unwrap().expose(), "\u{feff}пёс кот\r\nкот\r\n");
    assert!(ed.dirty && !ed.pending && !ed.remote_saving);
    assert_eq!(ed.marks.ranges(), &[(1, 1)]);
    click(&ctx, &mut ed, "all");
    assert_eq!(ed.body().unwrap().expose(), "\u{feff}пёс пёс\r\nпёс\r\n");
    assert_eq!(ed.opened.as_ref().unwrap().as_str(), "Кот кот\nкот\n");
    click(&ctx, &mut ed, "undo");
    assert_eq!(ed.body().unwrap().expose(), "\u{feff}пёс кот\r\nкот\r\n");
    assert!(!ed.remote_saving);
}
#[test]
fn large_replace_undo_keeps_the_pre_edit_bytes_within_the_history_budget() {
    let ctx = Context::default();
    let original = format!(
        "\u{feff}start\r\n{}",
        format!("{}\r\n", "x".repeat(89)).repeat(1500)
    );
    let mut ed = opened(&original);
    assert!(ed.draft.as_ref().unwrap().body.len() > MAX / 2);
    frame(&ctx, &mut ed, vec![], 840.);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "start");
    ctrl(&ctx, &mut ed, Key::H);
    type_text(&ctx, &mut ed, "finish");
    click(&ctx, &mut ed, "one");
    assert!(ed.body().unwrap().expose() == original.replacen("start", "finish", 1));
    assert!(ed.history.as_ref().unwrap().total_bytes() <= MAX);
    click(&ctx, &mut ed, "undo");
    assert!(ed.body().unwrap().expose() == original);
    assert!(ed.current_version_kept());
    click(&ctx, &mut ed, "all");
    assert!(!ed.current_version_kept());
    ed.remember(history::Reason::Manual);
    assert!(ed.current_version_kept());
    frame(&ctx, &mut ed, vec![], 840.);
    assert!(!ed.search.buttons.iter().any(|(name, _)| *name == "undo"));
}

#[test]
fn replace_all_counts_only_changed_hits_and_undo_restores_the_original() {
    let ctx = Context::default();
    let original = "\u{feff}Кот кот\r\nКОТ\r\n";
    let mut ed = opened(original);
    frame(&ctx, &mut ed, vec![], 840.);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "кот");
    ctrl(&ctx, &mut ed, Key::H);
    type_text(&ctx, &mut ed, "кот");
    for count in [2, 0] {
        click(&ctx, &mut ed, "all");
        assert_eq!(ed.body().unwrap().expose(), "\u{feff}кот кот\r\nкот\r\n");
        let labels = frame(&ctx, &mut ed, vec![], 840.);
        let expected = format!("Заменено: {count} · только в черновике");
        let message = labels.iter().find(|(s, _)| s.starts_with("Заменено:"));
        assert_eq!(message.map(|(s, _)| s), Some(&expected));
    }
    click(&ctx, &mut ed, "undo");
    assert_eq!(ed.body().unwrap().expose(), original);
    assert!(!ed.pending && !ed.remote_saving);
}

#[test]
fn replace_all_with_identical_text_keeps_the_current_hit() {
    let ctx = Context::default();
    let mut ed = opened("кот кот\nкот\n");
    frame(&ctx, &mut ed, vec![], 840.);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "кот");
    ctrl(&ctx, &mut ed, Key::H);
    type_text(&ctx, &mut ed, "кот");
    let before = ed.search.hit();
    assert!(before.is_some(), "поиск обязан найти первое совпадение");
    click(&ctx, &mut ed, "all");
    assert_eq!(
        ed.body().unwrap().expose(),
        "кот кот\nкот\n",
        "замена тем же текстом не меняет тело"
    );
    assert_eq!(
        ed.search.hit(),
        before,
        "Replace All без изменений не сдвигает текущее совпадение"
    );
    assert!(!ed.dirty);
}

#[test]
fn all_is_literal_and_pending_writes_are_guarded() {
    let ctx = Context::default();
    let mut ed = opened("x x");
    frame(&ctx, &mut ed, vec![], 840.);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "x");
    ctrl(&ctx, &mut ed, Key::H);
    type_text(&ctx, &mut ed, "x$1");
    ed.remote_saving = true;
    click(&ctx, &mut ed, "all");
    assert_eq!(ed.body().unwrap().expose(), "x x");
    ed.remote_saving = false;
    click(&ctx, &mut ed, "all");
    assert_eq!(ed.body().unwrap().expose(), "x$1 x$1");
    let mut second = opened("x x");
    second.doc = 8;
    frame(&ctx, &mut second, vec![], 840.);
    assert_eq!(second.search.hit(), None);
    assert!(!second.dirty);
}
#[test]
fn empty_replacement_deletes_matches_and_empty_search_does_nothing() {
    let ctx = Context::default();
    let mut ed = opened("axaxa");
    frame(&ctx, &mut ed, vec![], 840.);
    click(&ctx, &mut ed, "all");
    assert!(!ed.dirty);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "x");
    click(&ctx, &mut ed, "all");
    assert_eq!(ed.body().unwrap().expose(), "aaa");
}
#[test]
fn replace_all_checks_encoded_size_before_expansion() {
    let s = "x".repeat(MAX);
    let hits = find_replace::Query::new("x").matches(&s);
    assert!(find_replace::replaced(&s, &hits, &"Y".repeat(4096), false, false).is_none());
    assert!(find_replace::replaced(&s, &hits, "Y", false, false).is_some());
    assert!(find_replace::replaced(&s, &hits, "Y", true, false).is_none());
    let line = "a\n".repeat(MAX / 2);
    assert!(find_replace::replaced(&line, &[(0, 1)], "b", false, true).is_none());
}

#[test]
fn toolbar_filter_buttons_change_which_words_can_be_replaced() {
    let ctx = Context::default();
    let mut ed = opened("Кот кот котик кот_2");
    frame(&ctx, &mut ed, vec![], 840.);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "кот");
    for (name, count) in [("Слово", "1/2"), ("Aa", "1/1")] {
        let fields = frame(&ctx, &mut ed, vec![], 840.);
        let pos = fields.iter().find(|(s, _)| s == name).unwrap().1.center();
        for pressed in [true, false] {
            frame(
                &ctx,
                &mut ed,
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
                840.,
            );
        }
        let labels = frame(&ctx, &mut ed, vec![], 840.);
        assert!(
            labels.iter().any(|(s, _)| s == count),
            "button {name}: {count}"
        );
    }
    ctrl(&ctx, &mut ed, Key::H);
    type_text(&ctx, &mut ed, "дом");
    click(&ctx, &mut ed, "all");
    assert_eq!(ed.body().unwrap().expose(), "Кот дом котик кот_2");
}
#[test]
fn find_scrolls_the_current_highlight_into_view_and_preserves_focus() {
    let ctx = Context::default();
    let mut ed = opened(&format!("{}target=42\n", "line\n".repeat(150)));
    frame(&ctx, &mut ed, vec![], 840.);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "target");
    let mut visible = false;
    for _ in 0..28 {
        let out = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(840., 700.))),
                ..Default::default()
            },
            |ui| {
                ed.controls(ui, Language::Ru, true, false, false, true);
            },
        );
        for item in out.shapes {
            if let egui::Shape::Text(t) = item.shape
                && t.galley.job.text.contains("target=42")
            {
                let a = ed.search.hit().unwrap().0;
                let first = t.galley.job.text[..a].chars().count();
                let rect = t
                    .galley
                    .pos_from_cursor(egui::text::CCursor::new(first))
                    .translate(t.pos.to_vec2());
                let painted = t.galley.job.sections.iter().any(|s| {
                    s.byte_range.start.0 == a
                        && s.format.background == egui::Color32::from_rgb(255, 199, 71)
                });
                visible = painted && item.clip_rect.contains(rect.center());
            }
        }
        if visible {
            break;
        }
    }
    assert!(visible, "highlighted match outside the editor viewport");
    let id = egui::Id::new(("sftp-document-body", ed.pane, ed.doc)).with("find");
    assert!(ctx.memory(|m| m.has_focus(id)));
}
#[test]
fn leading_quantifier_cannot_replace_literal_hits_in_regex_mode() {
    let ctx = Context::default();
    let mut ed = opened("*x *x");
    frame(&ctx, &mut ed, vec![], 840.);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "*x");
    assert!(ed.search.hit().is_some());
    ctrl(&ctx, &mut ed, Key::H);
    type_text(&ctx, &mut ed, "y");
    click(&ctx, &mut ed, "regex");
    click(&ctx, &mut ed, "all");
    assert_eq!(ed.body().unwrap().expose(), "*x *x");
    assert!(!ed.dirty && !ed.pending && ed.search.hit().is_none());
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, r"\*x");
    click(&ctx, &mut ed, "all");
    assert_eq!(ed.body().unwrap().expose(), "y y");
    assert!(ed.dirty && !ed.pending);
}

#[test]
fn invalid_class_range_cannot_replace_the_draft() {
    let ctx = Context::default();
    let original = r"Ж [0-\d] A5 ё";
    let mut ed = opened(original);
    frame(&ctx, &mut ed, vec![], 840.);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, r"[0-\d]");
    assert!(ed.search.hit().is_some());
    ctrl(&ctx, &mut ed, Key::H);
    type_text(&ctx, &mut ed, "+");
    click(&ctx, &mut ed, "regex");
    click(&ctx, &mut ed, "all");
    assert_eq!(ed.body().unwrap().expose(), original);
    assert!(!ed.dirty && !ed.pending && ed.search.hit().is_none());
    let labels = frame(&ctx, &mut ed, vec![], 840.);
    assert!(
        labels
            .iter()
            .any(|(s, _)| s.starts_with("Шаблон не поддерживается"))
    );
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "[0-9]");
    click(&ctx, &mut ed, "all");
    assert_eq!(ed.body().unwrap().expose(), r"Ж [+-\d] A+ ё");
    assert!(ed.dirty && !ed.pending);
}

#[test]
fn replace_shows_search_budget_failure_in_the_changed_draft() {
    let ctx = Context::default();
    let mut ed = opened("b");
    frame(&ctx, &mut ed, vec![], 840.);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "a*a*a*a*a*b");
    click(&ctx, &mut ed, "regex");
    let replacement = "a".repeat(90) + "c";
    ctrl(&ctx, &mut ed, Key::H);
    type_text(&ctx, &mut ed, &replacement);
    click(&ctx, &mut ed, "all");
    assert_eq!(ed.body().unwrap().expose(), replacement);
    let after = frame(&ctx, &mut ed, vec![], 840.);
    assert!(
        after
            .iter()
            .any(|(s, _)| s.starts_with("Шаблон слишком сложный"))
    );
    assert!(!after.iter().any(|(s, _)| s == "Не найдено"));
    click(&ctx, &mut ed, "undo");
    assert_eq!(ed.body().unwrap().expose(), "b");
    let restored = frame(&ctx, &mut ed, vec![], 840.);
    assert!(restored.iter().any(|(s, _)| s == "Замена отменена."));
    assert!(restored.iter().any(|(s, _)| s == "1/1"));
}

#[test]
fn undo_keeps_the_invalid_query_warning_visible() {
    let ctx = Context::default();
    let mut ed = opened("abc");
    frame(&ctx, &mut ed, vec![], 840.);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "a");
    click(&ctx, &mut ed, "one");
    assert_eq!(ed.body().unwrap().expose(), "bc");
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "[");
    click(&ctx, &mut ed, "regex");
    click(&ctx, &mut ed, "undo");
    assert_eq!(ed.body().unwrap().expose(), "abc");
    let restored = frame(&ctx, &mut ed, vec![], 840.);
    assert!(
        restored
            .iter()
            .any(|(s, _)| s.starts_with("Шаблон не поддерживается"))
    );
    assert!(!restored.iter().any(|(s, _)| s == "Не найдено"));
}

#[test]
fn editing_replacement_preserves_search_errors_until_query_changes() {
    let original = "a".repeat(90) + "c";
    for (pattern, warning) in [
        ("[", "Шаблон не поддерживается"),
        ("a*a*a*a*a*b", "Шаблон слишком сложный"),
    ] {
        let ctx = Context::default();
        let mut ed = opened(&original);
        frame(&ctx, &mut ed, vec![], 840.);
        ctrl(&ctx, &mut ed, Key::F);
        type_text(&ctx, &mut ed, pattern);
        click(&ctx, &mut ed, "regex");
        let before = frame(&ctx, &mut ed, vec![], 840.);
        assert!(before.iter().any(|(s, _)| s.starts_with(warning)));
        ctrl(&ctx, &mut ed, Key::H);
        type_text(&ctx, &mut ed, "new");
        let after = frame(&ctx, &mut ed, vec![], 840.);
        assert!(after.iter().any(|(s, _)| s == "new"));
        assert!(after.iter().any(|(s, _)| s.starts_with(warning)));
        assert!(!after.iter().any(|(s, _)| s == "Не найдено"));
        assert!(!ed.dirty && !ed.pending && ed.search.hit().is_none());
        ctrl(&ctx, &mut ed, Key::F);
        type_text(&ctx, &mut ed, "c$");
        let valid = frame(&ctx, &mut ed, vec![], 840.);
        assert!(!valid.iter().any(|(s, _)| s.starts_with(warning)));
        assert!(valid.iter().any(|(s, _)| s == "1/1"));
        click(&ctx, &mut ed, "all");
        assert_eq!(ed.body().unwrap().expose(), "a".repeat(90) + "new");
        ctrl(&ctx, &mut ed, Key::H);
        type_text(&ctx, &mut ed, "other");
        let reset = frame(&ctx, &mut ed, vec![], 840.);
        assert!(!reset.iter().any(|(s, _)| s.starts_with("Заменено:")));
    }
}

#[test]
fn empty_document_distinguishes_invalid_regex_from_no_hits() {
    let ctx = Context::default();
    let mut ed = opened("");
    frame(&ctx, &mut ed, vec![], 840.);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "[");
    let literal = frame(&ctx, &mut ed, vec![], 840.);
    assert!(literal.iter().any(|(s, _)| s == "Не найдено"));
    click(&ctx, &mut ed, "regex");
    let invalid = frame(&ctx, &mut ed, vec![], 840.);
    let syntax = |s: &str| s.starts_with("Шаблон не поддерживается");
    assert!(invalid.iter().any(|(s, _)| syntax(s)));
    assert!(!invalid.iter().any(|(s, _)| s == "Не найдено"));
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "[a]");
    let valid = frame(&ctx, &mut ed, vec![], 840.);
    assert!(valid.iter().any(|(s, _)| s == "Не найдено"));
    assert!(!valid.iter().any(|(s, _)| syntax(s)));
    assert!(!ed.dirty && !ed.pending);
    assert_eq!(ed.body().unwrap().expose(), "");
}

#[test]
fn regex_toggle_switches_the_search_and_reports_a_bad_pattern() {
    let ctx = Context::default();
    let mut ed = opened("порт 22 и 2222\n");
    frame(&ctx, &mut ed, vec![], 840.);
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, r"\d+");
    let labels = frame(&ctx, &mut ed, vec![], 840.);
    assert!(
        labels.iter().any(|(s, _)| s == "Не найдено"),
        "without the toggle the text is literal and matches nothing"
    );
    click(&ctx, &mut ed, "regex");
    let labels = frame(&ctx, &mut ed, vec![], 840.);
    assert!(
        labels.iter().any(|(s, _)| s == "1/2"),
        "the toggle must re-run the same text as a pattern"
    );
    // The toggle button took the focus, so open the field again: Ctrl+F also
    // selects its whole text, and typing replaces it.
    ctrl(&ctx, &mut ed, Key::F);
    type_text(&ctx, &mut ed, "(a)");
    let labels = frame(&ctx, &mut ed, vec![], 840.);
    let seen: Vec<&str> = labels.iter().map(|(s, _)| s.as_str()).collect();
    assert!(
        labels
            .iter()
            .any(|(s, _)| s.starts_with("Шаблон не поддерживается")),
        "the toolbar must say why the pattern was refused, seen {seen:?}"
    );
    assert!(
        !labels.iter().any(|(s, _)| s == "Не найдено"),
        "a refused pattern is not reported as zero matches"
    );
    assert!(!ed.dirty && !ed.pending);
}
