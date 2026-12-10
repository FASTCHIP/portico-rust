use eframe::egui::{
    self, Align2, Button, Color32, ComboBox, FontId, Key, RichText, Sense, Stroke, StrokeKind,
    TextEdit, Vec2,
};
use portico_model::{
    AccountMeta, Command, Language, PasswordChange, ProfileDraft, ProfileMeta, Protocol,
    SecretText, Settings, Theme, UI_SCALE_PERCENTAGES, UiFontWeight,
};
use std::path::PathBuf;
use zeroize::Zeroizing;

#[derive(Default)]
pub(crate) struct Secret {
    value: Zeroizing<String>,
    show: bool,
    focus_pending: bool,
}
impl Secret {
    #[cfg(test)]
    pub(crate) fn from_test_input(value: String) -> Self {
        Self {
            value: Zeroizing::new(value),
            ..Self::default()
        }
    }

    pub fn empty(&self) -> bool {
        self.value.is_empty()
    }
    pub fn take(&mut self) -> SecretText {
        SecretText::new(std::mem::take(&mut *self.value))
    }
    fn edit(&mut self, text: &str) {
        // Pre-reserve without reallocating a buffer containing secret bytes.
        if self.value.capacity() == 0 {
            self.value.reserve(4096);
        }
        if self.value.len().saturating_add(text.len()) <= 4096
            && !text.chars().any(char::is_control)
        {
            self.value.push_str(text);
        }
    }
    fn backspace(&mut self) {
        if let Some((i, _)) = self.value.char_indices().next_back() {
            let end = self.value.len();
            // SAFETY: i is a character boundary and the replaced bytes are valid ASCII.
            // Clear the deleted bytes before shrinking; String::pop alone would retain them.
            self.value.replace_range(i..end, &"\0\0\0\0"[..end - i]);
            self.value.truncate(i);
        }
    }
    pub fn ui(&mut self, ui: &mut egui::Ui, lang: Language, reveal: bool) {
        self.entry(ui, lang, reveal, false, false, false);
    }
    pub fn focus_ui(&mut self, ui: &mut egui::Ui, lang: Language, reveal: bool, first: bool) {
        self.entry(ui, lang, reveal, first, first, false);
    }
    pub fn interactive_ui(&mut self, ui: &mut egui::Ui, lang: Language, first: bool, index: usize) {
        self.entry(ui, lang, false, first && index == 0, first, true);
    }
    fn entry(
        &mut self,
        ui: &mut egui::Ui,
        lang: Language,
        reveal: bool,
        autofocus: bool,
        opening: bool,
        interactive: bool,
    ) {
        ui.horizontal(|ui| {
            let (r, response) = ui.allocate_exact_size(Vec2::new(222.0, 24.0), Sense::click());
            self.focus_pending |= autofocus;
            if response.enabled()
                && ui.is_visible()
                && (std::mem::take(&mut self.focus_pending)
                    || response.clicked()
                    || (response.hovered() && ui.input(|i| i.pointer.primary_pressed())))
            {
                response.request_focus();
            }
            let focus = response.has_focus();
            let mut handle = |ev: &egui::Event| {
                match ev {
                    egui::Event::Text(s) | egui::Event::Paste(s) => self.edit(s),
                    egui::Event::Key {
                        key: Key::Backspace,
                        pressed: true,
                        ..
                    } => self.backspace(),
                    _ => return false,
                }
                true
            };
            if focus && !opening {
                // Consume each event once, only in the focused field. Opening a dialog is not consent to reuse queued text.
                ui.input_mut(|input| input.events.retain(|ev| !handle(ev)));
            }
            let v = ui.visuals();
            ui.painter().rect(
                r,
                3.0,
                v.extreme_bg_color,
                if focus {
                    Stroke::new(2., v.selection.stroke.color)
                } else {
                    Stroke::new(1., v.weak_text_color())
                },
                StrokeKind::Inside,
            );
            let p = ui.painter().with_clip_rect(r.shrink(3.0));
            let font = FontId::monospace(13.0);
            let w = ui.fonts_mut(|f| f.glyph_width(&font, 'M')).max(1.0);
            let count = self.value.chars().count();
            if count == 0 {
                p.text(
                    r.left_center() + Vec2::new(if focus { 9.0 } else { 5.0 }, 0.0),
                    Align2::LEFT_CENTER,
                    if interactive {
                        lang.text("Введите ответ", "Enter answer")
                    } else {
                        lang.text("Введите пароль", "Enter password")
                    },
                    font.clone(),
                    v.weak_text_color(),
                );
            }
            let skip = count.saturating_sub((204.0 / w) as usize);
            for (i, c) in self.value.chars().skip(skip).enumerate() {
                p.text(
                    r.left_center() + Vec2::new(5.0 + i as f32 * w, 0.0),
                    Align2::LEFT_CENTER,
                    if reveal && self.show { c } else { '•' },
                    font.clone(),
                    v.text_color(),
                );
            }
            if focus {
                let x = r.left() + 5.0 + (count - skip) as f32 * w;
                p.vline(
                    x,
                    r.top() + 5.0..=r.bottom() - 5.0,
                    Stroke::new(2., v.text_color()),
                );
            }
            if reveal {
                ui.checkbox(
                    &mut self.show,
                    lang.text("Показать введённый", "Show typed password"),
                );
            }
            // Expose only bounds and a name; never a value or a SetValue action.
            ui.ctx().accesskit_node_builder(response.id, |node| {
                node.set_role(egui::accesskit::Role::PasswordInput);
                node.set_label(lang.text("Ручной ввод пароля", "Manual password entry"));
                node.set_bounds(egui::accesskit::Rect {
                    x0: r.min.x.into(),
                    y0: r.min.y.into(),
                    x1: r.max.x.into(),
                    y1: r.max.y.into(),
                });
                if response.enabled() {
                    node.add_action(egui::accesskit::Action::Focus);
                } else {
                    node.set_disabled();
                }
            });
            response
                .on_hover_cursor(egui::CursorIcon::Text)
                .on_hover_text(lang.text(
                    "Ручной ввод; Backspace удаляет последний символ",
                    "Manual input; Backspace deletes the last character",
                ));
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PasswordMode {
    Keep,
    Type,
    Book,
    Clear,
}
#[derive(Copy, Clone, PartialEq, Eq)]
enum RdpPage {
    General,
    Display,
    Experience,
    Export,
    Security,
}
pub(crate) struct ProfileForm {
    rdp_page: RdpPage,
    export: Box<crate::rdp_file::Export>,
    had_password: bool,
    focus_name: bool,
    draft: ProfileDraft,
    port: String,
    original: Option<(String, u16, String, Protocol)>,
    original_gateway: Option<Box<portico_model::GatewayRef>>,
    mode: PasswordMode,
    account: Option<String>,
    password: Secret,
}
impl ProfileForm {
    pub fn new(meta: Option<ProfileMeta>, folder: String) -> Self {
        let had_password = meta.as_ref().is_some_and(|p| p.has_password);
        let (draft, original) = match meta {
            Some(p) => {
                let binding = Some((p.host.clone(), p.port, p.username.clone(), p.protocol));
                (
                    ProfileDraft {
                        icon: p.icon,
                        resolution: p.resolution,
                        rdp_options: p.rdp_options,
                        gateway: p.gateway.clone(),
                        id: Some(p.id),
                        name: p.name,
                        folder: p.folder,
                        protocol: p.protocol,
                        host: p.host,
                        port: p.port,
                        username: p.username,
                    },
                    binding,
                )
            }
            None => (
                ProfileDraft {
                    icon: None,
                    resolution: Default::default(),
                    rdp_options: Default::default(),
                    gateway: None,
                    id: None,
                    name: String::new(),
                    folder,
                    protocol: Protocol::Ssh,
                    host: String::new(),
                    port: 22,
                    username: String::new(),
                },
                None,
            ),
        };
        Self {
            focus_name: true,
            had_password,
            rdp_page: RdpPage::General,
            export: Default::default(),
            original_gateway: draft.gateway.clone(),
            port: draft.port.to_string(),
            draft,
            original,
            mode: PasswordMode::Keep,
            account: None,
            password: Secret::default(),
        }
    }
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        lang: Language,
        accounts: &[AccountMeta],
        profiles: &[ProfileMeta],
    ) -> Option<Command> {
        let t = |a, b| lang.text(a, b);
        let rdp = self.draft.protocol == Protocol::Rdp;
        if rdp {
            ui.set_width((ui.ctx().content_rect().width() - 32.).clamp(180., 608.));
            ui.horizontal_wrapped(|ui| {
                for (page, name, width) in [
                    (RdpPage::General, t("Общие", "General"), 78.),
                    (RdpPage::Display, t("Экран", "Display"), 76.),
                    (RdpPage::Experience, t("Взаимодействие", "Experience"), 132.),
                    (
                        RdpPage::Export,
                        t("Ресурсы (.rdp)", "Resources (.rdp)"),
                        132.,
                    ),
                    (RdpPage::Security, t("Безопасность", "Security"), 120.),
                ] {
                    if ui
                        .add_sized(
                            [width, 26.],
                            Button::new(name).selected(self.rdp_page == page),
                        )
                        .clicked()
                    {
                        self.rdp_page = page;
                    }
                }
            });
            ui.separator();
        }
        let page_id = self.rdp_page as u8;
        let mut body = |ui: &mut egui::Ui| {
            if !rdp || self.rdp_page == RdpPage::General {
                egui::Grid::new("session-fields")
                    .num_columns(2)
                    .spacing([14.0, 8.0])
                    .show(ui, |ui| {
                        ui.label(t("Протокол", "Protocol"));
                        let prior = self.draft.protocol;
                        ComboBox::from_id_salt("session-protocol")
                            .selected_text(protocol_name(prior))
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.draft.protocol, Protocol::Ssh, "SSH");
                                ui.selectable_value(
                                    &mut self.draft.protocol,
                                    Protocol::Telnet,
                                    "Telnet",
                                );
                                ui.selectable_value(&mut self.draft.protocol, Protocol::Rdp, "RDP");
                            });
                        if prior != self.draft.protocol {
                            self.port = self.draft.protocol.default_port().to_string();
                            self.draft.gateway = None;
                            self.draft.resolution = Default::default();
                            self.draft.rdp_options = Default::default();
                            self.rdp_page = RdpPage::General;
                            self.draft.username.clear();
                            self.mode = PasswordMode::Clear;
                            self.password = Secret::default();
                            self.account = None;
                        }
                        ui.end_row();
                        let name = field(
                            ui,
                            t("Имя в списке подключений", "Connection display name"),
                            &mut self.draft.name,
                        );
                        if ui.is_visible() && name.enabled() && std::mem::take(&mut self.focus_name)
                        {
                            name.request_focus();
                        }
                        ui.label(t("Пиктограмма", "Session icon"));
                        crate::session_icons::picker(
                            ui,
                            lang,
                            self.draft.protocol,
                            &mut self.draft.icon,
                        );
                        ui.end_row();
                        field(ui, t("Папка", "Folder"), &mut self.draft.folder);
                        field(
                            ui,
                            t("Удалённый хост *", "Remote host *"),
                            &mut self.draft.host,
                        );
                        field(ui, t("Порт *", "Port *"), &mut self.port);
                        if self.draft.protocol == Protocol::Telnet {
                            return;
                        }
                        field(
                            ui,
                            t("Пользователь *", "Username *"),
                            &mut self.draft.username,
                        );
                        if self.draft.protocol == Protocol::Ssh {
                            ui.label(t("SSH-шлюз", "SSH gateway"));
                            let direct = t("Напрямую", "Direct");
                            let label = |p: &ProfileMeta| {
                                format!("{} · {}@{}:{}", p.name, p.username, p.host, p.port)
                            };
                            let current = self
                                .draft
                                .gateway
                                .as_ref()
                                .map(|g| {
                                    profiles
                                        .iter()
                                        .find(|p| p.id == g.id)
                                        .map(label)
                                        .unwrap_or_else(|| {
                                            format!("{}@{}:{}", g.username, g.host, g.port)
                                        })
                                })
                                .unwrap_or_else(|| direct.into());
                            ComboBox::from_id_salt("ssh-gateway")
                                .selected_text(current)
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut self.draft.gateway, None, direct);
                                    for p in profiles.iter().filter(|p| {
                                        p.protocol == Protocol::Ssh
                                            && p.has_password
                                            && p.gateway.is_none()
                                            && Some(&p.id) != self.draft.id.as_ref()
                                    }) {
                                        ui.selectable_value(
                                            &mut self.draft.gateway,
                                            Some(portico_model::GatewayRef::from_profile(p)),
                                            label(p),
                                        );
                                    }
                                });
                            ui.end_row();
                            ui.label("");
                            ui.small(t(
                                "Для шлюза нужен профиль с сохранённым паролем.",
                                "The gateway needs a profile with a saved password.",
                            ));
                            ui.end_row();
                        }
                        ui.label(t("Пароль", "Password"));
                        let prior = self.mode;
                        ComboBox::from_id_salt("password-mode")
                            .selected_text(password_mode_name(self.mode, lang, self.draft.protocol))
                            .show_ui(ui, |ui| {
                                for mode in [
                                    PasswordMode::Keep,
                                    PasswordMode::Type,
                                    PasswordMode::Book,
                                    PasswordMode::Clear,
                                ] {
                                    ui.selectable_value(
                                        &mut self.mode,
                                        mode,
                                        password_mode_name(mode, lang, self.draft.protocol),
                                    );
                                }
                            });
                        if prior != self.mode {
                            self.password = Secret::default();
                            self.account = None;
                        }
                        ui.end_row();
                        match self.mode {
                            PasswordMode::Type => {
                                ui.label(t("Новый пароль", "New password"));
                                self.password.focus_ui(ui, lang, true, prior != self.mode);
                                ui.end_row();
                            }
                            PasswordMode::Book => {
                                ui.label(t("Учётная запись", "Account"));
                                let mut picked = self.account.clone();
                                ComboBox::from_id_salt("account-source")
                                    .selected_text(
                                        accounts
                                            .iter()
                                            .find(|a| Some(&a.id) == picked.as_ref())
                                            .map(|a| a.name.as_str())
                                            .unwrap_or(t("Выберите запись", "Select an account")),
                                    )
                                    .show_ui(ui, |ui| {
                                        for a in accounts {
                                            ui.selectable_value(
                                                &mut picked,
                                                Some(a.id.clone()),
                                                format!("{} · {}", a.name, a.username),
                                            );
                                        }
                                    });
                                if picked != self.account
                                    && let Some(account) =
                                        accounts.iter().find(|a| Some(&a.id) == picked.as_ref())
                                {
                                    self.draft.username.clone_from(&account.username);
                                }
                                self.account = picked;
                                ui.end_row();
                            }
                            _ => {}
                        }
                    });
                if self.draft.protocol == Protocol::Rdp {
                    ui.small(match self.mode {
              PasswordMode::Keep if self.had_password => t("В профиле есть пароль. Если адрес и пользователь не изменятся, он будет использован после проверки сертификата.","A password is saved. It will be used after certificate verification if the endpoint and user stay unchanged."),
              PasswordMode::Keep|PasswordMode::Clear => t("Для подключения будет запрошен разовый пароль после проверки сертификата.","A one-time password will be requested after certificate verification."),
              PasswordMode::Type|PasswordMode::Book =>t("После сохранения этот пароль будет использован при следующем подключении, только после проверки сертификата.","After saving, this password will be used on the next connection, only after certificate verification.")});
                }
            } else if self.rdp_page == RdpPage::Display {
                ui.strong(t(
                    "Разрешение удалённого рабочего стола",
                    "Remote desktop resolution",
                ));
                egui::ComboBox::from_id_salt("rdp-resolution")
                    .selected_text(self.draft.resolution.label())
                    .show_ui(ui, |ui| {
                        for r in portico_model::rdp::Resolution::ALL {
                            ui.selectable_value(&mut self.draft.resolution, r, r.label());
                        }
                    });
                use portico_model::rdp::Depth::*;
                ui.label(t("Глубина цвета", "Color depth"));
                ui.horizontal(|ui| {
                    for (d, label) in [
                        (Auto, t("Авто", "Auto")),
                        (Bpp16, "16 bpp"),
                        (Bpp24, "24 bpp"),
                        (Bpp32, "32 bpp"),
                    ] {
                        ui.selectable_value(&mut self.draft.rdp_options.depth, d, label);
                    }
                });
                ui.small(t("Запрашивается у сервера при следующем входе. Масштаб открытой вкладки не меняется.","Requested from the server at the next login. Does not change the zoom of the open tab."));
            } else if self.rdp_page == RdpPage::Experience {
                let o = &mut self.draft.rdp_options;
                ui.strong(t("Запрашивать при подключении", "Request on connection"));
                for (flag, ru, en) in [
                    (&mut o.wallpaper, "Фон рабочего стола", "Desktop background"),
                    (
                        &mut o.dragging,
                        "Содержимое окна при перетаскивании",
                        "Window contents while dragging",
                    ),
                    (&mut o.animations, "Анимация меню", "Menu animations"),
                    (&mut o.styles, "Визуальные стили", "Visual styles"),
                    (&mut o.smoothing, "Сглаживание шрифтов", "Font smoothing"),
                    (
                        &mut o.composition,
                        "Композиция рабочего стола",
                        "Desktop composition",
                    ),
                ] {
                    ui.checkbox(flag, t(ru, en));
                }
                ui.small(t(
                    "Сервер может ограничить эффекты своей политикой.",
                    "Server policy may restrict effects.",
                ));
            } else if self.rdp_page == RdpPage::Export {
                self.export.ui(
                    ui,
                    lang,
                    &self.draft.host,
                    &self.port,
                    &self.draft.username,
                    (self.draft.resolution, self.draft.rdp_options),
                );
            } else {
                ui.strong(t("Проверка сервера", "Server verification"));
                ui.radio_value(
                    &mut self.draft.rdp_options.strict_name,
                    false,
                    t(
                        "Предупреждать при несовпадении IP и разрешать доверие по отпечатку",
                        "Warn on IP mismatch and allow fingerprint approval",
                    ),
                );
                ui.radio_value(
                    &mut self.draft.rdp_options.strict_name,
                    true,
                    t(
                        "Требовать совпадения имени или IP",
                        "Require a matching name or IP",
                    ),
                );
                ui.label(t("При первом входе сверьте SHA-256 сертификата. Изменившийся сертификат блокирует подключение до отправки пароля.","Verify the certificate SHA-256 on first use. A changed certificate blocks the connection before credentials are sent."));
                ui.small(t("Встроенный клиент: NLA / NTLM, сертификат RSA. Kerberos и перенаправление локальных устройств не поддерживаются.","Built-in client: NLA / NTLM and RSA certificate. Kerberos and local device redirection are not supported."));
            }
        };
        if rdp {
            let height = (ui.ctx().content_rect().height() - 190.).clamp(72., 350.);
            egui::ScrollArea::vertical()
                .id_salt(("rdp-page", page_id))
                .max_height(height)
                .min_scrolled_height(height)
                .auto_shrink([false, false])
                .show(ui, |ui| body(ui));
        } else {
            body(ui);
        }
        let port = self.port.trim().parse::<u16>().ok().filter(|p| *p != 0);
        let binding_changed = self
            .original
            .as_ref()
            .is_some_and(|(host, p, user, proto)| {
                host != self.draft.host.trim()
                    || Some(*p) != port
                    || user != self.draft.username.trim()
                    || *proto != self.draft.protocol
            });
        let binding_changed = binding_changed || self.draft.gateway != self.original_gateway;
        if binding_changed && self.mode == PasswordMode::Keep {
            ui.label(t(
                "Изменён адрес, шлюз или пользователь: прежний пароль не будет перенесён.",
                "The endpoint, gateway or username changed: the previous password will not be carried over.",
            ));
        }
        let valid = !self.draft.name.trim().is_empty()
            && !self.draft.host.trim().is_empty()
            && port.is_some()
            && (self.draft.protocol == Protocol::Telnet
                || (!self.draft.username.trim().is_empty()
                    && match self.mode {
                        PasswordMode::Type => !self.password.empty(),
                        PasswordMode::Book => accounts
                            .iter()
                            .any(|a| Some(&a.id) == self.account.as_ref()),
                        _ => true,
                    }));
        if ui
            .add_enabled(valid, Button::new(t("Сохранить", "Save")))
            .clicked()
        {
            let mut draft = self.draft.clone();
            draft.port = port.expect("validated port");
            for field in [
                &mut draft.name,
                &mut draft.folder,
                &mut draft.host,
                &mut draft.username,
            ] {
                *field = field.trim().into();
            }
            let password = if draft.protocol == Protocol::Telnet {
                draft.username.clear();
                PasswordChange::Clear
            } else {
                match self.mode {
                    PasswordMode::Keep if !binding_changed => PasswordChange::Keep,
                    PasswordMode::Keep | PasswordMode::Clear => PasswordChange::Clear,
                    PasswordMode::Type => PasswordChange::New(self.password.take()),
                    PasswordMode::Book => {
                        PasswordChange::FromAccount(self.account.take().expect("validated account"))
                    }
                }
            };
            Some(Command::SaveProfile { draft, password })
        } else {
            None
        }
    }
}
fn password_mode_name(mode: PasswordMode, lang: Language, protocol: Protocol) -> &'static str {
    match mode {
        PasswordMode::Keep => lang.text("Не менять", "Leave unchanged"),
        PasswordMode::Type => lang.text("Ввести вручную", "Enter manually"),
        PasswordMode::Book => lang.text("Из книги учётных записей", "From account book"),
        PasswordMode::Clear if protocol == Protocol::Rdp => {
            lang.text("Разовый пароль", "One-time password")
        }
        PasswordMode::Clear => lang.text("Очистить", "Clear"),
    }
}
pub(crate) fn protocol_name(p: Protocol) -> &'static str {
    match p {
        Protocol::Ssh => "SSH",
        Protocol::Rdp => "RDP",
        Protocol::Telnet => "Telnet",
    }
}

