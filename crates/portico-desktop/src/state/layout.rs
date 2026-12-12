//! Pane layout is persisted as a tiny versioned text record: one header line
//! holding the active group, then one line per group. Parsing is total — every
//! malformed byte sequence yields `None` instead of a panic, so a corrupted or
//! hand-edited file can never abort a restore.

use super::*;

const MAGIC: &str = "portico-layout;1;";
const MAX_GROUPS: usize = 16;
const MAX_GROUP_PANES: usize = 4;
const MAX_PANE_INDEX: usize = 31;

/// 1 = one, 2 = columns, 3 = rows, 4 = grid; mirrors `Split` variants explicitly,
/// so reordering the enum can never silently change a stored file.
fn split_code(split: Split) -> u8 {
    match split {
        Split::One => 1,
        Split::Columns => 2,
        Split::Rows => 3,
        Split::Grid => 4,
    }
}

fn split_from(code: u8) -> Option<Split> {
    match code {
        1 => Some(Split::One),
        2 => Some(Split::Columns),
        3 => Some(Split::Rows),
        4 => Some(Split::Grid),
        _ => None,
    }
}

impl Workspace {
    /// Positions inside `tabs` are unique by construction, which `decode` requires.
    fn saved_layout(&self) -> SavedLayout {
        let mut groups: Vec<SavedGroup> = Vec::new();
        let mut active = 0usize;
        for group in &self.groups {
            let panes: Vec<usize> = group
                .panes
                .iter()
                .filter_map(|id| self.tabs.iter().position(|tab| tab.id == *id))
                .take(MAX_GROUP_PANES)
                .collect();
            if panes.is_empty() || groups.len() == MAX_GROUPS {
                continue;
            }
            let focus = panes
                .iter()
                .position(|index| {
                    self.tabs
                        .get(*index)
                        .is_some_and(|tab| tab.id == group.focus)
                })
                .unwrap_or(0);
            groups.push(SavedGroup {
                split: split_code(group.split),
                focus,
                panes,
                profile: group.target.as_ref().map(|p| p.id.clone()),
            });
            if self.active.is_some_and(|id| group.panes.contains(&id)) {
                active = groups.len() - 1;
            }
        }
        SavedLayout { groups, active }
    }

    /// The current arrangement in the persisted format.
    pub(crate) fn layout_record(&self) -> String {
        encode(&self.saved_layout())
    }

    /// Called once per UI frame: writes the record only after a structural change.
    /// A busy or closed backend is not an error; the dirty flag keeps the next frame trying.
    pub fn sync_layout(&mut self) {
        if !self.layout_ready || !self.layout_dirty {
            return;
        }
        let record = self.layout_record();
        if record == self.layout_saved {
            self.layout_dirty = false;
            return;
        }
        if self.tx.send(Command::SaveLayout(record.clone())).is_ok() {
            self.layout_saved = record;
            self.layout_dirty = false;
        }
    }

    /// Applies a saved arrangement at most once per process. It emits no connection
    /// command: every restored pane is an empty placeholder until the user presses
    /// Connect, so restarting the client can never dial a host on its own.
    pub(crate) fn restore_layout(&mut self, text: &str) {
        if self.restored {
            return;
        }
        self.restored = true;
        if !self.tabs.is_empty() || self.offline {
            return;
        }
        let Some(saved) = decode(text) else {
            return;
        };
        let mut pushed = 0usize;
        for group in &saved.groups {
            let target = match &group.profile {
                Some(id) => match self.snapshot.profiles.iter().find(|p| &p.id == id) {
                    Some(profile) => Some(profile.clone()),
                    // The profile is gone; restoring its panes would invent a destination.
                    None => continue,
                },
                None => None,
            };
            let mut panes: Vec<PaneId> = Vec::new();
            for _ in 0..group.panes.len() {
                if self.tabs.len() >= MAX_PANES {
                    break;
                }
                let id = self.id();
                self.tabs.push(Tab {
                    id,
                    stage: Stage::Closed,
                    title: target.as_ref().map(|p| p.name.clone()).unwrap_or_default(),
                    protocol: target.as_ref().map(|p| p.protocol),
                    message: String::new(),
                    content: Content::Empty,
                    sftp: Sftp::default(),
                    metrics: None,
                    journal: None,
                    style: super::Tab::new_style(&self.snapshot.settings),
                    interactive: None,
                });
                panes.push(id);
            }
            let Some(first) = panes.first().copied() else {
                continue;
            };
            let focus = panes[group.focus.min(panes.len() - 1)];
            self.groups.push(Group {
                id: first,
                panes,
                focus,
                split: split_from(group.split).unwrap_or(Split::One),
                target,
                interactive: false,
            });
            pushed += 1;
        }
        if pushed > 0 {
            self.active = self
                .groups
                .get(saved.active.min(pushed - 1))
                .map(|group| group.focus);
        }
        self.layout_dirty = true;
        self.sync_layout();
    }

