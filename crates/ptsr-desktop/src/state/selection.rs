//! Ordered multi-selection of saved-connection ids for the sidebar.
//!
//! Pure logic only: no egui, no I/O, no network. The sidebar owns the visible
//! row order and feeds it into [`Selection::click`]; the batch-edit dialog reads
//! [`Selection::ids`] and [`Selection::active`].

/// Modifier state of a single sidebar click.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClickMods {
    /// Ctrl (or Cmd): toggle one id in the selection.
    pub toggle: bool,
    /// Shift: extend from the anchor to the clicked id over the visible order.
    pub extend: bool,
}

/// Ordered, duplicate-free selection of connection ids.
///
/// Invariants:
/// * `ids` never contains duplicates.
/// * `anchor` and `active`, when `Some`, always point at an id in `ids`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Selection {
    anchor: Option<String>,
    active: Option<String>,
    ids: Vec<String>,
}

impl Selection {
    /// Selected ids, in selection order.
    pub(crate) fn ids(&self) -> &[String] {
        &self.ids
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.ids.len()
    }

    pub(crate) fn contains(&self, id: &str) -> bool {
        self.ids.iter().any(|v| v.as_str() == id)
    }

    /// The id whose row menus/dialogs act on: the last clicked id, or None.
    pub(crate) fn active(&self) -> Option<&str> {
        self.active.as_deref()
    }

    /// One click on `id`; `visible` is the id order actually drawn, top to bottom.
    pub(crate) fn click(&mut self, visible: &[String], id: &str, mods: ClickMods) {
        if mods.toggle {
            // Toggle wins over extend when both modifiers are held.
            self.toggle(id);
        } else if !(mods.extend && self.extend_from_anchor(visible, id)) {
            // A missing anchor, or an endpoint filtered out of `visible`,
            // degrades to a plain click instead of guessing a range.
            self.plain(id);
        }
    }

    /// Drop ids that no longer exist (deleted profiles). Rows merely filtered out
    /// of the view stay selected: the hidden selection is restored when the
    /// filter is cleared.
    pub(crate) fn retain(&mut self, exists: impl Fn(&str) -> bool) {
        self.ids.retain(|v| exists(v.as_str()));

        if self.anchor.as_deref().is_some_and(|a| !exists(a)) {
            self.anchor = None;
        }
        if self.active.as_deref().is_some_and(|a| !exists(a)) {
            self.active = self.ids.last().cloned();
        }
    }

    pub(crate) fn clear(&mut self) {
        self.anchor = None;
        self.active = None;
        self.ids.clear();
    }

    /// Selection becomes exactly `[id]`.
    fn plain(&mut self, id: &str) {
        self.ids.clear();
        self.ids.push(id.to_owned());
        self.anchor = Some(id.to_owned());
        self.active = Some(id.to_owned());
    }

    /// Remove if selected, otherwise append at the end.
    fn toggle(&mut self, id: &str) {
        if let Some(pos) = self.ids.iter().position(|v| v.as_str() == id) {
            self.ids.remove(pos);
            let last = self.ids.last().cloned();
            self.active = last.clone();
            self.anchor = last;
        } else {
            self.ids.push(id.to_owned());
            self.active = Some(id.to_owned());
        }
    }

