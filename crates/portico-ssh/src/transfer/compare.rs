//! Pure comparison of a local and a remote directory listing (plan item 6.3,
//! comparison and conflicts).
//!
//! The UI needs to show, for every name, whether the two sides can be treated
//! as the same file. With only name, size, mode and modification time there is
//! no way to prove that two files hold the same bytes, so this module never
//! claims it: a row whose metadata agrees is `Same`, and `Same` means "safe to
//! treat as unchanged only after a byte check". Nothing here performs I/O.
//!
//! The rules that matter:
//! - one spelling of a name per side; two names that fold to the same one are
//!   refused, because the destination is a case-folding file system;
//! - a name that exists on both sides with different kind, size or metadata is
//!   a conflict, never an upload;
//! - missing size or missing modification time on either side makes the pair
//!   `Unverifiable` instead of equal, so a silent overwrite cannot be planned;
//! - the order is deterministic and independent of the order the OS returned.

use super::tree::Kind;
use std::collections::HashMap;

/// One entry of a listing on either side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Side<'a> {
    pub name: &'a str,
    pub kind: Kind,
    /// `None` when the listing did not report a size.
    pub size: Option<u64>,
    /// Modification time in seconds, `None` when the listing did not report it.
    pub modified: Option<u32>,
}

/// What the comparison decided for one name. The verdict is shared with the
/// window through `portico-model`, so there is one definition of a conflict.
pub use portico_model::compare::Verdict;

/// One row of the comparison result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row<'a> {
    /// The name as the local side spells it when present, otherwise remote.
    pub name: &'a str,
    pub verdict: Verdict,
    pub local: Option<Side<'a>>,
    pub remote: Option<Side<'a>>,
}

/// Why a listing could not be compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clash {
    /// Two entries share a key, or a name matches multiple entries on the other side.
    Duplicate(String),
}

