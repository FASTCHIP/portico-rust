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
        EditorReply::Opened(SecretText::new("one\ntwo\nthree\n".into())),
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
}
#[test]
fn too_large_conflict_reports_without_a_view() {
    let mut e = Editor::new(1, 8, "big.txt".into());
    e.receive(
        EditorReply::Opened(SecretText::new("a\n".into())),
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
        EditorReply::Opened(SecretText::new("a\nb\n".into())),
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
        EditorReply::Opened(SecretText::new("\u{feff}a\r\nb\r\n".into())),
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
/// The history list in the dialog must mirror what the draft held at each
/// accepted reply: the opened text first, then every save and applied merge.
#[test]
fn opened_text_is_the_first_kept_version() {
    let mut e = Editor::new(1, 11, "hist.txt".into());
    assert!(e.history.is_none());
    e.receive(
        EditorReply::Opened(SecretText::new("\u{feff}a\r\nb\r\n".into())),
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
        EditorReply::Opened(SecretText::new("one\n".into())),
        Language::Ru,
    );
    e.draft.as_mut().unwrap().body.push_str("two\n");
    e.remote_saving = true;
    e.pending = true;
    e.receive(
        EditorReply::Saved {
            bytes: 8,
            retained: false,
        },
        Language::Ru,
    );
    let kept = e.history.as_ref().expect("history");
    assert_eq!(kept.len(), 2);
    assert_eq!(kept.current_text(), Some("one\ntwo\n"));
    assert_eq!(kept.versions()[1].reason, history::Reason::Saved);
}
#[test]
fn an_applied_merge_is_kept_and_earlier_versions_survive() {
    let mut e = Editor::new(1, 13, "merge-hist.txt".into());
    e.receive(
        EditorReply::Opened(SecretText::new("one\ntwo\nthree\n".into())),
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
    assert!(e.apply_merge());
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
fn history_stops_at_twenty_versions() {
    let mut e = Editor::new(1, 14, "cap.txt".into());
    e.receive(
        EditorReply::Opened(SecretText::new("v0\n".into())),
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
