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
