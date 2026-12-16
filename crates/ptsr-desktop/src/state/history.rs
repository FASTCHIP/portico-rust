//! Session history helpers: RU/EN duration text and the bounded recent list.
use super::Language;

/// Formats a duration in milliseconds into a human-readable string.
pub(crate) fn human_duration(ms: u128, lang: Language) -> String {
    if ms < 1_000 {
        return lang.text("<1 с", "<1 s").to_string();
    }
    let total_secs = ms / 1_000;
    if total_secs < 60 {
        return format!("{} {}", total_secs, lang.text("с", "s"));
    }
    let total_mins = total_secs / 60;
    if total_mins < 60 {
        let secs = total_secs % 60;
        return if secs == 0 {
            format!("{} {}", total_mins, lang.text("мин", "min"))
        } else {
            format!(
                "{} {} {:02} {}",
                total_mins,
                lang.text("мин", "min"),
                secs,
                lang.text("с", "s")
            )
        };
    }
    let hours = total_mins / 60;
    let mins = total_mins % 60;
    if mins == 0 {
        format!("{} {}", hours, lang.text("ч", "h"))
    } else {
        format!(
            "{} {} {:02} {}",
            hours,
            lang.text("ч", "h"),
            mins,
            lang.text("мин", "min")
        )
    }
}

/// Inserts `id` at the front of `recent`, removing any prior occurrence.
/// An empty id changes nothing. `limit == 0` leaves the list empty.
pub(super) fn push_recent(recent: &mut Vec<String>, id: &str, limit: usize) {
    if limit == 0 {
        recent.clear();
        return;
    }
    if id.is_empty() {
        return;
    }
    recent.retain(|item| item != id);
    recent.insert(0, id.to_string());
    recent.truncate(limit);
}

/// Bounded store of the last-known session durations, keyed by profile id.
///
/// Entries are kept most-recently-recorded-first in a `Vec`: `HashMap` does not
/// preserve order and the Home view shows the list in recency order.
#[derive(Default)]
pub(crate) struct Durations {
    entries: Vec<(String, u128)>,
}

impl Durations {
    /// Records the last session duration of a profile, keeping at most `limit` entries.
    ///
    /// An empty `id` is a no-op. `limit == 0` clears the store. Recording an id
    /// that is already known updates the value and moves the entry to the front,
    /// so there are never duplicates.
    pub(crate) fn record(&mut self, id: &str, ms: u128, limit: usize) {
        if limit == 0 {
            self.entries.clear();
            return;
        }
        if id.is_empty() {
            return;
        }
        self.entries.retain(|(key, _)| key != id);
        self.entries.insert(0, (id.to_string(), ms));
        self.entries.truncate(limit);
    }

    /// Last known duration of a profile; `None` for an unknown or empty id.
    pub(crate) fn get(&self, id: &str) -> Option<u128> {
        if id.is_empty() {
            return None;
        }
        self.entries
            .iter()
            .find(|(key, _)| key == id)
            .map(|(_, value)| *value)
    }

    /// Number of stored entries (tests and diagnostics).
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Drops durations of profiles that no longer exist, so a deleted profile
    /// cannot leave a stale number behind.
    pub(crate) fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.entries.retain(|(id, _)| keep(id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_boundaries_in_both_languages() {
        assert_eq!(human_duration(0, Language::Ru), "<1 с");
        assert_eq!(human_duration(999, Language::En), "<1 s");
        assert_eq!(human_duration(1_000, Language::Ru), "1 с");
        assert_eq!(human_duration(59_999, Language::En), "59 s");
        assert_eq!(human_duration(60_000, Language::Ru), "1 мин");
        assert_eq!(human_duration(3_600_000, Language::En), "1 h");
        assert_eq!(human_duration(3_723_000, Language::Ru), "1 ч 02 мин");
        assert_eq!(human_duration(125_000, Language::En), "2 min 05 s");
        assert_eq!(human_duration(3_660_000, Language::Ru), "1 ч 01 мин");
    }

    #[test]
    fn recent_moves_a_repeat_to_the_front_without_duplicates() {
        let mut v = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        push_recent(&mut v, "c", 8);
        assert_eq!(v, vec!["c", "a", "b"]);
        push_recent(&mut v, "c", 8);
        assert_eq!(v, vec!["c", "a", "b"]);
    }

    #[test]
    fn recent_limit_zero_empties_and_empty_id_keeps_the_list() {
        let mut v = vec!["a".to_string(), "b".to_string()];
        push_recent(&mut v, "", 8);
        assert_eq!(v, vec!["a", "b"], "empty id must not touch the list");
        push_recent(&mut v, "c", 0);
        assert!(v.is_empty());
    }

    #[test]
    fn recent_trims_to_the_limit() {
        let mut v = Vec::new();
        for id in ["a", "b", "c", "d"] {
            push_recent(&mut v, id, 3);
        }
        assert_eq!(v, vec!["d", "c", "b"]);
    }

    #[test]
    fn durations_limit_zero_clears_and_empty_id_is_a_noop() {
        let mut d = Durations::default();
        d.record("a", 100, 5);
        assert_eq!(d.len(), 1);
        d.record("", 999, 5);
        assert_eq!(d.get("a"), Some(100), "empty id must not overwrite");
        assert_eq!(d.get(""), None);
        d.record("b", 200, 0);
        assert_eq!(d.len(), 0);
        assert_eq!(d.get("a"), None);
    }

    #[test]
    fn durations_limit_one_keeps_only_the_latest() {
        let mut d = Durations::default();
        d.record("x", 10, 1);
        d.record("y", 20, 1);
        assert_eq!(d.len(), 1);
        assert_eq!(d.get("y"), Some(20));
        assert_eq!(d.get("x"), None);
    }

    #[test]
    fn durations_limit_three_drops_the_oldest() {
        let mut d = Durations::default();
        for (id, ms) in [("a", 1), ("b", 2), ("c", 3), ("d", 4)] {
            d.record(id, ms, 3);
        }
        assert_eq!(d.len(), 3);
        assert_eq!(d.get("a"), None);
        assert_eq!(d.get("b"), Some(2));
        assert_eq!(d.get("d"), Some(4));
    }

    #[test]
    fn durations_update_moves_to_the_front_without_duplicates() {
        let mut d = Durations::default();
        d.record("a", 100, 3);
        d.record("b", 200, 3);
        d.record("c", 300, 3);
        d.record("a", 999, 3);
        assert_eq!(d.len(), 3, "no duplicates");
        assert_eq!(d.get("a"), Some(999));
        // "a" is now the most recent, so the next insert evicts "b".
        d.record("d", 400, 3);
        assert_eq!(d.len(), 3);
        assert_eq!(d.get("b"), None, "evicted entry was the second oldest");
        assert_eq!(d.get("a"), Some(999));
        assert_eq!(d.get("c"), Some(300));
        assert_eq!(d.get("d"), Some(400));
    }

    #[test]
    fn duration_reaches_the_human_readable_text() {
        let mut d = Durations::default();
        d.record("profile", 125_000, 10);
        let ms = d.get("profile").expect("recorded duration");
        assert_eq!(human_duration(ms, Language::Ru), "2 мин 05 с");
        assert_eq!(human_duration(ms, Language::En), "2 min 05 s");
    }

    #[test]
    fn durations_forget_removed_profiles() {
        let mut d = Durations::default();
        d.record("gone", 1_000, 8);
        d.record("kept", 2_000, 8);
        d.retain(|id| id == "kept");
        assert_eq!(d.get("gone"), None);
        assert_eq!(d.get("kept"), Some(2_000));
        assert_eq!(d.len(), 1);
    }
}
