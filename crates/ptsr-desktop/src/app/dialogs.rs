use super::*;
use crate::{
    forms::{AccountForm, DialogAction, TrustForm, field, folder_segment_ok, settings_ui, warning},
    state::Challenge,
};

impl PtsrApp {
    pub(super) fn modal(&mut self, ctx: &egui::Context, lang: Language) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let t = |a, b| lang.text(a, b);
        let result = egui::Modal::new(egui::Id::new("ptsr-dialog")).show(ctx, |ui| {
            ui.set_min_width(350.0);
            let folder_editable = |ui: &mut egui::Ui| {
                let editable = self.ws.ready && !self.ws.offline;
                if !editable {
                    warning(
                        ui,
                        t(
                            "Список подключений сейчас недоступен.",
                            "The session list is unavailable right now.",
                        ),
                    );
                }
                editable
            };
            let action = match &mut dialog {
                Dialog::Profile(form) => {
                    ui.heading(t("Параметры сессии", "Session details"));
                    // The grant page reads the store once when it opens; the
                    // backend answers with `Event::RdpShare`.
                    if let Some(profile) = form.share_pending() {
                        if self.ws.share.waiting_for(&profile) {
                            // Reopening during an accepted request defers the
                            // read. A full queue, in contrast, needs user retry.
                            form.share_retry(&profile);
                        } else if !self.ws.share_load(profile) {
                            form.share_read_refused();
                        }
                    }
                    form.ui(
                        ui,
                        lang,
                        &self.ws.snapshot.accounts,
                        &self.ws.snapshot.profiles,
                        &self.ws.share,
                        &self.ws.drive,
                    )
                    .map_or(DialogAction::Stay, |command| match command {
                        // The grant write goes through the workspace, which marks
                        // the answer as pending before it leaves: the page shows
                        // "reading" until the store's own value comes back.
                        Command::SetRdpShare { profile, root, .. } => {
                            form.share_write_dispatched(self.ws.share_set(profile, root));
                            DialogAction::Stay
                        }
                        Command::ClearRdpShare { profile, .. } => {
                            form.share_write_dispatched(self.ws.share_clear(profile));
                            DialogAction::Stay
                        }
                        command => DialogAction::Send(command),
                    })
                }
                Dialog::Account(form) => {
                    ui.heading(t("Учётная запись", "Account"));
                    form.ui(ui, lang)
                        .map_or(DialogAction::Stay, DialogAction::Send)
                }
                Dialog::GroupEdit(form) => form
                    .ui(ui, lang)
                    .map_or(DialogAction::Stay, DialogAction::Send),
                Dialog::Tools(tools)=>tools.draw(ui,lang,&self.ws),
                Dialog::About => {
                    ui.heading(t("О приложении", "About PTSR"));
                    ui.strong(ptsr_model::build_label());
                    ui.label(t("ПТСР · Персональный Терминал Сессий и Ресурсов", "Personal Terminal for Sessions and Resources"));
                    ui.label(t("PTSR — всё под контролем. Почти.", "Keep calm and reconnect."));
                    ui.label(t("Автор PTSR: fastchip · MIT", "PTSR author: fastchip · MIT"));
                    ui.collapsing(t("Лицензия PTSR", "PTSR license"), |ui| {
                        ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
                            ui.label(include_str!("../../../../LICENSE"));
                        });
                    });
                    ui.separator();
                    ui.strong(t("Сторонние компоненты", "Third-party components"));
                    ui.label(t("Версии, авторы и лицензии указаны в NOTICE-INDEX.json рядом с программой. Оригинальные тексты — в папке notices/.",
                               "See NOTICE-INDEX.json next to the executable for component versions, authors and licenses. The original notices are in notices/."));
                    DialogAction::Stay
                }
                Dialog::Accounts => self.accounts(ui, lang),
                Dialog::Settings(form) => {
                    ui.heading(t("Настройки", "Settings"));
                    settings_ui(ui, form, lang)
                }
                Dialog::DeleteProfile { id, name } => confirm(
                    ui,
                    lang,
                    t("Удалить сессию?", "Delete this session?"),
                    name,
                    Command::DeleteProfile(id.clone()),
                ),
                Dialog::DeleteAccount { id, name } => confirm(
                    ui,
                    lang,
                    t("Удалить учётную запись?", "Delete this account?"),
                    name,
                    Command::DeleteAccount(id.clone()),
                ),
                Dialog::Promote { id, name } => {
                    ui.heading(t(
                        "Скопировать пароль в книгу?",
                        "Copy the password to the account book?",
                    ));
                    ui.label(t(
                        "Сохранённый пароль не будет показан.",
                        "The stored password will not be displayed.",
                    ));
                    egui::Grid::new("promote").show(ui, |ui| {
                        field(ui, t("Имя записи *", "Account display name *"), name)
                    });
                    if ui
                        .add_enabled(
                            !name.trim().is_empty(),
                            Button::new(t("Подтвердить", "Confirm")),
                        )
                        .clicked()
                    {
                        DialogAction::Send(Command::PromoteProfile {
                            id: id.clone(),
                            name: name.trim().into(),
                        })
                    } else {
                        DialogAction::Stay
                    }
                }
                Dialog::Folder(path) => {
                    ui.heading(t("Новая папка", "New folder"));
                    egui::Grid::new("new-folder").show(ui, |ui| {
                        field(
                            ui,
                            t("Путь папки (через /)", "Folder path (separate with /)"),
                            path,
                        )
                    });
                    let editable = folder_editable(ui);
                    if ui
                        .add_enabled(editable && !path.trim().is_empty(), Button::new(t("Создать", "Create")))
                        .clicked()
                    {
                        DialogAction::Send(Command::AddFolder(path.trim().into()))
                    } else {
                        DialogAction::Stay
                    }
                }
                Dialog::FolderTags { path, text } => {
                    ui.heading(t("Метки папки", "Folder tags"));
                    ui.label(RichText::new(path.as_str()).monospace());
                    egui::Grid::new("folder-tags").show(ui, |ui| {
                        field(ui, t("Метки", "Tags"), text)
                    });
                    ui.small(t(
                        "Через запятую или пробел. Поиск по #метке включает вложенные сессии.",
                        "Separate with commas or spaces. Searching by #tag includes nested sessions.",
                    ));
                    let editable = folder_editable(ui);
                    if ui.add_enabled(editable, Button::new(t("Сохранить", "Save"))).clicked() {
                        DialogAction::Send(Command::SetFolderTags {
                            path: path.clone(),
                            tags: parse_tags(text),
                        })
                    } else {
                        DialogAction::Stay
                    }
                }
                Dialog::RenameFolder { path, name } => {
                    ui.heading(t("Переименовать папку", "Rename folder"));
                    ui.label(RichText::new(path.as_str()).monospace());
                    let current = path.rsplit('/').next().unwrap_or(path.as_str());
                    egui::Grid::new("rename-folder").show(ui, |ui| {
                        field(ui, t("Новое имя папки", "New folder name"), name)
                    });
                    let (profiles, folders) = super::sidebar::folder_usage(
                        &self.ws.snapshot.folders,
                        &self.ws.snapshot.profiles,
                        path,
                    );
                    ui.small(format!(
                        "{}: {profiles} · {}: {folders}",
                        t("Сессии", "Sessions"),
                        t("Папки", "Folders")
                    ));
                    ui.small(t(
                        "Вложенные папки и сессии переместятся вместе с папкой. Имя не может содержать «/».",
                        "Child folders and sessions move with it. The name cannot contain “/”.",
                    ));
                    let editable = folder_editable(ui);
                    let target=super::sidebar::folder_after_rename(path,path,name.trim());
                    let collides=target!=*path && self.ws.snapshot.folders.iter().map(String::as_str).chain(self.ws.snapshot.profiles.iter().map(|p|p.folder.as_str())).any(|p|super::sidebar::folder_within(p,&target));
                    if collides{warning(ui,t("Папка с таким именем уже существует.","A folder with that name already exists."));}
                    let ok = editable && folder_segment_ok(name) && name.trim() != current && !collides;
                    if ui
                        .add_enabled(ok, Button::new(t("Переименовать", "Rename")))
                        .clicked()
                    {
                        DialogAction::Send(Command::RenameFolder {
                            path: path.clone(),
                            name: name.trim().into(),
                        })
                    } else {
                        DialogAction::Stay
                    }
                }
                Dialog::DeleteFolder { path } => {
                    ui.heading(t("Удалить папку?", "Delete this folder?"));
                    ui.label(RichText::new(path.as_str()).monospace());
                    let (profiles, folders) = super::sidebar::folder_usage(
                        &self.ws.snapshot.folders,
                        &self.ws.snapshot.profiles,
                        path,
                    );
                    ui.label(format!(
                        "{}: {profiles} · {}: {folders} ({})",
                        t("Сессии", "Sessions"),
                        t("Папки", "Folders"),
                        t("включая эту", "including this one")
                    ));
                    ui.small(t(
                        "Удаляются записи PTSR внутри папки. Файлы и сеансы на серверах не затрагиваются.",
                        "PTSR entries inside the folder are deleted. Files and sessions on servers are untouched.",
                    ));
                    warning(
                        ui,
                        t(
                            "Восстановить удалённые подключения в PTSR нельзя.",
                            "PTSR cannot restore deleted connections.",
                        ),
                    );
                    let editable = folder_editable(ui);
                    if ui
                        .add_enabled(editable, Button::new(t("Удалить папку", "Delete folder")))
                        .clicked()
                    {
                        DialogAction::Send(Command::DeleteFolder { path: path.clone() })
                    } else {
                        DialogAction::Stay
                    }
                }
                Dialog::Telnet(profile) | Dialog::RestoredTelnet { profile, .. } => {
                    ui.heading(t("Подключиться по Telnet?", "Connect using Telnet?"));
                    ui.label(format!("{} — {}:{}", profile.name, profile.host, profile.port));
                    warning(ui, t(
                        "Telnet не шифрует трафик. Всё, что вы введёте, включая логин и пароль, передаётся открытым текстом. Данные из книги не отправляются.",
                        "Telnet does not encrypt traffic. Anything you type, including your login and password, travels in plaintext. Account-book credentials are not sent.",
                    ));
                    if ui.button(t("Подключиться без шифрования", "Connect without encryption")).clicked() {
                        DialogAction::ConnectTelnet(profile.clone())
                    } else { DialogAction::Stay }
                }
                Dialog::Journal { pane, consent } => self.journal(ui, lang, *pane, *consent),
                Dialog::Keys(form) => self.keys(ui, lang, form),
                Dialog::Trust(form) => self.trust(ui, lang, form),
                Dialog::DeleteRemote {
                    pane,
                    dir,
                    name,
                    is_dir,
                } => {
                    ui.heading(if *is_dir {
                        t("Удалить пустую папку?", "Delete the empty folder?")
                    } else {
                        t("Удалить файл с сервера?", "Delete the file on the server?")
                    });
                    ui.label(
                        RichText::new(super::sidebar::remote_join(dir, name)).monospace(),
                    );
                    ui.small(t(
                        "Удаляется один выбранный объект. Папка — только если она пуста; вложенные файлы не затрагиваются.",
                        "Only the selected entry is deleted. A folder only when it is empty; nested files are untouched.",
                    ));
                    warning(
                        ui,
                        t(
                            "Восстановить удалённое в PTSR нельзя.",
                            "PTSR cannot restore a deleted entry.",
                        ),
                    );
                    let live = self.ws.tab(*pane).is_some_and(Tab::connected_ssh);
                    if !live {
                        warning(ui, t("Сессия больше не подключена.", "The session is no longer connected."));
                    }
                    if ui
                        .add_enabled(live, Button::new(t("Удалить", "Delete")))
                        .clicked()
                    {
                        DialogAction::Send(Command::Delete {
                            pane: *pane,
                            dir: dir.clone(),
                            name: name.clone(),
                            is_dir: *is_dir,
                        })
                    } else {
                        DialogAction::Stay
                    }
                }
                Dialog::Mode {
                    pane,
                    dir,
                    name,
                    shown,
                    input,
                } => {
                    ui.heading(t("Права доступа", "Permissions"));
                    ui.label(RichText::new(super::sidebar::remote_join(dir, name)).monospace());
                    let current = *shown & ptsr_model::mode::PERMISSIONS;
                    ui.small(format!(
                        "{} {} · {current:03o}",
                        t("Сейчас", "Now"),
                        ptsr_model::mode::symbolic(*shown)
                    ));
                    ui.horizontal(|ui| {
                        ui.label(t("Новый режим", "New mode"));
                        ui.add(
                            egui::TextEdit::singleline(input)
                                .desired_width(90.0)
                                .char_limit(4),
                        );
                    });
                    let parsed = ptsr_model::mode::parse(input);
                    match parsed {
                        Some(mode) => {
                            let kind = *shown & ptsr_model::mode::KIND;
                            ui.small(format!(
                                "{} {} · {mode:03o}",
                                t("Станет", "Becomes"),
                                ptsr_model::mode::symbolic(kind | mode)
                            ));
                        }
                        None => {
                            warning(
                                ui,
                                t(
                                    "Нужны ровно три восьмеричные цифры (000–777) или 0xxx. Знак, пробел, u+rw и специальные биты не принимаются.",
                                    "Exactly three octal digits (000–777) or 0xxx. A sign, a space, u+rw and special bits are refused.",
                                ),
                            );
                        }
                    }
                    ui.small(t(
                        "Тип объекта сохраняется, остальные биты с сервера не стираются: при setuid/setgid/sticky или неизвестном бите изменение откажется. Новый режим подтверждается чтением с сервера.",
                        "The entry type is preserved and no server bit is dropped: setuid/setgid/sticky or an unknown bit makes the change refuse. The new mode is confirmed by reading it back.",
                    ));
                    let live = self.ws.tab(*pane).is_some_and(Tab::connected_ssh);
                    if !live {
                        warning(
                            ui,
                            t("Сессия больше не подключена.", "The session is no longer connected."),
                        );
                    }
                    let ready = parsed.filter(|mode| *mode != current);
                    if ui
                        .add_enabled(live && ready.is_some(), Button::new(t("Применить", "Apply")))
                        .clicked()
                    {
                        DialogAction::Send(Command::Chmod {
                            pane: *pane,
                            dir: dir.clone(),
                            name: name.clone(),
                            shown: *shown,
                            requested: ready.unwrap_or_default(),
                        })
                    } else {
                        DialogAction::Stay
                    }
                }
                Dialog::Sync {
                    pane,
                    comparison,
                    path,
                    local,
                    rows,
                } => {
                    ui.heading(t("Синхронизация", "Synchronisation"));
                    ui.label(RichText::new(path.clone()).monospace());
                    ui.small(format!("{}: {}", t("Локальная папка", "Local folder"), local.display()));
                    ui.small(t(
                        "Отправляются только отмеченные имена. Существующие на сервере записи не перезаписываются и не удаляются; имя, появившееся на сервере после сравнения, будет отклонено с причиной.",
                        "Only ticked names are sent. Entries already on the server are neither replaced nor deleted; a name the server gained after the comparison is refused with its reason.",
                    ));
                    let mut all = rows.iter().all(|(_, on)| *on);
                    if ui.checkbox(&mut all, t("Все имена", "All names")).changed() {
                        for row in rows.iter_mut() {
                            row.1 = all;
                        }
                    }
                    ScrollArea::vertical()
                        .id_salt("sync-rows")
                        .max_height(220.0)
                        .show(ui, |ui| {
                            for (name, on) in rows.iter_mut() {
                                let mut checked = *on;
                                if ui.checkbox(&mut checked, name.as_str()).changed() {
                                    *on = checked;
                                }
                            }
                        });
                    let chosen = rows.iter().filter(|(_, on)| *on).count();
                    let live = self.ws.tab(*pane).filter(|tab| tab.connected_ssh());
                    let ready = live
                        .and_then(|tab| tab.sftp.sync_offer(*comparison))
                        .is_some_and(|view| {
                            view.path == *path && std::path::Path::new(&view.local) == local.as_path()
                        });
                    if live.is_none() {
                        warning(
                            ui,
                            t("Сессия больше не подключена.", "The session is no longer connected."),
                        );
                    } else if !ready {
                        warning(ui, t(
                            "Сравнение устарело или SFTP занят. Закройте окно и сравните папки ещё раз.",
                            "Comparison is stale or SFTP is busy. Close this dialog and compare the folders again.",
                        ));
                    }
                    if chosen == 0 {
                        warning(ui, t("Отметьте хотя бы одно имя.", "Tick at least one name."));
                    }
                    if ui
                        .add_enabled(
                            ready && chosen != 0,
                            Button::new(format!("{} {chosen}", t("Отправить", "Send"))),
                        )
                        .clicked()
                    {
                        DialogAction::Sync {
                            pane: *pane,
                            comparison: *comparison,
                            names: rows.iter().filter(|(_, on)| *on).map(|(name, _)| name.clone()).collect(),
                        }
                    } else {
                        DialogAction::Stay
                    }
                }
                Dialog::Transfer {
                    pane,
                    dir,
                    name,
                    local,
                } => {
                    ui.heading(if name.is_some() {
                        t("Скачать файл", "Download file")
                    } else {
                        t("Загрузить файл", "Upload file")
                    });
                    ui.label(format!(
                        "SFTP: {}",
                        name.as_ref()
                            .map_or_else(|| dir.clone(), |n| super::sidebar::remote_join(dir, n))
                    ));
                    let available = self.ws.active == Some(*pane) && self.ws.tab(*pane).is_some_and(Tab::connected_ssh);
                    local.ui(ui, lang, name.as_deref(), available);
                    if name.is_none() {
                        ui.small(t(
                            "На сервере будет использовано имя локального файла.",
                            "The remote file will use the local basename.",
                        ));
                    }
                    let path = local.path();
                    let refusal = path.as_deref().and_then(|path| {
                        if name.is_some() {
                            check_download(path).err()
                        } else {
                            check_upload(path).err()
                        }
                    });
                    if let Some(reason) = refusal {
                        warning(
                            ui,
                            match reason {
                                TransferRefusal::Taken => t(
                                    "Файл с таким именем уже есть. Выберите другое имя: существующий файл не заменяется.",
                                    "That name is already taken. Choose another one: an existing file is never replaced.",
                                ),
                                TransferRefusal::NoFolder => t(
                                    "Локальная папка не существует. Укажите путь внутри существующей папки.",
                                    "The local folder does not exist. Choose an existing folder.",
                                ),
                                TransferRefusal::NotPlainFolder => t(
                                    "Выберите обычную папку, а не ссылку или точку подключения.",
                                    "Choose a regular folder, not a link or junction.",
                                ),
                                TransferRefusal::NotPlainFile => t(
                                    "Выберите существующий локальный файл, а не папку или ссылку.",
                                    "Choose an existing local file, not a folder or link.",
                                ),
                                TransferRefusal::Unreadable => t(
                                    "Не удалось проверить локальный путь.",
                                    "The local path cannot be checked.",
                                ),
                            },
                        );
                    }
                    if !available {
                        warning(
                            ui,
                            t(
                                "Сессия больше не подключена.",
                                "The session is no longer connected.",
                            ),
                        );
                    }
                    if ui
                        .add_enabled(
                            path.is_some() && available && refusal.is_none(),
                            Button::new(t("Передать", "Transfer")),
                        )
                        .clicked()
                        && let Some(local) = path
                    {
                        DialogAction::Send(if let Some(name) = name {
                            Command::Download {
                                pane: *pane,
                                dir: dir.clone(),
                                name: name.clone(),
                                local,
                            }
                        } else {
                            Command::Upload {
                                pane: *pane,
                                dir: dir.clone(),
                                local,
                            }
                        })
                    } else {
                        DialogAction::Stay
                    }
                }
            };
            let dismiss = if matches!(dialog, Dialog::About) { t("Закрыть", "Close") } else { t("Отмена", "Cancel") };
            if ui.button(dismiss).clicked() {
                DialogAction::Close
            } else {
                action
            }
        });
        if result.should_close() {
            return;
        }
        match result.inner {
            DialogAction::Stay => self.dialog = Some(dialog),
            DialogAction::Close => {}
            DialogAction::Split { owner, split } => {
                self.ws.change_layout(owner, split, true);
                self.focus_terminal = true;
            }
            DialogAction::Open(next) => self.dialog = Some(next),
            DialogAction::Send(Command::ListRdpPins) => {
                if self.ws.pins_load()
                    && let Dialog::Trust(form) = &mut dialog
                {
                    form.confirm = None;
                }
                self.dialog = Some(dialog);
            }
            DialogAction::Send(command) => {
                let accounts = matches!(
                    command,
                    Command::CreateAccount { .. }
                        | Command::EditAccount { .. }
                        | Command::DeleteAccount(_)
                        | Command::PromoteProfile { .. }
                );
                let macro_owner =
                    if matches!(command, Command::SaveMacro { .. } | Command::DeleteMacro(_))
                        && let Dialog::Tools(tools) = &dialog
                    {
                        Some(tools.pane())
                    } else {
                        None
                    };
                // A folder rename or deletion moves the folder the tree has selected;
                // keep the selection pointing at the same node instead of a path that
                // no longer exists.
                let next_folder = match &command {
                    Command::RenameFolder { path, name } => Some(
                        super::sidebar::folder_after_rename(&self.folder, path, name.trim()),
                    ),
                    Command::DeleteFolder { path } => {
                        Some(super::sidebar::folder_after_delete(&self.folder, path))
                    }
                    _ => None,
                };
                if self.ws.send(command) {
                    if let Some(folder) = next_folder {
                        self.folder = folder;
                    }
                    if accounts {
                        self.dialog = Some(Dialog::Accounts);
                    } else if let Some(id) = macro_owner {
                        self.dialog = Some(Dialog::Tools(crate::tools::Tool::book(id)));
                    } else {
                        self.focus_terminal = true;
                    }
                } else if let Dialog::GroupEdit(form) = &mut dialog {
                    form.send_refused();
                    self.dialog = Some(dialog);
                } else if matches!(
                    dialog,
                    Dialog::Folder(_) | Dialog::FolderTags { .. } | Dialog::RenameFolder { .. }
                ) {
                    self.dialog = Some(dialog);
                }
            }
            DialogAction::Settings(settings) => self.ws.settings(settings),
            DialogAction::Sync {
                pane,
                comparison,
                names,
            } => {
                if self.ws.sync_local(pane, comparison, names) {
                    self.focus_terminal = true;
                } else {
                    // Nothing was sent: the comparison the dialog was built from
                    // is gone, the folder changed or a run is already going.
                    self.ws.notice = lang
                        .text(
                            "Синхронизация не начата: сравнение устарело или сессия закрыта.",
                            "The synchronisation did not start: the comparison is stale or the session is closed.",
                        )
                        .into();
                    self.dialog = Some(dialog);
                }
            }
            DialogAction::JournalStart(pane) => match self.ws.start_journal(pane) {
                Ok(()) => {
                    self.ws.notice = lang
                            .text(
                                "Запись сеанса начата. В журнал попадают только факты: начало, объём вывода и ввода в байтах, причина остановки. Содержимое терминала не записывается.",
                                "Session recording started. The journal holds facts only: start, output and input byte counts, stop reason. Terminal content is never written.",
                            )
                            .into();
                    self.focus_terminal = true;
                }
                Err(message) => self.ws.notice = message,
            },
            DialogAction::JournalStop(pane) => {
                self.ws.stop_journal(pane, "user");
                self.ws.notice = lang
                    .text("Запись сеанса остановлена.", "Session recording stopped.")
                    .into();
                self.focus_terminal = true;
            }
            DialogAction::ConnectTelnet(profile) => {
                match dialog {
                    Dialog::RestoredTelnet { pane, .. } => {
                        self.ws.confirm_restored_telnet(pane, &profile);
                    }
                    Dialog::Telnet(_) => self.ws.confirm_telnet(&profile),
                    _ => return,
                }
                self.focus_terminal = true;
            }
            DialogAction::Forwards(edit) => {
                self.ws.forwards_edit(edit);
                // The tunnel dialog stays open: a refused rule is reported in the
                // notice bar while the list the user is editing is still there.
                self.dialog = Some(dialog);
            }
            DialogAction::Keys(edit) => {
                let reset = match &edit {
                    crate::state::KeyEdit::Add(_) | crate::state::KeyEdit::Update { .. } => true,
                    crate::state::KeyEdit::Remove(id) => {
                        matches!(&dialog,Dialog::Keys(form) if form.selected==Some(*id))
                    }
                    _ => false,
                };
                if self.ws.keys_edit(edit)
                    && reset
                    && let Dialog::Keys(form) = &mut dialog
                {
                    form.clear();
                }
                self.dialog = Some(dialog);
            }
            DialogAction::ForgetPin {
                host,
                port,
                fingerprint,
            } => {
                // The store refuses a stale row and answers with what it holds
                // now; the window stays open so the person sees the result.
                self.ws.pins_forget(host, port, fingerprint);
                self.dialog = Some(dialog);
            }
        }
    }
    fn journal(&mut self, ui: &mut Ui, lang: Language, pane: u64, consent: bool) -> DialogAction {
        let t = |a, b| lang.text(a, b);
        ui.heading(t("Журнал сеанса", "Session journal"));
        ui.label(t(
            "Отдельный файл в каталоге профиля. Записываются только факты: начало, объём вывода и ввода в байтах, причина остановки.",
            "A separate file inside the profile directory. Only facts are written: start, output and input byte counts, stop reason.",
        ));
        ui.small(t(
            "Содержимое терминала, текст экрана, адрес сервера и имя пользователя в журнал не попадают. Без отметки согласия файл не создаётся.",
            "Terminal content, screen text, server address and user name never reach the journal. Without the consent mark no file is created.",
        ));
        if self.ws.offline || !self.ws.tab(pane).is_some_and(|tab| tab.connected_ssh()) {
            ui.label(t(
                "Сеанс SSH недоступен. Запись невозможна.",
                "SSH session unavailable. Recording is not possible.",
            ));
            return DialogAction::Stay;
        }
        if self.ws.recording(pane) {
            ui.label(t("Запись идёт.", "Recording is on."));
            return if ui
                .button(t("Остановить запись", "Stop recording"))
                .clicked()
            {
                DialogAction::JournalStop(pane)
            } else {
                DialogAction::Stay
            };
        }
        let mut checked = consent;
        let mut action = DialogAction::Stay;
        if ui
            .checkbox(
                &mut checked,
                t(
                    "Я согласен на запись фактов этого сеанса",
                    "I consent to recording facts of this session",
                ),
            )
            .changed()
        {
            action = DialogAction::Open(Dialog::Journal {
                pane,
                consent: checked,
            });
        }
        if ui
            .add_enabled(
                checked && self.ws.can_record(),
                egui::Button::new(t("Начать запись", "Start recording")),
            )
            .clicked()
        {
            action = DialogAction::JournalStart(pane);
        }
        if !self.ws.can_record() {
            ui.small(t(
                "Каталог профиля недоступен: запись невозможна.",
                "Profile directory unavailable: recording is not possible.",
            ));
        }
        action
    }

    /// Key manager: the saved list is a set of descriptions. Nothing here reads
    /// a key file, asks for a passphrase or starts an agent.
    fn keys(
        &mut self,
        ui: &mut Ui,
        lang: Language,
        form: &mut crate::forms::KeysForm,
    ) -> DialogAction {
        use crate::forms::KEY_ALGORITHMS;
        use crate::state::KeyEdit;
        let t = |a, b| lang.text(a, b);
        ui.heading(t("Ключи SSH", "SSH keys"));
        ui.label(t(
            "Список описывает файлы ключей: метка, алгоритм, отпечаток и путь. \
             Байты ключа и парольная фраза не читаются и не хранятся. \
             Выбор по умолчанию сохраняется только в списке. Подключение и системный агент не запускаются.",
            "The list describes key files: label, algorithm, fingerprint and path. \
             Key bytes and passphrases are never read or stored. \
             The default is a list preference only. No connection or system agent is started.",
        ));
        if !self.ws.keys.loaded() {
            ui.small(t(
                "Хранилище ещё не вернуло список ключей: изменения недоступны.",
                "The store has not delivered the key list yet: edits are unavailable.",
            ));
            return DialogAction::Stay;
        }
        if !self.ws.keys.readable() {
            ui.strong(t(
                "Файл сохранённых ключей не читается. Список показан пустым и не перезаписывается.",
                "The saved-key file is unreadable. The list is shown empty and is never rewritten.",
            ));
            return DialogAction::Stay;
        }
        let default_id = self.ws.keys.list().default_id();
        let rows: Vec<(u64, String, &'static str, String, String, bool)> = self
            .ws
            .keys
            .list()
            .entries()
            .iter()
            .map(|entry| {
                (
                    entry.id,
                    entry.label.clone(),
                    entry.algorithm.as_str(),
                    entry.fingerprint.clone(),
                    entry.path.clone(),
                    default_id == Some(entry.id),
                )
            })
            .collect();
        let mut edit: Option<KeyEdit> = None;
        let mut fill: Option<u64> = None;
        if rows.is_empty() {
            ui.small(t(
                "Сохранённых ключей нет. Запись описывает существующий файл и никогда его не заменяет.",
                "No saved keys. An entry describes an existing file and never replaces it.",
            ));
        }
        ScrollArea::vertical().max_height(170.0).show(ui, |ui| {
            for (id, label, algorithm, fingerprint, path, is_default) in &rows {
                ui.push_id(id, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(format!("{label} · {algorithm}"));
                        ui.monospace(crate::state::short_fingerprint(fingerprint, 16))
                            .on_hover_text(fingerprint);
                        if *is_default {
                            ui.small(t("по умолчанию", "default"));
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.small(path);
                        if ui.button(t("Изменить", "Edit")).clicked() {
                            fill = Some(*id);
                        }
                        let label = if *is_default {
                            t("Снять выбор", "Clear default")
                        } else {
                            t("По умолчанию", "Make default")
                        };
                        if ui.button(label).clicked() {
                            edit = Some(KeyEdit::SetDefault((!*is_default).then_some(*id)));
                        }
                        if ui.button(t("Удалить", "Delete")).clicked() {
                            edit = Some(KeyEdit::Remove(*id));
                        }
                    });
                });
            }
        });
        if let Some(id) = fill
            && let Some(entry) = self.ws.keys.list().get(id)
        {
            form.edit(entry);
        }
        if let Some(edit) = edit {
            // The dialog stays open: the workspace reports a refused edit in the
            // notice bar while the list the user is working with is still there.
            return DialogAction::Keys(edit);
        }
        ui.separator();
        ui.heading(if form.selected.is_some() {
            t("Правка записи", "Edit entry")
        } else {
            t("Новая запись", "New entry")
        });
        let editing = form.selected;
        if let Some(id) = editing {
            ui.monospace(format!("id {id}"));
            ui.label(t(
                "Отпечаток и путь определяют ключ. Чтобы их изменить, удалите запись и добавьте новую.",
                "Fingerprint and path identify the key. To change them, delete the entry and add a new one.",
            ));
            ui.monospace(&form.fingerprint);
            ui.monospace(&form.path);
        }
        egui::Grid::new("key-fields")
            .num_columns(2)
            .spacing([10.0, 6.0])
            .show(ui, |ui| {
                field(ui, t("Метка", "Label"), &mut form.label);
                ui.end_row();
                if editing.is_none() {
                    ui.label(t("Алгоритм", "Algorithm"));
                    egui::ComboBox::from_id_salt("key-algorithm")
                        .selected_text(
                            KEY_ALGORITHMS[form.algorithm.min(KEY_ALGORITHMS.len() - 1)].as_str(),
                        )
                        .show_ui(ui, |ui| {
                            for (index, algorithm) in KEY_ALGORITHMS.iter().enumerate() {
                                ui.selectable_value(&mut form.algorithm, index, algorithm.as_str());
                            }
                        });
                    ui.end_row();
                    field(ui, t("Отпечаток", "Fingerprint"), &mut form.fingerprint);
                    ui.end_row();
                    field(ui, t("Путь к файлу", "Key file path"), &mut form.path);
                    ui.end_row();
                }
                field(ui, t("Комментарий", "Comment"), &mut form.comment);
                ui.end_row();
            });
        let ready = !form.label.trim().is_empty() && !form.comment.contains('\t');
        let ready = ready
            && match editing {
                Some(_) => true,
                None => !form.fingerprint.trim().is_empty() && !form.path.trim().is_empty(),
            };
        let save_label = if editing.is_some() {
            t("Сохранить изменения", "Save changes")
        } else {
            t("Добавить запись", "Add entry")
        };
        let mut action = DialogAction::Stay;
        if ui
            .add_enabled(ready, egui::Button::new(save_label))
            .clicked()
        {
            action = match editing {
                Some(id) => DialogAction::Keys(KeyEdit::Update {
                    id,
                    label: form.label.trim().to_owned(),
                    comment: form.comment.trim().to_owned(),
                }),
                None => DialogAction::Keys(KeyEdit::Add(ptsr_model::keys::KeyEntry {
                    id: self.ws.keys.next_id(),
                    label: form.label.trim().to_owned(),
                    algorithm: KEY_ALGORITHMS[form.algorithm.min(KEY_ALGORITHMS.len() - 1)],
                    fingerprint: form
                        .fingerprint
                        .trim()
                        .strip_prefix("SHA256:")
                        .unwrap_or(form.fingerprint.trim())
                        .to_owned(),
                    comment: form.comment.trim().to_owned(),
                    path: form.path.trim().to_owned(),
                })),
            };
        }
        if editing.is_some() && ui.button(t("Отменить правку", "Stop editing")).clicked()
        {
            form.clear();
            action = DialogAction::Stay;
        }
        action
    }

    fn accounts(&self, ui: &mut Ui, lang: Language) -> DialogAction {
        let t = |a, b| lang.text(a, b);
        ui.heading(t("Книга учётных записей", "Account book"));
        ui.small(t(
            "Сохранённые пароли не отображаются.",
            "Stored passwords are not displayed.",
        ));
        let mut action = DialogAction::Stay;
        ui.horizontal(|ui| {
            if ui.button(t("Новая запись", "New account")).clicked() {
                action = DialogAction::Open(Dialog::Account(AccountForm::new(None)));
            }
            if let Some(p) = self
                .ws
                .profile()
                .filter(|p| p.protocol == Protocol::Ssh && p.has_password)
                && ui
                    .button(t("Из выбранной сессии…", "From selected session…"))
                    .clicked()
            {
                action = DialogAction::Open(Dialog::Promote {
                    id: p.id.clone(),
                    name: p.name.clone(),
                });
            }
        });
        ui.separator();
        ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
            egui::Grid::new("account-book")
                .striped(true)
                .show(ui, |ui| {
                    ui.strong(t("Имя записи", "Account name"));
                    ui.strong(t("Пользователь", "Username"));
                    ui.strong(t("Действия", "Actions"));
                    ui.end_row();
                    for a in &self.ws.snapshot.accounts {
                        ui.label(&a.name);
                        ui.label(&a.username);
                        ui.horizontal(|ui| {
                            if ui.button(t("Правка", "Edit")).clicked() {
                                action = DialogAction::Open(Dialog::Account(AccountForm::new(
                                    Some(a.clone()),
                                )));
                            }
                            if ui.button(t("Удалить", "Delete")).clicked() {
                                action = DialogAction::Open(Dialog::DeleteAccount {
                                    id: a.id.clone(),
                                    name: a.name.clone(),
                                });
                            }
                        });
                        ui.end_row();
                    }
                });
            if self.ws.snapshot.accounts.is_empty() {
                ui.label(t("Книга пуста", "No accounts"));
            }
        });
        action
    }
    /// The pinned-certificate window (plan items 7.1 and 8.1). It shows what the
    /// store last reported and nothing else: a request that failed is shown as
    /// unreadable, not as an empty list, and a revoke needs a second click on
    /// the exact row the person saw.
    pub(super) fn trust(
        &mut self,
        ui: &mut Ui,
        lang: Language,
        form: &mut TrustForm,
    ) -> DialogAction {
        let t = |a, b| lang.text(a, b);
        ui.set_min_width(620.0);
        ui.heading(t("Закреплённые сертификаты RDP", "Pinned RDP certificates"));
        ui.label(t(
            "Доверие закрепляет сертификат за адресом и портом. Пока закрепление есть, сервер с другим сертификатом по этому адресу будет отвергнут.",
            "Trust pins one certificate to an address and port. While the pin exists, a server presenting a different certificate at that address is refused.",
        ));
        ui.small(t(
            "Отпечаток показан неполностью: восемь первых и четыре последних знака. Полное значение нужно только для сверки с администратором.",
            "The fingerprint is shown in part: eight leading and four trailing digits. The full value is only for checking with an administrator.",
        ));
        let mut action = DialogAction::Stay;
        if !self.ws.pins.loaded() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(t("Чтение списка закреплений…", "Reading the pin list…"));
            });
            return action;
        }
        if self.ws.pins.unreadable() {
            form.confirm = None;
            let message = if self.ws.pins.too_large {
                t(
                    "Список закреплений слишком велик для показа. Отзыв в этом окне недоступен.",
                    "The pin list is too large to display. Revoke is unavailable in this window.",
                )
            } else {
                t(
                    "Файл доверия не читается или повреждён. Отзыв недоступен, файл не перезаписывается.",
                    "The trust file is unreadable or damaged. Revoke is unavailable and the file is not rewritten.",
                )
            };
            warning(ui, message);
            if ui.button(t("Прочитать заново", "Read again")).clicked() {
                action = DialogAction::Send(Command::ListRdpPins);
            }
            return action;
        }
        // A confirmation belongs to the exact row that was shown. If a refresh
        // removed or changed that row, the confirmation is dropped instead of
        // moving onto its neighbour.
        if let Some((host, port, fingerprint)) = &form.confirm
            && !self.ws.pins.rows().iter().any(|row| {
                row.host == *host && row.port == *port && row.fingerprint == *fingerprint
            })
        {
            form.confirm = None;
        }
        ui.horizontal(|ui| {
            ui.checkbox(
                &mut form.full,
                t("Показать полный отпечаток", "Show the full fingerprint"),
            );
            if ui.button(t("Обновить", "Refresh")).clicked() {
                action = DialogAction::Send(Command::ListRdpPins);
            }
        });
        ui.separator();
        let rows = self.ws.pins.rows();
        if rows.is_empty() {
            ui.label(t(
                "Закреплённых сертификатов нет.",
                "No certificates are pinned.",
            ));
        }
        let conflicts = self.ws.pins.conflicts();
        ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
            for row in rows {
                ui.horizontal(|ui| {
                    ui.monospace(format!("{}:{}", row.host, row.port));
                    let shown = if form.full {
                        row.fingerprint.clone()
                    } else {
                        ptsr_model::pins::mask(&row.fingerprint)
                    };
                    ui.monospace(shown);
                    if conflicts.contains(&row.address()) {
                        ui.label(t(
                            "у адреса больше одного отпечатка",
                            "more than one fingerprint for this address",
                        ));
                    }
                    let confirming =
                        form.confirm
                            .as_ref()
                            .is_some_and(|(host, port, fingerprint)| {
                                *host == row.host
                                    && *port == row.port
                                    && *fingerprint == row.fingerprint
                            });
                    if confirming {
                        if ui
                            .button(t("Подтвердить отзыв", "Confirm revoke"))
                            .clicked()
                        {
                            form.confirm = None;
                            action = DialogAction::ForgetPin {
                                host: row.host.clone(),
                                port: row.port,
                                fingerprint: row.fingerprint.clone(),
                            };
                        }
                        if ui.button(t("Не отзывать", "Keep the pin")).clicked() {
                            form.confirm = None;
                        }
                    } else if ui.button(t("Отозвать", "Revoke")).clicked() {
                        form.confirm = Some((row.host.clone(), row.port, row.fingerprint.clone()));
                    }
                });
            }
        });
        if form.confirm.is_some() {
            ui.small(t(
                "Отзыв нельзя отменить: при следующем входе сертификат будет запрошен заново.",
                "A revoke cannot be undone: the next sign-in asks about the certificate again.",
            ));
        }
        action
    }
    pub(super) fn challenge(&mut self, ctx: &egui::Context, lang: Language) {
        let Some(challenge) = self.ws.challenges.front() else {
            return;
        };
        let pane = challenge.pane();
        let Some(tab) = self.ws.tab(pane).filter(|tab| tab.can_authenticate()) else {
            self.ws.challenges.pop_front();
            self.challenge_pane = None;
            self.challenge_secret = Secret::default();
            self.challenge_key = None;
            return;
        };
        let title = tab.title.clone();
        let rdp = tab.protocol == Some(Protocol::Rdp);
        let first = self.challenge_pane != Some(pane);
        if first {
            self.challenge_secret = Secret::default();
            self.challenge_key = None;
            self.challenge_pane = Some(pane);
        }
        let t = |a, b| lang.text(a, b);
        let response = egui::Modal::new(egui::Id::new(("connection-challenge",pane))).show(ctx, |ui| {
            ui.set_min_width(350.0);
            ui.small(format!("{title} · #{pane}"));
            let trust = match challenge {
                Challenge::Jump{step,gateway,target,fingerprint,..} => {
                    use ptsr_model::JumpStep::*;
                    ui.heading(match step {
                        GatewayKey => t("Проверка ключа шлюза", "Verify gateway host key"),
                        SecondGatewayKey => t("Проверка ключа второго шлюза", "Verify second gateway host key"),
                        ContinueToGateway => t("Переход ко второму шлюзу", "Continue to second gateway"),
                        TargetKey => t("Проверка ключа конечного сервера", "Verify target host key"),
                        Continue => t("Вход на шлюз выполнен", "Signed in to gateway"),
                    });
                    ui.label(format!("{}: {gateway}",t("Шлюз","Gateway")));ui.label(format!("{}: {target}",t("Назначение","Target")));
                    if let Some(fp)=fingerprint {ui.label(RichText::new(fp).monospace());ui.label(t("Сверьте отпечаток с администратором.","Verify the fingerprint with your administrator."));} else {ui.label(t("Соединение с конечным сервером ещё не открыто.","No connection to the target has been opened yet."));} true
                }
                Challenge::Trust { host, port, fingerprint,name_mismatch, .. } => {
                    ui.heading(if rdp { t("Проверка сертификата RDP", "Verify RDP certificate") }
                        else { t("Проверка ключа сервера", "Verify server host key") });
                    ui.label(format!("{host}:{port}"));
                    if *name_mismatch {ui.strong(t("IP не указан в сертификате. Если это не тот сервер, он может получить ваши учётные данные. Отмените вход, если отпечаток не подтверждён.","The IP is not in this certificate. A different server could receive your credentials. Cancel unless you have verified the fingerprint."));}
                    ui.label(RichText::new(fingerprint).monospace());
                    ui.label(if rdp { t(
                        "Сверьте SHA-256 отпечаток сертификата с администратором. Доверие закрепляет этот сертификат за адресом и портом; вход выполняется отдельно.",
                        "Verify the certificate SHA-256 fingerprint with your administrator. Trust pins this certificate to the host and port; it does not sign you in.",
                    ) } else { t("Сверьте отпечаток с администратором. Подтверждение ключа не выполняет вход.", "Verify the fingerprint with your administrator. Trusting it does not sign you in.") });
                    true
                }
                Challenge::Password { label, .. } => {
                    ui.heading(t("Одноразовый запрос пароля", "One-time password prompt"));
                    ui.label(label);
                    ui.label(t("Данные применяются только для этой попытки и не сохраняются.", "These credentials are used only for this attempt and are not saved."));
                    let mut key = !rdp && self.challenge_key.is_some();
                    let changed=!rdp && ui.checkbox(&mut key, t("Использовать файл ключа SSH", "Use an SSH key file")).changed();
                    if changed {
                        self.challenge_secret = Secret::default();
                        self.challenge_key = key.then(crate::picker::Selection::default);
                    }
                    if !rdp && let Some(key) = &mut self.challenge_key {
                        key.ui(ui, lang, None, true);
                        ui.label(t("Парольная фраза (необязательно)", "Passphrase (optional)"));
                    }
                    ui.push_id(key, |ui| self.challenge_secret.focus_ui(ui, lang, false, !key && (first || changed)));
                    false
                }
            };
            ui.horizontal(|ui| {
                let cancel = ui.button(t("Отмена", "Cancel"));
                if first && trust { cancel.request_focus(); }
                let key = self.challenge_key.as_ref().filter(|_| !rdp).and_then(|key| key.path()).filter(|p| p.is_file());
                let valid = trust || if !rdp && self.challenge_key.is_some() { key.is_some() } else { !self.challenge_secret.empty() };
                let accept = ui.add_enabled(valid, Button::new(match challenge {
                    Challenge::Jump { step:ptsr_model::JumpStep::ContinueToGateway, .. } => t("Продолжить ко второму шлюзу", "Connect to second gateway"),
                    Challenge::Jump { step:ptsr_model::JumpStep::Continue, .. } => t("Продолжить к серверу", "Continue to target"),
                    _ if trust => t("Доверять", "Trust"),
                    _ => t("Отправить", "Send"),
                }));
                (cancel.clicked(), accept.clicked(), key)
            }).inner
        });
        // An async RDP challenge may appear between the press and release of the
        // Connect gesture. Do not treat an unrelated backdrop click as a trust decision.
        // Escape and the explicit Cancel button still cancel, and closing the tab cancels its lane.
        let should_close = if rdp || matches!(challenge, Challenge::Jump { .. }) {
            response.response.should_close()
                || (response.is_top_modal
                    && !response.any_popup_open
                    && ctx.input_mut(|input| {
                        input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
                    }))
        } else {
            response.should_close()
        };
        let (cancel, accept, key) = response.inner;
        let cancel = cancel || should_close;
        if cancel || accept {
            let Some(challenge) = self.ws.challenges.pop_front() else {
                return;
            };
            self.challenge_pane = None;
            match challenge {
                Challenge::Jump {
                    step, fingerprint, ..
                } => {
                    self.ws.send(Command::AnswerJump {
                        pane,
                        step,
                        fingerprint,
                        accept: accept && !cancel,
                    });
                }
                Challenge::Trust { fingerprint, .. } => {
                    self.ws.send(Command::AnswerTrust {
                        pane,
                        fingerprint,
                        accept: accept && !cancel,
                    });
                }
                Challenge::Password { .. } if cancel && rdp => self.ws.cancel_rdp_login(pane),
                Challenge::Password { .. } if cancel => self.ws.close(pane),
                Challenge::Password { .. } => {
                    let command = if let Some(path) = key {
                        Command::AnswerKeyFile {
                            pane,
                            path,
                            passphrase: (!self.challenge_secret.empty())
                                .then(|| self.challenge_secret.take()),
                        }
                    } else {
                        Command::AnswerPassword {
                            pane,
                            answer: self.challenge_secret.take(),
                        }
                    };
                    self.ws.send(command);
                }
            }
            self.challenge_secret = Secret::default();
            self.challenge_key = None;
        }
    }
}
/// The worker checks again when the transfer starts: this is only preflight.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum TransferRefusal {
    Taken,
    NoFolder,
    NotPlainFolder,
    NotPlainFile,
    Unreadable,
}