    /// Select the visible slice between anchor and clicked id, inclusive, in
    /// visible order. Returns false when it cannot be honoured.
    fn extend_from_anchor(&mut self, visible: &[String], id: &str) -> bool {
        let Some(anchor) = self.anchor.as_deref() else {
            return false;
        };
        let Some(anchor_pos) = visible.iter().position(|v| v.as_str() == anchor) else {
            return false;
        };
        let Some(clicked_pos) = visible.iter().position(|v| v.as_str() == id) else {
            return false;
        };

        let (lo, hi) = if anchor_pos <= clicked_pos {
            (anchor_pos, clicked_pos)
        } else {
            (clicked_pos, anchor_pos)
        };

        self.ids.clear();
        self.ids.extend_from_slice(&visible[lo..=hi]);
        self.active = Some(id.to_owned());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn mods(toggle: bool, extend: bool) -> ClickMods {
        ClickMods { toggle, extend }
    }

    #[test]
    fn plain_click_replaces_a_multi_selection() {
        let visible = v(&["p1", "p2", "p3"]);
        let mut sel = Selection::default();
        sel.click(&visible, "p1", mods(false, false));
        sel.click(&visible, "p2", mods(true, false));
        sel.click(&visible, "p3", mods(true, false));
        assert_eq!(sel.len(), 3);

        sel.click(&visible, "p2", mods(false, false));

        assert_eq!(sel.ids(), v(&["p2"]).as_slice());
        assert_eq!(sel.active(), Some("p2"));
    }

    #[test]
    fn plain_click_on_the_only_selected_row_is_idempotent() {
        let visible = v(&["p1", "p2"]);
        let mut sel = Selection::default();
        sel.click(&visible, "p1", mods(false, false));
        sel.click(&visible, "p1", mods(false, false));

        assert_eq!(sel.ids(), v(&["p1"]).as_slice());
        assert_eq!(sel.len(), 1);
        assert_eq!(sel.active(), Some("p1"));
    }

    #[test]
    fn ctrl_click_adds_then_removes_and_resets_when_empty() {
        let visible = v(&["p1", "p2"]);
        let mut sel = Selection::default();
        sel.click(&visible, "p1", mods(false, false));
        sel.click(&visible, "p2", mods(true, false));
        assert_eq!(sel.ids(), v(&["p1", "p2"]).as_slice());
        assert_eq!(sel.active(), Some("p2"));

        sel.click(&visible, "p1", mods(true, false));
        assert_eq!(sel.ids(), v(&["p2"]).as_slice());
        assert_eq!(sel.active(), Some("p2"));

        sel.click(&visible, "p2", mods(true, false));
        assert!(sel.is_empty());
        assert_eq!(sel.len(), 0);
        assert_eq!(sel.active(), None);
    }

    #[test]
    fn ctrl_click_twice_leaves_the_id_deselected() {
        let visible = v(&["p1", "p2"]);
        let mut sel = Selection::default();
        sel.click(&visible, "p1", mods(false, false));
        sel.click(&visible, "p1", mods(true, false));
        assert!(sel.is_empty());
        sel.click(&visible, "p1", mods(true, false));
        assert_eq!(sel.ids(), v(&["p1"]).as_slice());
        assert_eq!(sel.active(), Some("p1"));
    }

    #[test]
    fn shift_click_forward_selects_the_middle_slice_in_order() {
        let visible = v(&["p1", "p2", "p3", "p4", "p5"]);
        let mut sel = Selection::default();
        sel.click(&visible, "p2", mods(false, false));
        sel.click(&visible, "p4", mods(false, true));

        assert_eq!(sel.ids(), v(&["p2", "p3", "p4"]).as_slice());
        assert_eq!(sel.active(), Some("p4"));
    }

    #[test]
    fn shift_click_backward_selects_the_same_slice_in_visible_order() {
        let visible = v(&["p1", "p2", "p3", "p4", "p5"]);
        let mut sel = Selection::default();
        sel.click(&visible, "p4", mods(false, false));
        sel.click(&visible, "p2", mods(false, true));

        assert_eq!(sel.ids(), v(&["p2", "p3", "p4"]).as_slice());
        assert_eq!(sel.active(), Some("p2"));
    }

    #[test]
    fn shift_click_with_anchor_filtered_out_behaves_like_a_plain_click() {
        let full = v(&["p1", "p2", "p3"]);
        let filtered = v(&["p2", "p3"]);
        let mut sel = Selection::default();
        sel.click(&full, "p1", mods(false, false));
        sel.click(&filtered, "p3", mods(false, true));

        assert_eq!(sel.ids(), v(&["p3"]).as_slice());
        assert_eq!(sel.active(), Some("p3"));
    }

    #[test]
    fn shift_click_with_clicked_id_missing_from_visible_behaves_like_a_plain_click() {
        let visible = v(&["p1", "p2", "p3"]);
        let mut sel = Selection::default();
        sel.click(&visible, "p1", mods(false, false));
        sel.click(&visible, "gone", mods(false, true));

        assert_eq!(sel.ids(), v(&["gone"]).as_slice());
        assert_eq!(sel.active(), Some("gone"));
    }

    #[test]
    fn shift_click_without_an_anchor_behaves_like_a_plain_click() {
        let visible = v(&["p1", "p2", "p3"]);
        let mut sel = Selection::default();
        sel.click(&visible, "p3", mods(false, true));

        assert_eq!(sel.ids(), v(&["p3"]).as_slice());
        assert_eq!(sel.active(), Some("p3"));
    }

    #[test]
    fn toggle_wins_over_extend() {
        let visible = v(&["p1", "p2", "p3"]);
        let mut sel = Selection::default();
        sel.click(&visible, "p1", mods(false, false));
        sel.click(&visible, "p3", mods(true, true));

        assert_eq!(sel.ids(), v(&["p1", "p3"]).as_slice());
        assert_eq!(sel.active(), Some("p3"));
    }

    #[test]
    fn retain_drops_deleted_rows_and_repoints_the_active_id() {
        let visible = v(&["p1", "p2", "p3"]);
        let mut sel = Selection::default();
        sel.click(&visible, "p1", mods(false, false));
        sel.click(&visible, "p2", mods(true, false));
        sel.click(&visible, "p3", mods(true, false));
        assert_eq!(sel.len(), 3);

        sel.retain(|id| id != "p3");
        assert_eq!(sel.ids(), v(&["p1", "p2"]).as_slice());
        assert_eq!(sel.active(), Some("p2"));

        // Dropping the anchor is fine as long as ids remain.
        sel.retain(|id| id != "p1");
        assert_eq!(sel.ids(), v(&["p2"]).as_slice());
        assert_eq!(sel.active(), Some("p2"));

        sel.retain(|_| false);
        assert!(sel.is_empty());
        assert_eq!(sel.active(), None);
        assert_eq!(sel.anchor, None);
    }

    #[test]
    fn clear_empties_the_selection() {
        let visible = v(&["p1", "p2"]);
        let mut sel = Selection::default();
        sel.click(&visible, "p1", mods(false, false));
        sel.click(&visible, "p2", mods(true, false));
        sel.clear();
        assert!(sel.is_empty());
        assert_eq!(sel.active(), None);
        // A later shift-click has no anchor left and behaves like a plain click.
        sel.click(&visible, "p2", mods(false, true));
        assert_eq!(sel.ids(), v(&["p2"]).as_slice());
    }
}
