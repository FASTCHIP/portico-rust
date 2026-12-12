use super::*;
use crate::{
    forms::{AccountForm, DialogAction, field, folder_segment_ok, settings_ui, warning},
    state::Challenge,
};

impl PorticoApp {
    pub(super) fn modal(&mut self, ctx: &egui::Context, lang: Language) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let t = |a, b| lang.text(a, b);
        let result = egui::Modal::new(egui::Id::new("portico-dialog")).show(ctx, |ui| {
            ui.set_min_width(350.0);
            let action = match &mut dialog {
                Dialog::Profile(form) => {
                    ui.heading(t("Параметры сессии", "Session details"));
                    form.ui(ui, lang, &self.ws.snapshot.accounts,&self.ws.snapshot.profiles)
                        .map_or(DialogAction::Stay, DialogAction::Send)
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
                    ui.heading(t("О приложении", "About Portico"));
                    ui.strong(portico_model::build_label());
                    ui.label(t("Автор Portico: fastchip · MIT", "Portico author: fastchip · MIT"));
                    ui.collapsing(t("Лицензия Portico", "Portico license"), |ui| {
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
                    if ui
                        .add_enabled(!path.trim().is_empty(), Button::new(t("Создать", "Create")))
                        .clicked()
                    {
                        DialogAction::Send(Command::AddFolder(path.trim().into()))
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
                        "Удаляются записи Portico внутри папки. Файлы и сеансы на серверах не затрагиваются.",
                        "Portico entries inside the folder are deleted. Files and sessions on servers are untouched.",
                    ));
                    warning(
                        ui,
                        t(
                            "Восстановить удалённые подключения в Portico нельзя.",
                            "Portico cannot restore deleted connections.",
                        ),
                    );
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
                    if ui
                        .add_enabled(editable, Button::new(t("Удалить папку", "Delete folder")))
                        .clicked()
                    {
                        DialogAction::Send(Command::DeleteFolder { path: path.clone() })
                    } else {
                        DialogAction::Stay
                    }
                }
                Dialog::Telnet(profile) => {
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
                            "Восстановить удалённое в Portico нельзя.",
                            "Portico cannot restore a deleted entry.",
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
                    let path = local.path().filter(|path| name.is_some() || path.is_file());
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
                            path.is_some() && available,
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
                }
            }
            DialogAction::Settings(settings) => self.ws.settings(settings),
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
                self.ws.confirm_telnet(&profile);
                self.focus_terminal = true;
            }
            DialogAction::Forwards(edit) => {
                self.ws.forwards_edit(edit);
                // The tunnel dialog stays open: a refused rule is reported in the
                // notice bar while the list the user is editing is still there.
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
                    use portico_model::JumpStep::*;
                    ui.heading(match step { GatewayKey=>t("Проверка ключа шлюза","Verify gateway host key"),TargetKey=>t("Проверка ключа конечного сервера","Verify target host key"),Continue=>t("Вход на шлюз выполнен","Signed in to gateway") });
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
                let accept = ui.add_enabled(valid, Button::new(if matches!(challenge, Challenge::Jump{step:portico_model::JumpStep::Continue,..}) {t("Продолжить к серверу","Continue to target")} else if trust { t("Доверять", "Trust") } else { t("Отправить", "Send") }));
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
