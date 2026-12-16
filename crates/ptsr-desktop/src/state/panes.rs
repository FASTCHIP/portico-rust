use super::*;
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub(crate) enum Split {
    #[default]
    One,
    Columns,
    Rows,
    Grid,
}
impl Split {
    pub fn dimensions(self) -> (usize, usize) {
        match self {
            Self::One => (1, 1),
            Self::Columns => (2, 1),
            Self::Rows => (1, 2),
            Self::Grid => (2, 2),
        }
    }
    pub fn count(self) -> usize {
        let (x, y) = self.dimensions();
        x * y
    }
    pub fn label(self, l: Language) -> &'static str {
        match self {
            Self::One => l.text("Одна панель", "Single pane"),
            Self::Columns => l.text("Две колонки", "Two columns"),
            Self::Rows => l.text("Две строки", "Two rows"),
            Self::Grid => l.text("Сетка 2×2", "Grid 2×2"),
        }
    }
}
pub(crate) struct Group {
    pub id: PaneId,
    pub panes: Vec<PaneId>,
    pub focus: PaneId,
    pub split: Split,
    pub target: Option<ProfileMeta>,
    pub(super) login: SshLogin,
}
impl Workspace {
    pub fn group(&self, pane: PaneId) -> Option<&Group> {
        self.groups.iter().find(|g| g.panes.contains(&pane))
    }
    pub fn focus(&mut self, pane: PaneId) {
        if let Some(g) = self.groups.iter_mut().find(|g| g.panes.contains(&pane)) {
            g.focus = pane;
            self.set_active(Some(pane));
        }
    }
    pub fn needs_confirmation(&self, owner: PaneId, split: Split) -> bool {
        self.group(owner).is_some_and(|g| {
            split.count() < g.panes.len() || (split.count() > g.panes.len() && g.target.is_some())
        })
    }
    pub fn change_layout(&mut self, owner: PaneId, split: Split, confirmed: bool) {
        if self.offline
            || self.active.and_then(|id| self.group(id)).map(|g| g.id) != Some(owner)
            || (!confirmed && self.needs_confirmation(owner, split))
        {
            return;
        }
        let Some(group) = self.group(owner) else {
            return;
        };
        if group
            .target
            .as_ref()
            .is_some_and(|p| p.protocol == Protocol::Rdp)
        {
            return;
        }
        let original = group.target.as_ref();
        let login = group.login;
        let panes = group.panes.clone();
        let count = split.count();
        if count > panes.len() {
            if self.tabs.len() + count - panes.len() > MAX_PANES {
                self.notice = self
                    .snapshot
                    .settings
                    .language
                    .text("Достигнут предел открытых панелей.", "Too many open panes.")
                    .into();
                return;
            }
            let target = original
                .and_then(|t| {
                    self.snapshot
                        .profiles
                        .iter()
                        .find(|p| p.same_destination(t))
                })
                .cloned();
            if original.is_some() && target.is_none() {
                self.notice = self
                    .snapshot
                    .settings
                    .language
                    .text(
                        "Назначение профиля изменилось. Откройте новую вкладку.",
                        "The profile destination changed. Open a new tab.",
                    )
                    .into();
                return;
            }
            let mut opened = Vec::new();
            for _ in panes.len()..count {
                let Some(id) = self.spawn_pane(target.as_ref(), login, None) else {
                    for id in opened {
                        self.close(id);
                    }
                    return;
                };
                let g = self
                    .groups
                    .iter_mut()
                    .find(|g| g.id == owner)
                    .expect("owned group");
                g.panes.push(id);
                opened.push(id);
            }
            // A partial expansion is rolled back above. Only committed panes
            // may affect recent profiles or start a duration record.
            if let Some(profile) = &target {
                for id in opened {
                    self.track_session(id, profile);
                }
            }
        } else if count < panes.len() {
            for id in &panes[count..] {
                self.close(*id);
            }
        }
        if let Some(g) = self.groups.iter_mut().find(|g| g.id == owner) {
            g.split = split;
        }
        self.layout_dirty = true;
    }
    pub fn close_group(&mut self, owner: PaneId) {
        if let Some(group) = self.groups.iter().find(|g| g.id == owner) {
            for id in group.panes.clone().into_iter().rev() {
                self.close(id);
            }
        }
        self.layout_dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    #[test]
    fn closing_split_owner_keeps_layout_controls_live() {
        for focus_index in [0, 2] {
            let (t, cmd) = channel();
            let (_e, rx) = channel();
            let mut w = Workspace::new(t, rx);
            w.local();
            let old = w.active.unwrap();
            w.change_layout(old, Split::Grid, false);
            let panes = w.group(old).unwrap().panes.clone();
            assert_eq!(cmd.try_iter().count(), 4);
            w.focus(panes[focus_index]);
            w.close(old);
            assert!(matches!(cmd.try_recv(), Ok(Command::Close(id)) if id == old));
            let owner = panes[1];
            let focus = panes[focus_index.max(1)];
            assert_eq!(w.active, Some(focus));
            assert_eq!(w.group(focus).unwrap().focus, focus);
            w.change_layout(old, Split::One, true);
            w.close_group(old);
            assert_eq!(cmd.try_iter().count(), 0);
            let group = w.group(focus).unwrap();
            assert_eq!(group.panes, panes[1..]);
            assert_eq!(group.id, owner);
            assert!(w.needs_confirmation(owner, Split::Rows));
            w.change_layout(owner, Split::Rows, false);
            assert_eq!(cmd.try_iter().count(), 0);
            w.change_layout(owner, Split::Rows, true);
            assert!(matches!(cmd.try_recv(), Ok(Command::Close(id)) if id == panes[3]));
            assert_eq!(cmd.try_iter().count(), 0);
            assert_eq!(w.group(owner).unwrap().split, Split::Rows);
            assert_eq!(w.group(owner).unwrap().panes, panes[1..3]);
            assert_eq!(w.active, Some(focus));
        }
    }

    #[test]
    fn layout_does_not_duplicate_input_or_close_the_other_tab() {
        let (t, cmd) = channel();
        let (_e, rx) = channel();
        let mut w = Workspace::new(t, rx);
        w.local();
        let a = w.active.unwrap();
        w.local();
        let b = w.active.unwrap();
        assert_eq!(cmd.try_iter().count(), 2);
        w.focus(a);
        w.change_layout(a, Split::Columns, false);
        let panes = w.group(a).unwrap().panes.clone();
        assert_eq!(panes.len(), 2);
        assert!(matches!(cmd.recv().unwrap(),Command::OpenLocal{pane,..} if pane==panes[1]));
        w.change_layout(a, Split::Rows, false);
        assert_eq!(w.group(a).unwrap().panes, panes);
        assert_eq!(cmd.try_iter().count(), 0);
        w.focus(panes[1]);
        w.event(Event::Bytes {
            pane: a,
            bytes: b"visible\x1b[5n".to_vec(),
        });
        assert!(
            matches!(cmd.recv().unwrap(),Command::Input{pane,bytes} if pane==a&&bytes==b"\x1b[0n")
        );
        assert_eq!(cmd.try_iter().count(), 0);
        w.change_layout(a, Split::One, false);
        assert_eq!(w.group(a).unwrap().panes, panes);
        w.change_layout(a, Split::One, true);
        assert!(matches!(cmd.recv().unwrap(),Command::Close(id) if id==panes[1]));
        assert_eq!(w.active, Some(a));
        assert!(w.tab(b).is_some());
        w.close_group(a);
        assert!(matches!(cmd.recv().unwrap(),Command::Close(id) if id==a));
        assert!(w.tab(b).is_some());
    }
    #[test]
    fn expanding_ssh_uses_current_metadata_only_for_new_panes() {
        for interactive in [false, true] {
            let (t, cmd) = channel();
            let (_e, rx) = channel();
            let mut w = Workspace::new(t, rx);
            let old = ssh_profile();
            w.snapshot.profiles.push(old.clone());
            let login = if interactive {
                SshLogin::Interactive
            } else {
                SshLogin::Standard
            };
            w.open_with_mode(Some(old.clone()), login);
            let owner = w.active.unwrap();
            cmd.try_recv().unwrap();
            w.snapshot.profiles.clear();
            w.change_layout(owner, Split::Columns, true);
            assert!(cmd.try_recv().is_err());
            let mut current = old.clone();
            current.name = "renamed".into();
            current.folder = "moved".into();
            w.snapshot.profiles.push(current.clone());
            w.change_layout(owner, Split::Grid, true);
            let group = w.group(owner).unwrap();
            assert_eq!(group.panes.len(), 4);
            assert_eq!(w.tab(owner).unwrap().title, old.name);
            for id in &group.panes[1..] {
                let (pane, target) = match cmd.try_recv().unwrap() {
                    Command::ConnectChecked { pane, target, .. } if !interactive => (pane, target),
                    Command::ConnectInteractive { pane, target, .. } if interactive => {
                        (pane, target)
                    }
                    _ => panic!("wrong connection mode"),
                };
                assert_eq!(pane, *id);
                assert_eq!(target, current);
                assert_eq!(w.tab(*id).unwrap().title, current.name);
            }
            assert!(cmd.try_recv().is_err());
        }
    }
    #[test]
    fn snapshot_selection_keeps_survivors_and_retargets_only_a_deleted_row() {
        let (tx, commands) = channel();
        let (_events, rx) = channel();
        let mut w = Workspace::new(tx, rx);
        let snapshot = |ids: &[&str]| {
            Event::Snapshot(Snapshot {
                profiles: ids
                    .iter()
                    .map(|id| ProfileMeta {
                        id: (*id).into(),
                        ..ssh_profile()
                    })
                    .collect(),
                ..Default::default()
            })
        };
        w.event(snapshot(&["a", "b", "c", "d"]));
        w.pick("a");
        for id in ["b", "c", "d"] {
            w.pick_click(
                &[],
                id,
                ClickMods {
                    toggle: true,
                    extend: false,
                },
            );
        }
        w.recent = ["d", "b", "a", "c"].map(String::from).to_vec();
        // Reordering a snapshot must not reorder a selection or its recents.
        w.event(snapshot(&["d", "c", "a"]));
        assert_eq!(w.selection.ids(), ["a", "c", "d"]);
        assert_eq!(w.profile().unwrap().id, "d");
        assert_eq!(w.recent, ["d", "a", "c"]);
        w.event(snapshot(&["c", "a"]));
        assert_eq!(w.selection.ids(), ["a", "c"]);
        assert_eq!(w.selection.active(), Some("c"));
        assert_eq!(w.profile().unwrap().id, "c");
        assert_eq!(w.recent, ["a", "c"]);
        w.event(snapshot(&[]));
        assert!(w.selection.is_empty() && w.selected.is_none() && w.recent.is_empty());
        w.event(snapshot(&["d"]));
        assert!(w.profile().is_none() && w.selection.active().is_none());
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn removed_profile_cannot_inherit_a_live_sessions_duration_on_id_reuse() {
        let (tx, commands) = channel();
        let (_events, rx) = channel();
        let mut w = Workspace::new(tx, rx);
        let a = ssh_profile();
        let mut b = a.clone();
        b.id = "other".into();
        let snapshot = |profiles| {
            Event::Snapshot(Snapshot {
                profiles,
                ..Default::default()
            })
        };
        w.event(snapshot(vec![a.clone(), b.clone()]));
        let open = |w: &mut Workspace, profile| {
            w.open(Some(profile));
            let pane = w.active.unwrap();
            assert!(
                matches!(commands.try_recv(),Ok(Command::ConnectChecked{pane:id,..}) if id==pane)
            );
            w.event(Event::State {
                pane,
                stage: Stage::Connected,
                message: String::new(),
            });
            pane
        };
        let old = open(&mut w, a.clone());
        let sibling = open(&mut w, b.clone());
        b.name = "renamed".into();
        w.event(snapshot(vec![b.clone()]));
        w.event(snapshot(vec![a.clone(), b]));
        assert!(w.tab(old).unwrap().connected_ssh() && w.tab(sibling).unwrap().connected_ssh());
        assert!(commands.try_recv().is_err());
        w.close(old);
        assert!(w.durations.get(&a.id).is_none());
        w.close(sibling);
        assert!(w.durations.get("other").is_some());
        assert_eq!(commands.try_iter().count(), 2);
        let fresh = open(&mut w, a.clone());
        w.close(fresh);
        assert!(w.durations.get(&a.id).is_some());
    }

    #[test]
    fn terminal_duration_is_recorded_once_before_the_tab_is_closed() {
        for terminal in [Some(Stage::Closed), Some(Stage::Failed), None] {
            let (tx, _commands) = channel();
            let (events, rx) = channel();
            let mut w = Workspace::new(tx, rx);
            let state = |pane, stage| Event::State {
                pane,
                stage,
                message: String::new(),
            };
            w.open(Some(ssh_profile()));
            let failed = w.active.unwrap();
            w.event(state(failed, Stage::Failed));
            w.close(failed);
            assert_eq!(w.durations.get("q"), None);

            w.open(Some(ssh_profile()));
            let pane = w.active.unwrap();
            w.event(state(pane, Stage::Connected));
            w.sessions.get_mut(&pane).unwrap().since =
                Some(Instant::now() - std::time::Duration::from_secs(5));
            if let Some(stage) = terminal {
                w.event(state(pane, stage));
            } else {
                drop(events);
                w.poll();
            }
            assert!(w.tab(pane).unwrap().ended());
            assert!(w.durations.get("q").is_some_and(|ms| ms >= 5_000));
            assert!(!w.sessions.contains_key(&pane));
            w.durations.record("q", 123, 10);
            w.event(state(pane, Stage::Closed));
            w.close(pane);
            assert_eq!(w.durations.get("q"), Some(123));
        }
    }

    #[test]
    fn duration_starts_at_the_first_connected_event() {
        let (tx, _commands) = channel();
        let (_e, rx) = channel();
        let mut w = Workspace::new(tx, rx);
        w.open(Some(ssh_profile()));
        let pane = w.active.unwrap();
        let connected = || Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        };
        assert!(w.sessions[&pane].since.is_none());
        let before = Instant::now();
        w.event(connected());
        let started = w.sessions[&pane].since.unwrap();
        assert!(started >= before);
        w.event(connected());
        assert_eq!(w.sessions[&pane].since, Some(started));
    }

    #[test]
    fn split_session_history_commits_only_after_the_whole_expansion() {
        use ptsr_model::command_queue::{self, Delivery};
        let (tx, commands) = command_queue::channel(1);
        let (_e, rx) = channel();
        let mut w = Workspace::new(tx, rx);
        let profile = ssh_profile();
        w.snapshot.profiles.push(profile.clone());
        w.open(Some(profile));
        let owner = w.active.unwrap();
        assert!(matches!(
            commands.recv(),
            Delivery::Command(Command::ConnectChecked { .. })
        ));
        w.recent.insert(0, "other".into());
        // One slot: Grid accepts one open before the next hits Busy.
        w.change_layout(owner, Split::Grid, true);
        assert_eq!(w.group(owner).unwrap().panes, [owner]);
        assert_eq!(w.recent, ["other", "q"]);
        assert_eq!(w.sessions.len(), 1);
        assert!(w.durations.get("q").is_none());
        w.change_layout(owner, Split::Columns, true);
        let child = w.group(owner).unwrap().panes[1];
        assert!(
            matches!(commands.recv(), Delivery::Command(Command::ConnectChecked {pane,..}) if pane==child)
        );
        w.event(Event::State {
            pane: child,
            stage: Stage::Connected,
            message: String::new(),
        });
        w.close(child);
        assert!(w.durations.get("q").is_some());
        assert_eq!(w.recent, ["q", "other"]);
        assert_eq!(w.sessions.len(), 1);
    }

    fn ssh_profile() -> ProfileMeta {
        ProfileMeta {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            id: "q".into(),
            name: "demo".into(),
            folder: String::new(),
            protocol: Protocol::Ssh,
            host: "127.0.0.1".into(),
            port: 2222,
            username: "qa".into(),
            has_password: false,
            tags: Vec::new(),
        }
    }
    #[test]
    fn remote_expansion_requires_exact_identity_and_confirmation() {
        let (t, cmd) = channel();
        let (_e, rx) = channel();
        let mut w = Workspace::new(t, rx);
        let p = ssh_profile();
        w.snapshot.profiles.push(p.clone());
        w.open(Some(p));
        let a = w.active.unwrap();
        cmd.recv().unwrap();
        w.change_layout(a, Split::Grid, false);
        assert_eq!(cmd.try_iter().count(), 0);
        w.snapshot.profiles[0].username = "other".into();
        w.change_layout(a, Split::Grid, true);
        assert_eq!(cmd.try_iter().count(), 0);
        w.snapshot.profiles[0].username = "qa".into();
        w.change_layout(a, Split::Grid, true);
        assert_eq!(
            cmd.try_iter()
                .filter(|c| matches!(c,Command::ConnectChecked{target,..}if target.id=="q"))
                .count(),
            3
        );
    }
}
