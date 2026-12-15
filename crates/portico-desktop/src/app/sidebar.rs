use super::*;
mod drag;
mod index;
use crate::state::{compact_size, progress_label};
use eframe::egui::{Align, Align2, FontId, Pos2, Rect, StrokeKind};
pub(super) use index::TreeIndex;
use portico_model::{TransferKind, TransferState};

/// Bound the displayed suffix without changing the path used by the transfer.
fn sync_tail(path: &str, limit: usize) -> String {
    let (mut text, suffix) = match path.char_indices().rev().nth(limit) {
        Some((i, c)) => (String::from("…"), &path[i + c.len_utf8()..]),
        None => (String::new(), path),
    };
    text.extend(suffix.chars().map(|c| {
        if c.is_control() || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            char::REPLACEMENT_CHARACTER
        } else {
            c
        }
    }));
    text
}

/// Drag payload for moving a saved connection or a whole folder in the tree,
/// and for pulling one remote file down into the local folder pane.
#[derive(Clone)]
pub(super) enum DragNode {
    Profile(String),
    Folder(String),
    /// A file row of the remote listing: pulling it to the local pane proposes
    /// a download, and the transfer dialog still asks before anything is sent.
    RemoteFile {
        pane: PaneId,
        root: String,
        folder: std::path::PathBuf,
        dir: String,
        name: String,
    },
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
    fn group_menu(&mut self, ui: &mut Ui, lang: Language) {
        use crate::forms::protocol_name;
        let t = |a, b| lang.text(a, b);
        let groups = &self.ws.snapshot.dynamic_groups;
        if self
            .active_group
            .as_ref()
            .is_some_and(|g| !groups.contains(g))
        {
            self.active_group = None;
        }
        let mut remove = None;
        ui.menu_button(t("Группы", "Groups"), |ui| {
            if ui.button(t("Без группы", "No group filter")).clicked() {
                self.active_group = None;
                ui.close();
            }
            ScrollArea::vertical().max_height(180.).show(ui, |ui| {
                for g in groups {
                    let label = format!("{} · {} #{}", g.name, protocol_name(g.protocol), g.tag);
                    if ui
                        .selectable_label(self.active_group.as_ref() == Some(g), label)
                        .clicked()
                    {
                        self.active_group = Some(g.clone());
                        ui.close();
                    }
                }
            });
            ui.separator();
            if ui
                .add_enabled(
                    groups.len() < portico_model::DynamicGroup::LIMIT && self.group_draft.is_none(),
                    Button::new(t("Создать группу", "Create group")),
                )
                .clicked()
            {
                self.group_draft = Some(Default::default());
                ui.close();
            }
            if let Some(g) = &self.active_group
                && ui
                    .button(t("Удалить группу", "Delete group"))
                    .on_hover_text(t(
                        "Подключения останутся в книге",
                        "Keep all saved sessions",
                    ))
                    .clicked()
            {
                remove = Some(g.clone());
                ui.close();
            }
        });
        if let Some(group) = remove {
            self.ws.send(Command::RemoveDynamicGroup(group));
        }
    }

