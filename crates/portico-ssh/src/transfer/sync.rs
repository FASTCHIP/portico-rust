//! Planning for a confirmed synchronisation of the names a comparison showed
//! as existing only locally (plan item 6.3, synchronisation).
//!
//! The comparison is a snapshot taken without writing anything. This planner
//! turns the confirmed names into the steps that may follow it, and refuses
//! every name it cannot send safely. It performs the local metadata reads the
//! decision needs, but no transfer, no dial and no configuration: the caller
//! lists the server folder and executes the steps.
//!
//! Rules that matter for the release:
//! - a name is a portable single name, never a path, so one confirmation
//!   cannot step outside the folder it compared;
//! - a name the server has gained since the snapshot is refused, including one
//!   that differs only by case — nothing is overwritten or merged into;
//! - a local symbolic link, device or socket is counted and refused, never
//!   followed;
//! - the plan is sorted, so the order does not depend on how the confirmation
//!   was assembled, and a refusal is never silent: it travels with its name.

use super::validate_basename;
use portico_model::sync::{Refusal, Step};
use std::path::Path;

/// Caps applied before one byte is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// How many names one confirmation may carry.
    pub max_names: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self { max_names: 500 }
    }
}

/// What the confirmation will do, and what it will not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Steps in execution order; `File` and `Folder` sorted by name bytes.
    pub steps: Vec<Step>,
    /// Names that stay behind with the reason, sorted by name bytes.
    pub refused: Vec<(String, Refusal)>,
}

impl Plan {
    pub fn files(&self) -> usize {
        self.steps
            .iter()
            .filter(|s| matches!(s, Step::File { .. }))
            .count()
    }
    pub fn folders(&self) -> usize {
        self.steps
            .iter()
            .filter(|s| matches!(s, Step::Folder { .. }))
            .count()
    }
}

