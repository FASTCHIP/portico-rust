//! Saved SSH forward rules shown in the tunnel dialog (plan item 6.1).
//!
//! The store keeps one printable record; this module owns its interpretation:
//! a record that parses becomes an editable list, a record that does not parse
//! stays read-only, so a foreign or hand-edited file is never overwritten by a
//! click in the interface. Nothing here dials, listens or touches the disk.
use portico_model::{Command, ForwardKind, ForwardList, ForwardRule, PaneId};

/// The saved rules plus their readability state.
#[derive(Debug, Clone)]
pub(crate) struct SavedForwards {
    list: ForwardList,
    /// `false` when the stored text exists but is not a valid rule list.
    readable: bool,
    /// Set once the store has delivered its record; until then nothing may be
    /// saved, because a write would replace a list this process never read.
    loaded: bool,
}

impl Default for SavedForwards {
    fn default() -> Self {
        Self {
            list: ForwardList::new(),
            readable: true,
            loaded: false,
        }
    }
}

impl SavedForwards {
    pub fn unavailable() -> Self {
        Self {
            loaded: true,
            readable: false,
            ..Self::default()
        }
    }

    /// Empty text or a list that parses is usable; anything else is read-only.
    pub fn load(text: &str) -> Self {
        let (list, readable) = if text.is_empty() {
            (ForwardList::new(), true)
        } else {
            match ForwardList::parse(text) {
                Ok(list) => (list, true),
                Err(_) => (ForwardList::new(), false),
            }
        };
        Self {
            list,
            readable,
            loaded: true,
        }
    }

    /// `true` once the stored record has been delivered by the backend.
    pub fn loaded(&self) -> bool {
        self.loaded
    }

    pub fn readable(&self) -> bool {
        self.readable
    }

    pub fn list(&self) -> &ForwardList {
        &self.list
    }

    /// Text to persist, or `None` while the stored record is unreadable.
    pub fn text(&self) -> Option<String> {
        self.readable.then(|| self.list.render())
    }

    /// Adds a rule; a duplicate id or an exhausted list comes back as the
    /// model's own message, never as a silent replacement.
    pub fn add(&mut self, rule: ForwardRule) -> Result<(), String> {
        self.list.add(rule).map_err(|e| e.to_string())
    }

    pub fn remove(&mut self, id: &str) -> bool {
        self.list.remove(id)
    }

    pub fn set_auto_start(&mut self, id: &str, on: bool) -> bool {
        self.list.set_auto_start(id, on)
    }

    /// The command that starts one saved rule on a pane.
    pub fn start(&self, id: &str, pane: PaneId) -> Option<Command> {
        let rule = self.list.get(id)?;
        Some(match rule.kind {
            ForwardKind::Local => Command::LocalTunnel {
                pane,
                remote_port: Some(rule.remote_port),
                local_port: Some(rule.local_port),
            },
            ForwardKind::Socks => Command::SocksTunnel { pane, enable: true },
        })
    }

    /// Commands to run once a pane reaches `Connected`.
    ///
    /// The transport runs one local tunnel and one SOCKS proxy per pane, so at
    /// most one rule of each kind is started: a second auto-start rule of the
    /// same kind would replace the first without telling the user. Stored order
    /// decides which one.
    pub fn autostart(&self, pane: PaneId) -> Vec<Command> {
        let mut local: Option<&ForwardRule> = None;
        let mut socks: Option<&ForwardRule> = None;
        for rule in self.list.iter().filter(|rule| rule.auto_start) {
            match rule.kind {
                ForwardKind::Local if local.is_none() => local = Some(rule),
                ForwardKind::Socks if socks.is_none() => socks = Some(rule),
                ForwardKind::Local | ForwardKind::Socks => {}
            }
        }
        let mut out = Vec::new();
        if let Some(rule) = local {
            out.push(Command::LocalTunnel {
                pane,
                remote_port: Some(rule.remote_port),
                local_port: Some(rule.local_port),
            });
        }
        if socks.is_some() {
            out.push(Command::SocksTunnel { pane, enable: true });
        }
        out
    }

    /// A fresh id derived from a display name: lowercase letters, digits and
    /// dashes, never empty, never longer than the model's id limit.
    pub fn suggest_id(&self, name: &str) -> String {
        let mut id = String::with_capacity(name.len());
        for ch in name.trim().chars() {
            let lower = ch.to_ascii_lowercase();
            if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
                id.push(lower);
            } else if !id.is_empty() && !id.ends_with('-') {
                id.push('-');
            }
        }
        while id.ends_with('-') {
            id.pop();
        }
        let base = if id.is_empty() { "fwd".to_string() } else { id };
        let base: String = base.chars().take(24).collect();
        if self.list.get(&base).is_none() {
            return base;
        }
        for index in 2..=64u32 {
            let candidate = format!("{base}-{index}");
            if self.list.get(&candidate).is_none() {
                return candidate;
            }
        }
        base
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PANE: PaneId = 7;

