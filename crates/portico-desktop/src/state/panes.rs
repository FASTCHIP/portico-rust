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
    pub(super) interactive: bool,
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
        let target = group.target.clone();
        let interactive = group.interactive;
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
            if let Some(t) = &target
                && !self.snapshot.profiles.iter().any(|p| p.same_destination(t))
            {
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
                let Some(id) = self.spawn_pane(target.as_ref(), interactive) else {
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
    fn remote_expansion_requires_exact_identity_and_confirmation() {
        let (t, cmd) = channel();
        let (_e, rx) = channel();
        let mut w = Workspace::new(t, rx);
        let p = ProfileMeta {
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
        };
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
