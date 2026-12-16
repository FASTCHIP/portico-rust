use super::*;
fn entry(n: &str, dir: bool) -> Entry {
    Entry {
        name: n.into(),
        is_dir: dir,
        size: None,
        mode: None,
    }
}
fn tree() -> Sftp {
    Sftp {
        path: "/root".into(),
        entries: vec![entry("a", true), entry("ab", true)],
        ..Default::default()
    }
}
fn open(s: &mut Sftp, id: u64, parent: &str, name: &str, items: Vec<Entry>) {
    let path = format!("{parent}/{name}");
    assert!(s.can_expand(parent, name));
    s.await_branch(id, path.clone());
    assert!(s.finish_branch(id, &path, items, Language::En));
}
#[test]
fn collapse_drops_descendants_and_stale_reply_not_prefix_sibling() {
    let mut s = tree();
    open(&mut s, 1, "/root", "a", vec![entry("sub", true)]);
    open(&mut s, 2, "/root", "ab", vec![]);
    s.await_branch(3, "/root/a/sub".into());
    s.selection = Some(("/root/a/sub".into(), None));
    s.collapse("/root/a");
    assert!(!s.finish_branch(3, "/root/a/sub", vec![], Language::En));
    assert!(s.branches.contains_key("/root/ab"));
    assert!(s.selection.is_none());
    assert_eq!(s.path, "/root");
}
#[test]
fn unlisted_or_unsafe_or_redirected_branches_are_not_actionable() {
    let mut s = tree();
    for n in [".", "..", "a/sub", "x", "\\x"] {
        assert!(!s.can_expand("/root", n));
    }
    s.await_branch(1, "/root/a".into());
    assert!(!s.finish_branch(2, "/root/a", vec![], Language::En));
    assert!(s.finish_branch(1, "/other", vec![entry("file", false)], Language::En));
    assert!(s.branches.is_empty());
    assert!(!s.message.is_empty());
    assert!(s.can_expand("/root", "a"));
}
#[test]
fn cached_entries_and_expanded_folders_are_bounded() {
    let mut s = tree();
    open(
        &mut s,
        1,
        "/root",
        "a",
        vec![entry("x", false); MAX_CACHED + 1],
    );
    assert!(s.branches.is_empty());
    for i in 0..MAX_BRANCHES {
        s.branches.insert(format!("/root/{i}"), vec![]);
    }
    assert!(!s.can_expand("/root", "a"));
}
