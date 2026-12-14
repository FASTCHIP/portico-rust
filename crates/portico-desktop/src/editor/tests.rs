use super::*;
#[test]
fn exact_text_roundtrips_and_new_lines_follow_source() {
    for text in ["\u{feff}имя=A\r\n", "a\nb\r\nc", "", "x\r", "x"] {
        let d = Draft::from_text(text);
        assert_eq!(&*d.encode(), text);
    }
    let mut d = Draft::from_text("\u{feff}a\r\n");
    d.body.push_str("b\n");
    assert_eq!(&*d.encode(), "\u{feff}a\r\nb\r\n");
}
#[test]
fn local_draft_never_overwrites_or_leaves_stage() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("draft.txt");
    save_new(&p, b"edited").unwrap();
    assert_eq!(
        save_new(&p, b"second").unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"edited");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

/// `receive` ignores a reply while no request is pending; the app arms this
/// flag when a check is sent, so the tests do the same.
fn checked(e: &mut Editor, reply: EditorReply) {
    e.pending = true;
    e.receive(reply, Language::Ru);
}
fn conflict(remote: &str, blocks: Vec<portico_model::ConflictBlock>) -> EditorReply {
    EditorReply::Checked {
        unchanged: false,
        conflict: Some(Box::new(portico_model::ConflictView {
            remote: SecretText::new(remote.to_owned()),
            blocks,
            truncated: false,
        })),
    }
}
#[test]
fn refused_save_shows_three_versions_and_applies_the_chosen_side() {
    let mut e = Editor::new(1, 7, "notes.txt".into());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("one\ntwo\nthree\n".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::Ru,
    );
    e.draft.as_mut().unwrap().body.push_str("draft\n");
    let blocks = vec![portico_model::ConflictBlock {
        base: (1, 2),
        local: (1, 2),
        remote: (1, 2),
    }];
    checked(&mut e, conflict("one\nSERVER\nthree\nextra\n", blocks));
    let view = e.merge.as_ref().expect("three-version view");
    assert_eq!(view.base_lines(0), ["two"]);
    assert_eq!(view.local_lines(0), ["two"]);
    assert_eq!(view.remote_lines(0), ["SERVER"]);
    assert_eq!(&*e.draft.as_ref().unwrap().body, "one\ntwo\nthree\ndraft\n");
    e.merge
        .as_mut()
        .unwrap()
        .choose(0, merge_view::Side::Remote);
    assert!(e.apply_merge());
    assert_eq!(
        &*e.draft.as_ref().unwrap().body,
        "one\nSERVER\nthree\ndraft\n"
    );
    assert!(e.merge.is_none());
    assert!(e.dirty);
    e.remote_saving = true;
    checked(&mut e, EditorReply::Failed("not saved".into()));
    assert!(e.dirty);
    assert_eq!(e.opened.as_deref().unwrap().as_str(), "one\ntwo\nthree\n");
    assert!(!e.marks.is_empty());
}
#[test]
fn conflict_notice_only_promises_a_renderable_comparison() {
    for lang in [Language::Ru, Language::En] {
        let mut e = Editor::new(1, 8, "notes.txt".into());
        e.receive(
            EditorReply::Opened {
                text: SecretText::new("a\n".into()),
                encoding: EditorEncoding::Utf8,
            },
            lang,
        );
        e.draft.as_mut().unwrap().body.push_str("draft\n");
        e.dirty = true;
        let block = |end| portico_model::ConflictBlock {
            base: (0, 1),
            local: (0, 1),
            remote: (0, end),
        };
        let mut frame = editor_frames(lang);
        for (reply, visible) in [
            (conflict("b\n", vec![block(1)]), true),
            (
                EditorReply::Checked {
                    unchanged: false,
                    conflict: None,
                },
                false,
            ),
            (conflict("b\n", vec![block(2)]), false),
        ] {
            e.pending = true;
            e.receive(reply, lang);
            assert_eq!(e.merge.is_some(), visible);
            assert_eq!(
                editor_has_text(
                    &frame(&mut e, None),
                    lang.text("три версии", "three versions")
                ),
                visible
            );
            assert_eq!(
                e.notice
                    .contains(lang.text("локальную копию", "local copy")),
                !visible
            );
            assert_eq!(&*e.draft.as_ref().unwrap().body, "a\ndraft\n");
            assert!(e.dirty && !e.pending);
        }
    }
}