    fn group_form(&mut self, ui: &mut Ui, lang: Language) {
        let t = |a, b| lang.text(a, b);
        if let Some(g) = &self.active_group {
            ui.label(format!(
                "{} · {} #{}",
                g.name,
                crate::forms::protocol_name(g.protocol),
                g.tag
            ));
        }
        let Some(draft) = &mut self.group_draft else {
            return;
        };
        ui.label(t("Имя группы", "Group name"));
        ui.add(
            egui::TextEdit::singleline(&mut draft.name)
                .id_salt("group-name")
                .desired_width(f32::INFINITY)
                .char_limit(48),
        );
        ui.label(t("Метка", "Tag"));
        ui.add(
            egui::TextEdit::singleline(&mut draft.tag)
                .id_salt("group-tag")
                .desired_width(f32::INFINITY),
        );
        ui.horizontal_wrapped(|ui| {
            for protocol in [Protocol::Ssh, Protocol::Rdp, Protocol::Telnet] {
                ui.selectable_value(
                    &mut draft.protocol,
                    protocol,
                    crate::forms::protocol_name(protocol),
                );
            }
        });
        let group = portico_model::DynamicGroup {
            name: draft.name.trim().to_owned(),
            tag: draft
                .tag
                .trim()
                .trim_start_matches('#')
                .trim_start()
                .to_lowercase(),
            protocol: draft.protocol,
        };
        let valid = group.can_add_to(&self.ws.snapshot.dynamic_groups);
        if !valid && !group.name.is_empty() && !group.tag.is_empty() {
            ui.label(t(
                "Нужно уникальное имя и метка до 24 знаков",
                "Use a unique name and a tag up to 24 characters",
            ));
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(valid, Button::new(t("Сохранить группу", "Save group")))
                .clicked()
                && self.ws.send(Command::AddDynamicGroup(group))
                || ui.button(t("Отмена", "Cancel")).clicked()
            {
                self.group_draft = None;
            }
        });
    }

    fn tree(&mut self, ui: &mut Ui, lang: Language, p: Palette) {
        let t = |a, b| lang.text(a, b);
        ui.add_space(4.0);
        let heading = ui
            .horizontal_wrapped(|ui| {
                let rect = ui.strong(t("Сессии пользователя", "User sessions")).rect;
                ui.toggle_value(&mut self.favorites_only, t("Избранное", "Favorites"))
                    .on_hover_text(t(
                        "Только избранные. Добавить через меню подключения",
                        "Show favorites only. Add from the session menu",
                    ));
                self.group_menu(ui, lang);
                rect
            })
            .inner;
        self.group_form(ui, lang);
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
            &self.ws.snapshot,
            query,
            self.favorites_only.then_some(&self.ws.snapshot.favorites),
            self.active_group.as_ref(),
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
        let press = |ui: &mut Ui, key: Key| consume_plain_key(ui, key, true);
        // egui moves keyboard focus geometrically on arrow keys; keep it here.
        let keep = |ui: &mut Ui, id: egui::Id| {
            ui.memory_mut(|m| {
                m.request_focus(id);
                m.move_focus(egui::FocusDirection::None);
            });
        };
        let row_id = nav[index].0;
        let filtered =
            self.favorites_only || self.active_group.is_some() || !self.query.trim().is_empty();
        if let TreeItem::Folder(path) = &nav[index].2
            && !filtered
        {
            if press(ui, Key::ArrowRight) {
                self.folded.remove(path);
                keep(ui, row_id);
                return;
            }
            if !self.folded.contains(path) && press(ui, Key::ArrowLeft) {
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
        let filtered = self.favorites_only || self.active_group.is_some() || !query.is_empty();
        let expanded = filtered || !self.folded.contains(path);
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
                    !filtered,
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
                    if ui
                        .add_enabled(
                            editable,
                            Button::new(lang.text("Метки папки…", "Folder tags…")),
                        )
                        .clicked()
                    {
                        let tags = self.ws.snapshot.folder_tags.get(path);
                        self.dialog = Some(Dialog::FolderTags {
                            path: path.into(),
                            text: tags.map(|t| t.join(", ")).unwrap_or_default(),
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
                if !filtered && row_key(ui, &response, Key::Enter) {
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
                if self.ws.snapshot.favorites.contains(&p.id) {
                    ui.painter().text(
                        response.rect.left_center() - egui::vec2(10.0, 0.0),
                        egui::Align2::CENTER_CENTER,
                        "★",
                        egui::FontId::proportional(14.0),
                        ui.visuals().text_color(),
                    );
                }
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
                    let favorite = self.ws.snapshot.favorites.contains(&p.id);
                    let action = if favorite {
                        lang.text("Убрать из избранного", "Remove from favorites")
                    } else {
                        lang.text("В избранное", "Add to favorites")
                    };
                    if ui
                        .add_enabled(self.ws.ready && !self.ws.offline, Button::new(action))
                        .clicked()
                    {
                        self.ws.send(Command::SetFavorite {
                            id: p.id.clone(),
                            enabled: !favorite,
                        });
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
        let mut pull: Option<(String, String, std::path::PathBuf)> = None;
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
            if address.changed() {
                remote.edit_address();
                request = None;
            }
            let refresh = square(
                ui,
                "↻",
                t("Открыть путь / обновить", "Open path / refresh"),
                true,
            )
            .clicked();
            if refresh || (address.lost_focus() && fresh_plain_key(ui, Key::Enter)) {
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
        let enable_transfer = remote.listing_ready();
        let mut transfer = None;
        #[cfg(windows)]
        let mut prepare = false;
        let mut cancel = None;
        let mut pause = None;
        let mut list = Listing {
            pane,
            ..Default::default()
        };
        let mut compare = None;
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
        #[cfg(windows)]
        if let Some(export) = &mut remote.export {
            if !export.show(
                ui,
                lang,
                &remote.transfers,
                &mut cancel,
                &mut remote.message,
            ) {
                remote.export = None;
            }
        } else {
            // Keep the row and its widget id stable when a file becomes
            // selected. Inserting a control on selection steals list focus.
            let can_prepare = enable_transfer
                && remote
                    .selection
                    .as_ref()
                    .is_some_and(|(_, name)| name.is_some());
            prepare = ui.add_enabled(can_prepare, raised(t("Для Проводника", "Prepare for Explorer")))
                .on_hover_text(t("Скачать временную копию, затем перетащить её в Проводник. Оригинал останется на сервере.", "Download a temporary copy, then drag it to Explorer. The original stays on the server."))
                .clicked();
        }
        // Rows come only from lane events: the button asks for a cancel and the
        // row changes when the lane confirms it, never optimistically.
        if !remote.transfers.is_empty() {
            ui.separator();
            ui.small(t("Передачи", "Transfers"));
            let max_height = (ui.available_height() * 0.32).clamp(44.0, 148.0);
            ScrollArea::vertical()
                .id_salt(("transfers", pane))
                .max_height(max_height)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for row in &remote.transfers {
                        ui.push_id(row.id, |ui| {
                            ui.horizontal(|ui| {
                                let arrow = match row.kind {
                                    TransferKind::Upload => "↑",
                                    TransferKind::Download => "↓",
                                };
                                let state = match row.state {
                                    TransferState::Queued => t("в очереди", "queued"),
                                    TransferState::Running => t("идёт", "running"),
                                    TransferState::Paused => t("пауза", "paused"),
                                    TransferState::Done => t("готово", "done"),
                                    TransferState::Failed => t("ошибка", "failed"),
                                    TransferState::Cancelled => t("отменено", "cancelled"),
                                    TransferState::Unconfirmed => t("проверьте файл", "check file"),
                                };
                                // Reserve space for the action before truncating a long name.
                                if matches!(
                                    row.state,
                                    TransferState::Running | TransferState::Paused
                                ) {
                                    let held = row.state == TransferState::Paused;
                                    let label = if held {
                                        t("Далее", "Resume")
                                    } else {
                                        t("Пауза", "Pause")
                                    };
                                    let hint = if held {
                                        t("Продолжить передачу", "Resume this transfer")
                                    } else {
                                        t(
                                            "Приостановить после текущего блока",
                                            "Pause after the current chunk",
                                        )
                                    };
                                    if ui.small_button(label).on_hover_text(hint).clicked() {
                                        pause = Some((row.id, !held));
                                    }
                                }
                                if row.state.active()
                                    && ui
                                        .small_button(t("Отменить", "Cancel"))
                                        .on_hover_text(t(
                                            "Остановить эту передачу",
                                            "Stop this transfer",
                                        ))
                                        .clicked()
                                {
                                    cancel = Some(row.id);
                                }
                                ui.add(
                                    egui::Label::new(format!("{arrow} {state} · {}", row.name))
                                        .truncate(),
                                )
                                .on_hover_text(&row.name);
                            });
                            // Bytes, rate and time left under the row; the
                            // pane only shows what the transport reported.
                            if let Some(progress) = &row.progress {
                                ui.small(progress_label(progress, row.state, lang));
                            }
                        });
                    }
                });
        }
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
        ui.separator();
        let local_zone_top = ui.cursor().top();
        ui.strong(t("Локальная папка", "Local folder"));
        {
            let local = &mut remote.local;
            let mut edited = false;
            let mut read = false;
            let mut up = false;
            ui.horizontal(|ui| {
                if square(
                    ui,
                    "↑",
                    t("Родительская папка", "Parent directory"),
                    local.folder.is_some(),
                )
                .clicked()
                {
                    up = true;
                }
                let field = ui.add(
                    egui::TextEdit::singleline(&mut local.address)
                        .hint_text(t("Абсолютный путь к папке", "Absolute folder path"))
                        .desired_width((ui.available_width() - 29.0).max(20.0)),
                );
                edited = field.changed();
                if edited {
                    local.clear_listing();
                }
                let refresh = square(
                    ui,
                    "↻",
                    t("Открыть папку / обновить", "Open folder / refresh"),
                    true,
                )
                .clicked();
                if refresh || (field.lost_focus() && fresh_plain_key(ui, Key::Enter)) {
                    read = true;
                }
            });
            if up {
                local.up(lang);
            }
            if read {
                local.refresh(lang);
            }
            if !local.error.is_empty() {
                crate::forms::warning(ui, &local.error);
            } else if local.folder.is_none() {
                ui.small(t(
                    "Введите путь к папке и нажмите Enter.",
                    "Type a folder path and press Enter.",
                ));
            }
            if local.truncated {
                ui.small(t(
                    "Показаны первые 4096 записей.",
                    "Only the first 4096 entries are shown.",
                ));
            }
            if local.skipped > 0 {
                ui.small(format!(
                    "{}: {}",
                    t("Пропущено записей", "Skipped entries"),
                    local.skipped
                ));
            }
            // Rows are read once per folder; a click only selects, so a slow
            // disk is never touched by moving the pointer.
            let mut pick = None;
            let mut enter = None;
            if local.folder.is_some() {
                let max_height = (ui.available_height() * 0.35).clamp(56.0, 200.0);
                ScrollArea::vertical()
                    .id_salt(("local", pane))
                    .max_height(max_height)
                    .show(ui, |ui| {
                        for entry in &local.entries {
                            let label = match entry.size {
                                Some(bytes) => {
                                    format!("{}  ·  {}", entry.name, compact_size(bytes, lang))
                                }
                                None => entry.name.clone(),
                            };
                            let mut text = egui::RichText::new(label);
                            if entry.is_dir {
                                text = text.strong();
                            }
                            if entry.is_link {
                                text = text.italics();
                            }
                            let shown = ui.selectable_label(
                                local.selected.as_deref() == Some(entry.name.as_str()),
                                text,
                            );
                            if shown.clicked() {
                                pick = Some(entry.name.clone());
                            }
                            if shown.double_clicked() && entry.is_dir && !entry.is_link {
                                enter = Some(entry.name.clone());
                            }
                        }
                        if local.entries.is_empty() && local.error.is_empty() {
                            ui.small(t("Пустая папка", "Empty folder"));
                        }
                    });
            }
            if let Some(name) = pick {
                local.select(&name);
            }
            if let Some(name) = enter.as_deref()
                && let Some(folder) = local.folder.as_deref()
                && let Some(target) = crate::state::local_child(folder, name)
            {
                local.open(&target.to_string_lossy(), lang);
            }
            // A refresh can change the contents even at the same path. A
            // failed read must not leave the previous folder's offers active.
            if edited || up || read || enter.is_some() {
                remote.invalidate_comparison();
            }
        }
        // Pulling a file row down: the local folder pane is the drop target and
        // only proposes the destination. The transfer dialog still asks, so a
        // released drag never sends bytes by itself.
        let zone_rect = Rect::from_min_max(
            egui::pos2(ui.min_rect().left(), local_zone_top),
            egui::pos2(ui.max_rect().right(), ui.cursor().top()),
        );
        let zone = ui.interact(
            zone_rect,
            ui.id().with(("sftp-local-drop", pane)),
            Sense::hover(),
        );
        // The drag can outlive a tab switch, navigation or branch collapse.
        // Match a file in this frame's tree, not the current selection.
        if enable_transfer
            && ui.is_enabled()
            && self.dialog.is_none()
            && request.is_none()
            && list.action.is_none()
            && let Some(DragNode::RemoteFile {
                pane: source,
                root,
                folder,
                dir,
                name,
            }) = zone.dnd_hover_payload::<DragNode>().as_deref()
            && *source == pane
            && root == &path
            && remote.local.folder.as_ref() == Some(folder)
            && list.nav.iter().any(|(_, _, row)| {
                matches!(row,
                FileRow::File { dir: d, name: n } if d == dir && n == name)
            })
        {
            ui.painter().rect_stroke(
                zone_rect,
                3.0,
                Stroke::new(1.5, ui.visuals().selection.stroke.color),
                StrokeKind::Inside,
            );
            if zone.dnd_release_payload::<DragNode>().is_some()
                && let Some(target) = remote.local.save_target(name)
            {
                pull = Some((dir.clone(), name.clone(), target));
            }
        }
        // Read-only comparison of the remote folder with the local one. The
        // button is the only way to start it; the result stays visible until
        // either folder changes, so a shown conflict never disappears on its own.
        ui.separator();
        {
            let local_folder = remote.local.folder.clone();
            let mut start = false;
            ui.horizontal(|ui| {
                let ready = local_folder.is_some() && remote.comparison_ready() && enable_transfer;
                start = ui
                    .add_enabled(ready, raised(t("⇄ Сравнить", "⇄ Compare")))
                    .on_hover_text(t(
                        "Сравнить удалённый каталог с локальной папкой. Только чтение: ничего не копируется и не удаляется.",
                        "Compare the remote directory with the local folder. Read only: nothing is copied or deleted.",
                    ))
                    .clicked();
                if remote.compare_pending.is_some() {
                    ui.small(t("Сравнение…", "Comparing…"));
                } else if let Some(view) = &remote.compare {
                    ui.small(format!(
                        "{}: {} · {}: {}",
                        t("конфликтов", "conflicts"),
                        view.conflicts(),
                        t("пропущено", "skipped"),
                        view.skipped
                    ));
                }
            });
            if start && let Some(folder) = local_folder {
                compare = Some(folder);
            }
        }
        // Confirmed synchronisation: the only names that can be offered are the
        // ones a finished comparison reported as existing only locally. The
        // dialog still lists every name, so a click never sends anything.
        if remote.sync_pending.is_some() {
            if let Some((target, count)) = &remote.sync_target {
                ui.small(format!(
                    "{} {count} → {}",
                    t("Синхр.", "Sync"),
                    sync_tail(target, 12)
                ))
                .on_hover_ui(|ui| {
                    ui.label(format!(
                        "{}: {count}",
                        t("Выбрано элементов", "Selected items")
                    ));
                    ui.label(sync_tail(target, 256));
                });
            } else {
                ui.small(t("Синхронизация…", "Synchronising…"));
            }
        } else if let Some(view) = &remote.compare {
            let offered = view
                .lines
                .iter()
                .filter(|l| l.verdict == portico_model::compare::Verdict::OnlyLocal);
            let count = offered.clone().count();
            if count > 0 {
                let mut open = false;
                ui.horizontal(|ui| {
                    open = ui
                        .add_enabled(
                            remote.sync_offer(view.request).is_some(),
                            raised(t("⇧ Отправить локальные…", "⇧ Send local…")),
                        )
                        .on_hover_text(t(
                            "Отправить выбранные имена на сервер. Существующие записи не перезаписываются и не удаляются; имя, появившееся на сервере после сравнения, будет отклонено.",
                            "Send the chosen names to the server. Existing entries are neither replaced nor deleted; a name the server gained after the comparison is refused.",
                        ))
                        .clicked();
                    ui.small(format!("{}: {count}", t("только локально", "only local")));
                });
                if open {
                    self.dialog = Some(Dialog::Sync {
                        pane,
                        comparison: view.request,
                        path: view.path.clone(),
                        local: std::path::PathBuf::from(view.local.clone()),
                        rows: offered.map(|line| (line.name.clone(), true)).collect(),
                    });
                }
            }
        }
        if let Some(view) = &mut remote.compare {
            let mut only = view.only_conflicts;
            ui.checkbox(&mut only, t("Только конфликты", "Only conflicts"));
            view.only_conflicts = only;
            let unknown = view.count(portico_model::compare::Verdict::Unverifiable);
            ui.small(format!(
                "{} {} · {} {} · {} {} · {} {}",
                t("Только локально", "Only local"),
                view.count(portico_model::compare::Verdict::OnlyLocal),
                t("только на сервере", "only remote"),
                view.count(portico_model::compare::Verdict::OnlyRemote),
                t("совпало по метаданным", "metadata equal"),
                view.count(portico_model::compare::Verdict::Same),
                t("не проверить", "unverifiable"),
                unknown,
            ));
            if unknown > 0 || view.skipped > 0 {
                ui.small(t(
                    "Сравнение неполное: часть имён пропущена или не проверена. Байты не сверялись.",
                    "Incomplete comparison: some names were skipped or could not be checked. Bytes were not compared.",
                ));
            } else if view.conflicts() == 0 {
                ui.small(t(
                    "Конфликтов нет. «Совпало» значит «совпали метаданные», байты не сверялись.",
                    "No conflicts. \"Metadata equal\" does not mean the bytes were compared.",
                ));
            }
            let max_height = (ui.available_height() * 0.35).clamp(56.0, 200.0);
            ScrollArea::vertical()
                .id_salt(("compare", pane))
                .max_height(max_height)
                .show(ui, |ui| {
                    for line in view.visible() {
                        let mut label = format!("{}  {}", line.verdict.badge(), line.name);
                        if line.verdict == portico_model::compare::Verdict::SizeDiffers {
                            let size = |v: Option<u64>| {
                                v.map_or_else(
                                    || t("неизвестно", "unknown").to_owned(),
                                    |b| compact_size(b, lang),
                                )
                            };
                            label = format!(
                                "{label}  ·  {} ≠ {}",
                                size(line.local_size),
                                size(line.remote_size)
                            );
                        }
                        let text = egui::RichText::new(label);
                        let text = if line.verdict.is_conflict() {
                            text.strong()
                        } else {
                            text
                        };
                        ui.add(egui::Label::new(text).truncate())
                            .on_hover_text(&line.name);
                    }
                    if view.visible().next().is_none() {
                        ui.small(t("Нечего показать.", "Nothing to show."));
                    }
                });
        }
        // Both path helpers may read disk. Only resolve the requested side
        // on a button click, never on a repaint or during a drag.
        let transfer = transfer.filter(|_| enable_transfer).map(|(dir, name)| {
            let local = match &name {
                Some(leaf) => remote
                    .local
                    .save_target(leaf)
                    .map(|p| crate::picker::Selection::suggest(&p)),
                None => remote
                    .local
                    .selected_file()
                    .map(crate::picker::Selection::chosen),
            }
            .unwrap_or_default();
            Dialog::Transfer {
                pane,
                dir,
                name,
                local,
            }
        });
        #[cfg(windows)]
        let export_source = if prepare
            && ui.is_enabled()
            && self.dialog.is_none()
            && request.is_none()
            && list.action.is_none()
            && let Some((dir, Some(name))) = &remote.selection
            && list.nav.iter().any(|(_, _, row)| {
                matches!(row,
                FileRow::File { dir: d, name: n } if d == dir && n == name)
            }) {
            Some((dir.clone(), name.clone()))
        } else {
            None
        };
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
            Some(FileAction::Mode(dir, name, shown)) => {
                self.dialog = Some(Dialog::Mode {
                    pane,
                    dir,
                    name,
                    shown,
                    input: format!("{:03o}", shown & portico_model::mode::PERMISSIONS),
                })
            }
            None => {}
        }
        #[cfg(windows)]
        if let Some((dir, name)) = export_source {
            if let Some(export) = crate::explorer::Export::new(&dir, &name) {
                if self.ws.send(Command::Download {
                    pane,
                    dir,
                    name,
                    local: export.local.clone(),
                }) && let Some(tab) = self.ws.tab_mut(pane)
                {
                    tab.sftp.export = Some(export);
                }
            } else if let Some(tab) = self.ws.tab_mut(pane) {
                tab.sftp.message = t(
                    "Не удалось подготовить временный путь.",
                    "Cannot prepare a temporary path.",
                )
                .into();
            }
        }
        if let Some(addr) = request {
            self.ws.list(pane, addr);
        }
        if let Some(folder) = compare {
            self.ws.compare_dirs(pane, folder);
        }
        if let Some((transfer, paused)) = pause {
            self.ws.send(Command::PauseTransfer {
                pane,
                transfer,
                paused,
            });
        }
        if let Some(transfer) = cancel {
            self.ws.send(Command::CancelTransfer { pane, transfer });
        }
        if let Some(dialog) = transfer {
            self.dialog = Some(dialog);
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
        // Raw input bypasses disabled widgets. Recheck the listing after this
        // frame's navigation, and never accept files behind a modal.
        let allow_drop = ui.is_enabled()
            && self.dialog.is_none()
            && !self.ws.exchange.opened()
            && self
                .ws
                .tab(pane)
                .is_some_and(|tab| tab.sftp.listing_ready());
        if allow_drop
            && ui.ctx().input(|i| !i.raw.hovered_files.is_empty())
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
        if allow_drop {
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
                    // A drag that ends back over Portico must not upload its
                    // own temporary copy to this or another SSH connection.
                    #[cfg(windows)]
                    if self
                        .ws
                        .tabs
                        .iter()
                        .any(|t| t.sftp.export.as_ref().is_some_and(|e| e.local == local))
                    {
                        continue;
                    }
                    if super::dialogs::check_upload(&local).is_err() {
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
        if let Some((dir, name, target)) = pull {
            self.dialog = Some(Dialog::Transfer {
                pane,
                dir,
                name: Some(name),
                local: crate::picker::Selection::suggest(&target),
            });
        }
    }
}
#[derive(Default)]
struct Listing {
    pane: PaneId,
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
    let press = |ui: &mut Ui, key: Key| consume_plain_key(ui, key, true);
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
        // Toggle also cancels a pending expansion, so only Left may issue it again.
        let open_or_loading = tree.branches.contains_key(&child)
            || tree
                .branch_pending
                .as_ref()
                .is_some_and(|(_, path, _)| path == &child);
        if press(ui, Key::ArrowRight) {
            keep(ui, row_id);
            return (!open_or_loading).then(|| FileAction::Toggle(parent.clone(), name.clone()));
        }
        if open_or_loading && press(ui, Key::ArrowLeft) {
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
    if !fresh_plain_key(ui, Key::Enter) {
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
    /// Open the permission dialog for one row: `shown` is the mode that row
    /// carried, so the transport can refuse when the server moved on.
    Mode(String, String, u32),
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
                let mut r = ui.selectable_label(selected, label);
                if !e.is_dir {
                    // A file row can be pulled with the mouse towards the local
                    // pane; a folder has no recursive download, so it stays
                    // undraggable rather than promising one. The same id and rect
                    // are reused, so a plain click still selects the row.
                    r = ui.interact(r.rect, r.id, Sense::click_and_drag());
                    if r.drag_started()
                        && tree.listing_ready()
                        && let Some(folder) = &tree.local.folder
                    {
                        r.dnd_set_drag_payload(DragNode::RemoteFile {
                            pane: list.pane,
                            root: tree.path.clone(),
                            folder: folder.clone(),
                            dir: parent.to_owned(),
                            name: e.name.clone(),
                        });
                    }
                }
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
                    let shown_mode = e.mode;
                    if ui
                        .add_enabled(
                            shown_mode.is_some(),
                            Button::new(t("Права…", "Permissions…")),
                        )
                        .on_disabled_hover_text(t(
                            "Сервер не сообщил режим для этой строки",
                            "The server did not report a mode for this row",
                        ))
                        .clicked()
                        && let Some(shown) = shown_mode
                    {
                        list.action = Some(FileAction::Mode(parent.into(), e.name.clone(), shown));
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
fn fresh_plain_key(ui: &mut Ui, key: Key) -> bool {
    consume_plain_key(ui, key, false)
}
fn consume_plain_key(ui: &mut Ui, key: Key, allow_repeat: bool) -> bool {
    ui.input_mut(|input| {
        let before = input.events.len();
        input.events.retain(|event| {
            !matches!(
                event,
                egui::Event::Key { key: k, pressed: true, repeat, modifiers, .. }
                    if *k == key && *modifiers == egui::Modifiers::NONE && (allow_repeat || !repeat)
            )
        });
        input.events.len() != before
    })
}
fn row_key(ui: &mut Ui, r: &egui::Response, key: Key) -> bool {
    r.enabled()
        && r.has_focus()
        && ui.memory(|m| m.is_above_modal_layer(ui.layer_id()))
        && fresh_plain_key(ui, key)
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