    /// Explicit Connect on a restored pane: the first command that touches the network.
    pub fn connect_pane(&mut self, pane: PaneId) {
        if self.offline || self.active != Some(pane) {
            return;
        }
        let usable = self
            .tab(pane)
            .is_some_and(|tab| matches!(tab.content, Content::Empty) && tab.stage == Stage::Closed);
        if !usable {
            return;
        }
        let Some(group) = self.group(pane) else {
            return;
        };
        let target = group.target.clone();
        let interactive = group.interactive;
        let (cols, rows) = self.geometry;
        let command = match &target {
            Some(p) if interactive => Command::ConnectInteractive {
                pane,
                target: p.clone(),
                cols,
                rows,
            },
            Some(p) => Command::ConnectChecked {
                pane,
                target: p.clone(),
                cols,
                rows,
            },
            None => Command::OpenLocal { pane, cols, rows },
        };
        if !self.send(command) {
            return;
        }
        let content = match target.as_ref().map(|p| p.protocol) {
            Some(Protocol::Rdp) => Content::Desktop(Default::default()),
            _ => Content::Terminal(Box::new(crate::vt::Terminal::new(
                cols,
                rows,
                self.snapshot.settings.history,
            ))),
        };
        if let Some(tab) = self.tab_mut(pane) {
            tab.content = content;
            tab.stage = Stage::Connecting;
            tab.message.clear();
            tab.metrics = None;
            tab.interactive = interactive.then(interactive::Login::default);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(super) struct SavedGroup {
    /// 1 = one, 2 = columns, 3 = rows, 4 = grid; mirrors `Split` discriminants.
    pub split: u8,
    /// Index inside `panes` that owns keyboard focus.
    pub focus: usize,
    /// Indices of open tabs, in visual order.
    pub panes: Vec<usize>,
    /// Profile id shared by the panes, when the group was opened from one.
    pub profile: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(super) struct SavedLayout {
    pub groups: Vec<SavedGroup>,
    /// Index of the active group inside `groups`.
    pub active: usize,
}

/// Serializes a layout. `active` is written explicitly, never derived from a
/// group's focus, so a layout with several groups round-trips unchanged.
pub(super) fn encode(layout: &SavedLayout) -> String {
    let mut out = String::from(MAGIC);
    out.push_str(&layout.active.to_string());
    for g in &layout.groups {
        out.push('\n');
        out.push_str(&g.split.to_string());
        out.push(';');
        out.push_str(&g.focus.to_string());
        out.push(';');
        let panes: Vec<String> = g.panes.iter().map(|p| p.to_string()).collect();
        out.push_str(&panes.join(","));
        out.push(';');
        out.push_str(g.profile.as_deref().unwrap_or(""));
    }
    out
}

/// Parses `encode` output (CRLF tolerated) and rejects anything outside the
/// documented bounds.
pub(super) fn decode(text: &str) -> Option<SavedLayout> {
    let normalized = text.replace("\r\n", "\n");
    let mut lines = normalized.lines();
    let header = lines.next()?;
    let active: usize = header.strip_prefix(MAGIC)?.trim().parse().ok()?;
    let mut groups: Vec<SavedGroup> = Vec::new();
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split(';').collect();
        if parts.len() != 4 {
            return None;
        }
        let split: u8 = parts[0].trim().parse().ok()?;
        if !(1..=4).contains(&split) {
            return None;
        }
        let focus: usize = parts[1].trim().parse().ok()?;
        let mut panes: Vec<usize> = Vec::new();
        for token in parts[2].split(',') {
            let index: usize = token.trim().parse().ok()?;
            if index > MAX_PANE_INDEX || panes.contains(&index) {
                return None;
            }
            panes.push(index);
        }
        if panes.is_empty() || panes.len() > MAX_GROUP_PANES || focus >= panes.len() {
            return None;
        }
        let profile = match parts[3] {
            "" => None,
            name if name.chars().any(char::is_control) => return None,
            name => Some(name.to_string()),
        };
        groups.push(SavedGroup {
            split,
            focus,
            panes,
            profile,
        });
        if groups.len() > MAX_GROUPS {
            return None;
        }
    }
    let active_ok = if groups.is_empty() {
        active == 0
    } else {
        active < groups.len()
    };
    active_ok.then_some(SavedLayout { groups, active })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn sample() -> SavedLayout {
        SavedLayout {
            groups: vec![
                SavedGroup {
                    split: 2,
                    focus: 1,
                    panes: vec![0, 3],
                    profile: Some("Проект".into()),
                },
                SavedGroup {
                    split: 1,
                    focus: 0,
                    panes: vec![7],
                    profile: None,
                },
            ],
            active: 1,
        }
    }

    #[test]
    fn roundtrip_keeps_active_group_and_cyrillic_profile() {
        let layout = sample();
        assert_eq!(decode(&encode(&layout)).as_ref(), Some(&layout));
    }

    #[test]
    fn crlf_and_trailing_newline_are_tolerated() {
        let text = encode(&sample()).replace('\n', "\r\n") + "\r\n";
        assert_eq!(decode(&text).as_ref(), Some(&sample()));
    }

    #[test]
    fn header_only_is_empty_layout() {
        assert_eq!(decode(MAGIC.trim_end_matches(';')).map(|l| l.groups), None);
        let text = format!("{MAGIC}0");
        assert_eq!(decode(&text), Some(SavedLayout::default()));
    }

    #[test]
    fn rejects_out_of_range_values() {
        for bad in [
            format!("{MAGIC}0\n0;0;1;"),
            format!("{MAGIC}0\n2;2;1,2;"),
            format!("{MAGIC}0\n2;0;1,2,3,4,5;"),
            format!("{MAGIC}0\n2;0;1,1;"),
            format!("{MAGIC}0\n2;0;32;"),
            format!("{MAGIC}0\n2;0;1;de\u{7}mo"),
            format!("{MAGIC}0\n2;0;1"),
            "2;0;1,2;".to_string(),
            String::new(),
            "x".to_string(),
        ] {
            assert_eq!(decode(&bad), None, "{bad:?}");
        }
    }

    #[test]
    fn rejects_active_group_out_of_bounds() {
        assert_eq!(decode(&format!("{MAGIC}1\n1;0;0;")), None);
        assert_eq!(decode(&format!("{MAGIC}1")), None);
        assert!(decode(&format!("{MAGIC}1\n1;0;0;\n1;0;1;")).is_some());
    }

    #[test]
    fn rejects_more_than_sixteen_groups() {
        let groups: Vec<String> = (0..17).map(|i| format!("1;0;{i};")).collect();
        let text = format!("{MAGIC}0\n{}", groups.join("\n"));
        assert_eq!(decode(&text), None);
        let ok: Vec<String> = (0..16).map(|i| format!("1;0;{i};")).collect();
        assert!(decode(&format!("{MAGIC}0\n{}", ok.join("\n"))).is_some());
    }

    fn profile(id: &str, name: &str) -> ProfileMeta {
        ProfileMeta {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            tags: Vec::new(),
            id: id.into(),
            name: name.into(),
            folder: String::new(),
            protocol: Protocol::Ssh,
            host: "fixture.invalid".into(),
            port: 22,
            username: "qa".into(),
            has_password: false,
        }
    }

    fn workspace() -> (Workspace, Receiver<Command>) {
        let (tx, commands) = channel();
        let (_events, rx) = channel();
        (Workspace::new(tx, rx), commands)
    }

    #[test]
    fn restore_rebuilds_panes_without_any_connection() {
        let (mut ws, commands) = workspace();
        ws.snapshot.profiles.push(profile("p1", "Fixture"));
        ws.restore_layout(&format!("{MAGIC}0\n2;1;0,1;p1"));
        assert_eq!(ws.tabs.len(), 2);
        assert!(
            ws.tabs
                .iter()
                .all(|tab| matches!(tab.content, Content::Empty) && tab.stage == Stage::Closed)
        );
        assert_eq!(ws.tabs[0].title, "Fixture");
        assert_eq!(ws.groups.len(), 1);
        assert_eq!(ws.groups[0].split, Split::Columns);
        assert_eq!(ws.active, Some(ws.groups[0].focus));
        // Only the layout write may be queued: nothing that reaches a host.
        for command in commands.try_iter() {
            assert!(matches!(command, Command::SaveLayout(_)), "{command:?}");
        }
    }

    #[test]
    fn restore_drops_groups_whose_profile_is_gone() {
        let (mut ws, commands) = workspace();
        ws.snapshot.profiles.push(profile("p1", "Fixture"));
        ws.restore_layout(&format!("{MAGIC}1\n1;0;0;ghost\n1;0;1;p1"));
        assert_eq!(ws.groups.len(), 1);
        assert_eq!(ws.tabs.len(), 1);
        assert_eq!(ws.active, Some(ws.groups[0].focus));
        assert!(ws.tabs.iter().all(|tab| tab.title == "Fixture"));
        assert_eq!(
            commands
                .try_iter()
                .filter(|c| !matches!(c, Command::SaveLayout(_)))
                .count(),
            0
        );
    }

    #[test]
    fn restore_applies_only_once_per_process() {
        let (mut ws, _commands) = workspace();
        ws.snapshot.profiles.push(profile("p1", "Fixture"));
        // An empty record still consumes the single application: a later layout
        // event must not resurrect panes the user did not see restored.
        ws.restore_layout(&format!("{MAGIC}0"));
        assert!(ws.tabs.is_empty());
        ws.restore_layout(&format!("{MAGIC}0\n1;0;0;p1"));
        assert!(ws.tabs.is_empty() && ws.groups.is_empty());

        let (mut ws, _commands) = workspace();
        ws.snapshot.profiles.push(profile("p1", "Fixture"));
        ws.restore_layout(&format!("{MAGIC}0\n1;0;0;p1"));
        ws.restore_layout(&format!("{MAGIC}0\n1;0;0;p1\n1;0;1;p1"));
        assert_eq!(ws.tabs.len(), 1);
        assert_eq!(ws.groups.len(), 1);
    }

    #[test]
    fn restore_ignores_corrupt_record_and_open_panes() {
        let (mut ws, _commands) = workspace();
        ws.snapshot.profiles.push(profile("p1", "Fixture"));
        ws.restore_layout("portico-layout;9\n2;0;0;p1");
        assert!(ws.tabs.is_empty() && ws.groups.is_empty());
        ws.local();
        assert_eq!(ws.tabs.len(), 1);
        ws.restored = false;
        ws.restore_layout(&format!("{MAGIC}0\n1;0;0;p1"));
        assert_eq!(ws.tabs.len(), 1);
        assert!(ws.groups.iter().all(|g| g.target.is_none()));
    }

    #[test]
    fn restored_pane_connects_only_on_request() {
        let (mut ws, commands) = workspace();
        ws.snapshot.profiles.push(profile("p1", "Fixture"));
        ws.restore_layout(&format!("{MAGIC}0\n1;0;0;p1"));
        let pane = ws.active.unwrap();
        commands.try_iter().for_each(drop);
        ws.connect_pane(pane);
        let sent: Vec<Command> = commands.try_iter().collect();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(matches!(sent[0], Command::ConnectChecked { pane: p, .. } if p == pane));
        let tab = ws.tab(pane).unwrap();
        assert!(matches!(tab.content, Content::Terminal(_)));
        assert_eq!(tab.stage, Stage::Connecting);
        // A second press on the already-dialing pane must not dial twice.
        ws.connect_pane(pane);
        assert_eq!(commands.try_iter().count(), 0);
    }

    #[test]
    fn connect_ignores_a_pane_that_is_not_active() {
        let (mut ws, commands) = workspace();
        ws.snapshot.profiles.push(profile("p1", "Fixture"));
        ws.restore_layout(&format!("{MAGIC}0\n2;0;0,1;p1"));
        let other = ws.groups[0].panes[1];
        commands.try_iter().for_each(drop);
        ws.connect_pane(other);
        assert_eq!(commands.try_iter().count(), 0);
    }

    #[test]
    fn layout_is_written_only_after_backend_reports_its_record() {
        let (mut ws, commands) = workspace();
        ws.snapshot.profiles.push(profile("p1", "Fixture"));
        let p = ws.snapshot.profiles[0].clone();
        ws.open(Some(p));
        commands.try_iter().for_each(drop);
        ws.sync_layout();
        assert_eq!(commands.try_iter().count(), 0);
        // The backend reports its (empty) record, which arms persistence.
        ws.event(Event::Layout(String::new()));
        ws.sync_layout();
        let sent: Vec<Command> = commands.try_iter().collect();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(matches!(sent[0], Command::SaveLayout(_)));
    }

    #[test]
    fn layout_is_written_once_per_change() {
        let (mut ws, commands) = workspace();
        ws.snapshot.profiles.push(profile("p1", "Fixture"));
        let p = ws.snapshot.profiles[0].clone();
        ws.event(Event::Layout(String::new()));
        ws.open(Some(p));
        commands.try_iter().for_each(drop);
        ws.sync_layout();
        let first = commands.try_iter().collect::<Vec<Command>>();
        assert_eq!(first.len(), 1, "{first:?}");
        assert!(matches!(first[0], Command::SaveLayout(_)));
        ws.sync_layout();
        assert_eq!(commands.try_iter().count(), 0);
        ws.close(ws.active.unwrap());
        ws.sync_layout();
        let second = commands.try_iter().collect::<Vec<Command>>();
        assert!(
            second.iter().any(|c| matches!(c, Command::SaveLayout(_))),
            "{second:?}"
        );
    }
}