    fn local(id: &str, auto: bool, port: u16) -> ForwardRule {
        ForwardRule::new(id, ForwardKind::Local, "rule", auto, 2222, port, "10.0.0.5")
            .expect("valid rule")
    }

    fn socks(id: &str, auto: bool) -> ForwardRule {
        ForwardRule::new(id, ForwardKind::Socks, "proxy", auto, 1080, 0, "").expect("valid rule")
    }

    #[test]
    fn empty_text_is_readable_and_empty() {
        let saved = SavedForwards::load("");
        assert!(saved.readable());
        assert_eq!(saved.list().len(), 0);
        assert_eq!(saved.text().as_deref(), Some("portico-forward;1\n"));
    }

    #[test]
    fn valid_text_round_trips_through_text() {
        let text = "portico-forward;1\nfwd-1 local my%20rule 1 2222 22 10.0.0.5\nfwd-2 socks proxy 0 1080 0\n";
        let saved = SavedForwards::load(text);
        assert!(saved.readable());
        assert_eq!(saved.list().len(), 2);
        assert_eq!(saved.text().as_deref(), Some(text));
    }

    #[test]
    fn foreign_text_is_unreadable_and_never_rewritten() {
        let saved = SavedForwards::load("hello\n");
        assert!(!saved.readable());
        assert_eq!(saved.list().len(), 0);
        assert_eq!(saved.text(), None);
    }

    #[test]
    fn duplicate_id_is_refused_with_the_model_message() {
        let mut saved = SavedForwards::load("");
        saved.add(local("fwd-1", false, 22)).expect("first add");
        let err = saved
            .add(local("fwd-1", true, 2200))
            .expect_err("duplicate");
        assert!(err.contains("fwd-1"), "{err}");
        assert_eq!(saved.list().len(), 1);
        // The refused rule did not flip the stored one.
        assert!(!saved.list().get("fwd-1").expect("kept").auto_start);
    }

    #[test]
    fn start_builds_the_existing_commands_only() {
        let mut saved = SavedForwards::load("");
        saved.add(local("fwd-1", false, 2222)).expect("local");
        saved.add(socks("fwd-2", false)).expect("socks");
        assert!(matches!(
            saved.start("fwd-1", PANE),
            Some(Command::LocalTunnel {
                pane: PANE,
                remote_port: Some(2222),
                local_port: Some(2222)
            })
        ));
        assert!(matches!(
            saved.start("fwd-2", PANE),
            Some(Command::SocksTunnel {
                pane: PANE,
                enable: true
            })
        ));
        assert!(saved.start("missing", PANE).is_none());
    }

    #[test]
    fn autostart_takes_one_rule_of_each_kind_in_stored_order() {
        let mut saved = SavedForwards::load("");
        saved.add(local("a", true, 2201)).expect("first local");
        saved.add(local("b", true, 2202)).expect("second local");
        saved.add(socks("c", false)).expect("socks off");
        let commands = saved.autostart(PANE);
        assert_eq!(commands.len(), 1);
        assert!(matches!(
            commands[0],
            Command::LocalTunnel {
                pane: PANE,
                remote_port: Some(2201),
                local_port: Some(2222)
            }
        ));
        saved.set_auto_start("c", true);
        let commands = saved.autostart(PANE);
        assert_eq!(commands.len(), 2);
        assert!(matches!(
            commands[1],
            Command::SocksTunnel {
                pane: PANE,
                enable: true
            }
        ));
        saved.set_auto_start("a", false);
        let commands = saved.autostart(PANE);
        assert!(matches!(
            commands[0],
            Command::LocalTunnel {
                pane: PANE,
                remote_port: Some(2202),
                local_port: Some(2222)
            }
        ));
    }

    #[test]
    fn remove_and_toggle_report_unknown_ids() {
        let mut saved = SavedForwards::load("");
        saved.add(local("fwd-1", false, 22)).expect("add");
        assert!(!saved.remove("nope"));
        assert!(!saved.set_auto_start("nope", true));
        assert!(saved.set_auto_start("fwd-1", true));
        assert!(saved.remove("fwd-1"));
        assert_eq!(saved.list().len(), 0);
    }

    #[test]
    fn suggested_ids_are_unique_slugs() {
        let mut saved = SavedForwards::load("");
        assert_eq!(saved.suggest_id("My Tunnel"), "my-tunnel");
        assert_eq!(saved.suggest_id("!!!"), "fwd");
        saved
            .add(
                ForwardRule::new("my-tunnel", ForwardKind::Local, "x", false, 1, 2, "h")
                    .expect("rule"),
            )
            .expect("add");
        assert_eq!(saved.suggest_id("My Tunnel"), "my-tunnel-2");
        let long = saved.suggest_id(&"a".repeat(80));
        assert!(long.len() <= 32, "{long}");
    }
}