pub(crate) struct AccountForm {
    id: Option<String>,
    name: String,
    username: String,
    password: Secret,
}
impl AccountForm {
    pub fn new(a: Option<AccountMeta>) -> Self {
        if let Some(a) = a {
            Self {
                id: Some(a.id),
                name: a.name,
                username: a.username,
                password: Secret::default(),
            }
        } else {
            Self {
                id: None,
                name: String::new(),
                username: String::new(),
                password: Secret::default(),
            }
        }
    }
    pub fn ui(&mut self, ui: &mut egui::Ui, lang: Language) -> Option<Command> {
        let t = |a, b| lang.text(a, b);
        egui::Grid::new("account-fields")
            .num_columns(2)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                field(
                    ui,
                    t("Имя записи *", "Account display name *"),
                    &mut self.name,
                );
                field(ui, t("Пользователь *", "Username *"), &mut self.username);
                ui.label(t("Пароль", "Password"));
                self.password.ui(ui, lang, true);
                ui.end_row();
            });
        if self.id.is_some() {
            ui.small(t(
                "Пустой пароль оставит сохранённый без изменений.",
                "Leave the password empty to keep the stored one.",
            ));
        }
        let valid = !self.name.trim().is_empty()
            && !self.username.trim().is_empty()
            && (self.id.is_some() || !self.password.empty());
        if !ui
            .add_enabled(valid, Button::new(t("Сохранить", "Save")))
            .clicked()
        {
            return None;
        }
        let name = self.name.trim().into();
        let username = self.username.trim().into();
        Some(match &self.id {
            Some(id) => Command::EditAccount {
                id: id.clone(),
                name,
                username,
                password: (!self.password.empty()).then(|| self.password.take()),
            },
            None => Command::CreateAccount {
                name,
                username,
                password: self.password.take(),
            },
        })
    }
}

