//! Three-way text comparison for a save conflict: the opened base text, the
//! local edit and the current server text. In-memory only, no I/O, no async.
//! Line numbers are zero-based indices of `str::lines()`; a trailing newline
//! adds no line and comparison is exact, byte for byte.
/// More lines on either side is a refusal, not a partial result.
pub const MAX_LINES: usize = 2000;
/// Why a comparison was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeError {
    /// One side exceeded [`MAX_LINES`]; no partial diff is produced.
    TooLarge,
}
/// One change against the base text: the base range with no counterpart and the
/// matching range in the other text (`other` may be empty for an insertion).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub base: (usize, usize),
    pub other: (usize, usize),
}
/// One conflict as seen by a three-column view: the base range both sides
/// changed plus the lines each side actually holds for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub base: (usize, usize),
    pub local: (usize, usize),
    pub remote: (usize, usize),
}
/// Base ranges `[start, end)` whose lines have no counterpart in `other`,
/// ascending. `start == end` is a pure insertion before base line `start`.
///
/// # Errors
/// [`MergeError::TooLarge`] when either side exceeds [`MAX_LINES`] lines.
pub fn hunks(base: &str, other: &str) -> Result<Vec<(usize, usize)>, MergeError> {
    Ok(hunks_full(base, other)?
        .into_iter()
        .map(|h| h.base)
        .collect())
}
/// Same comparison as [`hunks`], but every change also carries the range it
/// occupies in `other`, which a conflict view needs to show both sides.
///
/// # Errors
/// [`MergeError::TooLarge`] when either side exceeds [`MAX_LINES`] lines.
pub fn hunks_full(base: &str, other: &str) -> Result<Vec<Hunk>, MergeError> {
    let base_lines: Vec<&str> = base.lines().collect();
    let other_lines: Vec<&str> = other.lines().collect();
    let (n, m) = (base_lines.len(), other_lines.len());
    if n > MAX_LINES || m > MAX_LINES {
        return Err(MergeError::TooLarge);
    }
    if n == 0 {
        return Ok(if m == 0 {
            Vec::new()
        } else {
            vec![Hunk {
                base: (0, 0),
                other: (0, m),
            }]
        });
    }
    let width = m + 1;
    // Longest common subsequence table over lines, filled row by row.
    let mut dp = vec![0u32; (n + 1) * width];
    for i in 1..=n {
        for j in 1..=m {
            dp[i * width + j] = if base_lines[i - 1] == other_lines[j - 1] {
                dp[(i - 1) * width + (j - 1)] + 1
            } else {
                dp[(i - 1) * width + j].max(dp[i * width + (j - 1)])
            };
        }
    }
    // Backtrack to the matched pairs, then read the gaps between them.
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    let (mut i, mut j) = (n, m);
    while i > 0 && j > 0 {
        if base_lines[i - 1] == other_lines[j - 1] {
            pairs.push((i - 1, j - 1));
            i -= 1;
            j -= 1;
        } else if dp[(i - 1) * width + j] >= dp[i * width + (j - 1)] {
            i -= 1;
        } else {
            j -= 1;
        }
    }
    pairs.reverse();
    let mut out: Vec<Hunk> = Vec::new();
    let mut cursor = (0usize, 0usize); // next base / other line not yet accounted
    for &(bi, oj) in &pairs {
        let gap_base = bi - cursor.0;
        let gap_other = oj - cursor.1;
        // The other-side gap belongs to the same change either way.
        let other = (cursor.1, oj);
        if gap_base > 0 {
            out.push(Hunk {
                base: (cursor.0, bi),
                other,
            });
        } else if gap_other > 0 {
            out.push(Hunk {
                base: (bi, bi),
                other,
            });
        }
        cursor = (bi + 1, oj + 1);
    }
    // Tail: deletions or an append after the last match.
    if cursor.0 < n {
        out.push(Hunk {
            base: (cursor.0, n),
            other: (cursor.1, m),
        });
    } else if cursor.1 < m {
        out.push(Hunk {
            base: (n, n),
            other: (cursor.1, m),
        });
    }
    Ok(out)
}
/// One merged group of changes, with the lines each side holds for it.
#[derive(Clone, Copy, Debug)]
struct Group {
    base: (usize, usize),
    local: Option<(usize, usize)>,
    remote: Option<(usize, usize)>,
}
/// Sort both sides by base range and fold everything that touches into groups.
/// The single implementation behind [`conflicts`] and [`blocks`].
fn groups(local: &[Hunk], remote: &[Hunk]) -> Vec<Group> {
    let mut all: Vec<(&Hunk, bool)> = Vec::with_capacity(local.len() + remote.len());
    all.extend(local.iter().map(|h| (h, false)));
    all.extend(remote.iter().map(|h| (h, true)));
    all.sort_unstable_by_key(|(h, from_remote)| (h.base, *from_remote));
    let mut out: Vec<Group> = Vec::new();
    let mut current: Option<Group> = None;
    for (hunk, from_remote) in all {
        let extended = match current.as_mut() {
            Some(g) if touches(g.base, hunk.base) => {
                g.base = (g.base.0.min(hunk.base.0), g.base.1.max(hunk.base.1));
                let slot = if from_remote {
                    &mut g.remote
                } else {
                    &mut g.local
                };
                *slot = Some(match *slot {
                    None => hunk.other,
                    Some(s) => (s.0.min(hunk.other.0), s.1.max(hunk.other.1)),
                });
                true
            }
            _ => false,
        };
        if extended {
            continue;
        }
        if let Some(g) = current.take() {
            out.push(g);
        }
        current = Some(Group {
            base: hunk.base,
            local: if from_remote { None } else { Some(hunk.other) },
            remote: if from_remote { Some(hunk.other) } else { None },
        });
    }
    if let Some(g) = current {
        out.push(g);
    }
    out
}
/// Base ranges where BOTH sides changed the text: connected groups of changes
/// that contain at least one change from each side. Ascending, disjoint.
pub fn conflicts(a: &[(usize, usize)], b: &[(usize, usize)]) -> Vec<(usize, usize)> {
    // Ranges carry no other-side span; only the grouping matters here.
    let lhs: Vec<Hunk> = a.iter().map(|&r| Hunk { base: r, other: r }).collect();
    let rhs: Vec<Hunk> = b.iter().map(|&r| Hunk { base: r, other: r }).collect();
    groups(&lhs, &rhs)
        .into_iter()
        .filter(|g| g.local.is_some() && g.remote.is_some())
        .map(|g| g.base)
        .collect()
}
/// Conflicts with the lines each side holds, ready for a three-column view.
/// A caller builds the merged text by taking the LOCAL text and replacing the
/// `local` range lines of every block it resolves to the server with the lines
/// of that block's `remote` range.
///
/// # Errors
/// [`MergeError::TooLarge`] when any of the three texts exceeds [`MAX_LINES`].
pub fn blocks(base: &str, local: &str, remote: &str) -> Result<Vec<Block>, MergeError> {
    let lhs = hunks_full(base, local)?;
    let rhs = hunks_full(base, remote)?;
    Ok(groups(&lhs, &rhs)
        .into_iter()
        .filter_map(|g| match (g.local, g.remote) {
            (Some(local), Some(remote)) => Some(Block {
                base: g.base,
                local,
                remote,
            }),
            _ => None,
        })
        .collect())
}
/// True when two base ranges interact: real intersection, the same insertion
/// point, or an insertion strictly inside a longer range.
fn touches(a: (usize, usize), b: (usize, usize)) -> bool {
    let (first, second) = if a.0 <= b.0 { (a, b) } else { (b, a) };
    if first.0 == first.1 {
        // Insertion before `first.0`: conflicts when it lands at the same point
        // or strictly inside the other range.
        first.0 == second.0 || (second.0 < first.0 && first.0 < second.1)
    } else {
        // A change touches anything that starts before it ends.
        second.0 < first.1
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const BASE: &str = "alpha\nbeta\ngamma\n";
    fn lines_of(text: &str) -> Vec<&str> {
        text.lines().collect()
    }
    #[test]
    fn identical_texts_have_no_hunks() {
        assert_eq!(hunks(BASE, BASE), Ok(Vec::new()));
    }
    #[test]
    fn one_changed_line_is_one_hunk() {
        assert_eq!(hunks(BASE, "alpha\nBETA\ngamma\n"), Ok(vec![(1, 2)]));
    }
    #[test]
    fn insertion_at_start_is_an_empty_range_at_zero() {
        assert_eq!(
            hunks("alpha\nbeta\n", "first\nalpha\nbeta\n"),
            Ok(vec![(0, 0)])
        );
    }
    #[test]
    fn deleted_last_line_is_the_final_range() {
        assert_eq!(hunks(BASE, "alpha\nbeta\n"), Ok(vec![(2, 3)]));
    }
    #[test]
    fn appended_lines_are_an_insertion_after_the_end() {
        assert_eq!(
            hunks("alpha\nbeta\n", "alpha\nbeta\ngamma\n"),
            Ok(vec![(2, 2)])
        );
        assert_eq!(hunks("", "one\ntwo\n"), Ok(vec![(0, 0)]));
        assert_eq!(hunks("alpha\n", ""), Ok(vec![(0, 1)]));
    }
    #[test]
    fn two_distant_edits_give_ascending_ranges() {
        assert_eq!(
            hunks("a\nb\nc\nd\ne\n", "a\nB\nc\nd\nE\n"),
            Ok(vec![(1, 2), (4, 5)])
        );
    }
    #[test]
    fn too_many_lines_is_refused_on_both_sides() {
        let big = "x\n".repeat(MAX_LINES + 1);
        assert_eq!(hunks(&big, "x\n"), Err(MergeError::TooLarge));
        assert_eq!(hunks("x\n", &big), Err(MergeError::TooLarge));
    }
    #[test]
    fn disjoint_changes_do_not_conflict() {
        assert!(conflicts(&[(1, 2)], &[(5, 6)]).is_empty());
        assert!(conflicts(&[(1, 2)], &[(2, 3)]).is_empty());
        assert!(conflicts(&[(0, 0)], &[(1, 2)]).is_empty());
    }
    #[test]
    fn overlapping_changes_merge_transitively() {
        assert_eq!(conflicts(&[(1, 3), (6, 8)], &[(2, 7)]), vec![(1, 8)]);
        assert_eq!(conflicts(&[(1, 2)], &[(1, 2)]), vec![(1, 2)]);
    }
    #[test]
    fn one_side_alone_never_conflicts() {
        assert!(conflicts(&[(1, 3), (2, 4)], &[]).is_empty());
        assert!(conflicts(&[], &[(1, 3), (2, 4)]).is_empty());
        assert!(conflicts(&[(0, 0)], &[]).is_empty());
    }
    #[test]
    fn insertions_conflict_at_a_shared_point_or_inside_a_change() {
        assert_eq!(conflicts(&[(2, 2)], &[(2, 2)]), vec![(2, 2)]);
        assert_eq!(conflicts(&[(2, 6)], &[(4, 4)]), vec![(2, 6)]);
        assert_eq!(conflicts(&[(1, 3)], &[(1, 1)]), vec![(1, 3)]);
    }
    #[test]
    fn hunks_full_carries_both_sides() {
        assert_eq!(
            hunks_full(BASE, "alpha\nBETA\nGAMMA\n"),
            Ok(vec![Hunk {
                base: (1, 3),
                other: (1, 3)
            }])
        );
        assert_eq!(
            hunks_full("alpha\nbeta\n", "alpha\nX\nbeta\n"),
            Ok(vec![Hunk {
                base: (1, 1),
                other: (1, 2)
            }])
        );
    }
    #[test]
    fn hunks_full_insertion_and_deletion_map_to_empty_ranges() {
        assert_eq!(
            hunks_full("alpha\nbeta\n", "alpha\nbeta\ngamma\n"),
            Ok(vec![Hunk {
                base: (2, 2),
                other: (2, 3)
            }])
        );
        assert_eq!(
            hunks_full(BASE, "alpha\nbeta\n"),
            Ok(vec![Hunk {
                base: (2, 3),
                other: (2, 2)
            }])
        );
        assert_eq!(
            hunks_full("", "one\ntwo\n"),
            Ok(vec![Hunk {
                base: (0, 0),
                other: (0, 2)
            }])
        );
    }
    #[test]
    fn blocks_are_empty_when_only_one_side_changed() {
        assert!(
            blocks(BASE, "alpha\nBETA\ngamma\n", BASE)
                .unwrap()
                .is_empty()
        );
        assert!(
            blocks(BASE, BASE, "alpha\nbeta\nGAMMA\n")
                .unwrap()
                .is_empty()
        );
        assert!(blocks(BASE, BASE, BASE).unwrap().is_empty());
    }
    #[test]
    fn blocks_agree_with_conflicts() {
        let fixtures = [
            (
                "alpha\nbeta\ngamma\n",
                "alpha\nBETA\ngamma\n",
                "alpha\nbeta2\ngamma\n",
            ),
            (
                "alpha\nbeta\ngamma\n",
                "alpha\nbeta\nextra\ngamma\n",
                "alpha\nBETA\ngamma\n",
            ),
            (
                "a\nb\nc\nd\ne\nf\ng\nh\n",
                "a\nB\nc\nd\ne\nf\nG\nh\n",
                "a\nb\nC\nd\ne\nF\ng\nh\n",
            ),
            ("", "one\n", "two\n"),
        ];
        for (base, local, remote) in fixtures {
            let expected = conflicts(&hunks(base, local).unwrap(), &hunks(base, remote).unwrap());
            let got: Vec<(usize, usize)> = blocks(base, local, remote)
                .unwrap()
                .iter()
                .map(|b| b.base)
                .collect();
            assert_eq!(got, expected, "fixture {base:?} / {local:?} / {remote:?}");
        }
    }
    #[test]
    fn block_spans_cover_the_side_content() {
        let base = "one\ntwo\nthree\nfour\n";
        let local = "one\nTWO\nthree\nfour\nfive\n";
        let remote = "one\nother\nmore\nfour\n";
        let got = blocks(base, local, remote).unwrap();
        assert_eq!(got.len(), 1);
        let b = got[0];
        assert_eq!(&lines_of(local)[b.local.0..b.local.1], &["TWO"]);
        assert_eq!(
            &lines_of(remote)[b.remote.0..b.remote.1],
            &["other", "more"]
        );
        assert!(b.base.0 < b.base.1);
        // Choosing the server side must actually produce the server lines.
        let mut lines = lines_of(local);
        lines.splice(
            b.local.0..b.local.1,
            lines_of(remote)[b.remote.0..b.remote.1].to_vec(),
        );
        assert_eq!(lines, ["one", "other", "more", "three", "four", "five"]);
    }
    #[test]
    fn too_many_lines_is_refused_for_blocks() {
        let big = "x\n".repeat(MAX_LINES + 1);
        assert_eq!(blocks(&big, "x\n", "y\n"), Err(MergeError::TooLarge));
        assert_eq!(blocks("x\n", &big, "y\n"), Err(MergeError::TooLarge));
        assert_eq!(blocks("x\n", "y\n", &big), Err(MergeError::TooLarge));
    }
    #[test]
    fn trailing_newline_adds_no_line() {
        assert_eq!(hunks_full("a\nb\n", "a\nb\n"), Ok(Vec::new()));
        assert_eq!(hunks_full("a\nb\n", "a\nb"), Ok(Vec::new()));
        assert_eq!(lines_of("a\nb\n"), ["a", "b"]);
    }
}