/// Compare one directory listing of each side, name by name.
pub fn compare<'a>(local: &[Side<'a>], remote: &[Side<'a>]) -> Result<Vec<Row<'a>>, Clash> {
    #[derive(Default)]
    struct Index {
        lower: HashMap<String, usize>,
        upper: HashMap<String, usize>,
    }
    fn index(sides: &[Side<'_>]) -> Result<Index, Clash> {
        let mut map = Index::default();
        for (i, side) in sides.iter().enumerate() {
            if map.lower.insert(side.name.to_lowercase(), i).is_some() {
                return Err(Clash::Duplicate(side.name.to_lowercase()));
            }
            if map.upper.insert(super::upper_name(side.name), i).is_some() {
                return Err(Clash::Duplicate(super::upper_name(side.name)));
            }
        }
        Ok(map)
    }

    // Validate local uniqueness too, but only remote lookups need an index afterwards.
    index(local)?;
    let right = index(remote)?;
    let mut matched = vec![false; remote.len()];
    let mut rows = Vec::with_capacity(local.len().max(remote.len()));
    // Matching either key is not transitive. Reject one-to-many in both
    // directions rather than leaving an arbitrary spelling available for sync.
    for l in local {
        let lower = right.lower.get(&l.name.to_lowercase());
        let upper = right.upper.get(&super::upper_name(l.name));
        let other = match (lower, upper) {
            (Some(a), Some(b)) if a != b => return Err(Clash::Duplicate(l.name.into())),
            (Some(&i), _) | (_, Some(&i)) => {
                if matched[i] {
                    return Err(Clash::Duplicate(remote[i].name.into()));
                }
                matched[i] = true;
                Some(&remote[i])
            }
            _ => None,
        };
        rows.push(Row {
            name: l.name,
            verdict: other.map_or(Verdict::OnlyLocal, |r| judge(l, r)),
            local: Some(l.clone()),
            remote: other.cloned(),
        });
    }
    for (r, used) in remote.iter().zip(matched) {
        if !used {
            rows.push(Row {
                name: r.name,
                verdict: Verdict::OnlyRemote,
                local: None,
                remote: Some(r.clone()),
            });
        }
    }
    rows.sort_by_cached_key(|row| row.name.to_lowercase());
    Ok(rows)
}

fn judge(local: &Side<'_>, remote: &Side<'_>) -> Verdict {
    if local.name != remote.name {
        // Same folded key, different spelling: one destination name.
        return Verdict::CaseAlias;
    }
    if local.kind != remote.kind {
        return Verdict::KindDiffers;
    }
    let (Some(ls), Some(rs)) = (local.size, remote.size) else {
        return Verdict::Unverifiable;
    };
    if ls != rs {
        return Verdict::SizeDiffers;
    }
    match (local.modified, remote.modified) {
        (Some(lm), Some(rm)) if lm == rm => Verdict::Same,
        (Some(_), Some(_)) => Verdict::MetaDiffers,
        _ => Verdict::Unverifiable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, size: u64, modified: u32) -> Side<'_> {
        Side {
            name,
            kind: Kind::File,
            size: Some(size),
            modified: Some(modified),
        }
    }

    fn dir(name: &str) -> Side<'_> {
        Side {
            name,
            kind: Kind::Dir,
            size: Some(0),
            modified: Some(1_700_000_000),
        }
    }

    fn verdicts(rows: &[Row<'_>]) -> Vec<(String, Verdict)> {
        rows.iter()
            .map(|row| (row.name.to_owned(), row.verdict))
            .collect()
    }

    #[test]
    fn agreeing_metadata_is_same_and_only_local_is_not_uploaded_implicitly() {
        let local = [file("a.txt", 10, 5), file("new.txt", 1, 5)];
        let remote = [file("a.txt", 10, 5)];
        let rows = compare(&local, &remote).unwrap();
        assert_eq!(
            verdicts(&rows),
            vec![
                ("a.txt".to_owned(), Verdict::Same),
                ("new.txt".to_owned(), Verdict::OnlyLocal)
            ]
        );
    }

    #[test]
    fn remote_only_is_reported_and_not_deleted() {
        let rows = compare(&[], &[file("keep.txt", 3, 7)]).unwrap();
        assert_eq!(
            verdicts(&rows),
            vec![("keep.txt".to_owned(), Verdict::OnlyRemote)]
        );
        assert!(rows[0].local.is_none());
    }

    #[test]
    fn size_and_kind_differences_are_conflicts() {
        let local = [file("s.txt", 4, 9), dir("d")];
        let remote = [file("s.txt", 5, 9), file("d", 0, 1_700_000_000)];
        let rows = compare(&local, &remote).unwrap();
        assert_eq!(
            verdicts(&rows),
            vec![
                ("d".to_owned(), Verdict::KindDiffers),
                ("s.txt".to_owned(), Verdict::SizeDiffers)
            ]
        );
    }

    #[test]
    fn equal_size_with_different_or_missing_time_is_never_equal() {
        let local = [
            file("m.txt", 4, 9),
            Side {
                name: "n.txt",
                kind: Kind::File,
                size: Some(4),
                modified: None,
            },
        ];
        let remote = [file("m.txt", 4, 10), file("n.txt", 4, 9)];
        let rows = compare(&local, &remote).unwrap();
        assert_eq!(
            verdicts(&rows),
            vec![
                ("m.txt".to_owned(), Verdict::MetaDiffers),
                ("n.txt".to_owned(), Verdict::Unverifiable)
            ]
        );
    }

    #[test]
    fn missing_size_on_either_side_is_unverifiable() {
        let local = [Side {
            name: "x.bin",
            kind: Kind::File,
            size: None,
            modified: Some(1),
        }];
        let remote = [file("x.bin", 12, 1)];
        let rows = compare(&local, &remote).unwrap();
        assert_eq!(rows[0].verdict, Verdict::Unverifiable);
    }

    #[test]
    fn a_case_alias_between_the_sides_is_reported_not_copied() {
        let rows = compare(&[file("Report.TXT", 3, 2)], &[file("report.txt", 3, 2)]).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].verdict, Verdict::CaseAlias);
        assert_eq!(rows[0].name, "Report.TXT");
        assert!(rows[0].remote.is_some());
    }

    #[test]
    fn dual_case_compare_pairs_aliases_but_does_not_expand_sharp_s() {
        for (l, r) in [("I.txt", "ı.txt"), ("ſ.txt", "S.txt"), ("ος", "οσ")] {
            let local = [file(l, 4, 1), dir("ß")];
            let remote = [dir(r), file("ss", 5, 1)];
            let rows = compare(&local, &remote).unwrap();
            assert_eq!(rows.len(), 3);
            let row = rows.iter().find(|row| row.name == l).unwrap();
            assert_eq!(row.verdict, Verdict::CaseAlias);
            assert_eq!(row.remote.as_ref(), Some(&remote[0]));
            assert!(
                rows.iter()
                    .any(|row| row.name == "ß" && row.verdict == Verdict::OnlyLocal)
            );
            assert!(
                rows.iter()
                    .any(|row| row.name == "ss" && row.verdict == Verdict::OnlyRemote)
            );
            let dup = [file(l, 4, 1), dir(r)];
            assert!(compare(&dup, &[]).is_err());
            assert!(compare(&[], &dup).is_err());
        }
    }

    #[test]
    fn dual_case_compare_rejects_ambiguous_pairs_in_either_direction() {
        let pivot = [dir("KI.txt")];
        let mut pair = [dir("Ki.txt"), dir("Kı.txt")];
        for _ in 0..2 {
            assert_eq!(compare(&pair, &[]).unwrap().len(), 2);
            assert!(compare(&pivot, &pair).is_err());
            assert!(compare(&pair, &pivot).is_err());
            pair.reverse();
        }
    }

    #[test]
    fn one_listing_holding_two_spellings_of_a_name_is_refused() {
        let err = compare(&[file("dup.txt", 1, 1), file("DUP.TXT", 2, 1)], &[]).unwrap_err();
        assert_eq!(err, Clash::Duplicate("dup.txt".to_owned()));
    }

    #[test]
    fn order_is_stable_and_ignores_input_order() {
        let first = [file("banana", 1, 1), file("Apple", 1, 1)];
        let second = [file("Apple", 1, 1), file("banana", 1, 1)];
        let a = compare(&first, &[]).unwrap();
        let b = compare(&second, &[]).unwrap();
        assert_eq!(a, b);
        let names: Vec<&str> = a.iter().map(|row| row.name).collect();
        assert_eq!(names, ["Apple", "banana"]);
    }

    #[test]
    fn cyrillic_names_fold_and_stay_in_order() {
        let rows = compare(&[file("Ёлка.txt", 2, 3), file("ёж.txt", 2, 3)], &[]).unwrap();
        let names: Vec<&str> = rows.iter().map(|row| row.name).collect();
        assert_eq!(names, ["ёж.txt", "Ёлка.txt"]);
        let alias = compare(&[file("Отчёт.txt", 1, 1)], &[file("отчёт.txt", 1, 1)]).unwrap();
        assert_eq!(alias.len(), 1);
        assert_eq!(alias[0].verdict, Verdict::CaseAlias);
    }
}
