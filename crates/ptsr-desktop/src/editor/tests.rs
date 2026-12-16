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
fn local_draft_requires_a_literal_file_leaf() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("draft.txt");
    for suffix in [
        "/",
        "/.",
        "//.",
        #[cfg(windows)]
        "\\",
        #[cfg(windows)]
        "\\.",
    ] {
        let mut path = target.clone();
        path.as_mut_os_string().push(suffix);
        assert_eq!(
            save_new(&path, b"draft").unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput,
            "{suffix}"
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
    save_new(&target, b"draft").unwrap();
    assert_eq!(std::fs::read(target).unwrap(), b"draft");
}

#[cfg(any(unix, windows))]
#[test]
fn local_draft_rejects_a_linked_parent_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let linked = crate::state::linked_test_folder(dir.path());
    let result = save_new(&linked.join("draft.txt"), b"draft");
    assert_eq!(
        std::fs::read_dir(dir.path().join("other")).unwrap().count(),
        0
    );
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidInput);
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
fn conflict(remote: &str, blocks: Vec<ptsr_model::ConflictBlock>) -> EditorReply {
    EditorReply::Checked {
        unchanged: false,
        conflict: Some(Box::new(ptsr_model::ConflictView {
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
    let blocks = vec![ptsr_model::ConflictBlock {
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
        let block = |end| ptsr_model::ConflictBlock {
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
            conflict: Some(Box::new(ptsr_model::ConflictView {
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
    let blocks = vec![ptsr_model::ConflictBlock {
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
    let blocks = vec![ptsr_model::ConflictBlock {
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
            let blocks = vec![ptsr_model::ConflictBlock {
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
            vec![ptsr_model::ConflictBlock {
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
fn merge_undo_restores_the_unbookmarked_local_draft() {
    let mut e = Editor::new(1, 13, "edit.conf".into());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("\u{feff}имя=A\r\n".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::En,
    );
    e.draft.as_mut().unwrap().body = Zeroizing::new("имя=C\n".into());
    e.draft_changed();
    checked(
        &mut e,
        conflict(
            "\u{feff}имя=B\r\n",
            vec![ptsr_model::ConflictBlock {
                base: (0, 1),
                local: (0, 1),
                remote: (0, 1),
            }],
        ),
    );
    let mut frame = editor_frames(Language::En);
    frame(&mut e, Some("From server"));
    frame(&mut e, Some("Apply the chosen sides to the draft"));
    assert_eq!(e.body().unwrap().expose(), "\u{feff}имя=B\r\n");
    frame(&mut e, Some("Draft history"));
    frame(&mut e, Some("Undo"));
    assert_eq!(e.body().unwrap().expose(), "\u{feff}имя=C\r\n");
    assert!(e.dirty && e.merge.is_none());
    frame(&mut e, Some("Redo"));
    assert_eq!(e.body().unwrap().expose(), "\u{feff}имя=B\r\n");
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
    let blocks = vec![ptsr_model::ConflictBlock {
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
fn ssh_config_open_paints_directives_and_saves_exact_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let body = "# café 界\nHost узел\n  Include \"путь #1\" # хвост\nMatch host узел\n";
    for (name, original) in [
        (
            "ssh_config",
            format!("\u{feff}{}", body.replace('\n', "\r\n")),
        ),
        ("sshd_config", body.to_owned()),
    ] {
        let path = dir.path().join(name);
        let mut e = Editor::new(1, 17, format!("/etc/ssh/{name}"));
        e.receive(
            EditorReply::Opened {
                text: SecretText::new(original.clone()),
                encoding: EditorEncoding::Utf8,
            },
            Language::En,
        );
        let mut frame = editor_frames(Language::En);
        let shown = frame(&mut e, None);
        assert_eq!(e.mode().label(), "SSH config", "{name}");
        assert!(editor_has_text(&shown, "SSH config"));
        let job = shown
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.job.text == body => Some(&t.galley.job),
                _ => None,
            })
            .expect("painted editor body");
        let color = |token: &str| {
            job.sections
                .iter()
                .find(|s| body[s.byte_range.start.0..s.byte_range.end.0].contains(token))
                .unwrap_or_else(|| panic!("missing styled section {token}"))
                .format
                .color
        };
        assert_eq!(color("Host"), color("Include"));
        assert_eq!(color("Host"), color("Match"));
        assert_eq!(color("# café 界"), color("# хвост"));
        assert_ne!(color("Host"), color("# хвост"));
        assert_ne!(color("Host"), color("узел"));
        assert_ne!(color("# хвост"), color("узел"));
        assert_ne!(color("\"путь #1\""), color("# хвост"));
        assert!(!e.dirty);
        e.picker = Selection::chosen(path.clone());
        frame(&mut e, Some("Save local copy"));
        assert!(e.writing.is_some());
        wait_for_local_write(&mut e);
        assert!(e.store_notice.contains("Local copy saved"));
        assert_eq!(std::fs::read(path).unwrap(), original.as_bytes());
    }
}

fn wait_for_local_write(e: &mut Editor) {
    let ctx = egui::Context::default();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while e.writing.is_some() {
        assert!(std::time::Instant::now() < deadline);
        let _ = ctx.run_ui(Default::default(), |_| {
            assert!(matches!(e.show(&ctx, Language::En, false), Action::Stay))
        });
    }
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
        wait_for_local_write(&mut e);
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
fn same_frame_save_shortcut_and_local_click_start_only_one_write() {
    for (connected, checking, shortcut) in [
        (true, false, true),
        (true, false, false),
        (false, false, true),
        (true, true, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.txt");
        let mut e = Editor::new(1, 17, "sample.txt".into());
        e.receive(
            EditorReply::Opened {
                text: SecretText::new("draft\r\n".into()),
                encoding: EditorEncoding::Utf8,
            },
            Language::En,
        );
        e.pending = checking;
        e.dirty = true;
        e.picker = Selection::chosen(path.clone());
        let action = click_with_shortcut(&mut e, connected, "Save local copy", shortcut);
        let remote = connected && !checking && shortcut;
        let local = e.writing.take().map(|rx| {
            rx.recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()
                .unwrap()
        });
        assert_eq!(matches!(action, Action::Save), remote);
        assert_eq!(e.remote_saving, remote);
        assert_eq!(e.pending, remote || checking);
        assert_eq!(local, (!remote).then(|| path.clone()));
        if remote {
            assert!(!path.exists());
        } else {
            assert_eq!(std::fs::read(path).unwrap(), b"draft\r\n");
        }
    }
}

#[test]
fn same_frame_save_keeps_embedded_editor_visible() {
    for shortcut in [false, true] {
        let mut e = Editor::new(1, 17, "sample.txt".into());
        e.receive(
            EditorReply::Opened {
                text: SecretText::new("draft".into()),
                encoding: EditorEncoding::Utf8,
            },
            Language::En,
        );
        e.dirty = true;
        let action = click_with_shortcut(&mut e, true, "Minimize to terminal", shortcut);
        assert_eq!(matches!(action, Action::Save), shortcut);
        assert_eq!(e.remote_saving, shortcut);
        assert_eq!(e.pending, shortcut);
        assert_eq!(e.hidden, !shortcut);
        assert!(e.dirty);
    }
}

#[test]
fn same_frame_save_and_close_preserve_the_remote_write() {
    for dirty in [false, true] {
        for shortcut in [false, true] {
            let mut e = Editor::new(1, 17, "sample.txt".into());
            e.receive(
                EditorReply::Opened {
                    text: SecretText::new("text".into()),
                    encoding: EditorEncoding::Utf8,
                },
                Language::En,
            );
            e.dirty = dirty;
            let action = click_with_shortcut(&mut e, true, "Close editor", shortcut);
            assert_eq!(matches!(action, Action::Save), shortcut);
            assert_eq!(matches!(action, Action::Close), !dirty && !shortcut);
            assert_eq!(e.discard, dirty && !shortcut);
            assert_eq!(e.pending, shortcut);
            assert_eq!(e.remote_saving, shortcut);
            assert!(e.writing.is_none());
        }
    }
}

#[test]
fn fullscreen_shortcuts_toggle_once_and_only_without_modifiers() {
    use egui::{Key, Modifiers, ViewportCommand, ViewportId};
    let mut e = Editor::new(1, 17, "sample.txt".into());
    let ctx = egui::Context::default();
    let mut frame = |full, key, pressed, modifiers| {
        let mut raw = egui::RawInput::default();
        raw.viewports.get_mut(&ViewportId::ROOT).unwrap().fullscreen = Some(full);
        raw.events.push(egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        });
        let out = ctx.run_ui(raw, |ui| {
            assert!(matches!(
                e.controls(ui, Language::En, true, false, false, true),
                Action::Stay
            ));
        });
        out.viewport_output[&ViewportId::ROOT]
            .commands
            .iter()
            .filter_map(|cmd| match cmd {
                ViewportCommand::Fullscreen(value) => Some(*value),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let none = Modifiers::NONE;
    assert_eq!(frame(false, Key::F11, true, none), [true]);
    // egui marks a second down without an intervening release as a repeat.
    assert!(frame(true, Key::F11, true, none).is_empty());
    assert!(frame(true, Key::F11, false, none).is_empty());
    for key in [Key::F11, Key::Escape] {
        for mods in [Modifiers::SHIFT, Modifiers::ALT, Modifiers::CTRL] {
            assert!(frame(true, key, true, mods).is_empty());
            assert!(frame(true, key, false, mods).is_empty());
        }
        assert_eq!(frame(true, key, true, none), [false]);
        assert!(frame(false, key, false, none).is_empty());
    }
    assert!(frame(false, Key::Escape, true, none).is_empty());
}

#[test]
fn remote_save_click_consumes_simultaneous_shortcut_once() {
    for shortcut in [false, true] {
        let mut e = Editor::new(1, 17, "sample.txt".into());
        e.receive(
            EditorReply::Opened {
                text: SecretText::new("draft".into()),
                encoding: EditorEncoding::Utf8,
            },
            Language::En,
        );
        let action = click_with_shortcut(&mut e, true, "Write to server", shortcut);
        assert!(matches!(action, Action::Save));
        assert!(e.pending && e.remote_saving && e.writing.is_none());
    }
}

fn click_with_shortcut(e: &mut Editor, connected: bool, label: &str, shortcut: bool) -> Action {
    let ctx = egui::Context::default();
    let mut action = Action::Stay;
    let mut frame = |events| {
        let raw = egui::RawInput {
            events,
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1100., 1200.),
            )),
            ..Default::default()
        };
        ctx.run_ui(raw, |ui| {
            let writing = e.remote_saving || e.writing.is_some();
            let next = e.controls(ui, Language::En, connected, writing, false, false);
            if matches!(next, Action::Save) {
                assert!(
                    !ui.input(|i| i.key_pressed(egui::Key::S)),
                    "unconsumed save shortcut"
                );
            }
            if !matches!(next, Action::Stay) {
                assert!(matches!(action, Action::Stay));
                action = next;
            }
        })
    };
    frame(vec![]);
    let shot = frame(vec![]);
    let pos = shot
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.job.text == label => {
                Some(t.pos + t.galley.rect.center().to_vec2())
            }
            _ => None,
        })
        .unwrap();
    let button = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    frame(vec![egui::Event::PointerMoved(pos), button(true)]);
    let mut events = vec![button(false)];
    if shortcut {
        events.push(egui::Event::Key {
            key: egui::Key::S,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        });
    }
    frame(events);
    action
}

#[test]
fn size_boundary_rejects_whole_selection_replacement_before_same_frame_save() {
    use egui::{Event, Key, Modifiers};
    let key = |key, pressed| Event::Key {
        key,
        physical_key: Some(key),
        pressed,
        repeat: false,
        modifiers: Modifiers::CTRL | Modifiers::COMMAND,
    };
    for (src, bad, good) in [
        ("draft", "x".repeat(MAX + 1), "ok"),
        (
            "\u{feff}draft\r\n",
            format!("{}я\n", "x".repeat(MAX - 6)),
            "\u{feff}ok",
        ),
    ] {
        let mut e = Editor::new(1, 17, "sample.txt".into());
        e.receive(
            EditorReply::Opened {
                text: SecretText::new(src.into()),
                encoding: EditorEncoding::Utf8,
            },
            Language::En,
        );
        let ctx = egui::Context::default();
        let id = egui::Id::new(("sftp-document-body", e.pane, e.doc));
        let frame = |e: &mut Editor, events| {
            let mut saves = 0;
            let raw = egui::RawInput {
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(raw, |ui| {
                if matches!(
                    e.controls(ui, Language::En, true, false, false, false),
                    Action::Save
                ) {
                    saves += 1;
                }
            });
            saves
        };
        let replace = |text| {
            vec![
                key(Key::A, true),
                key(Key::A, false),
                Event::Text(text),
                key(Key::S, true),
                key(Key::S, false),
            ]
        };
        frame(&mut e, vec![]);
        ctx.memory_mut(|m| m.request_focus(id));
        assert_eq!(frame(&mut e, replace(bad)), 0, "published rejected edit");
        assert!(e.body().unwrap().expose() == src);
        assert!(!e.dirty && !e.remote_saving && !e.pending);
        assert!(e.store_notice.contains("256 KiB"));
        assert_eq!(frame(&mut e, replace("ok".into())), 1);
        assert_eq!(e.body().unwrap().expose(), good);
        assert!(e.store_notice.is_empty());
    }
}

#[test]
fn remote_shortcut_only_saves_once_per_exact_press_even_after_ack() {
    use egui::{Key, Modifiers as M};
    let mut e = Editor::new(1, 17, "sample.txt".into());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("draft".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::En,
    );
    let ctx = egui::Context::default();
    let frame = |e: &mut Editor, connected, modifiers, pressed, expected: bool| {
        let raw = egui::RawInput {
            events: vec![egui::Event::Key {
                key: Key::S,
                physical_key: Some(Key::S),
                pressed,
                repeat: false,
                modifiers,
            }],
            ..Default::default()
        };
        let mut saves = 0;
        let mut retained = false;
        let _ = ctx.run_ui(raw, |ui| {
            match e.controls(ui, Language::En, connected, e.remote_saving, false, false) {
                Action::Save => saves += 1,
                Action::Stay => (),
                _ => panic!("unexpected action"),
            }
            // A second layout pass does not receive events again.
            retained |= ui.input(|i| {
                i.events
                    .iter()
                    .any(|event| matches!(event, egui::Event::Key { key: Key::S, .. }))
            });
        });
        assert_eq!(saves, usize::from(expected), "{modifiers:?}");
        assert_eq!(retained, !expected, "{connected} {pressed} {modifiers:?}");
    };
    let save = M::CTRL | M::COMMAND;
    for (connected, mods) in [
        (true, save | M::SHIFT),
        (true, save | M::ALT),
        (false, save),
    ] {
        frame(&mut e, connected, mods, true, false);
        frame(&mut e, connected, mods, false, false);
        assert!(!e.pending && !e.remote_saving);
    }
    frame(&mut e, true, save, true, true);
    assert!(e.pending && e.remote_saving);
    e.receive(
        EditorReply::Saved {
            bytes: 5,
            retained: false,
        },
        Language::En,
    );
    assert!(!e.pending && !e.remote_saving);
    frame(&mut e, true, save, true, false);
    frame(&mut e, true, save, false, false);
    frame(&mut e, true, save, true, true);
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
            vec![ptsr_model::ConflictBlock {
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
        e.pending = true;
        assert!(e.apply_merge());
        // Keeping our version of a conflicting file still needs close protection.
        assert!(e.merge.is_none() && e.dirty && !e.discard);
        assert!(e.pending && !e.check_stale);
        assert_eq!(e.history.as_ref().unwrap().len(), 1);
        assert!(e.draft.as_ref().unwrap().encode() == original);
        e.receive(
            EditorReply::Checked {
                unchanged: true,
                conflict: None,
            },
            Language::En,
        );
        assert_eq!(e.notice, "Source unchanged at time of check.");
        assert!(e.dirty && !e.pending);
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
                    vec![ptsr_model::ConflictBlock {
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
fn restore_current_version_keeps_the_inflight_comparison_valid() {
    let mut e = Editor::new(1, 15, "history.txt".into());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("a".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::En,
    );
    let mut frame = editor_frames(Language::En);
    e.pending = true;
    frame(&mut e, Some("Draft history"));
    frame(&mut e, Some("Restore"));
    assert!(e.pending);
    assert!(!e.check_stale);
    assert!(!e.dirty);
    assert_eq!(e.draft.as_ref().unwrap().body.as_str(), "a");
    let kept = e.history.as_ref().unwrap();
    assert_eq!(kept.position(), Some(0));
    assert_eq!(kept.len(), 1);
    e.receive(
        EditorReply::Checked {
            unchanged: true,
            conflict: None,
        },
        Language::En,
    );
    assert!(editor_has_text(
        &frame(&mut e, None),
        "Source unchanged at time of check."
    ));
}

#[test]
fn restore_equal_text_moves_the_cursor_without_invalidating_a_check() {
    let mut e = Editor::new(1, 16, "history.txt".into());
    e.receive(
        EditorReply::Opened {
            text: SecretText::new("a".into()),
            encoding: EditorEncoding::Utf8,
        },
        Language::En,
    );
    for value in ["b", "a"] {
        *e.draft.as_mut().unwrap().body = value.into();
        e.remember(history::Reason::Manual);
    }
    let mut frame = editor_frames(Language::En);
    e.pending = true;
    e.dirty = true;
    frame(&mut e, Some("Draft history"));
    frame(&mut e, Some("Restore"));
    assert_eq!(e.history.as_ref().unwrap().position(), Some(0));
    assert!(e.dirty && e.pending && !e.check_stale);
    frame(&mut e, Some("Redo"));
    assert_eq!(e.draft.as_ref().unwrap().body.as_str(), "b");
    assert!(e.dirty && e.pending && e.check_stale);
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
            vec![ptsr_model::ConflictBlock {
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
fn gutter_numbers_are_visible_only_at_logical_line_starts() {
    let body = format!("first\n{}\nlast", "long line ".repeat(40));
    let mut editor = Editor::new(1, 17, "/file.txt".into());
    editor.receive(
        EditorReply::Opened {
            text: SecretText::new(body.clone()),
            encoding: EditorEncoding::Utf8,
        },
        Language::En,
    );
    let mut frame = editor_frames(Language::En);
    for enabled in [true, false, true] {
        let shot = frame(&mut editor, None);
        let mut labels = Vec::new();
        let mut heads = Vec::new();
        for shape in &shot.shapes {
            let egui::Shape::Text(text) = &shape.shape else {
                continue;
            };
            let value = &text.galley.job.text;
            if value == &body {
                let rows = &text.galley.rows;
                assert!(rows.len() > 3, "the middle line must wrap");
                for (i, row) in rows.iter().enumerate() {
                    if i == 0 || rows[i - 1].ends_with_newline {
                        heads.push(text.pos.y + row.pos.y);
                    }
                }
            } else if let Ok(number) = value.trim().parse::<usize>() {
                assert!(shape.clip_rect.contains(text.pos));
                labels.push((number, text.pos.y));
            }
        }
        assert_eq!(heads.len(), 3);
        assert_eq!(labels.len(), if enabled { 3 } else { 0 });
        for (i, (number, top)) in labels.into_iter().enumerate() {
            assert_eq!(number, i + 1);
            assert!((top - heads[i]).abs() <= 1.0);
        }
        frame(&mut editor, Some("Line numbers"));
    }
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
    let blocks = vec![ptsr_model::ConflictBlock {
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