#[test]
fn too_large_conflict_reports_without_a_view() {
    let mut e = Editor::new(1, 8, "big.txt".into());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("a\n".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::Ru,
    );
    checked(
        &mut e,
        EditorReply::Checked {
            unchanged: false,
            conflict: Some(Box::new(portico_model::ConflictView {
                remote: SecretText::new("b\n".into()),
                blocks: Vec::new(),
                truncated: true,
            })),
        },
    );
    assert!(e.merge.is_none());
    assert!(!e.notice.is_empty());
    assert!(!e.apply_merge());
}
#[test]
fn a_matching_check_clears_the_previous_comparison() {
    let mut e = Editor::new(1, 9, "same.txt".into());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("a\nb\n".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::Ru,
    );
    let blocks = vec![portico_model::ConflictBlock {
        base: (1, 2),
        local: (1, 2),
        remote: (1, 2),
    }];
    checked(&mut e, conflict("a\nX\n", blocks));
    assert!(e.merge.is_some());
    e.pending = true;
    e.receive(
        EditorReply::Checked {
            unchanged: true,
            conflict: None,
        },
        Language::En,
    );
    assert!(e.merge.is_none());
}
#[test]
fn comparison_uses_the_draft_line_normalisation() {
    let mut e = Editor::new(1, 10, "crlf.txt".into());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("\u{feff}a\r\nb\r\n".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::Ru,
    );
    // The draft stores "a\nb\n"; the server text arrives with BOM and CRLF and
    // must still line up with the block the transport computed.
    let blocks = vec![portico_model::ConflictBlock {
        base: (1, 2),
        local: (1, 2),
        remote: (1, 2),
    }];
    checked(&mut e, conflict("\u{feff}a\r\nX\r\n", blocks));
    let view = e.merge.as_ref().expect("view");
    assert_eq!(view.remote_lines(0), ["X"]);
    assert_eq!(view.local_lines(0), ["b"]);
}
#[test]
fn mixed_line_endings_outside_a_merge_survive_encoding() {
    for tail in ["", "\r\n"] {
        for side in [merge_view::Side::Local, merge_view::Side::Remote] {
            let mut editor = Editor::new(1, 21, "mixed.txt".into());
            let original = format!("\u{feff}head\r\nbase\nlast{tail}");
            editor.receive(
                EditorReply::Opened {
                    text: SecretText::new(original.clone()),
                    encoding: EditorEncoding::Utf8,
                },
                Language::En,
            );
            let draft = editor.draft.as_mut().unwrap();
            *draft.body = draft.body.replace("base", "draft");
            let blocks = vec![portico_model::ConflictBlock {
                base: (1, 2),
                local: (1, 2),
                remote: (1, 2),
            }];
            checked(
                &mut editor,
                conflict(&original.replace("base", "server"), blocks),
            );
            editor.merge.as_mut().unwrap().choose(0, side);
            assert!(editor.apply_merge());
            let chosen = match side {
                merge_view::Side::Local => "draft",
                merge_view::Side::Remote => "server",
            };
            let encoded = editor.draft.as_ref().unwrap().encode();
            assert_eq!(*encoded, original.replace("base", chosen));
        }
    }
}
/// The history list in the dialog must mirror what the draft held at each
/// accepted reply: the opened text first, then every save and applied merge.
#[test]
fn opened_text_is_the_first_kept_version() {
    let mut e = Editor::new(1, 11, "hist.txt".into());
    assert!(e.history.is_none());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("\u{feff}a\r\nb\r\n".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::Ru,
    );
    let kept = e.history.as_ref().expect("history after open");
    assert_eq!(kept.len(), 1);
    assert_eq!(kept.position(), Some(0));
    assert_eq!(kept.current_text(), Some("a\nb\n"));
    assert_eq!(kept.versions()[0].reason, history::Reason::Opened);
    assert_eq!(kept.versions()[0].bytes, 4);
}
#[test]
fn a_saved_draft_adds_a_version() {
    let mut e = Editor::new(1, 12, "hist.txt".into());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("one\n".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::Ru,
    );
    e.draft.as_mut().unwrap().body.push_str("two\n");
    e.refresh_marks();
    assert!(!e.marks.is_empty());
    e.remote_saving = true;
    e.pending = true;
    e.receive(
        EditorReply::Saved {
            bytes: 8,
            retained: false,
        },
        Language::Ru,
    );
    assert!(e.marks.is_empty(), "the acknowledged text is the new base");
    e.draft.as_mut().unwrap().body.push_str("three\n");
    e.refresh_marks();
    assert_eq!(e.marks.ranges(), &[(3, 3)]);
    checked(
        &mut e,
        conflict(
            "one\nremote\n",
            vec![portico_model::ConflictBlock {
                base: (1, 2),
                local: (1, 2),
                remote: (1, 2),
            }],
        ),
    );
    let view = e.merge.as_ref().expect("second line exists after saving");
    assert_eq!(view.base_lines(0), ["two"]);
    assert_eq!(view.remote_lines(0), ["remote"]);
    let kept = e.history.as_ref().expect("history");
    assert_eq!(kept.len(), 2);
    assert_eq!(kept.current_text(), Some("one\ntwo\n"));
    assert_eq!(kept.versions()[1].reason, history::Reason::Saved);
}
#[test]
fn an_applied_merge_is_kept_and_earlier_versions_survive() {
    let mut e = Editor::new(1, 13, "merge-hist.txt".into());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("one\ntwo\nthree\n".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::Ru,
    );
    e.draft.as_mut().unwrap().body.push_str("draft\n");
    e.remember(history::Reason::Manual);
    let blocks = vec![portico_model::ConflictBlock {
        base: (1, 2),
        local: (1, 2),
        remote: (1, 2),
    }];
    checked(&mut e, conflict("one\nSERVER\nthree\n", blocks));
    e.merge
        .as_mut()
        .unwrap()
        .choose(0, merge_view::Side::Remote);
    e.discard = true;
    e.remote_saving = true;
    assert!(!e.apply_merge() && e.discard);
    e.remote_saving = false;
    assert!(e.apply_merge());
    assert!(!e.discard && e.dirty);
    let kept = e.history.as_mut().expect("history");
    assert_eq!(kept.len(), 3);
    assert_eq!(
        kept.current_text(),
        Some("one\nSERVER\nthree\ndraft\n"),
        "the merged text is the newest version"
    );
    assert_eq!(kept.versions()[2].reason, history::Reason::MergeApplied);
    assert_eq!(kept.restore(0), Some("one\ntwo\nthree\n"));
    assert_eq!(kept.restore(1), Some("one\ntwo\nthree\ndraft\n"));
}
#[test]
fn save_guard_local_write_dismisses_discard_and_waits_for_ack() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("copy.txt");
    for exists in [false, true] {
        let mut e = Editor::new(1, 17, "sample.txt".into());
        let body = if exists { "new" } else { "first\r\n" };
        e.receive(
            EditorReply::Opened {
                text: SecretText::new(body.into()),
                encoding: EditorEncoding::Utf8,
            },
            Language::En,
        );
        e.dirty = true;
        e.picker = Selection::chosen(path.clone());
        let mut frame = editor_frames(Language::En);
        frame(&mut e, Some("Close editor"));
        assert!(e.discard);
        let shot = frame(&mut e, Some("Save local copy"));
        let guarded = e.writing.is_some()
            && e.dirty
            && !e.discard
            && !editor_has_text(&shot, "Discard and close");
        let ctx = egui::Context::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while e.writing.is_some() {
            assert!(std::time::Instant::now() < deadline);
            let _ = ctx.run_ui(Default::default(), |_| {
                assert!(matches!(e.show(&ctx, Language::En, false), Action::Stay))
            });
        }
        assert!(guarded);
        assert_eq!(e.dirty, exists);
        assert_eq!(std::fs::read(&path).unwrap(), b"first\r\n");
        assert!(e.store_notice.contains(if exists {
            "already exists"
        } else {
            "Local copy saved"
        }));
    }
}

