//! A tab owns at most one secondary terminal. For as long as it is visible,
//! its underlying shell keeps receiving output and VT replies independently.
use super::{Command, Content, PaneId, Tab, Workspace};
use crate::vt::Terminal;
use ptsr_model::mux::{Engine, Inventory, Reply, Request};
#[derive(Default)]
pub(crate) struct Panel {
    pub server: String,
    pub epoch: u64,
    pub token: u64,
    pub visible: bool,
    pub busy: bool,
    pub inventory: Option<Inventory>,
    pub name: String,
    pub engine: Option<Engine>,
    pub label: String,
    pub readonly: bool,
    pub installer: bool,
    pub confirm: Option<Request>,
    pub status: String,
    pub recent: Option<ptsr_model::mux::Target>,
    pub shell: Option<Box<Terminal>>,
}
impl Tab {
    pub(crate) fn mux_restore(&mut self) {
        let m = &mut self.mux;
        if let Some(mut shell) = m.shell.take() {
            shell.mouse.deactivate();
            self.content = Content::Terminal(shell);
        }
        m.label.clear();
        m.readonly = false;
        m.installer = false;
        m.confirm = None;
        m.token = 0;
    }
    pub(crate) fn mux_reset(&mut self) {
        self.mux_restore();
        let visible = self.mux.visible;
        self.mux = Panel {
            visible,
            server: std::mem::take(&mut self.mux.server),
            recent: self.mux.recent.take(),
            ..Default::default()
        };
    }
}
impl Workspace {
    pub(crate) fn mux_request(&mut self, pane: PaneId, request: Request) {
        let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) else {
            return;
        };
        let epoch = tab.mux.epoch;
        if epoch == 0 || tab.mux.busy {
            return;
        }
        if let Some(t) = tab.term_mut() {
            t.mouse.deactivate();
        }
        tab.mux.confirm = None;
        if self.send(Command::Mux {
            pane,
            epoch,
            request,
        }) && let Some(tab) = self.tab_mut(pane)
        {
            tab.mux.busy = true;
            tab.mux.status.clear();
        }
    }
    pub(crate) fn mux_event(&mut self, pane: PaneId, epoch: u64, reply: Reply) {
        let history = self.snapshot.settings.history;
        let lang = self.snapshot.settings.language;
        let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) else {
            return;
        };
        if let Reply::Ready = reply {
            if epoch <= tab.mux.epoch {
                return;
            }
            tab.mux_reset();
            tab.mux.epoch = epoch;
            if tab.mux.visible {
                self.mux_request(pane, Request::Refresh);
            }
            return;
        }
        if epoch != tab.mux.epoch || epoch == 0 {
            return;
        }
        match reply {
            Reply::Ready => {}
            Reply::Inventory(inv) => {
                let m = &mut tab.mux;
                if m.engine.is_none_or(|e| !inv.engines.contains(&e)) {
                    m.engine = inv.preferred();
                }
                if m.name.is_empty() {
                    m.name = (1..=1024)
                        .map(|n| format!("job-{n}"))
                        .find(|name| !inv.rows.iter().any(|r| r.label == *name))
                        .unwrap_or_default();
                }
                if let Some(t) = inv
                    .rows
                    .iter()
                    .find(|r| format!("{} · {}", r.engine.label(), r.label) == m.label)
                {
                    m.recent = Some(t.clone());
                } else if let Some(old) = m.recent.as_ref() {
                    m.recent = inv
                        .rows
                        .iter()
                        .find(|r| {
                            r.id == old.id
                                && r.created == old.created
                                && r.label == old.label
                                && r.engine == old.engine
                        })
                        .cloned();
                }
                m.inventory = Some(inv);
                m.busy = false;
            }
            Reply::Opened {
                token,
                label,
                readonly,
                installer,
            } => {
                if token == 0 || token <= tab.mux.token {
                    return;
                }
                tab.mux_restore();
                let Content::Terminal(current) = &mut tab.content else {
                    return;
                };
                current.mouse.deactivate();
                let (rows, cols) = current.screen().size();
                let (cols, rows) = (cols.get(), rows.get());
                let next = Box::new(Terminal::new(
                    cols,
                    rows,
                    if installer { 0 } else { history },
                ));
                tab.mux.shell = Some(std::mem::replace(current, next));
                let m = &mut tab.mux;
                m.label = label;
                m.token = token;
                m.installer = installer;
                m.readonly = readonly;
                m.busy = false;
                m.visible = true;
                m.name.clear();
                m.status.clear();
                let _ = self.send(Command::Mux {
                    pane,
                    epoch,
                    request: Request::Resize { token, cols, rows },
                });
                if !installer {
                    let _ = self.send(Command::Mux {
                        pane,
                        epoch,
                        request: Request::Refresh,
                    });
                }
            }
            Reply::Output { token, bytes } => {
                if token != tab.mux.token || tab.mux.shell.is_none() {
                    return;
                }
                let readonly = tab.mux.readonly;
                if let Some(term) = tab.term_mut() {
                    let answer = term.process(&bytes);
                    if !answer.is_empty() && !readonly {
                        let _ = self.send(Command::Mux {
                            pane,
                            epoch,
                            request: Request::Keys {
                                token,
                                bytes: answer,
                            },
                        });
                    }
                }
            }
            Reply::Closed { token, code } => {
                if token != tab.mux.token {
                    return;
                }
                let installing = tab.mux.installer;
                tab.mux_restore();
                let m = &mut tab.mux;
                m.status = match (installing, code) {
                    (true, Some(0)) => lang
                        .text(
                            "Установка завершена. Проверьте список.",
                            "Install completed. Check inventory.",
                        )
                        .into(),
                    (true, _) => lang
                        .text(
                            "Установка не подтверждена. Проверьте права или выберите PTSR Tools.",
                            "Installation not confirmed. Check access or choose PTSR Tools.",
                        )
                        .into(),
                    (false, Some(n)) if n != 0 => format!(
                        "{}: {n}",
                        lang.text("Клиент завершён, код", "Client exited with code")
                    ),
                    _ => lang
                        .text(
                            "Обычный SSH. Сеансы можно открыть из списка.",
                            "Original SSH shell. Choose a session to return.",
                        )
                        .into(),
                };
            }
            Reply::Error(text) => {
                tab.mux.busy = false;
                tab.mux.status = text;
            }
        }
    }
    pub(super) fn route_mux_input(&self, cmd: Command) -> Option<Command> {
        match cmd {
            Command::Input { pane, bytes } => {
                let m = &self.tab(pane)?.mux;
                if m.token == 0 {
                    Some(Command::Input { pane, bytes })
                } else if m.readonly || m.busy {
                    None
                } else {
                    Some(Command::Mux {
                        pane,
                        epoch: m.epoch,
                        request: Request::Keys {
                            token: m.token,
                            bytes,
                        },
                    })
                }
            }
            Command::PlayMacro { pane, .. } if self.tab(pane).is_some_and(|t| t.mux.token != 0) => {
                None
            }
            _ => Some(cmd),
        }
    }
}
