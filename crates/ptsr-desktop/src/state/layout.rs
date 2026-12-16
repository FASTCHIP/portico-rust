//! Pane layout is persisted as a tiny versioned text record: one header line
//! holding the active group, then one line per group. Parsing is total — every
//! malformed byte sequence yields `None` instead of a panic, so a corrupted or
//! hand-edited file can never abort a restore.

use super::*;

const MAGIC: &str = "ptsr-layout;1;";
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
            if panes.is_empty() {
                continue;
            }
            let is_active = self.active.is_some_and(|id| group.panes.contains(&id));
            if groups.len() == MAX_GROUPS {
                if !is_active {
                    continue;
                }
                // Trade the last saved group for the active one without
                // changing the record limit or the order of earlier groups.
                groups.pop();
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
            if is_active {
                active = groups.len() - 1;
            }
        }
        SavedLayout { groups, active }
    }

    /// The current arrangement in the persisted format.
    pub(crate) fn layout_record(&self) -> String {
        encode(&self.saved_layout())
    }

    /// Keep a newer change dirty while a save is in flight. A busy queue
    /// retries next frame; a refused write waits for a new change.
    pub fn sync_layout(&mut self) {
        if !self.layout_ready || !self.layout_dirty || self.layout_pending.is_some() || self.offline
        {
            return;
        }
        let record = self.layout_record();
        if record == self.layout_saved {
            self.layout_dirty = false;
            return;
        }
        if self.tx.send(Command::SaveLayout(record.clone())).is_ok() {
            self.layout_pending = Some(record);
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
        let mut selected = false;
        for (index, group) in saved.groups.iter().enumerate() {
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
                    mux: Default::default(),
                    metrics: None,
                    ssh_generation: 0,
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
                login: SshLogin::Standard,
            });
            // Keep the last earlier fallback until the saved group or its
            // first surviving successor is reached in the original order.
            if !selected {
                self.active = Some(focus);
                selected = index >= saved.active;
            }
        }
        self.layout_dirty = true;
        self.sync_layout();
    }

    /// Return the endpoint to display for plaintext consent instead of dialing it.
    pub fn connect_pane(&mut self, pane: PaneId) -> Option<ProfileMeta> {
        self.connect_restored(pane, None)
    }

    pub fn confirm_restored_telnet(&mut self, pane: PaneId, approved: &ProfileMeta) {
        self.connect_restored(pane, Some(approved));
    }

    fn connect_restored(
        &mut self,
        pane: PaneId,
        approved: Option<&ProfileMeta>,
    ) -> Option<ProfileMeta> {
        if self.offline || self.active != Some(pane) {
            return None;
        }
        let tab = self.tab(pane)?;
        if !matches!(tab.content, Content::Empty) || tab.stage != Stage::Closed {
            return None;
        }
        let index = self.groups.iter().position(|g| g.panes.contains(&pane))?;
        let group = &self.groups[index];
        let target = if let Some(previous) = &group.target {
            let Some(current) = self
                .snapshot
                .profiles
                .iter()
                .find(|p| p.same_destination(previous))
            else {
                self.notice = self
                    .snapshot
                    .settings
                    .language
                    .text(
                        "Профиль удалён или назначение изменилось. Выберите профиль заново.",
                        "Profile removed or destination changed. Select the profile again.",
                    )
                    .into();
                return None;
            };
            Some(current.clone())
        } else {
            None
        };
        match (target.as_ref(), approved) {
            (Some(p), None) if p.protocol == Protocol::Telnet => return target,
            (Some(p), Some(shown))
                if p.protocol == Protocol::Telnet && p.same_destination(shown) => {}
            (_, Some(_)) => return None,
            (_, None) => {}
        }
        let login = group.login;
        let (cols, rows) = self.geometry;
        let command = login.command(target.as_ref(), pane, cols, rows);
        if !self.send(command) {
            return None;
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
            if let Some(profile) = &target {
                tab.title.clone_from(&profile.name);
            }
            tab.content = content;
            tab.stage = Stage::Connecting;
            tab.message.clear();
            tab.metrics = None;
            tab.interactive = (login == SshLogin::Interactive).then(interactive::Login::default);
        }
        if let Some(profile) = &target {
            self.track_session(pane, profile);
        }
        self.groups[index].target = target;
        None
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
    // Indices refer to the shared tabs list, not to positions in one group.
    let mut seen = [false; MAX_PANE_INDEX + 1];
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split(';').collect();
        if parts.len() != 4 {
            return None;
        }
        let split: u8 = parts[0].trim().parse().ok()?;
        let capacity = split_from(split)?.count().min(MAX_GROUP_PANES);
        let focus: usize = parts[1].trim().parse().ok()?;
        let mut panes: Vec<usize> = Vec::new();
        for token in parts[2].split(',') {
            let index: usize = token.trim().parse().ok()?;
            if panes.len() >= capacity || index > MAX_PANE_INDEX || seen[index] {
                return None;
            }
            seen[index] = true;
            panes.push(index);
        }
        if panes.is_empty() || focus >= panes.len() {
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

    #[test]
    fn decode_enforces_split_capacity_without_requiring_full_groups() {
        for group in ["1;0;0,1;", "2;0;0,1,2;", "3;2;0,1,2;", "4;4;0,1,2,3,4;"] {
            let record = format!("{MAGIC}0\n{group}");
            assert!(decode(&record).is_none(), "{group}");
            let (mut ws, commands) = workspace();
            ws.restore_layout(&record);
            assert!(ws.tabs.is_empty() && ws.groups.is_empty() && ws.active.is_none());
            assert!(commands.try_iter().next().is_none());
        }
        for group in ["1;0;3;", "2;0;3;", "3;1;0,3;", "4;1;0,3;", "4;3;0,1,2,3;"] {
            let record = format!("{MAGIC}0\n{group}");
            assert_eq!(encode(&decode(&record).unwrap()), record);
        }
    }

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
    fn restored_session_is_timed_only_after_explicit_connection() {
        let (mut ws, commands) = workspace();
        ws.snapshot.profiles.push(profile("p1", "Fixture"));
        ws.restore_layout(&format!("{MAGIC}0\n1;0;0;p1"));
        let pane = ws.active.unwrap();
        assert!(ws.sessions.is_empty() && ws.recent.is_empty());
        ws.connect_pane(pane);
        assert!(matches!(commands.try_recv(), Ok(Command::ConnectChecked {pane:p,..}) if p==pane));
        assert_eq!(ws.recent, ["p1"]);
        ws.event(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        });
        ws.close(pane);
        assert!(ws.durations.get("p1").is_some());
    }

    #[test]
    fn rdp_reconnect_replaces_ended_pane_at_max_panes() {
        let (mut ws, commands) = workspace();
        let mut target = profile("desk", "Fixture");
        target.protocol = Protocol::Rdp;
        target.port = Protocol::Rdp.default_port();
        ws.snapshot.profiles.push(target);
        ws.restore_layout(&format!("{MAGIC}0\n1;0;0;desk"));
        let old = ws.active.unwrap();
        ws.connect_pane(old);
        assert!(
            matches!(commands.try_recv(), Ok(Command::ConnectChecked { pane, .. }) if pane == old)
        );
        ws.tab_mut(old).unwrap().stage = Stage::Failed;
        for _ in ws.tabs.len()..MAX_PANES {
            ws.local();
        }
        assert_eq!(commands.try_iter().count(), MAX_PANES - 1);
        ws.focus(old);
        ws.local();
        assert!(commands.try_recv().is_err());
        let before = ws.layout_record();
        let mut ids: Vec<_> = ws.tabs.iter().map(|t| t.id).collect();
        assert_eq!(ids.len(), MAX_PANES);
        ws.reconnect_rdp(old);
        let fresh = ws.active.unwrap();
        assert_ne!(fresh, old);
        assert!(ws.tab(old).is_none() && !ws.sessions.contains_key(&old));
        assert!(
            matches!(commands.try_recv(), Ok(Command::ConnectChecked { pane, .. }) if pane == fresh)
        );
        assert!(commands.try_recv().is_err());
        ids[0] = fresh;
        assert_eq!(ws.tabs.iter().map(|t| t.id).collect::<Vec<_>>(), ids);
        assert_eq!(ws.layout_record(), before);
        ws.tab_mut(fresh).unwrap().stage = Stage::Closed;
        drop(commands);
        ws.reconnect_rdp(fresh);
        assert!(ws.offline && ws.sessions.contains_key(&fresh));
        assert_eq!(ws.active, Some(fresh));
        assert_eq!(ws.tabs.iter().map(|t| t.id).collect::<Vec<_>>(), ids);
        assert_eq!(ws.layout_record(), before);
    }

    #[test]
    fn rdp_reconnect_replaces_only_the_active_slot_between_neighboring_splits() {
        for middle in ["1;0;2;desk", "2;0;2,3;desk", "2;1;2,3;desk"] {
            let (mut ws, commands) = workspace();
            let mut target = profile("desk", "Fixture");
            target.protocol = Protocol::Rdp;
            target.port = Protocol::Rdp.default_port();
            ws.snapshot.profiles.push(target);
            ws.restore_layout(&format!("{MAGIC}1\n2;1;0,1;\n{middle}\n3;0;4,5;"));
            let old = ws.active.unwrap();
            ws.connect_pane(old);
            assert!(
                matches!(commands.try_recv(), Ok(Command::ConnectChecked { pane, .. }) if pane == old)
            );
            ws.tab_mut(old).unwrap().stage = Stage::Failed;
            let before = ws.layout_record();
            let mut ids: Vec<_> = ws.tabs.iter().map(|t| t.id).collect();
            let i = ids.iter().position(|&id| id == old).unwrap();
            ws.reconnect_rdp(old);
            let fresh = ws.active.unwrap();
            assert_ne!(fresh, old);
            assert!(
                matches!(commands.try_recv(), Ok(Command::ConnectChecked { pane, .. }) if pane == fresh)
            );
            assert!(commands.try_recv().is_err());
            ids[i] = fresh;
            assert_eq!(ws.tabs.iter().map(|t| t.id).collect::<Vec<_>>(), ids);
            assert_eq!(ws.layout_record(), before);
            assert_eq!(ws.groups[1].focus, fresh);
            assert_eq!(ws.groups[1].id, ws.groups[1].panes[0]);
            assert!(ws.tab(old).is_none() && !ws.sessions.contains_key(&old));
            assert!(ws.sessions.contains_key(&fresh));

            // Refusal by the command sink must leave the old slot in place.
            ws.tab_mut(fresh).unwrap().stage = Stage::Closed;
            drop(commands);
            ws.reconnect_rdp(fresh);
            assert!(ws.offline);
            assert_eq!(ws.active, Some(fresh));
            assert_eq!(ws.layout_record(), before);
            assert_eq!(ws.tabs.iter().map(|t| t.id).collect::<Vec<_>>(), ids);
            assert!(ws.sessions.contains_key(&fresh));
        }
    }

    #[test]
    fn saved_layout_keeps_the_active_split_beyond_the_group_limit() {
        let (mut ws, _commands) = workspace();
        for _ in 0..MAX_GROUPS {
            ws.local();
        }
        let target = profile("p1", "Fixture");
        ws.snapshot.profiles.push(target.clone());
        ws.open(Some(target.clone()));
        ws.change_layout(ws.active.unwrap(), Split::Columns, true);
        let second = ws.groups[MAX_GROUPS].panes[1];
        ws.local(); // The active group need not be last.
        ws.focus(second);
        let record = ws.layout_record();
        let saved = decode(&record).unwrap();
        assert_eq!(saved.groups.len(), MAX_GROUPS);
        assert_eq!(saved.active, MAX_GROUPS - 1);
        for (index, group) in saved.groups[..saved.active].iter().enumerate() {
            assert_eq!(group.panes, [index]);
        }
        let split = &saved.groups[saved.active];
        assert_eq!(split.panes, [MAX_GROUPS, MAX_GROUPS + 1]);
        assert_eq!(split.profile.as_deref(), Some("p1"));
        let (mut restored, commands) = workspace();
        restored.snapshot.profiles.push(target);
        restored.restore_layout(&record);
        let last = restored.groups.last().unwrap();
        assert_eq!(last.split, Split::Columns);
        assert_eq!(restored.active, Some(last.panes[1]));
        assert!(
            commands
                .try_iter()
                .all(|c| matches!(c, Command::SaveLayout(_)))
        );

        ws.focus(ws.groups[3].focus);
        let saved = decode(&ws.layout_record()).unwrap();
        assert_eq!(saved.active, 3);
        assert_eq!(saved.groups.len(), MAX_GROUPS);
        assert_eq!(saved.groups.last().unwrap().panes, [MAX_GROUPS - 1]);
    }

    #[test]
    fn restore_rejects_repeated_panes_across_groups_before_creating_tabs() {
        let valid = format!("{MAGIC}1\n2;0;31,2;\n2;1;17,0;");
        assert_eq!(encode(&decode(&valid).unwrap()), valid);
        let invalid = format!("{MAGIC}1\n2;0;31,2;\n2;1;17,31;");
        let (mut ws, commands) = workspace();
        ws.restore_layout(&invalid);
        assert!(ws.tabs.is_empty() && ws.groups.is_empty() && ws.active.is_none());
        assert!(commands.try_iter().next().is_none());
        assert_eq!(decode(&invalid), None);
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
    fn restore_selects_by_original_index_when_profiles_disappear() {
        for (active, expected) in [(0, 0), (1, 0), (2, 1), (3, 1), (4, 1)] {
            let (mut ws, commands) = workspace();
            ws.snapshot
                .profiles
                .extend([profile("a", "A"), profile("b", "B")]);
            ws.restore_layout(&format!(
                "{MAGIC}{active}\n1;0;0;old\n2;1;1,2;a\n1;0;3;gone\n2;1;4,5;b\n1;0;6;last"
            ));
            assert_eq!(ws.groups.len(), 2);
            assert_eq!(ws.active, Some(ws.groups[expected].panes[1]), "{active}");
            assert_eq!(decode(&ws.layout_record()).unwrap().active, expected);
            assert!(ws.tabs.iter().all(|t| t.stage == Stage::Closed));
            assert!(
                commands
                    .try_iter()
                    .all(|c| matches!(c, Command::SaveLayout(_)))
            );
        }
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
        ws.restore_layout("ptsr-layout;9\n2;0;0;p1");
        assert!(ws.tabs.is_empty() && ws.groups.is_empty());
        ws.local();
        assert_eq!(ws.tabs.len(), 1);
        ws.restored = false;
        ws.restore_layout(&format!("{MAGIC}0\n1;0;0;p1"));
        assert_eq!(ws.tabs.len(), 1);
        assert!(ws.groups.iter().all(|g| g.target.is_none()));
    }

    #[test]
    fn restored_pane_rechecks_the_destination_before_sending() {
        let (mut ws, commands) = workspace();
        let original = profile("p1", "Before");
        ws.snapshot.profiles.push(original.clone());
        ws.restore_layout(&format!("{MAGIC}0\n1;0;0;p1\n1;0;1;"));
        let pane = ws.active.unwrap();
        let local = ws.groups[1].focus;
        let saved = ws.layout_record();
        commands.try_iter().for_each(drop);
        let mut edited = original;
        edited.port += 1;
        for (lang, profiles, expected) in [
            (Language::En, vec![], "Profile"),
            (
                Language::Ru,
                vec![edited, profile("other", "Before")],
                "Профиль",
            ),
        ] {
            ws.snapshot.settings.language = lang;
            ws.snapshot.profiles = profiles;
            ws.notice.clear();
            ws.connect_pane(pane);
            assert!(commands.try_recv().is_err());
            assert!(ws.notice.starts_with(expected));
            let tab = ws.tab(pane).unwrap();
            assert!(matches!(tab.content, Content::Empty) && tab.stage == Stage::Closed);
            assert_eq!(ws.layout_record(), saved);
        }
        let renamed = profile("p1", "After");
        ws.snapshot.profiles = vec![renamed.clone()];
        ws.connect_pane(pane);
        assert!(
            matches!(commands.try_recv(), Ok(Command::ConnectChecked {pane: id, target, ..}) if id == pane && target == renamed)
        );
        assert_eq!(ws.tab(pane).unwrap().title, renamed.name);
        assert_eq!(ws.group(pane).unwrap().target.as_ref(), Some(&renamed));
        ws.focus(local);
        ws.connect_pane(local);
        assert!(
            matches!(commands.try_recv(), Ok(Command::OpenLocal {pane: id, ..}) if id == local)
        );
        assert!(commands.try_recv().is_err());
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
    fn layout_disk_unrecognized_text_does_not_arm_saving_on_later_edits() {
        for data in ["foreign", "ptsr-layout;1;0\n1;0;0,1;"] {
            let (mut ws, commands) = workspace();
            ws.event(Event::Layout(data.into()));
            assert!(!ws.notice.is_empty());
            ws.event(Event::Layout(String::new()));
            ws.open(Some(profile("p1", "Fixture")));
            ws.sync_layout();
            assert!(!ws.layout_ready && ws.layout_pending.is_none());
            assert!(
                !commands
                    .try_iter()
                    .any(|cmd| matches!(cmd, Command::SaveLayout(_)))
            );
        }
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
    fn layout_ack_does_not_confirm_enqueue_or_send_a_second_record_while_waiting() {
        let (mut ws, commands) = workspace();
        ws.event(Event::Layout(String::new()));
        ws.open(Some(profile("p1", "Fixture")));
        commands.try_iter().for_each(drop);
        ws.sync_layout();
        assert!(
            matches!(commands.try_recv(), Ok(Command::SaveLayout(record)) if record == ws.layout_record())
        );
        assert!(
            ws.layout_saved.is_empty(),
            "enqueue is not a disk acknowledgement"
        );
        ws.close(ws.active.unwrap());
        ws.sync_layout();
        assert!(ws.layout_dirty);
        assert!(
            !commands
                .try_iter()
                .any(|c| matches!(c, Command::SaveLayout(_)))
        );
    }

    #[test]
    fn layout_ack_preserves_reverts_new_edits_and_refusal_without_retrying() {
        for (saved, revert) in [(true, true), (false, true), (true, false), (false, false)] {
            let (mut ws, commands) = workspace();
            let initial = ws.layout_record();
            ws.event(Event::Layout(initial.clone()));
            ws.event(Event::LayoutSaved(true));
            assert_eq!(commands.try_iter().count(), 0);
            ws.open(Some(profile("p1", "First")));
            let sent = ws.layout_record();
            ws.sync_layout();
            assert!(
                commands
                    .try_iter()
                    .any(|c| matches!(c, Command::SaveLayout(record) if record == sent))
            );
            if revert {
                ws.close(ws.active.unwrap());
            } else {
                ws.open(Some(profile("p2", "Second")));
            }
            let latest = ws.layout_record();
            assert_eq!(latest == initial, revert);
            ws.sync_layout();
            assert!(
                !commands
                    .try_iter()
                    .any(|c| matches!(c, Command::SaveLayout(_)))
            );
            ws.event(Event::LayoutSaved(saved));
            assert_eq!(ws.layout_saved, if saved { sent } else { initial });
            ws.sync_layout();
            if latest != ws.layout_saved {
                assert!(
                    matches!(commands.try_recv(), Ok(Command::SaveLayout(record)) if record == latest)
                );
                ws.event(Event::LayoutSaved(false));
                assert_ne!(ws.layout_saved, latest);
            }
            ws.sync_layout();
            assert!(ws.layout_pending.is_none() && !ws.layout_dirty);
            assert_eq!(commands.try_iter().count(), 0);
        }
    }

    #[test]
    fn layout_ack_busy_does_not_consume_the_change() {
        use ptsr_model::command_queue::{self, Delivery};
        let (tx, commands) = command_queue::channel(1);
        let (_events, rx) = channel();
        let mut ws = Workspace::new(tx, rx);
        ws.event(Event::Layout(String::new()));
        ws.open(Some(profile("p1", "Fixture")));
        ws.sync_layout();
        assert!(ws.layout_dirty && ws.layout_pending.is_none());
        assert!(matches!(
            commands.recv(),
            Delivery::Command(Command::ConnectChecked { .. })
        ));
        ws.sync_layout();
        assert_eq!(ws.layout_pending, Some(ws.layout_record()));
        assert!(
            matches!(commands.recv(), Delivery::Command(Command::SaveLayout(record)) if record == ws.layout_record())
        );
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
        ws.event(Event::LayoutSaved(true));
        assert_eq!(ws.layout_saved, ws.layout_record());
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