#[test]
fn save_guard_remote_shortcut_still_dismisses_discard() {
    let mut e = Editor::new(1, 17, "sample.txt".into());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("text".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::En,
    );
    e.dirty = true;
    e.discard = true;
    let ctx = egui::Context::default();
    let input = egui::RawInput {
        events: vec![egui::Event::Key {
            key: egui::Key::S,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        }],
        ..Default::default()
    };
    let mut saved = false;
    let _ = ctx.run_ui(input, |ui| {
        saved |= matches!(
            e.controls(ui, Language::En, true, e.remote_saving, false, false),
            Action::Save
        );
    });
    assert!(saved && e.pending && e.remote_saving && e.dirty && !e.discard);
}

fn editor_frames(lang: Language) -> impl FnMut(&mut Editor, Option<&str>) -> egui::FullOutput {
    let ctx = egui::Context::default();
    let mut time = 0.0;
    let mut frame = move |e: &mut Editor, events| {
        time += 0.25;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1100., 1200.),
            )),
            time: Some(time),
            events,
            ..Default::default()
        };
        ctx.run_ui(input, |ui| {
            assert!(matches!(
                e.controls(ui, lang, true, e.remote_saving, false, false),
                Action::Stay
            ));
        })
    };
    move |e, label| {
        frame(e, vec![]);
        let output = frame(e, vec![]);
        let Some(label) = label else {
            return output;
        };
        let pos = output
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.job.text == label => {
                    Some(t.pos + t.galley.rect.center().to_vec2())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("button missing: {label}"));
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(e, vec![egui::Event::PointerMoved(pos), button(true)]);
        frame(e, vec![button(false)])
    }
}