/// Check the folder before querying a child through a possible directory link.
fn check_parent(path: &std::path::Path) -> Result<(), TransferRefusal> {
    let folder = path.parent().ok_or(TransferRefusal::NoFolder)?;
    match crate::state::plain_folder(folder) {
        Ok(true) => Ok(()),
        Ok(false) => Err(TransferRefusal::NotPlainFolder),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(TransferRefusal::NoFolder),
        Err(_) => Err(TransferRefusal::Unreadable),
    }
}

pub(super) fn check_upload(path: &std::path::Path) -> Result<(), TransferRefusal> {
    check_parent(path)?;
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(()),
        _ => Err(TransferRefusal::NotPlainFile),
    }
}

fn check_download(path: &std::path::Path) -> Result<(), TransferRefusal> {
    check_parent(path)?;
    match std::fs::symlink_metadata(path) {
        Ok(_) => Err(TransferRefusal::Taken),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(TransferRefusal::Unreadable),
    }
}

fn confirm(ui: &mut Ui, lang: Language, title: &str, name: &str, command: Command) -> DialogAction {
    ui.heading(title);
    ui.label(name);
    warning(
        ui,
        lang.text("Действие нельзя отменить.", "This action cannot be undone."),
    );
    if ui
        .button(lang.text("Подтвердить удаление", "Confirm deletion"))
        .clicked()
    {
        DialogAction::Send(command)
    } else {
        DialogAction::Stay
    }
}