pub(crate) enum Dialog {
    About,
    Tools(crate::tools::Tool),
    Profile(ProfileForm),
    Accounts,
    Account(AccountForm),
    Settings(Settings),
    DeleteProfile {
        id: String,
        name: String,
    },
    DeleteAccount {
        id: String,
        name: String,
    },
    Promote {
        id: String,
        name: String,
    },
    Folder(String),
    /// Rename only the last segment; children and sessions move with the folder.
    RenameFolder {
        path: String,
        name: String,
    },
    /// Remove the folder, its child folders and every stored session inside.
    DeleteFolder {
        path: String,
    },
    Telnet(ProfileMeta),
    DeleteRemote {
        pane: u64,
        dir: String,
        name: String,
        is_dir: bool,
    },
    Transfer {
        pane: u64,
        dir: String,
        name: Option<String>,
        local: crate::picker::Selection,
    },
}

pub(crate) enum DialogAction {
    Split {
        owner: u64,
        split: crate::state::Split,
    },
    Stay,
    Close,
    Open(Dialog),
    Send(Command),
    Settings(Settings),
    ConnectTelnet(ProfileMeta),
}

/// Mirrors the profile store's rules for one folder segment so the dialog does
/// not offer a name the store would refuse. The store stays the authority.
pub(crate) fn folder_segment_ok(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && name.chars().count() <= 1024
        && !matches!(name, "." | "..")
        && !name.contains(['/', '\\'])
        && !name.chars().any(|c| {
            c.is_control()
                || matches!(c,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

pub(crate) fn field(ui: &mut egui::Ui, label: &str, value: &mut String) -> egui::Response {
    let id = ui.label(label).id;
    let mut r = ui
        .add(TextEdit::singleline(value).desired_width(255.0))
        .labelled_by(id);
    if r.has_focus() {
        ui.painter().rect_stroke(
            r.rect,
            3.0,
            Stroke::new(2., ui.visuals().selection.stroke.color),
            StrokeKind::Inside,
        );
    }
    if r.enabled() && ui.is_visible() && ui.clip_rect().intersects(r.rect) {
        use egui::accesskit::{Action, ActionData};
        let mut changed = false;
        ui.input_mut(|input| {
            input.consume_accesskit_action_requests(r.id, |request| {
                if request.action != Action::SetValue {
                    return false;
                }
                if let Some(ActionData::Value(text)) = &request.data
                    && text.len() <= 32_767
                    && !text
                        .chars()
                        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
                    && value.as_str() != text.as_ref()
                {
                    value.clear();
                    value.push_str(text);
                    changed = true;
                }
                true
            });
        });
        ui.ctx()
            .accesskit_node_builder(r.id, |node| node.add_action(Action::SetValue));
        if changed {
            r.mark_changed();
            ui.ctx().request_repaint();
        }
    }
    ui.end_row();
    r
}
fn theme_name(theme: Theme, lang: Language) -> &'static str {
    match theme {
        Theme::Light => lang.text("Светлая", "Light"),
        Theme::Dark => lang.text("Тёмная", "Dark"),
        Theme::BlackGreen => lang.text("Чёрно-зелёная", "Black & green"),
    }
}
fn weight_name(weight: UiFontWeight, lang: Language) -> &'static str {
    match weight {
        UiFontWeight::Light => lang.text("Тонкий", "Light weight"),
        UiFontWeight::Regular => lang.text("Обычный", "Regular"),
        UiFontWeight::Bold => lang.text("Жирный", "Bold"),
    }
}
pub(crate) fn settings_ui(ui: &mut egui::Ui, form: &mut Settings, lang: Language) -> DialogAction {
    let t = |a, b| lang.text(a, b);
    // Keep the reset and Save outside the scrolling field list: at 150% on the
    // 650x420 minimum window both must stay reachable without scrolling.
    if ui
        .button(t("Сбросить оформление", "Reset appearance"))
        .on_hover_text(t(
            "Вернуть масштаб 100% и обычную толщину шрифта",
            "Return to 100% scale and regular weight",
        ))
        .clicked()
    {
        form.ui_scale_percent = 100;
        form.ui_font_weight = UiFontWeight::Regular;
    }
    let room = (ui.ctx().content_rect().height() - 170.0).max(88.0);
    egui::ScrollArea::vertical()
        .id_salt("settings-fields-scroll")
        .max_height(room)
        .show(ui, |ui| {
            egui::Grid::new("settings-fields")
                .num_columns(2)
                .spacing([14.0, 8.0])
                .show(ui, |ui| {
                    ui.label(t("Язык интерфейса", "Interface language"));
                    ComboBox::from_id_salt("settings-language")
                        .selected_text(form.language.text("Русский", "English"))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut form.language, Language::Ru, "Русский");
                            ui.selectable_value(&mut form.language, Language::En, "English");
                        });
                    ui.end_row();
                    ui.label(t("Тема", "Theme"));
                    ComboBox::from_id_salt("settings-theme")
                        .selected_text(theme_name(form.theme, lang))
                        .show_ui(ui, |ui| {
                            for theme in [Theme::Light, Theme::Dark, Theme::BlackGreen] {
                                ui.selectable_value(
                                    &mut form.theme,
                                    theme,
                                    theme_name(theme, lang),
                                );
                            }
                        });
                    ui.end_row();
                    ui.label(t("Масштаб интерфейса", "Interface scale"));
                    ComboBox::from_id_salt("settings-scale")
                        .selected_text(format!("{}%", form.ui_scale_percent))
                        .show_ui(ui, |ui| {
                            for percent in UI_SCALE_PERCENTAGES {
                                ui.selectable_value(
                                    &mut form.ui_scale_percent,
                                    percent,
                                    format!("{percent}%"),
                                );
                            }
                        });
                    ui.end_row();
                    ui.label(t("Толщина шрифта", "Font weight"));
                    ComboBox::from_id_salt("settings-weight")
                        .selected_text(weight_name(form.ui_font_weight, lang))
                        .show_ui(ui, |ui| {
                            for weight in [
                                UiFontWeight::Light,
                                UiFontWeight::Regular,
                                UiFontWeight::Bold,
                            ] {
                                ui.selectable_value(
                                    &mut form.ui_font_weight,
                                    weight,
                                    weight_name(weight, lang),
                                );
                            }
                        });
                    ui.end_row();
                    ui.label(t("Размер шрифта терминала", "Terminal font size"));
                    ComboBox::from_id_salt("settings-size")
                        .selected_text(form.font_size.to_string())
                        .show_ui(ui, |ui| {
                            for n in [12, 14, 16, 18, 20, 24] {
                                ui.selectable_value(&mut form.font_size, n, n.to_string());
                            }
                        });
                    ui.end_row();
                    ui.label(t(
                        "Строк истории новых вкладок",
                        "Scrollback lines in new tabs",
                    ));
                    ComboBox::from_id_salt("settings-history")
                        .selected_text(form.history.to_string())
                        .show_ui(ui, |ui| {
                            for n in [1000, 5000, 10000, 50000] {
                                ui.selectable_value(&mut form.history, n, n.to_string());
                            }
                        });
                    ui.end_row();
                    ui.checkbox(
                        &mut form.copy_on_select,
                        t(
                            "Копировать выделение SSH при отпускании мыши",
                            "Copy SSH selection on mouse release",
                        ),
                    );
                    ui.end_row();
                    ui.checkbox(&mut form.ssh_metrics, t("Метрики SSH", "SSH host metrics"));
                    ui.end_row();
                    ui.label(t("Ширина боковой панели", "Sidebar width"));
                    ui.add(egui::DragValue::new(&mut form.sidebar_width).range(180..=900));
                    ui.end_row();
                });
        });
    let save = ui.button(t("Сохранить", "Save")).clicked();
    ui.small(t(
        "Масштаб и толщина шрифта не меняют размер шрифта терминала.",
        "Interface scale and font weight do not change the terminal font size.",
    ));
    ui.small(t(
        "Параметры экрана RDP находятся в свойствах подключения.",
        "RDP display options are in connection properties.",
    ));
    if save {
        DialogAction::Settings(form.clone())
    } else {
        DialogAction::Stay
    }
}
pub(crate) fn valid_local(path: &str) -> Option<PathBuf> {
    let path = path.trim();
    let p = PathBuf::from(path);
    (p.is_absolute() && p.file_name().is_some() && !path.chars().any(char::is_control)).then_some(p)
}
pub(crate) fn warning(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).color(if ui.visuals().dark_mode {
        Color32::LIGHT_RED
    } else {
        Color32::from_rgb(160, 28, 28)
    }));
}