fn editor_has_text(shot: &egui::FullOutput, text: &str) -> bool {
    shot.shapes
        .iter()
        .any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text.contains(text)))
}

fn merge_at_size(lang: Language, bom: &str, nl: &str, size: usize) -> Editor {
    let mut e = Editor::new(1, 17, "budget.txt".into());
    let local = format!("{bom}kept{nl}mine{nl}");
    e.receive(
        EditorReply::Opened {
            text: SecretText::new(local),
            encoding: EditorEncoding::Utf8,
        },
        lang,
    );
    // Put the large line beyond the 40-line preview, not in the visible editor.
    let padding = size - bom.len() - "kept".len() - 42 * nl.len() - "ё".len();
    let remote = format!("{}ё{}\n", "\n".repeat(40), "a".repeat(padding));
    assert!(remote.len() <= MAX);
    checked(
        &mut e,
        conflict(
            &remote,
            vec![portico_model::ConflictBlock {
                base: (1, 2),
                local: (1, 2),
                remote: (0, 41),
            }],
        ),
    );
    e.merge
        .as_mut()
        .unwrap()
        .choose_all(merge_view::Side::Remote);
    e
}

#[test]
fn merge_budget_counts_multibyte_text_bom_and_restored_crlf_before_commit() {
    for (bom, nl) in [
        ("", "\n"),
        ("\u{feff}", "\n"),
        ("", "\r\n"),
        ("\u{feff}", "\r\n"),
    ] {
        let mut e = merge_at_size(Language::En, bom, nl, MAX + 1);
        let original = e.draft.as_ref().unwrap().encode();
        e.discard = true;
        assert!(!e.apply_merge());
        assert!(e.discard && !e.dirty);
        assert_eq!(e.history.as_ref().unwrap().len(), 1);
        assert!(e.draft.as_ref().unwrap().encode() == original);
        assert_eq!(e.merge.as_ref().unwrap().summary(), (1, 1));
        e.merge
            .as_mut()
            .unwrap()
            .choose_all(merge_view::Side::Local);
        assert!(e.apply_merge());
        let mut e = merge_at_size(Language::En, bom, nl, MAX);
        assert!(e.apply_merge());
        assert_eq!(e.draft.as_ref().unwrap().encode().len(), MAX);
    }
}

