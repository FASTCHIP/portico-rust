use super::*;
mod drag;
mod index;
use eframe::egui::{Align, Align2, FontId, Pos2, Rect, StrokeKind};
pub(super) use index::TreeIndex;

/// Drag payload for moving a saved connection or a whole folder in the tree.
#[derive(Clone)]
pub(super) enum DragNode {
    Profile(String),
    Folder(String),
}

/// What a rendered row stands for, in display order, so arrow keys can move
/// between exactly the rows the user can see.
#[derive(Clone)]
enum TreeItem {
    Folder(String),
    Profile { id: String, folder: String },
}
type TreeNav = Vec<(egui::Id, Rect, TreeItem)>;

impl PorticoApp {
    pub(super) fn sidebar_ui(&mut self, ui: &mut Ui, lang: Language, p: Palette) {
        let t = |a, b| lang.text(a, b);
        let can_files = self.ws.active_tab().is_some_and(Tab::connected_ssh);
        ui.horizontal_top(|ui| {
            let h = ui.available_height();
            Frame::new()
                .fill(rgb(p.toolbar_bg))
                .inner_margin(3)
                .show(ui, |ui| {
                    ui.set_min_height((h - 6.0).max(0.0));
                    ui.vertical(|ui| {
                        if ui
                            .add_sized([28.0, 28.0], Button::new("▤").selected(!self.files))
                            .on_hover_text(t("Сессии", "Sessions"))
                            .clicked()
                        {
                            self.files = false;
                        }
                        if can_files
                            && ui
                                .add_sized([28.0, 28.0], Button::new("⇅").selected(self.files))
                                .on_hover_text("SFTP")
                                .clicked()
                        {
                            self.files = true;
                        }
                    });
                });
            ui.vertical(|ui| {
                ui.set_min_width(ui.available_width());
                if self.files && can_files {
                    self.sftp(ui, lang);
                } else {
                    self.tree(ui, lang, p);
                }
            });
        });
    }
    fn tree(&mut self, ui: &mut Ui, lang: Language, p: Palette) {
        let t = |a, b| lang.text(a, b);
        ui.add_space(4.0);
        let heading = ui.strong(t("Сессии пользователя", "User sessions")).rect;
        let mut collapse = false;
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .id(egui::Id::new("session-filter"))
                    .hint_text(t("Фильтр сессий…", "Filter sessions…"))
                    .desired_width((ui.available_width() - 62.0).max(35.0)),
            );
            if square(ui, "+", t("Раскрыть все", "Expand all"), true).clicked() {
                self.folded.clear();
            }
            if square(ui, "−", t("Свернуть все", "Collapse all"), true).clicked() {
                collapse = true;
            }
        });
        ui.separator();
        let query = self.query.trim().to_lowercase();
        let mut index = std::mem::take(&mut self.book_index);
        index.refresh(
            self.ws.book_epoch,
            &self.ws.snapshot.folders,
            &self.ws.snapshot.profiles,
            query,
        );
        if collapse {
            self.folded.clone_from(&index.paths);
        }
        let list = &index.list;
        let root_profiles = &index.root_profiles;
        let mut nav: TreeNav = Vec::new();
        let scroll = ScrollArea::vertical()
            .auto_shrink([false, false])
            .id_salt("session-tree")
            .max_height((ui.available_height() - 72.0).max(22.0))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let rows = TreeRows {
                    query: &index.query,
                    profiles: list,
                    children: &index.children,
                    lang,
                };
                for f in &index.roots {
                    self.folder_row(ui, f, 0, &rows, &mut nav);
                }
                self.profile_group(ui, root_profiles, 0, lang, &mut nav);
                if root_profiles.is_empty() && list.values().all(Vec::is_empty) {
                    ui.label(
                        RichText::new(t("Нет подходящих сессий", "No matching sessions"))
                            .color(rgb(p.muted)),
                    );
                }
                // Rows are all laid out now: arrow keys can walk this exact list.
                self.tree_keys(ui, &nav);
            });
        self.book_index = index;
        self.tree_drag(ui, lang, p, &nav, heading, scroll);
        self.tree_keys(ui, &nav);
        // Ctrl/Shift click: the range is resolved against the rows drawn this
        // frame, in draw order, once every row is known.
        if let Some((id, mods)) = self.pending_click.take() {
            let visible: Vec<String> = nav
                .iter()
                .filter_map(|(_, _, item)| match item {
                    TreeItem::Profile { id, .. } => Some(id.clone()),
                    TreeItem::Folder(_) => None,
                })
                .collect();
            self.ws.pick_click(&visible, &id, mods);
        }
        ui.separator();
        if self.ws.selection.len() >= 2 {
            let label = format!(
                "{} ({})",
                t("Групповая правка", "Group edit"),
                self.ws.selection.len()
            );
            if ui
                .add_enabled(self.ws.ready && !self.ws.offline, Button::new(label))
                .on_hover_text(t(
                    "Изменить папку, метки, порт или шлюз у выделенных сессий",
                    "Change folder, tags, port or gateway of the selected sessions",
                ))
                .clicked()
            {
                self.open_group_edit();
            }
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    self.ws.ready && !self.ws.offline,
                    Button::new(t("+ Папка", "+ Folder")),
                )
                .clicked()
            {
                self.dialog = Some(Dialog::Folder(if self.folder.is_empty() {
                    String::new()
                } else {
                    format!("{}/", self.folder)
                }));
            }
            if let Some(p) = self.ws.profile().filter(|_| !self.ws.offline).cloned() {
                if ui.button(t("Правка", "Edit")).clicked() {
                    self.dialog = Some(Dialog::Profile(ProfileForm::new(
                        Some(p.clone()),
                        String::new(),
                    )));
                }
                if ui.button(t("Удалить", "Delete")).clicked() {
                    self.dialog = Some(Dialog::DeleteProfile {
                        id: p.id,
                        name: p.name,
                    });
                }
            } else if !self.folder.is_empty() {
                // The same two actions as the folder context menu, for discoverability.
                if ui
                    .add_enabled(
                        self.ws.ready && !self.ws.offline,
                        Button::new(t("Правка", "Edit")),
                    )
                    .clicked()
                {
                    self.dialog = Some(Dialog::RenameFolder {
                        path: self.folder.clone(),
                        name: self
                            .folder
                            .rsplit('/')
                            .next()
                            .unwrap_or(&self.folder)
                            .to_owned(),
                    });
                }
                if ui
                    .add_enabled(
                        self.ws.ready && !self.ws.offline,
                        Button::new(t("Удалить", "Delete")),
                    )
                    .clicked()
                {
                    self.dialog = Some(Dialog::DeleteFolder {
                        path: self.folder.clone(),
                    });
                }
            }
        });
        ui.small(format!(
            "{}: {}",
            t("Сессии", "Sessions"),
            self.ws.snapshot.profiles.len()
        ));
    }
    /// Open the batch editor for the current multi-selection. Needs at least two
    /// rows: a single connection has the full editor already.
    fn open_group_edit(&mut self) {
        if self.ws.selection.is_empty() {
            return;
        }
        let selected: Vec<ProfileMeta> = self.ws.selected_profiles().into_iter().cloned().collect();
        if selected.len() < 2 {
            return;
        }
        self.dialog = Some(Dialog::GroupEdit(crate::forms::GroupEditForm::new(
            &selected,
            &self.ws.snapshot.profiles,
        )));
    }
    /// Move one connection to `folder` (empty = root). A no-op drop sends
    /// nothing; a name already present in the target folder is refused here
    /// with a readable message and the store enforces the same rule.
    fn drop_profile(&mut self, id: &str, folder: &str, lang: Language) {
        let Some(p) = self
            .ws
            .snapshot
            .profiles
            .iter()
            .find(|p| p.id == id)
            .cloned()
        else {
            return;
        };
        if p.folder == folder {
            return;
        }
        let clash = self
            .ws
            .snapshot
            .profiles
            .iter()
            .any(|o| o.id != id && o.folder == folder && o.name == p.name);
        if clash {
            let target = if folder.is_empty() {
                lang.text("Корень", "Root")
            } else {
                folder
            };
            self.ws.notice = match lang {
                Language::Ru => format!(
                    "В папке «{target}» уже есть подключение «{}». Переименуйте одно из них.",
                    p.name
                ),
                Language::En => format!(
                    "The folder “{target}” already has a connection named “{}”. Rename one of them.",
                    p.name
                ),
            };
            return;
        }
        if self.ws.send(Command::MoveProfile {
            id: id.into(),
            folder: folder.into(),
        }) {
            self.ws.pick(id);
            self.folded.remove(folder);
            self.folder = folder.into();
        }
    }
    /// Drop a dragged folder onto another folder (or the tree root). The store
    /// refuses a move into its own subtree or onto a taken name; those refusals
    /// are shown here without sending a command that could not succeed.
    pub(super) fn drop_folder(&mut self, from: &str, parent: &str, lang: Language) {
        if from.is_empty() || self.ws.offline {
            return;
        }
        let name = from.rsplit('/').next().unwrap_or(from);
        let current = from.rsplit_once('/').map_or("", |(p, _)| p);
        if current == parent {
            return;
        }
        let target = if parent.is_empty() {
            name.to_owned()
        } else {
            format!("{parent}/{name}")
        };
        let notice = if parent == from
            || parent
                .strip_prefix(from)
                .is_some_and(|rest| rest.starts_with('/'))
        {
            Some(match lang {
                Language::Ru => "Папку нельзя переместить внутрь неё самой.".to_owned(),
                Language::En => "A folder cannot be moved inside itself.".to_owned(),
            })
        } else if self.ws.snapshot.folders.iter().any(|f| f == &target)
            || self.ws.snapshot.folders.iter().any(|f| {
                f.strip_prefix(&format!("{target}/"))
                    .is_some_and(|rest| !rest.is_empty())
            })
        {
            Some(match lang {
                Language::Ru => {
                    format!("Папка «{target}» уже существует. Переименуйте одну из них.")
                }
                Language::En => {
                    format!("The folder “{target}” already exists. Rename one of them.")
                }
            })
        } else {
            None
        };
        if let Some(text) = notice {
            self.ws.notice = text;
            return;
        }
        if self.ws.send(Command::MoveFolder {
            path: from.into(),
            parent: parent.into(),
        }) {
            // The selection follows the moved subtree instead of pointing at a
            // path that no longer exists.
            let follow = |path: &str| -> String {
                if path == from || path.strip_prefix(from).is_some_and(|r| r.starts_with('/')) {
                    format!("{target}{}", &path[from.len()..])
                } else {
                    path.to_owned()
                }
            };
            let folder = follow(&self.folder);
            self.folder = folder;
            self.folded = self.folded.iter().map(|p| follow(p)).collect();
        }
    }
    /// Arrow keys walk exactly the rows drawn this frame. Moving selects the row
    /// like a click does and never connects; Right/Left expand or collapse a
    /// folder, and Left on an already collapsed row steps to its parent folder.
    fn tree_keys(&mut self, ui: &mut Ui, nav: &TreeNav) {
        let Some(index) = nav
            .iter()
            .position(|(id, ..)| ui.memory(|m| m.has_focus(*id)))
        else {
            return;
        };
        if !ui.memory(|m| m.is_above_modal_layer(ui.layer_id())) {
            return;
        }
        let press =
            |ui: &mut Ui, key: Key| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
        // egui moves keyboard focus geometrically on arrow keys; keep it here.
        let keep = |ui: &mut Ui, id: egui::Id| {
            ui.memory_mut(|m| {
                m.request_focus(id);
                m.move_focus(egui::FocusDirection::None);
            });
        };
        let row_id = nav[index].0;
        let filtered = !self.query.trim().is_empty();
        if let TreeItem::Folder(path) = &nav[index].2
            && !filtered
        {
            if press(ui, Key::ArrowRight) {
                self.folded.remove(path);
                keep(ui, row_id);
                return;
            }
            if press(ui, Key::ArrowLeft) && !self.folded.contains(path) {
                self.folded.insert(path.clone());
                keep(ui, row_id);
                return;
            }
        }
        let target = if press(ui, Key::ArrowDown) {
            Some((index + 1).min(nav.len() - 1))
        } else if press(ui, Key::ArrowUp) {
            Some(index.saturating_sub(1))
        } else if press(ui, Key::Home) {
            Some(0)
        } else if press(ui, Key::End) {
            Some(nav.len() - 1)
        } else if press(ui, Key::ArrowLeft) {
            tree_parent(nav, &nav[index].2)
        } else {
            None
        };
        let Some(target) = target.filter(|t| *t != index) else {
            return;
        };
        let (id, rect, item) = &nav[target];
        ui.scroll_to_rect_animation(
            *rect,
            Some(Align::Center),
            egui::style::ScrollAnimation::none(),
        );
        keep(ui, *id);
        match item {
            TreeItem::Folder(path) => {
                self.folder.clone_from(path);
                self.ws.unpick();
            }
            TreeItem::Profile { id, folder } => {
                self.folder.clone_from(folder);
                self.ws.pick(id);
            }
        }
    }
    fn folder_row(
        &mut self,
        ui: &mut Ui,
        path: &str,
        depth: usize,
        rows: &TreeRows<'_>,
        nav: &mut TreeNav,
    ) {
        let TreeRows {
            query,
            profiles,
            children,
            lang,
        } = *rows;
        if !query.is_empty()
            && !path.to_lowercase().contains(query)
            && !profiles.iter().any(|(group, rows)| {
                !rows.is_empty()
                    && (group == path
                        || group.strip_prefix(path).is_some_and(|s| s.starts_with('/')))
            })
        {
            return;
        }
        let expanded = !query.is_empty() || !self.folded.contains(path);
        ui.push_id(path, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.;
                if depth != 0 {
                    indent(ui, depth);
                }
                if square(
                    ui,
                    if expanded { "−" } else { "+" },
                    if expanded {
                        lang.text("Свернуть", "Collapse")
                    } else {
                        lang.text("Раскрыть", "Expand")
                    },
                    query.is_empty(),
                )
                .clicked()
                {
                    if expanded {
                        self.folded.insert(path.into());
                    } else {
                        self.folded.remove(path);
                    }
                }
                let name = path.rsplit('/').next().unwrap_or(path);
                let selected = self.folder == path && self.ws.selected.is_none();
                let response = tree_button(ui, format!("▱ {name}"), selected);
                response.dnd_set_drag_payload(DragNode::Folder(path.into()));
                nav.push((response.id, response.rect, TreeItem::Folder(path.into())));
                let editable = self.ws.ready && !self.ws.offline;
                response.context_menu(|ui| {
                    if ui
                        .add_enabled(
                            editable,
                            Button::new(lang.text("Новая папка внутри", "New folder inside")),
                        )
                        .clicked()
                    {
                        self.dialog = Some(Dialog::Folder(format!("{path}/")));
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            editable,
                            Button::new(lang.text("Переименовать…", "Rename…")),
                        )
                        .clicked()
                    {
                        self.dialog = Some(Dialog::RenameFolder {
                            path: path.into(),
                            name: name.into(),
                        });
                        ui.close();
                    }
                    // Copies the folder, its subfolders and connections beside the
                    // original under a free "… (copy)" name; the source is untouched.
                    if ui
                        .add_enabled(
                            editable,
                            Button::new(lang.text("Дублировать папку", "Duplicate folder")),
                        )
                        .clicked()
                    {
                        self.ws.send(Command::DuplicateFolder(path.into()));
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            editable,
                            Button::new(lang.text("Удалить папку…", "Delete folder…")),
                        )
                        .clicked()
                    {
                        self.dialog = Some(Dialog::DeleteFolder { path: path.into() });
                        ui.close();
                    }
                });
                if query.is_empty() && row_key(ui, &response, Key::Enter) {
                    if expanded {
                        self.folded.insert(path.into());
                    } else {
                        self.folded.remove(path);
                    }
                }
                if editable && row_key(ui, &response, Key::F2) {
                    self.dialog = Some(Dialog::RenameFolder {
                        path: path.into(),
                        name: name.into(),
                    });
                }
                if editable && row_key(ui, &response, Key::Delete) {
                    self.dialog = Some(Dialog::DeleteFolder { path: path.into() });
                }
                if response.clicked() || response.secondary_clicked() {
                    if response.clicked() {
                        response.request_focus();
                    }
                    self.folder = path.into();
                    self.ws.unpick();
                }
            })
        });
        if expanded {
            if let Some(folders) = children.get(path) {
                for child in folders {
                    self.folder_row(ui, child, depth + 1, rows, nav);
                }
            }
            if let Some(profiles) = profiles.get(path) {
                self.profile_group(ui, profiles, depth + 1, lang, nav);
            }
        }
    }
    fn profile_group(
        &mut self,
        ui: &mut Ui,
        indices: &[usize],
        depth: usize,
        lang: Language,
        nav: &mut TreeNav,
    ) {
        let selected = self.ws.selected.as_ref().and_then(|id| {
            indices
                .iter()
                .position(|&i| self.ws.snapshot.profiles[i].id == *id)
        });
        visible::rows(ui, indices.len(), selected, |ui, i| {
            let p = self.ws.snapshot.profiles[indices[i]].clone();
            self.profile_row(ui, &p, depth, lang, nav);
        });
    }
    fn profile_row(
        &mut self,
        ui: &mut Ui,
        p: &ProfileMeta,
        depth: usize,
        lang: Language,
        nav: &mut TreeNav,
    ) {
        use crate::forms::protocol_name;
        ui.push_id(&p.id, |ui| {
            // A row can be dragged onto a folder row (or the empty tree area)
            // to move the connection; a plain click still selects it.

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x=3.;
                if depth!=0 {indent(ui,depth);}
                ui.add_space(18.0);
                let target = format!(
                    "{} · {}@{}:{}",
                    protocol_name(p.protocol),
                    p.username,
                    p.host,
                    p.port
                );
                let is_selected = self.ws.selection.contains(&p.id);
                let response=ui.add(crate::session_icons::row(ui,p.icon,p.protocol,&p.name).selected(is_selected).frame_when_inactive(is_selected).sense(Sense::click_and_drag())).on_hover_text(target);
                response.dnd_set_drag_payload(DragNode::Profile(p.id.clone()));
                nav.push((
                    response.id,
                    response.rect,
                    TreeItem::Profile {
                        id: p.id.clone(),
                        folder: p.folder.clone(),
                    },
                ));
                let enter = response.enabled() && response.has_focus() && ui.input_mut(|input| {
                    let initial_press = input.events.iter().any(|event| matches!(event,
                        egui::Event::Key { key: Key::Enter, pressed: true, repeat: false, modifiers, .. }
                            if *modifiers == egui::Modifiers::NONE));
                    if initial_press { input.consume_key(egui::Modifiers::NONE, Key::Enter); }
                    initial_press
                });
                if response.double_clicked() || enter || response.clicked() {
                    response.request_focus();
                    self.folder.clone_from(&p.folder);
                    let mods = ui.input(|i| crate::state::ClickMods {
                        toggle: i.modifiers.command || i.modifiers.ctrl,
                        extend: i.modifiers.shift,
                    });
                    if (mods.toggle || mods.extend) && !response.double_clicked() && !enter {
                        // The full drawn row order is only known once the tree is
                        // laid out; resolve the range at the end of this frame.
                        self.pending_click = Some((p.id.clone(), mods));
                    } else {
                        self.pick_profile(&p.id, response.double_clicked() || enter);
                    }
                }
                response.context_menu(|ui| {
                    if ui
                        .add_enabled(
                            !self.ws.offline,
                            Button::new(lang.text("Подключить", "Connect")),
                        )
                        .clicked()
                    {
                        self.pick_profile(&p.id, true);
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            !self.ws.offline,
                            Button::new(lang.text("Редактировать", "Edit")),
                        )
                        .clicked()
                    {
                        self.dialog = Some(Dialog::Profile(ProfileForm::new(
                            Some(p.clone()),
                            String::new(),
                        )));
                        ui.close();
                    }
                    // A copy keeps its own saved password (re-bound inside the
                    // store) and lands under a free "… (copy)" name.
                    if ui
                        .add_enabled(
                            !self.ws.offline,
                            Button::new(lang.text("Дублировать", "Duplicate")),
                        )
                        .clicked()
                    {
                        self.ws.send(Command::DuplicateProfile(p.id.clone()));
                        ui.close();
                    }
                    // A template copies the settings, not the destination: the
                    // new profile starts with an empty name, host and password.
                    if ui
                        .add_enabled(
                            !self.ws.offline,
                            Button::new(lang.text("Создать по образцу", "New from template")),
                        )
                        .clicked()
                    {
                        self.dialog = Some(Dialog::Profile(ProfileForm::from_template(p)));
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            !self.ws.offline,
                            Button::new(lang.text("Удалить", "Delete")),
                        )
                        .clicked()
                    {
                        self.dialog = Some(Dialog::DeleteProfile {
                            id: p.id.clone(),
                            name: p.name.clone(),
                        });
                        ui.close();
                    }
                });
                // The same two keys the folder rows already honour work on a
                // connection row, including one the arrows just moved to.
                let editable = self.ws.ready && !self.ws.offline;
                if editable && row_key(ui, &response, Key::F2) {
                    self.dialog = Some(Dialog::Profile(ProfileForm::new(
                        Some(p.clone()),
                        String::new(),
                    )));
                }
                if editable && row_key(ui, &response, Key::Delete) {
                    self.dialog = Some(Dialog::DeleteProfile {
                        id: p.id.clone(),
                        name: p.name.clone(),
                    });
                }
            });
        });
    }
    fn sftp(&mut self, ui: &mut Ui, lang: Language) {
        let t = |a, b| lang.text(a, b);
        ui.add_space(4.0);
        ui.strong("SFTP");
        let Some(pane) = self
            .ws
            .active
            .filter(|id| self.ws.tab(*id).is_some_and(Tab::connected_ssh))
        else {
            ui.label(t(
                "Откройте подключённую SSH-сессию для просмотра файлов.",
                "Open a connected SSH session to browse its files.",
            ));
            return;
        };
        let Some(tab) = self.ws.tab_mut(pane) else {
            return;
        };
        let remote = &mut tab.sftp;
        let mut request = None;
        ui.horizontal(|ui| {
            if square(
                ui,
                "↑",
                t("Родительская папка", "Parent directory"),
                !remote.path.is_empty(),
            )
            .clicked()
            {
                request = Some(remote_parent(&remote.path));
            }
            let address = ui.add(
                egui::TextEdit::singleline(&mut remote.address)
                    .desired_width((ui.available_width() - 29.0).max(20.0)),
            );
            let refresh = square(
                ui,
                "↻",
                t("Открыть путь / обновить", "Open path / refresh"),
                true,
            )
            .clicked();
            if refresh || (address.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))) {
                request = Some(remote.address.clone());
            }
        });
        if remote.pending.is_some() {
            ui.small(t("Запрос каталога…", "Directory requested…"));
        }
        if !remote.list_error.is_empty() {
            crate::forms::warning(ui, &remote.list_error);
        }
        if !remote.message.is_empty() {
            ui.label(&remote.message);
        }
        let path = remote.path.clone();
        let enable_transfer =
            remote.pending.is_none() && remote.list_error.is_empty() && !path.is_empty();
        let mut transfer = None;
        let mut list = Listing::default();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(enable_transfer, raised(t("↑ Загрузить", "↑ Upload")))
                .clicked()
            {
                let dir = remote
                    .selection
                    .as_ref()
                    .map_or_else(|| path.clone(), |(d, _)| d.clone());
                transfer = Some((dir, None));
            }
            if ui
                .add_enabled(
                    enable_transfer && remote.selection.as_ref().is_some_and(|(_, n)| n.is_some()),
                    raised(t("↓ Скачать", "↓ Download")),
                )
                .clicked()
            {
                transfer = remote.selection.clone();
            }
            if ui
                .add_enabled(
                    enable_transfer && remote.selection.as_ref().is_some_and(|(_, n)| n.is_some()),
                    raised(t("Редактировать", "Edit text")),
                )
                .clicked()
                && let Some((dir, Some(name))) = &remote.selection
            {
                list.action = Some(FileAction::Edit(remote_join(dir, name)));
            }
        });
        ui.separator();
        ScrollArea::vertical()
            .id_salt(("sftp", pane))
            .show(ui, |ui| {
                file_rows(ui, remote, &path, &remote.entries, 0, lang, &mut list);
                if enable_transfer && remote.entries.is_empty() {
                    ui.small(t("Пустая папка", "Empty directory"));
                }
                if matches!(list.action, None | Some(FileAction::Select(..))) {
                    // Enter also counts as a click on a focused row, so it may
                    // already have produced a selection; opening replaces it.
                    if let Some(action) = file_keys(ui, remote, &list.nav) {
                        list.action = Some(action);
                    }
                }
            });
        match list.action {
            Some(FileAction::Select(dir, name)) => remote.selection = Some((dir, name)),
            Some(FileAction::Open(dir)) => request = Some(dir),
            Some(FileAction::Edit(path)) => self.ws.open_editor(pane, path),
            Some(FileAction::Toggle(dir, name)) => self.ws.toggle_branch(pane, dir, name),
            Some(FileAction::Delete(dir, name, is_dir)) => {
                self.dialog = Some(Dialog::DeleteRemote {
                    pane,
                    dir,
                    name,
                    is_dir,
                })
            }
            None => {}
        }
        if let Some(addr) = request {
            self.ws.list(pane, addr);
        }
        if let Some((dir, name)) = transfer.filter(|_| enable_transfer) {
            self.dialog = Some(Dialog::Transfer {
                pane,
                dir,
                name,
                local: crate::picker::Selection::default(),
            });
        }
        // Dropping files from Explorer targets the folder row under the pointer,
        // not the directory currently listed. An upload never replaces an entry.
        let pointer = ui.ctx().pointer_latest_pos();
        let hit = pointer.and_then(|p| {
            list.targets
                .iter()
                .rev()
                .find(|(r, _)| r.contains(p))
                .map(|(r, d)| (*r, d.clone()))
        });
        if ui.ctx().input(|i| !i.raw.hovered_files.is_empty())
            && let Some((rect, dir)) = &hit
        {
            let color = ui.visuals().selection.stroke.color;
            ui.painter()
                .rect_stroke(*rect, 3.0, Stroke::new(1.5, color), StrokeKind::Inside);
            ui.painter().text(
                rect.left_bottom(),
                Align2::LEFT_TOP,
                format!("↓ {dir}"),
                FontId::proportional(12.0),
                color,
            );
        }
        if enable_transfer {
            let dropped: Vec<std::path::PathBuf> = ui.ctx().input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .filter_map(|f| f.path.clone())
                    .collect()
            });
            if !dropped.is_empty() {
                let dir = drop_dir(&list.targets, pointer, &path);
                for local in dropped {
                    if !local.is_file() {
                        continue;
                    }
                    if !self.ws.send(Command::Upload {
                        pane,
                        dir: dir.clone(),
                        local,
                    }) {
                        break;
                    }
                }
            }
        }
    }
}
#[derive(Default)]
struct Listing {
    action: Option<FileAction>,
    targets: Vec<(Rect, String)>,
    nav: Vec<(egui::Id, Rect, FileRow)>,
}
/// One rendered listing row, in display order.
enum FileRow {
    Dir { parent: String, name: String },
    File { dir: String, name: String },
}
/// Keyboard movement inside the SFTP listing: arrows select the neighbouring
/// row, Right/Left expand or collapse a folder (or step to its parent), Enter
/// opens a folder or the text editor. No key, no command.
fn file_keys(
    ui: &mut Ui,
    tree: &mut crate::state::Sftp,
    nav: &[(egui::Id, Rect, FileRow)],
) -> Option<FileAction> {
    let index = nav
        .iter()
        .position(|(id, ..)| ui.memory(|m| m.has_focus(*id)))?;
    if !ui.memory(|m| m.is_above_modal_layer(ui.layer_id())) {
        return None;
    }
    let press = |ui: &mut Ui, key: Key| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
    // egui moves keyboard focus geometrically on arrow keys; keep it on the row.
    let keep = |ui: &mut Ui, id: egui::Id| {
        ui.memory_mut(|m| {
            m.request_focus(id);
            m.move_focus(egui::FocusDirection::None);
        });
    };
    let row_id = nav[index].0;
    if let FileRow::Dir { parent, name } = &nav[index].2 {
        let child = remote_join(parent, name);
        if press(ui, Key::ArrowRight) {
            keep(ui, row_id);
            return (!tree.branches.contains_key(&child))
                .then(|| FileAction::Toggle(parent.clone(), name.clone()));
        }
        if press(ui, Key::ArrowLeft) && tree.branches.contains_key(&child) {
            keep(ui, row_id);
            return Some(FileAction::Toggle(parent.clone(), name.clone()));
        }
    }
    let target = if press(ui, Key::ArrowDown) {
        Some((index + 1).min(nav.len() - 1))
    } else if press(ui, Key::ArrowUp) {
        Some(index.saturating_sub(1))
    } else if press(ui, Key::Home) {
        Some(0)
    } else if press(ui, Key::End) {
        Some(nav.len() - 1)
    } else if press(ui, Key::ArrowLeft) {
        file_parent(nav, &nav[index].2)
    } else {
        None
    };
    if let Some(target) = target.filter(|t| *t != index) {
        let (id, rect, row) = &nav[target];
        ui.scroll_to_rect(*rect, Some(Align::Center));
        keep(ui, *id);
        tree.selection = Some(match row {
            FileRow::Dir { parent, name } => (remote_join(parent, name), None),
            FileRow::File { dir, name } => (dir.clone(), Some(name.clone())),
        });
        return None;
    }
    if !press(ui, Key::Enter) {
        return None;
    }
    Some(match &nav[index].2 {
        FileRow::Dir { parent, name } => FileAction::Open(remote_join(parent, name)),
        FileRow::File { dir, name } => FileAction::Edit(remote_join(dir, name)),
    })
}
/// The row a Left arrow steps to inside the listing: the folder that holds it.
fn file_parent(nav: &[(egui::Id, Rect, FileRow)], item: &FileRow) -> Option<usize> {
    let wanted = match item {
        FileRow::Dir { parent, .. } => parent.clone(),
        FileRow::File { dir, .. } => dir.clone(),
    };
    nav.iter().position(|(_, _, row)| match row {
        FileRow::Dir { parent, name } => remote_join(parent, name) == wanted,
        FileRow::File { .. } => false,
    })
}
enum FileAction {
    Toggle(String, String),
    Select(String, Option<String>),
    Open(String),
    Edit(String),
    Delete(String, String, bool),
}
fn file_rows(
    ui: &mut Ui,
    tree: &crate::state::Sftp,
    parent: &str,
    entries: &[portico_model::Entry],
    depth: usize,
    lang: Language,
    list: &mut Listing,
) {
    let t = |a, b| lang.text(a, b);
    for e in entries.iter().filter(|e| remote_basename(&e.name)) {
        let child = remote_join(parent, &e.name);
        let expanded = e.is_dir && tree.branches.contains_key(&child);
        let loading = tree
            .branch_pending
            .as_ref()
            .is_some_and(|(_, p, _)| p == &child);
        let row = ui.push_id((&child, e.is_dir), |ui| {
            ui.horizontal(|ui| {
                indent(ui, depth);
                if e.is_dir {
                    let tip = if loading {
                        t("Отменить раскрытие", "Cancel expansion")
                    } else if expanded {
                        t("Свернуть папку", "Collapse folder")
                    } else {
                        t("Раскрыть папку", "Expand folder")
                    };
                    if square(
                        ui,
                        if loading {
                            "…"
                        } else if expanded {
                            "−"
                        } else {
                            "+"
                        },
                        tip,
                        expanded || loading || tree.room_for_branch(depth),
                    )
                    .clicked()
                    {
                        list.action = Some(FileAction::Toggle(parent.into(), e.name.clone()));
                    }
                }
                let selected = tree.selection.as_ref().is_some_and(|(d, n)| {
                    if e.is_dir {
                        n.is_none() && d == &child
                    } else {
                        d == parent && n.as_deref() == Some(e.name.as_str())
                    }
                });
                let label = if e.is_dir {
                    format!("▱ {}", e.name)
                } else {
                    format!(
                        "{}  ·  {}",
                        e.name,
                        e.size.map_or_else(|| "—".into(), |n| format!("{n} B"))
                    )
                };
                let r = ui.selectable_label(selected, label);
                list.nav.push((
                    r.id,
                    r.rect,
                    if e.is_dir {
                        FileRow::Dir {
                            parent: parent.into(),
                            name: e.name.clone(),
                        }
                    } else {
                        FileRow::File {
                            dir: parent.into(),
                            name: e.name.clone(),
                        }
                    },
                ));
                let remove = || FileAction::Delete(parent.into(), e.name.clone(), e.is_dir);
                r.context_menu(|ui| {
                    if ui
                        .button(if e.is_dir {
                            t("Открыть папку", "Open folder")
                        } else {
                            t("Редактировать", "Edit")
                        })
                        .clicked()
                    {
                        list.action = Some(if e.is_dir {
                            FileAction::Open(child.clone())
                        } else {
                            FileAction::Edit(child.clone())
                        });
                        ui.close();
                    }
                    if ui.button(t("Удалить…", "Delete…")).clicked() {
                        list.action = Some(remove());
                        ui.close();
                    }
                });
                if row_key(ui, &r, Key::Delete) {
                    list.action = Some(remove());
                } else if r.double_clicked() {
                    list.action = Some(if e.is_dir {
                        FileAction::Open(child.clone())
                    } else {
                        FileAction::Edit(child.clone())
                    });
                } else if r.clicked() {
                    r.request_focus();
                    list.action = Some(if e.is_dir {
                        FileAction::Select(child.clone(), None)
                    } else {
                        FileAction::Select(parent.into(), Some(e.name.clone()))
                    });
                }
                // Deleting stays an explicit two-step action: this button only
                // asks for confirmation; nothing leaves the client here.
                if ui
                    .small_button("×")
                    .on_hover_text(format!("{} {}", t("Удалить", "Delete"), e.name))
                    .clicked()
                {
                    list.action = Some(FileAction::Delete(parent.into(), e.name.clone(), e.is_dir));
                }
            })
        });
        if e.is_dir {
            list.targets.push((row.response.rect, child.clone()));
        }
        if let Some(children) = tree.branches.get(&child).filter(|_| expanded) {
            if children.is_empty() {
                ui.horizontal(|ui| {
                    indent(ui, depth + 1);
                    ui.small(t("Пустая папка", "Empty directory"));
                });
            } else {
                file_rows(ui, tree, &child, children, depth + 1, lang, list);
            }
        }
    }
}
struct TreeRows<'a> {
    query: &'a str,
    profiles: &'a BTreeMap<String, Vec<usize>>,
    children: &'a BTreeMap<String, Vec<String>>,
    lang: Language,
}
fn indent(ui: &mut Ui, depth: usize) {
    ui.add_space((depth.min(12) * 10) as f32);
}
fn row_key(ui: &mut Ui, r: &egui::Response, key: Key) -> bool {
    r.enabled() && r.has_focus() && ui.memory(|m|m.is_above_modal_layer(ui.layer_id())) && ui.input_mut(|i|{let pressed=i.events.iter().any(|e|matches!(e,egui::Event::Key{key:k,pressed:true,repeat:false,modifiers,..} if *k==key && *modifiers==egui::Modifiers::NONE));if pressed {i.consume_key(egui::Modifiers::NONE,key);}pressed})
}
fn tree_button(ui: &mut Ui, label: String, selected: bool) -> egui::Response {
    ui.add_sized(
        [ui.available_width().max(18.0), 24.0],
        Button::new((label, egui::Atom::grow()))
            .selected(selected)
            .frame(false)
            .truncate()
            // A folder row can be dragged onto another folder (or the empty area)
            // exactly like a connection row; a plain click still only selects.
            .sense(Sense::click_and_drag()),
    )
}
fn square(ui: &mut Ui, label: &str, tip: &str, enabled: bool) -> egui::Response {
    ui.add_enabled(
        enabled,
        Button::new(label)
            .min_size([17.0, 17.0].into())
            .corner_radius(0),
    )
    .on_hover_text(tip)
}
fn folder_paths(folders: &[String], profiles: &[ProfileMeta]) -> (HashSet<String>, Vec<String>) {
    let mut paths = HashSet::new();
    for path in folders
        .iter()
        .map(String::as_str)
        .chain(profiles.iter().map(|p| p.folder.as_str()))
    {
        let mut partial = String::new();
        for part in path.split('/').filter(|x| !x.is_empty()).take(32) {
            if !partial.is_empty() {
                partial.push('/');
            }
            partial.push_str(part);
            paths.insert(partial.clone());
        }
    }
    let mut roots = paths
        .iter()
        .filter(|p| !p.contains('/'))
        .cloned()
        .collect::<Vec<_>>();
    roots.sort();
    (paths, roots)
}
/// Number of stored sessions and folders inside `path` (the folder itself counts).
pub(super) fn folder_usage(
    folders: &[String],
    profiles: &[ProfileMeta],
    path: &str,
) -> (usize, usize) {
    let (paths, _) = folder_paths(folders, profiles);
    (
        profiles
            .iter()
            .filter(|p| folder_within(&p.folder, path))
            .count(),
        paths.iter().filter(|p| folder_within(p, path)).count(),
    )
}
/// `path` equals `parent` or lies below it; both are `/`-joined, no trailing slash.
pub(super) fn folder_within(path: &str, parent: &str) -> bool {
    path == parent
        || path
            .strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with('/'))
}
/// Where the selection moves when `from` is renamed to its last segment `name`.
pub(super) fn folder_after_rename(path: &str, from: &str, name: &str) -> String {
    if !folder_within(path, from) {
        return path.into();
    }
    let parent = from.rsplit_once('/').map_or("", |(p, _)| p);
    let to = if parent.is_empty() {
        name.into()
    } else {
        format!("{parent}/{name}")
    };
    format!("{to}{}", &path[from.len()..])
}
/// Where the selection moves when the `gone` subtree is deleted: to its parent.
pub(super) fn folder_after_delete(path: &str, gone: &str) -> String {
    if !folder_within(path, gone) {
        return path.into();
    }
    gone.rsplit_once('/')
        .map_or_else(String::new, |(p, _)| p.into())
}
fn remote_basename(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}
pub(super) fn remote_join(path: &str, name: &str) -> String {
    format!("{}/{name}", path.trim_end_matches('/'))
}
fn remote_parent(path: &str) -> String {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) => "/".into(),
        Some((p, _)) => p.into(),
        None if path.starts_with('/') => "/".into(),
        None => "..".into(),
    }
}
/// Where a drop lands: the innermost folder row under the pointer, else the
/// directory the listing currently shows. A row drawn on top (nested branch)
/// wins over the row drawn before it.
pub(super) fn drop_dir(targets: &[(Rect, String)], pointer: Option<Pos2>, listed: &str) -> String {
    pointer
        .and_then(|p| {
            targets
                .iter()
                .rev()
                .find(|(r, _)| r.contains(p))
                .map(|(_, d)| d.clone())
        })
        .unwrap_or_else(|| listed.to_owned())
}

/// The row a Left arrow steps to: the folder that contains `item`.
fn tree_parent(nav: &TreeNav, item: &TreeItem) -> Option<usize> {
    let parent = match item {
        TreeItem::Folder(path) => path.rsplit_once('/').map(|(p, _)| p.to_owned())?,
        TreeItem::Profile { folder, .. } if !folder.is_empty() => folder.clone(),
        TreeItem::Profile { .. } => return None,
    };
    nav.iter()
        .position(|(_, _, row)| matches!(row, TreeItem::Folder(p) if p == &parent))
}
