use super::*;
use crate::{
    forms::{AccountForm, DialogAction, TrustForm, field, folder_segment_ok, settings_ui, warning},
    state::Challenge,
};

pub(super) enum LoginKey {
    Manual(crate::picker::Selection),
    Saved(ptsr_model::keys::KeyEntry),
}

impl LoginKey {
    fn manual() -> Self {
        Self::Manual(crate::picker::Selection::default())
    }

    fn path(&self) -> Option<std::path::PathBuf> {
        match self {
            Self::Manual(picker) => picker.path().filter(|p| p.is_file()),
            Self::Saved(entry) => crate::forms::valid_local(&entry.path),
        }
    }

    /// Return true on a change of identity so a passphrase cannot follow it.
    fn ui(&mut self, ui: &mut Ui, lang: Language, list: &ptsr_model::keys::KeyList) -> bool {
        let t = |a, b| lang.text(a, b);
        let mut changed = false;
        if let Self::Saved(entry) = self
            && list.get(entry.id) != Some(entry)
        {
            *self = Self::manual();
            changed = true;
        }
        if !list.is_empty() {
            ui.label(t("Из менеджера ключей", "From key manager"));
            ScrollArea::vertical().max_height(90.0).show(ui, |ui| {
                for entry in list.entries() {
                    let selected = matches!(self, Self::Saved(row) if row.id == entry.id);
                    ui.push_id(entry.id, |ui| {
                        ui.horizontal(|ui| {
                            if ui.selectable_label(selected, &entry.label).clicked() && !selected {
                                *self = Self::Saved(entry.clone());
                                changed = true;
                            }
                            ui.monospace(crate::state::short_fingerprint(&entry.fingerprint, 16));
                        });
                    });
                }
            });
        }
        match self {
            Self::Manual(picker) => picker.ui(ui, lang, None, true),
            Self::Saved(entry) => {
                ui.strong(format!("{} · {}", entry.label, entry.algorithm.as_str()));
                ui.add(egui::Label::new(&entry.path).wrap());
                if crate::forms::valid_local(&entry.path).is_none() {
                    warning(
                        ui,
                        t(
                            "Нужен локальный путь к файлу.",
                            "A local file path is required.",
                        ),
                    );
                }
                if ui.button(t("Выбрать вручную", "Choose manually")).clicked() {
                    *self = Self::manual();
                    changed = true;
                }
            }
        }
        changed
    }
}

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
                        Command::SetRdpReadOnlyFolder { profile, root, .. } => {
                            form.share_write_dispatched(self.ws.share_read_only_folder(profile, root));
                            DialogAction::Stay
                        }
                        Command::SetRdpFile { profile, path, .. } => {
                            form.share_write_dispatched(self.ws.share_file(profile, path));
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
                Dialog::DeleteProfile(p) => {
                    ui.heading(t("Удалить сессию?", "Delete this session?"));
                    ui.label(&p.name);
                    let folder = if p.folder.is_empty() { "/" } else { &p.folder };
                    ui.label(format!("{}: {folder}", t("Папка", "Folder")));
                    let host = if p.host.contains(':') && !p.host.starts_with('[') {
                        format!("[{}]", p.host)
                    } else {
                        p.host.clone()
                    };
                    ui.label(format!("{} · {host}:{}", crate::forms::protocol_name(p.protocol), p.port));
                    confirm(ui, lang, &p.username, self.ws.snapshot.profiles.contains(p), || Command::DeleteProfile(p.clone()))
                }
                Dialog::DeleteAccount(a) => {
                    ui.heading(t("Удалить учётную запись?", "Delete this account?"));
                    ui.label(&a.name);
                    confirm(ui, lang, &a.username, self.ws.snapshot.accounts.contains(a), || Command::DeleteAccount(a.clone()))
                }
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
                Dialog::DeleteFolder { expected, stale } => {
                    ui.heading(t("Удалить папку?", "Delete this folder?"));
                    ui.add(egui::Label::new(RichText::new(&expected.path).monospace()).wrap());
                    let profiles = expected.profiles.len();
                    let folders = expected.folders.len();
                    *stale |= !expected.matches(&self.ws.snapshot);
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
                    deletion_preview(ui, expected);
                    let editable = folder_editable(ui);
                    let button = if *stale {
                        warning(ui, lang.deletion_refused());
                        t("Удаление недоступно", "Deletion unavailable")
                    } else {
                        warning(ui, t(
                            "Восстановить удалённые подключения в PTSR нельзя.",
                            "PTSR cannot restore deleted connections.",
                        ));
                        t("Удалить папку", "Delete folder")
                    };
                    if ui.add_enabled(editable && !*stale, Button::new(button)).clicked() {
                        DialogAction::Send(Command::DeleteFolder { expected: expected.clone() })
                    } else {
                        DialogAction::Stay
                    }
                }
                Dialog::SoundOnce(profile) => {
                    ui.heading(t("Проверка звука RDP", "RDP sound check"));
                    ui.label(format!("{} — {}@{}:{}", profile.name, profile.username, profile.host, profile.port));
                    ui.label(t(
                        "Только этот вход: измерять звук с сервера и показывать пики за сеанс. Без воспроизведения и записи.",
                        "Only this login: measure incoming audio and show session peaks. No playback or recording.",
                    ));
                    if ui.button(t("Разрешить на один вход", "Allow for this login")).clicked() {
                        DialogAction::ConnectOnce
                    } else { DialogAction::Stay }
                }
                Dialog::PrintOnce(profile) => {
                    ui.heading(t("Приём задания печати по RDP", "Receive an RDP print job"));
                    ui.label(format!("{} — {}@{}:{}", profile.name, profile.username, profile.host, profile.port));
                    ui.label(t(
                        "Только этот вход: одно задание до 1 МиБ в память. Без печати и автоматического сохранения.",
                        "Only this login: one job up to 1 MiB in memory. No printing or automatic saving.",
                    ));
                    if ui.button(t("Разрешить на один вход", "Allow for this login")).clicked() {
                        DialogAction::ConnectOnce
                    } else { DialogAction::Stay }
                }
                Dialog::SavePrint { selection, failed, .. } => {
                    ui.heading(t("Новый файл .prn", "New .prn file"));
                    ui.label(t("Данные сервера не проверены. Перезапись запрещена.", "Untrusted server data. Existing files cannot be replaced."));
                    selection.ui(ui, lang, Some("job.prn"), true);
                    if *failed {
                        warning(ui, t("Не записано. Выберите новое имя .prn в локальной папке.", "Not saved. Choose a new .prn name in a local folder."));
                    }
                    let path = selection.path().filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("prn")));
                    if ui.add_enabled(path.is_some(), Button::new(t("Сохранить новый файл", "Save new file"))).clicked()
                        && let Some(path) = path {
                        DialogAction::WritePrint(path)
                    } else { DialogAction::Stay }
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
                Dialog::Journal { pane, generation, consent } => self.journal(ui, lang, *pane, *generation, *consent),
                Dialog::Keys(form) => self.keys(ui, lang, form),
                Dialog::Trust(form) => self.trust(ui, lang, form),
                Dialog::Security(stop) if ctx.content_rect().height() < 700.0 => ScrollArea::vertical()
                    .auto_shrink([true, false])
                    .max_height((ctx.content_rect().height() - 90.0).max(100.0))
                    .show(ui, |ui| self.security_overview(ui, lang, stop))
                    .inner,
                Dialog::Security(stop) => self.security_overview(ui, lang, stop),
                Dialog::Drafts => self.draft_list(ui, lang),
                Dialog::DraftDestination { name, picker } => {
                    ui.heading(t("Восстановить черновик", "Recover draft"));
                    ui.monospace(name.as_str());
                    ui.label(t("Выберите новый локальный файл вне профиля.", "Choose a new local file outside the profile."));
                    picker.ui(ui, lang, Some("draft.txt"), true);
                    let path = picker.path().filter(|p| ptsr_model::draft_destination(p));
                    if ui.add_enabled(path.is_some(), Button::new(t("Проверить путь", "Review destination"))).clicked()
                        && let Some(destination) = path
                    {
                        DialogAction::Open(Dialog::ConfirmDraft { name: name.clone(), destination })
                    } else {
                        DialogAction::Stay
                    }
                }
                Dialog::ConfirmDraft { name, destination } => {
                    ui.set_max_width(460.0);
                    ui.heading(t("Восстановить черновик?", "Recover draft?"));
                    ui.monospace(name.as_str());
                    warning(ui, t("Новый файл будет содержать открытый текст. Защищённая копия останется в профиле.", "The new file will contain plaintext. The protected copy will remain in the profile."));
                    ui.add(egui::Label::new(destination.display().to_string()).wrap());
                    if ui.button(t("Сохранить открытый текст", "Save plaintext")).clicked() {
                        DialogAction::Send(Command::RecoverDraft { name: name.clone(), destination: destination.clone() })
                    } else {
                        DialogAction::Stay
                    }
                }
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
            let dismiss = if matches!(dialog, Dialog::About | Dialog::Security(_)) { t("Закрыть", "Close") } else { t("Отмена", "Cancel") };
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
            DialogAction::Send(command @ Command::RecoverDraft { .. }) => {
                if self.ws.send(command) {
                    self.ws.notice = lang
                        .text("Восстановление черновика…", "Recovering draft…")
                        .into();
                } else {
                    self.dialog = Some(dialog);
                }
            }
            DialogAction::Send(cmd @ (Command::ListRdpPins | Command::ListSshPins)) => {
                let requested = if matches!(cmd, Command::ListSshPins) {
                    self.ws.ssh_pins_load()
                } else {
                    self.ws.pins_load()
                };
                if requested && let Dialog::Trust(form) = &mut dialog {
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
                    Command::DeleteFolder { expected } => Some(
                        super::sidebar::folder_after_delete(&self.folder, &expected.path),
                    ),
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
            DialogAction::ConnectOnce => match dialog {
                Dialog::PrintOnce(target) => self
                    .ws
                    .confirm_rdp_once(target, crate::state::RdpOnce::Print),
                Dialog::SoundOnce(target) => self
                    .ws
                    .confirm_rdp_once(target, crate::state::RdpOnce::Sound),
                _ => {}
            },
            DialogAction::WritePrint(path) => {
                if let Dialog::SavePrint { pane, failed, .. } = &mut dialog
                    && self.ws.active == Some(*pane)
                    && let Some(tab) = self.ws.tab_mut(*pane)
                    && let crate::state::Content::Desktop(desktop) = &mut tab.content
                    && let Some(crate::rdp_view::PrintJob::Ready(bytes)) = &desktop.print
                {
                    if crate::editor::save_new_bounded(&path, bytes, 1024 * 1024).is_ok() {
                        desktop.print = None;
                        self.ws.notice = t(
                            "Задание сохранено в новый файл.",
                            "Job saved to a new file.",
                        )
                        .into();
                    } else {
                        *failed = true;
                        self.dialog = Some(dialog);
                    }
                }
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
                if matches!(&dialog, Dialog::Trust(form) if form.ssh) {
                    self.ws.ssh_pins_request(Some(ptsr_model::pins::Pin {
                        host,
                        port,
                        fingerprint,
                    }));
                } else {
                    self.ws.pins_forget(host, port, fingerprint);
                }
                self.dialog = Some(dialog);
            }
        }
    }
    fn journal(
        &mut self,
        ui: &mut Ui,
        lang: Language,
        pane: u64,
        generation: u64,
        consent: bool,
    ) -> DialogAction {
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
        if self.ws.offline
            || !self
                .ws
                .tab(pane)
                .is_some_and(|tab| tab.connected_ssh() && tab.ssh_generation == generation)
        {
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
                generation,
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
                                action = DialogAction::Open(Dialog::DeleteAccount(a.clone()));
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

    fn live_rdp_counts(
        &self,
        ui: &mut Ui,
        lang: Language,
    ) -> BTreeMap<PaneId, ptsr_model::rdp::DriveAccess> {
        use crate::state::Content;
        use ptsr_model::rdp::DriveAccess;

        // Use the very same observations for the displayed counts and the confirmation.
        let mut drives = BTreeMap::new();
        let (mut writable, mut read_only, mut files) = (0, 0, 0);
        let (mut to_remote, mut to_local, mut waiting) = (0usize, 0usize, 0usize);
        for tab in &self.ws.tabs {
            if tab.stage == Stage::Connected
                && let Content::Desktop(view) = &tab.content
            {
                if let Some((policy, ready)) = view.text_access() {
                    if ready {
                        to_remote += usize::from(policy.to_remote);
                        to_local += usize::from(policy.to_local);
                    } else if policy.advertised() {
                        waiting += 1;
                    }
                }
                if let Some(access) = view.drive_access() {
                    drives.insert(tab.id, access);
                    match access {
                        DriveAccess::WritableFolder => writable += 1,
                        DriveAccess::ReadOnlyFolder => read_only += 1,
                        DriveAccess::SingleFile => files += 1,
                    }
                }
            }
        }
        ui.strong(lang.text(
            "Открытые панели RDP с диском P:",
            "Open RDP panes with drive P:",
        ));
        ui.label(format!(
            "{} {writable} · {} {read_only} · {} {files}",
            lang.text("Папка с записью:", "Writable folder:"),
            lang.text("Только чтение:", "Read-only folder:"),
            lang.text("Один файл:", "Single file:"),
        ));
        ui.strong(lang.text(
            "Обмен текстом в открытых панелях RDP",
            "Text sharing in open RDP panes",
        ));
        ui.label(format!(
            "{} {to_remote} · {} {to_local} · {} {waiting}",
            lang.text("На сервер:", "To server:"),
            lang.text("С сервера:", "From server:"),
            lang.text("Ожидают канала:", "Waiting for channel:"),
        ));
        drives
    }

    fn security_overview(
        &mut self,
        ui: &mut Ui,
        lang: Language,
        stop: &mut crate::forms::DriveStop,
    ) -> DialogAction {
        use crate::forms::DriveStop;
        use crate::state::{SecurityChange, SecurityState};
        let t = |a, b| lang.text(a, b);
        ui.heading(t("Центр безопасности", "Security center"));
        let drives = self.live_rdp_counts(ui, lang);
        if let DriveStop::Confirm { targets, stale } = stop {
            *stale |= *targets != drives;
            ui.strong(format!(
                "{} {}",
                t("Панелей для отключения:", "Panes to disconnect:"),
                targets.len()
            ));
            ui.label(t(
                "Отключится только диск P:. Сеансы и профили не изменятся.",
                "Only drive P: will disconnect. Sessions and profiles will stay unchanged.",
            ));
            if *stale {
                warning(
                    ui,
                    t(
                        "Панели или права изменились. Проверьте список заново.",
                        "Panes or permissions changed. Review the list again.",
                    ),
                );
            }
            let confirm = ui
                .add_enabled(
                    !*stale,
                    Button::new(t("Подтвердить отключение P:", "Confirm disconnecting P:")),
                )
                .clicked();
            if ui.button(t("Отмена", "Cancel")).clicked() {
                *stop = DriveStop::Idle;
            } else if confirm && !*stale {
                // A queued request is not an ACK. Only RdpDriveAccess changes the live counts.
                let mut failed = 0;
                for &pane in targets.keys() {
                    if !self.ws.send(Command::StopRdpDrive { pane }) {
                        failed += 1;
                    }
                }
                *stop = if failed == 0 {
                    DriveStop::Idle
                } else {
                    DriveStop::NotSent(failed)
                };
            }
            return DialogAction::Stay;
        }
        if drives.is_empty() {
            *stop = DriveStop::Idle;
        } else if !matches!(
            self.ws.security,
            SecurityState::Ready {
                confirming: Some(_),
                ..
            }
        ) {
            if let DriveStop::NotSent(count) = stop {
                warning(
                    ui,
                    &format!(
                        "{} {count}. {}",
                        t("Не отправлено:", "Not sent:"),
                        t("Проверьте доступ и повторите.", "Check access and retry.")
                    ),
                );
            }
            if ui
                .button(t(
                    "Отключить P: во всех панелях…",
                    "Disconnect P: in all panes…",
                ))
                .clicked()
            {
                *stop = DriveStop::Confirm {
                    targets: drives,
                    stale: false,
                };
                return DialogAction::Stay;
            }
        }
        ui.separator();
        match &mut self.ws.security {
            SecurityState::Loading(_) => {
                ui.label(t("Чтение сводки…", "Reading overview…"));
                return DialogAction::Stay;
            }
            SecurityState::Unavailable => warning(
                ui,
                t(
                    "Сводка недоступна. Повторите запрос.",
                    "Overview unavailable. Try again.",
                ),
            ),
            SecurityState::Saving(_) => {
                ui.label(t("Сохранение…", "Saving…"));
                return DialogAction::Stay;
            }
            SecurityState::Revoked(change) => {
                ui.label(match change {
                    SecurityChange::Text => t(
                        "Обмен текстом отключён в профилях RDP.",
                        "Text sharing disabled in saved RDP profiles.",
                    ),
                    SecurityChange::Drives => t(
                        "Сохранённые разрешения на файлы и папки RDP отозваны.",
                        "Saved RDP file and folder permissions revoked.",
                    ),
                });
                ui.small(t(
                    "Права открытых вкладок могут отличаться.",
                    "Open tabs may have different permissions.",
                ));
            }
            SecurityState::Refused => warning(
                ui,
                t(
                    "Не удалось сохранить. Обновите сводку и проверьте профили.",
                    "Could not save. Refresh the overview and check the profiles.",
                ),
            ),
            SecurityState::Ready {
                data,
                targets,
                confirming,
                stale,
            } => {
                ui.strong(t("Закрепления", "Pinned identities"));
                ui.label(format!(
                    "{} {}",
                    t("Ключи SSH:", "SSH keys:"),
                    data.ssh_pins
                ));
                ui.label(format!(
                    "{} {}",
                    t("Сертификаты RDP:", "RDP certificates:"),
                    data.rdp_pins
                ));
                ui.separator();
                ui.strong(t(
                    "Обмен текстом в сохранённых профилях RDP",
                    "Text sharing in saved RDP profiles",
                ));
                ui.label(format!(
                    "{} {}",
                    t("На сервер:", "To server:"),
                    data.to_remote
                ));
                ui.label(format!(
                    "{} {}",
                    t("С сервера:", "From server:"),
                    data.to_local
                ));
                ui.small(t(
                    "Права открытых вкладок могут отличаться.",
                    "Open tabs may have different permissions.",
                ));
                if !targets.is_empty() {
                    ui.label(format!(
                        "{} {}",
                        t("Профилей RDP:", "RDP profiles:"),
                        targets.len()
                    ));
                    if *confirming == Some(SecurityChange::Text) {
                        ui.strong(t(
                            "Отключить оба направления во всех этих профилях?",
                            "Disable both directions in all these profiles?",
                        ));
                        let confirm = ui
                            .add_enabled(
                                !*stale,
                                Button::new(t("Подтвердить отключение", "Confirm disabling")),
                            )
                            .clicked();
                        if ui.button(t("Отмена", "Cancel")).clicked() {
                            *confirming = None;
                        } else if confirm {
                            self.ws.revoke_rdp_text();
                            return DialogAction::Stay;
                        }
                    } else if ui
                        .add_enabled(
                            !*stale && confirming.is_none(),
                            Button::new(t("Отключить обмен текстом…", "Disable text sharing…")),
                        )
                        .clicked()
                    {
                        *confirming = Some(SecurityChange::Text);
                    }
                }
                if *stale {
                    warning(
                        ui,
                        t(
                            "Профили изменились. Обновите сводку.",
                            "Profiles changed. Refresh the overview.",
                        ),
                    );
                }
                ui.separator();
                ui.strong(t(
                    "Файлы и папки в профилях RDP",
                    "Files and folders in saved RDP profiles",
                ));
                let drives = &data.drives;
                for (label, count) in [
                    (t("Папки с записью:", "Writable folders:"), drives.writable),
                    (
                        t("Папки только для чтения:", "Read-only folders:"),
                        drives.read_only,
                    ),
                    (t("Отдельные файлы:", "Single files:"), drives.files),
                ] {
                    ui.label(format!("{label} {count}"));
                }
                if *confirming == Some(SecurityChange::Drives) {
                    ui.strong(t(
                        "Отозвать доступ во всех профилях RDP?",
                        "Revoke access in all RDP profiles?",
                    ));
                    ui.small(t(
                        "Открытые сеансы сохранят доступ до переподключения.",
                        "Open sessions keep access until reconnect.",
                    ));
                    let confirm = ui
                        .button(t("Подтвердить отзыв", "Confirm revocation"))
                        .clicked();
                    if ui.button(t("Отмена", "Cancel")).clicked() {
                        *confirming = None;
                    } else if confirm {
                        self.ws.revoke_rdp_drives();
                        return DialogAction::Stay;
                    }
                } else if drives.any()
                    && ui
                        .add_enabled(
                            confirming.is_none(),
                            Button::new(t(
                                "Отозвать доступ к файлам и папкам…",
                                "Revoke file and folder access…",
                            )),
                        )
                        .clicked()
                {
                    *confirming = Some(SecurityChange::Drives);
                }
                ui.separator();
                ui.strong(t("Аварийные копии редактора", "Editor recovery copies"));
                if let Some(used) = data.drafts_used {
                    let limit = ptsr_model::DraftInventory::LIMIT;
                    ui.label(format!("{} {used}/{limit}", t("Занято:", "Used:")));
                    if used >= limit {
                        warning(
                            ui,
                            t(
                                "Нет места для аварийной копии. Запись на сервер заблокирована.",
                                "No room for a recovery copy. Server save is blocked.",
                            ),
                        );
                    }
                } else {
                    warning(
                        ui,
                        t(
                            "Не удалось прочитать список черновиков.",
                            "Could not read the draft list.",
                        ),
                    );
                }
            }
        }
        ui.separator();
        let mut action = DialogAction::Stay;
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(t("Ключи серверов SSH", "SSH host keys"))
                .clicked()
                && self.ws.ssh_pins_load()
            {
                action = DialogAction::Open(Dialog::Trust(TrustForm {
                    ssh: true,
                    ..Default::default()
                }));
            }
            if ui
                .button(t("Сертификаты RDP", "RDP certificates"))
                .clicked()
                && self.ws.pins_load()
            {
                action = DialogAction::Open(Dialog::Trust(TrustForm::default()));
            }
            if ui.button(t("Черновики", "Drafts")).clicked() && self.ws.load_drafts() {
                action = DialogAction::Open(Dialog::Drafts);
            }
        });
        if ui.button(t("Обновить", "Refresh")).clicked() {
            self.ws.load_security();
        }
        action
    }

    fn draft_list(&self, ui: &mut Ui, lang: Language) -> DialogAction {
        use crate::state::DraftList;
        let t = |a, b| lang.text(a, b);
        ui.heading(t("Защищённые черновики SFTP", "Protected SFTP drafts"));
        let mut action = DialogAction::Stay;
        match &self.ws.drafts {
            DraftList::Loading => {
                ui.label(t("Чтение списка черновиков…", "Reading draft list…"));
            }
            DraftList::Unavailable => warning(
                ui,
                t(
                    "Не удалось прочитать список черновиков.",
                    "Could not read the draft list.",
                ),
            ),
            DraftList::Ready(inventory) => {
                let used = inventory.used();
                let limit = ptsr_model::DraftInventory::LIMIT;
                ui.label(format!("{} {used}/{limit}", t("Занято:", "Used:")));
                ui.label(format!(
                    "{} {} · {} {}",
                    t("Старые копии:", "Legacy copies:"),
                    inventory.legacy,
                    t("Не учитываются:", "Ignored:"),
                    inventory.ignored
                ));
                if used >= limit {
                    warning(
                        ui,
                        t(
                            "Нет места для аварийной копии. Запись на сервер заблокирована.",
                            "No room for a recovery copy. Server save is blocked.",
                        ),
                    );
                } else {
                    ui.label(t(
                        "Есть место для аварийной копии.",
                        "Room for a recovery copy is available.",
                    ));
                }
                let rows = &inventory.protected;
                if rows.is_empty() {
                    ui.label(t("Нет защищённых черновиков.", "No protected drafts."));
                    return action;
                }
                ui.label(t(
                    "Выберите копию для восстановления.",
                    "Select a copy to recover.",
                ));
                ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                    for name in rows {
                        if ui.button(name).clicked() {
                            action = DialogAction::Open(Dialog::DraftDestination {
                                name: name.clone(),
                                picker: crate::picker::Selection::default(),
                            });
                        }
                    }
                });
            }
        }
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
        let pins = if form.ssh {
            &self.ws.ssh_pins
        } else {
            &self.ws.pins
        };
        let refresh = || {
            DialogAction::Send(if form.ssh {
                Command::ListSshPins
            } else {
                Command::ListRdpPins
            })
        };
        if form.ssh {
            ui.heading(t("Отпечатки серверов SSH", "SSH host fingerprints"));
            ui.label(t("При смене ключа вход блокируется. Перед отзывом сверьте новый отпечаток с администратором.", "A changed key blocks login. Verify the new fingerprint with your administrator before revoking the old one."));
            match self.ws.ssh_revoked {
                Some(true) => {
                    ui.label(t("Доверие к ключу отозвано.", "Host key trust revoked."));
                }
                Some(false) => warning(
                    ui,
                    t(
                        "Отзыв не выполнен. Проверьте текущий список.",
                        "Revocation failed. Check the current list.",
                    ),
                ),
                None => (),
            }
        } else {
            ui.heading(t("Закреплённые сертификаты RDP", "Pinned RDP certificates"));
            ui.label(t(
            "Доверие закрепляет сертификат за адресом и портом. Пока закрепление есть, сервер с другим сертификатом по этому адресу будет отвергнут.",
            "Trust pins one certificate to an address and port. While the pin exists, a server presenting a different certificate at that address is refused.",
        ));
        }
        ui.small(t(
            "Отпечаток показан неполностью: восемь первых и четыре последних знака. Полное значение нужно только для сверки с администратором.",
            "The fingerprint is shown in part: eight leading and four trailing digits. The full value is only for checking with an administrator.",
        ));
        let mut action = DialogAction::Stay;
        if !pins.loaded() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(t("Чтение списка закреплений…", "Reading the pin list…"));
            });
            return action;
        }
        if pins.unreadable() {
            form.confirm = None;
            let message = if pins.too_large {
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
                action = refresh();
            }
            return action;
        }
        // A confirmation belongs to the exact row that was shown. If a refresh
        // removed or changed that row, the confirmation is dropped instead of
        // moving onto its neighbour.
        if let Some((host, port, fingerprint)) = &form.confirm
            && !pins.rows().iter().any(|row| {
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
                action = refresh();
            }
        });
        ui.separator();
        let rows = pins.rows();
        if rows.is_empty() {
            ui.label(if form.ssh {
                t(
                    "Нет закреплённых ключей SSH.",
                    "No SSH host keys are pinned.",
                )
            } else {
                t(
                    "Закреплённых сертификатов нет.",
                    "No certificates are pinned.",
                )
            });
        }
        let conflicts = pins.conflicts();
        ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
            for row in rows {
                ui.horizontal(|ui| {
                    ui.monospace(format!("{}:{}", row.host, row.port));
                    let shown = if form.full {
                        row.fingerprint.clone()
                    } else if form.ssh {
                        ptsr_model::pins::mask_ssh(&row.fingerprint)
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
            ui.small(if form.ssh {
                t(
                    "При следующем входе потребуется снова подтвердить ключ сервера.",
                    "The next login will require host key verification again.",
                )
            } else {
                t(
                    "Отзыв нельзя отменить: при следующем входе сертификат будет запрошен заново.",
                    "A revoke cannot be undone: the next sign-in asks about the certificate again.",
                )
            });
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
            let mut key_changed = false;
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
                        self.challenge_key = key.then(LoginKey::manual);
                    }
                    if !rdp && let Some(key) = &mut self.challenge_key {
                        if key.ui(ui, lang, self.ws.keys.list()) {
                            self.challenge_secret = Secret::default();
                            key_changed = true;
                        }
                        ui.label(t("Парольная фраза (необязательно)", "Passphrase (optional)"));
                    }
                    ui.push_id(key, |ui| self.challenge_secret.focus_ui(ui, lang, false, !key && (first || changed)));
                    false
                }
            };
            ui.horizontal(|ui| {
                let cancel = ui.button(t("Отмена", "Cancel"));
                if first && trust { cancel.request_focus(); }
                let key = self.challenge_key.as_ref().filter(|_| !rdp && !key_changed).and_then(LoginKey::path);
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
                            saved: match self.challenge_key.take() {
                                Some(LoginKey::Saved(entry)) => Some(Box::new(entry)),
                                _ => None,
                            },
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

fn deletion_preview(ui: &mut Ui, target: &ptsr_model::FolderDeletion) {
    let rows = target.folders.len() + target.profiles.len();
    let height = ui
        .spacing()
        .interact_size
        .y
        .max(ui.text_style_height(&egui::TextStyle::Body));
    ScrollArea::both()
        .id_salt(("delete-preview", &target.path))
        .max_height(130.)
        .show_rows(ui, height, rows, |ui, range| {
            for i in range {
                ui.horizontal(|ui| {
                    ui.set_min_height(height);
                    if let Some((path, tags)) = target.folders.get(i) {
                        ui.label(format!("▱ {path}"));
                        if !tags.is_empty() {
                            ui.weak(tags.join(", "));
                        }
                    } else {
                        let p = &target.profiles[i - target.folders.len()];
                        ui.label(format!("{} · {}", p.folder, p.name));
                        ui.weak(format!(
                            "{} · {}@{}:{}",
                            crate::forms::protocol_name(p.protocol),
                            p.username,
                            p.host,
                            p.port
                        ));
                    }
                });
            }
        });
}

fn confirm(
    ui: &mut Ui,
    lang: Language,
    username: &str,
    current: bool,
    command: impl FnOnce() -> Command,
) -> DialogAction {
    let user = if username.is_empty() { "—" } else { username };
    ui.label(format!("{}: {user}", lang.text("Пользователь", "Username")));
    if !current {
        warning(ui, lang.deletion_refused());
        // Keep Cancel from inheriting the confirm button's ID and pending click.
        ui.add_enabled(
            false,
            Button::new(lang.text("Удаление недоступно", "Deletion unavailable")),
        );
        return DialogAction::Stay;
    }
    warning(
        ui,
        lang.text("Действие нельзя отменить.", "This action cannot be undone."),
    );
    if ui
        .button(lang.text("Подтвердить удаление", "Confirm deletion"))
        .clicked()
    {
        DialogAction::Send(command())
    } else {
        DialogAction::Stay
    }
}