#[test]
fn merge_budget_warning_is_visible_and_choices_are_kept() {
    for lang in [Language::En, Language::Ru] {
        let mut e = merge_at_size(lang, "\u{feff}", "\r\n", MAX + 1);
        let mut frame = editor_frames(lang);
        let apply = lang.text(
            "Применить выбранное к черновику",
            "Apply the chosen sides to the draft",
        );
        frame(&mut e, Some(apply));
        assert!(e.merge.is_some() && !e.dirty);
        assert!(editor_has_text(
            &frame(&mut e, None),
            lang.text("превышает лимит", "exceeds the limit")
        ));
        frame(&mut e, Some(lang.text("Всё локально", "All local")));
        assert!(!editor_has_text(
            &frame(&mut e, None),
            lang.text("превышает лимит", "exceeds the limit")
        ));
        frame(&mut e, Some(apply));
        assert!(e.merge.is_none() && e.dirty);
        assert!(!editor_has_text(
            &frame(&mut e, None),
            lang.text("превышает лимит", "exceeds the limit")
        ));
    }
}

#[test]
fn dismissing_comparison_removes_only_the_view_instruction() {
    for lang in [Language::En, Language::Ru] {
        let mut frame = editor_frames(lang);
        let mut e = Editor::new(1, 16, "merge.txt".into());
        e.receive(
            EditorReply::Opened {
                text: SecretText::new("a\n".into()),
                encoding: EditorEncoding::Utf8,
            },
            lang,
        );
        let instruction = lang.text("три версии", "three versions");
        for button in [
            lang.text("Скрыть сравнение", "Hide comparison"),
            lang.text(
                "Применить выбранное к черновику",
                "Apply the chosen sides to the draft",
            ),
        ] {
            e.pending = true;
            e.receive(
                conflict(
                    "b\n",
                    vec![portico_model::ConflictBlock {
                        base: (0, 1),
                        local: (0, 1),
                        remote: (0, 1),
                    }],
                ),
                lang,
            );
            assert!(editor_has_text(&frame(&mut e, None), instruction));
            frame(&mut e, Some(button));
            assert!(e.merge.is_none());
            let shot = frame(&mut e, None);
            assert!(!editor_has_text(&shot, instruction), "{button}");
            assert!(editor_has_text(&shot, lang.text("Конфликт:", "Conflict:")));
        }
        e.pending = true;
        e.receive(EditorReply::Failed("write failed".into()), lang);
        assert!(editor_has_text(&frame(&mut e, None), "write failed"));
        e.pending = true;
        e.remote_saving = true;
        e.receive(
            EditorReply::Saved {
                bytes: 2,
                retained: false,
            },
            lang,
        );
        assert!(editor_has_text(
            &frame(&mut e, None),
            lang.text("Записано на сервер", "Written to server")
        ));
    }
}