/// Build the plan for `names` confirmed against the snapshot. `local_root` is
/// the folder the comparison read; `remote_names` is a fresh listing of the
/// remote folder taken after the confirmation.
pub fn plan(names: &[String], local_root: &Path, remote_names: &[String], limits: Limits) -> Plan {
    let mut out = Plan::default();
    if names.len() > limits.max_names {
        out.refused.push((String::new(), Refusal::TooMany));
        return out;
    }
    // A single remote listing covers the whole batch. Reserve each destination
    // in the same byte order in which the caller will publish the steps.
    let mut ordered: Vec<_> = names.iter().collect();
    ordered.sort_unstable();
    let mut remote = super::OccupiedNames::default();
    for name in remote_names {
        remote.record(name);
    }
    let mut previous = None;
    let mut reserved = super::OccupiedNames::default();
    for name in ordered {
        if previous.replace(name) == Some(name) {
            out.refused.push((name.clone(), Refusal::Duplicate));
            continue;
        }
        if validate_basename(name).is_err() {
            out.refused.push((name.clone(), Refusal::UnsafeName));
            continue;
        }
        if remote.contains(name) {
            out.refused.push((name.clone(), Refusal::AppearedRemotely));
            continue;
        }
        if let Err(error) = crate::check_sync_root(local_root) {
            let reason = if error.kind() == std::io::ErrorKind::InvalidInput {
                Refusal::NotAFileOrFolder
            } else {
                Refusal::MissingLocal
            };
            out.refused.push((name.clone(), reason));
            continue;
        }
        let meta = match std::fs::symlink_metadata(local_root.join(name)) {
            Ok(meta) => meta,
            Err(_) => {
                out.refused.push((name.clone(), Refusal::MissingLocal));
                continue;
            }
        };
        let kind = meta.file_type();
        if !kind.is_file() && !kind.is_dir() {
            // A link, a device or a socket: its target is never read.
            out.refused.push((name.clone(), Refusal::NotAFileOrFolder));
        } else if reserved.contains(name) {
            out.refused.push((name.clone(), Refusal::Duplicate));
        } else {
            // A rejected alias must not reserve its other spelling.
            reserved.record(name);
            out.steps.push(if kind.is_file() {
                Step::File { name: name.clone() }
            } else {
                Step::Folder { name: name.clone() }
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tempdir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("portico-sync-plan-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn sync_root_link_is_not_a_source_even_with_a_trailing_separator() {
        let dir = tempdir("root-link");
        let target = dir.join("other");
        fs::create_dir_all(target.join("tree")).unwrap();
        fs::write(target.join("note"), b"not selected").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, dir.join("listed")).unwrap();
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd.exe")
                .current_dir(&dir)
                .args(["/d", "/c", "mklink", "/j", "listed", "other"])
                .output()
                .unwrap()
                .status
                .success()
        );
        let names = ["tree".into(), "note".into()];
        assert_eq!(plan(&names, &target, &[], Limits::default()).steps.len(), 2);
        for path in [dir.join("listed"), dir.join("listed").join("")] {
            assert_eq!(fs::read(path.join("note")).unwrap(), b"not selected");
            let result = plan(&names, &path, &[], Limits::default());
            assert!(result.steps.is_empty(), "{result:?}");
            assert_eq!(
                result.refused,
                [
                    ("note".into(), Refusal::NotAFileOrFolder),
                    ("tree".into(), Refusal::NotAFileOrFolder)
                ]
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_and_a_folder_become_one_step_each_in_name_order() {
        let dir = tempdir("kinds");
        fs::write(dir.join("b.txt"), b"x").unwrap();
        fs::create_dir_all(dir.join("a")).unwrap();
        let plan = plan(&["b.txt".into(), "a".into()], &dir, &[], Limits::default());
        assert_eq!(
            plan.steps,
            [
                Step::Folder { name: "a".into() },
                Step::File {
                    name: "b.txt".into()
                }
            ]
        );
        assert!(plan.refused.is_empty());
        assert_eq!((plan.files(), plan.folders()), (1, 1));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_name_the_server_gained_is_refused_instead_of_replaced() {
        let dir = tempdir("exists");
        fs::write(dir.join("new.txt"), b"x").unwrap();
        let plan = plan(
            &["new.txt".into()],
            &dir,
            &["new.txt".into()],
            Limits::default(),
        );
        assert!(plan.steps.is_empty());
        assert_eq!(
            plan.refused,
            [("new.txt".to_string(), Refusal::AppearedRemotely)]
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_case_folded_name_on_the_server_is_refused_too() {
        let dir = tempdir("case");
        fs::write(dir.join("Readme.md"), b"x").unwrap();
        let plan = plan(
            &["Readme.md".into()],
            &dir,
            &["readme.md".into()],
            Limits::default(),
        );
        assert!(plan.steps.is_empty());
        assert_eq!(plan.refused[0].1, Refusal::AppearedRemotely);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dual_case_sync_only_reserves_accepted_destinations() {
        let dir = tempdir("two-keys");
        let mut names = ["SK.txt", "ſK.txt", "ſK.txt"].map(String::from);
        for name in &names {
            if !dir.join(name).exists() {
                fs::write(dir.join(name), b"x").unwrap();
            }
        }
        for _ in 0..2 {
            let batch = plan(&names, &dir, &[], Limits::default());
            assert_eq!(batch.refused, [("ſK.txt".into(), Refusal::Duplicate)]);
            // The middle name matches the first by upper and the last by lower.
            assert_eq!(
                batch.steps,
                ["SK.txt", "ſK.txt"].map(|n| Step::File { name: n.into() })
            );
            names.reverse();
        }
        let fresh = plan(&names[1..], &dir, &["SK.txt".into()], Limits::default());
        assert_eq!(
            fresh.refused,
            [("ſK.txt".into(), Refusal::AppearedRemotely)]
        );
        assert_eq!(fresh.files(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dual_case_sync_checks_each_remote_spelling_before_local_metadata() {
        let dir = tempdir("remote-keys");
        let remote = ["SK.txt", "ſK.txt", "ss"].map(String::from);
        let names = ["ſK.txt", "ß", "SK.txt", "Sk.txt"].map(String::from);
        fs::create_dir(dir.join("ß")).unwrap();
        let result = plan(&names, &dir, &remote, Limits::default());
        assert_eq!(result.steps, [Step::Folder { name: "ß".into() }]);
        assert_eq!(
            result.refused,
            ["Sk.txt", "SK.txt", "ſK.txt"].map(|n| (n.into(), Refusal::AppearedRemotely))
        );
        let upper = plan(
            &["ı.txt".into()],
            &dir,
            &["I.txt".into()],
            Limits::default(),
        );
        assert_eq!(upper.refused, [("ı.txt".into(), Refusal::AppearedRemotely)]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unicode_aliases_match_the_comparison_on_refresh_and_in_a_batch() {
        let dir = tempdir("unicode");
        fs::write(dir.join("Тест.txt"), b"a").unwrap();
        fs::write(dir.join("other.txt"), b"b").unwrap();
        let names = ["Тест.txt".into(), "other.txt".into()];
        let fresh = plan(&names, &dir, &["тест.txt".into()], Limits::default());
        assert_eq!(
            fresh.refused,
            [("Тест.txt".into(), Refusal::AppearedRemotely)]
        );
        assert_eq!(fresh.files(), 1);
        if !dir.join("тест.txt").exists() {
            fs::write(dir.join("тест.txt"), b"c").unwrap();
        }
        let both = ["тест.txt".into(), "Тест.txt".into()];
        let batch = plan(&both, &dir, &[], Limits::default());
        assert_eq!(batch.refused, [("тест.txt".into(), Refusal::Duplicate)]);
        assert_eq!(batch.files(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn batch_aliases_follow_the_remote_case_rule_in_either_order() {
        let dir = tempdir("batch-case");
        fs::write(dir.join("Note"), b"a").unwrap();
        if !dir.join("note").exists() {
            fs::write(dir.join("note"), b"b").unwrap();
        }
        let mut names = ["note".to_string(), "Note".to_string()];
        for _ in 0..2 {
            let batch = plan(&names, &dir, &[], Limits::default());
            assert_eq!(
                batch.steps,
                [Step::File {
                    name: "Note".into()
                }]
            );
            assert_eq!(batch.refused, [("note".into(), Refusal::Duplicate)]);
            names.reverse();
        }
        let taken = plan(&names, &dir, &["NOTE".into()], Limits::default());
        assert!(taken.steps.is_empty());
        assert_eq!(
            taken.refused,
            [
                ("Note".into(), Refusal::AppearedRemotely),
                ("note".into(), Refusal::AppearedRemotely),
            ]
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_unsafe_or_missing_name_is_refused_with_its_own_reason() {
        let dir = tempdir("bad");
        let plan = plan(
            &["../escape".into(), "absent".into(), "".into()],
            &dir,
            &[],
            Limits::default(),
        );
        assert!(plan.steps.is_empty());
        let reasons: Vec<Refusal> = plan.refused.iter().map(|r| r.1).collect();
        assert!(reasons.contains(&Refusal::UnsafeName));
        assert!(reasons.contains(&Refusal::MissingLocal));
        assert_eq!(plan.refused.len(), 3);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_symlink_is_never_followed() {
        let dir = tempdir("link");
        fs::write(dir.join("target.txt"), b"secret").unwrap();
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(dir.join("target.txt"), dir.join("link.txt"));
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(dir.join("target.txt"), dir.join("link.txt"));
        if made.is_err() {
            fs::remove_dir_all(&dir).unwrap();
            return; // the host cannot create links for this user; nothing to prove
        }
        let plan = plan(&["link.txt".into()], &dir, &[], Limits::default());
        assert!(plan.steps.is_empty());
        assert_eq!(
            plan.refused,
            [("link.txt".to_string(), Refusal::NotAFileOrFolder)]
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_repeated_name_is_refused_once_and_sent_once() {
        let dir = tempdir("dup");
        fs::write(dir.join("a.txt"), b"x").unwrap();
        let plan = plan(
            &["a.txt".into(), "a.txt".into()],
            &dir,
            &[],
            Limits::default(),
        );
        assert_eq!(plan.steps.len(), 1);
        assert_eq!(plan.refused, [("a.txt".to_string(), Refusal::Duplicate)]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn more_names_than_one_confirmation_may_carry_is_refused_whole() {
        let dir = tempdir("many");
        let names: Vec<String> = (0..3).map(|i| format!("{i}.txt")).collect();
        let plan = plan(&names, &dir, &[], Limits { max_names: 2 });
        assert!(plan.steps.is_empty());
        assert_eq!(plan.refused, [(String::new(), Refusal::TooMany)]);
        fs::remove_dir_all(&dir).unwrap();
    }
}