#[test]
fn history_buttons_protect_unkept_edits_and_preserve_redo() {
    let mut e = Editor::new(1, 15, "history.txt".into());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("a".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::En,
    );
    for suffix in ["b", "c"] {
        e.draft.as_mut().unwrap().body.push_str(suffix);
        e.remember(history::Reason::Manual);
    }
    let mut frame = editor_frames(Language::En);
    let mut click = |e: &mut Editor, label: &str| {
        frame(e, Some(label));
    };
    click(&mut e, "Draft history");
    e.dirty = true;
    click(&mut e, "Undo");
    assert_eq!(e.history.as_ref().unwrap().position(), Some(1));
    e.draft.as_mut().unwrap().body.push('Я');
    for label in ["Restore", "Undo", "Redo"] {
        click(&mut e, label);
        assert_eq!(e.draft.as_ref().unwrap().body.as_str(), "abЯ", "{label}");
        assert!(e.store_notice.contains("Keep this version"));
        let kept = e.history.as_ref().unwrap();
        assert_eq!(kept.position(), Some(1));
        assert_eq!(kept.text(2), Some("abc"));
        assert!(e.dirty);
    }
    e.draft.as_mut().unwrap().body.pop();
    e.remote_saving = true;
    click(&mut e, "Windows-1251");
    assert_eq!(e.save_encoding(), EditorEncoding::Utf8);
    click(&mut e, "Redo");
    assert_eq!(e.history.as_ref().unwrap().position(), Some(1));
    e.remote_saving = false;
    click(&mut e, "Redo");
    assert_eq!(e.draft.as_ref().unwrap().body.as_str(), "abc");
    e.draft.as_mut().unwrap().body.push('!');
    click(&mut e, "Keep this version");
    e.discard = true;
    click(&mut e, "Restore");
    assert_eq!(e.draft.as_ref().unwrap().body.as_str(), "a");
    assert!(!e.discard);
    assert_eq!(e.history.as_ref().unwrap().text(3), Some("abc!"));
}

#[test]
fn interrupted_check_unlocks_only_an_open_draft_and_ignores_late_results() {
    let ctx = egui::Context::default();
    let offline = |e: &mut Editor| {
        let _ = ctx.run_ui(Default::default(), |_| {
            assert!(matches!(e.show(&ctx, Language::En, false), Action::Stay));
        });
    };
    let mut e = Editor::new(1, 4, "sample".into());
    offline(&mut e);
    assert!(e.pending && e.draft.is_none());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("original".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::En,
    );
    e.pending = true;
    *e.draft.as_mut().unwrap().body = "edited".into();
    e.draft_changed();
    assert!(e.check_stale);
    offline(&mut e);
    assert!(!e.pending && !e.check_stale && e.dirty);
    e.receive(
        EditorReply::Checked {
            unchanged: true,
            conflict: None,
        },
        Language::En,
    );
    assert_eq!(e.notice, "Disconnected. File check interrupted.");
    assert_eq!(e.body().unwrap().expose(), "edited");
    e.pending = true;
    e.remote_saving = true;
    offline(&mut e);
    offline(&mut e);
    assert!(!e.pending && !e.remote_saving && e.dirty);
    assert_eq!(
        e.notice,
        "Disconnected. Check the file before saving again."
    );
}

#[test]
fn late_check_after_merge_and_history_requires_a_new_comparison() {
    let mut e = Editor::new(1, 4, "sample".into());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("abc".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::En,
    );
    let reply = || {
        conflict(
            "xyz",
            vec![portico_model::ConflictBlock {
                base: (0, 1),
                local: (0, 1),
                remote: (0, 1),
            }],
        )
    };
    checked(&mut e, reply());
    e.merge
        .as_mut()
        .unwrap()
        .choose(0, merge_view::Side::Remote);
    e.pending = true;
    assert!(e.apply_merge());
    e.receive(reply(), Language::En);
    assert!(e.merge.is_none() && !e.pending && e.dirty);
    assert_eq!(e.body().unwrap().expose(), "xyz");
    let mut frame = editor_frames(Language::En);
    frame(&mut e, Some("Draft history"));
    e.pending = true;
    frame(&mut e, Some("Undo"));
    assert_eq!(e.body().unwrap().expose(), "abc");
    e.receive(
        EditorReply::Checked {
            unchanged: true,
            conflict: None,
        },
        Language::En,
    );
    assert!(!e.pending && e.merge.is_none() && e.dirty);
    assert!(editor_has_text(
        &frame(&mut e, None),
        "Draft changed — please re-check."
    ));
    checked(&mut e, reply());
    assert!(e.merge.is_some());
}

#[test]
fn history_stops_at_twenty_versions() {
    let mut e = Editor::new(1, 14, "cap.txt".into());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("v0\n".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::Ru,
    );
    for n in 1..=25 {
        e.draft.as_mut().unwrap().body = Zeroizing::new(format!("v{n}\n"));
        e.remember(history::Reason::Manual);
    }
    let kept = e.history.as_ref().expect("history");
    assert_eq!(kept.len(), HISTORY_VERSIONS);
    assert_eq!(kept.current_text(), Some("v25\n"));
    assert!(kept.text(0).is_some_and(|text| text != "v0\n"));
}

#[test]
fn marks_line_counts_lines_but_truncates_by_range() {
    let mut e = Editor::new(1, 9, "notes.txt".into());
    e.marks = marks::EditMarks::between("a\nb\nc\nd\ne\nf\ng", "a\nB\nC\nD\ne\nf\nG");
    let count = e.marks.summary().unwrap();
    assert_eq!(
        e.marks_line(Language::Ru, count),
        "Отмеченные строки: 4 · 2–4, 7"
    );
    assert_eq!(
        e.marks_line(Language::En, count),
        "Marked lines: 4 · 2–4, 7"
    );
    e.marks = marks::EditMarks::between(
        "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\nm\nn",
        "A\nB\nc\nD\ne\nF\ng\nH\ni\nJ\nk\nL\nm\nN",
    );
    let count = e.marks.summary().unwrap();
    assert_eq!(
        e.marks_line(Language::En, count),
        "Marked lines: 8 · 1–2, 4, 6, 8, 10, 12, +1 more"
    );
    assert!(e.marks_line(Language::Ru, count).ends_with("+1 ещё"));
}

#[test]
fn marks_follow_the_draft_against_the_opened_text() {
    let mut e = Editor::new(1, 9, "notes.txt".into());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("one\ntwo\nthree\n".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::Ru,
    );
    assert!(e.marks.is_empty(), "an untouched draft has no marks");
    assert!(e.marks.summary().is_none());
    e.draft.as_mut().unwrap().body = Zeroizing::new("one\nTWO\nthree\n".into());
    e.refresh_marks();
    assert_eq!(e.marks.ranges(), &[(2, 2)]);
    let line = e.marks_line(Language::Ru, 1);
    assert!(line.contains('2') && line.contains("1"), "{line}");
    e.draft.as_mut().unwrap().body = Zeroizing::new("one\nновая\ntwo\nthree\nещё\n".into());
    e.refresh_marks();
    assert_eq!(e.marks.ranges(), &[(2, 2), (5, 5)]);
    // Back to the opened text: the marks disappear again.
    e.draft.as_mut().unwrap().body = Zeroizing::new("one\ntwo\nthree\n".into());
    e.refresh_marks();
    assert!(e.marks.is_empty());
}

#[test]
fn an_applied_merge_refreshes_the_marks() {
    let mut e = Editor::new(1, 10, "notes.txt".into());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("one\ntwo\nthree\n".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::Ru,
    );
    e.draft.as_mut().unwrap().body.push_str("draft\n");
    let blocks = vec![portico_model::ConflictBlock {
        base: (1, 2),
        local: (1, 2),
        remote: (1, 2),
    }];
    checked(&mut e, conflict("one\nSERVER\nthree\nextra\n", blocks));
    e.merge
        .as_mut()
        .unwrap()
        .choose(0, merge_view::Side::Remote);
    e.remote_saving = true;
    assert!(
        !e.apply_merge(),
        "do not change the body of an in-flight save"
    );
    e.remote_saving = false;
    assert!(e.apply_merge());
    assert_eq!(e.marks.ranges(), &[(2, 2), (4, 4)]);
}
