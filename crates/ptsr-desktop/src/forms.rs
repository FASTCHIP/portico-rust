use eframe::egui::{
    self, Align2, Button, Color32, ComboBox, FontId, Key, RichText, Sense, Stroke, StrokeKind,
    TextEdit, Vec2,
};
use ptsr_model::rdp::DriveAccess;
use ptsr_model::{
    AccountMeta, Command, Language, PasswordChange, ProfileDraft, ProfileMeta, Protocol,
    SecretText, Settings, Theme, UI_SCALE_PERCENTAGES, UiFontWeight,
};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

mod plan;

#[derive(Default)]
pub(crate) struct Secret {
    value: Zeroizing<String>,
    reveal_until: Option<f64>,
    focus_pending: bool,
}
impl Secret {
    fn reveal_control(&mut self, ui: &mut egui::Ui, lang: Language) -> bool {
        // Use the frame's monotonic clock, not a count of repaints. A click
        // on a stale checked box must not start another interval on resume.
        let now = ui.input(|i| i.time);
        let expired = self.reveal_until.is_some_and(|end| now >= end);
        if expired {
            self.reveal_until = None;
            ui.ctx().request_repaint();
        }
        let mut shown = self.reveal_until.is_some();
        let label = lang.text("Показать на 10 с", "Show for 10 s");
        if ui
            .add_enabled(!expired, egui::Checkbox::new(&mut shown, label))
            .changed()
        {
            self.reveal_until = shown.then_some(now + 10.0);
        }
        if let Some(end) = self.reveal_until {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64(end - now));
        }
        shown
    }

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
        self.reveal_until = None;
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
            let shown = reveal && self.reveal_control(ui, lang);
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
                    if shown { c } else { '•' },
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
    Share,
    Export,
    Security,
}
/// The "Local folder" page: an empty picker until the person chooses a folder,
/// and the profile whose grant the store was already asked about.
struct ShareDraft {
    pick: crate::picker::Selection,
    choosing: DriveAccess,
    asked: Option<String>,
    /// The folder this page showed last for `shown.0`, so a change made in
    /// another window can be named instead of silently swapping the folder.
    shown: Option<(String, Option<PathBuf>, Option<DriveAccess>)>,
    /// The profile whose answer this page caused by its own write: a change it
    /// made itself must not be reported as somebody else's.
    written: Option<String>,
    /// A local queue refusal has no matching store reply. Keep it visible
    /// until another explicit action instead of retrying on each repaint.
    refused: Option<ShareDispatch>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum ShareDispatch {
    Read,
    Write,
}
/// Whether the grant page may offer a revoke right now. A revoke while the
/// system dialog is still running would race its late answer: the folder would
/// come straight back as a fresh write without a new confirmation, so a person
/// who took the grant away would see it return. A command already queued by
/// this page refuses the second one too, so one frame never carries two writes.
fn revoke_offered(known: bool, has_folder: bool, dialog_running: bool, queued: bool) -> bool {
    known && has_folder && !dialog_running && !queued
}
/// Whether the grant page may ask the store again right now. "Refresh" is the
/// only control here that produces a read, and a read is not free: it marks the
/// answer as pending, so the page drops back to "reading" and the folder picker
/// is disabled. Asking it while this page's system dialog is running hides the
/// very choice being made and makes that choice wait for a second answer;
/// asking it in the same frame as a queued write puts two answers into the one
/// slot the page compares against, and only the first one that arrives is kept.
/// Both are refused instead of quietly losing what the person did.
fn refresh_offered(known: bool, dialog_running: bool, queued: bool) -> bool {
    known && !dialog_running && !queued
}

/// Whether the folder the person just picked is the one the store already
/// holds, so the page may leave without writing.
///
/// A write for a folder that is already in effect costs a full round trip: the
/// page drops back to "Reading the grant…" for an answer it is already showing,
/// and a store that cannot be written at this moment (a read-only volume, a file
/// held by a backup) answers with a refusal for a folder that is still shared.
/// The comparison is therefore the narrowest one that can only make two
/// spellings of one path equal — the `\\?\` and `\\?\UNC\` prefixes the system
/// dialog may add against the canonical form the store keeps, trailing
/// separators, and, on Windows where the filesystem ignores case, ASCII case.
/// Anything else, including a folder that merely looks similar, is a new choice
/// and goes to the store, which stays the only judge of what it keeps.
fn same_folder(stored: Option<&Path>, picked: &Path) -> bool {
    let Some(stored) = stored else {
        return false;
    };
    let kept = comparable_for(stored, cfg!(windows));
    let chosen = comparable_for(picked, cfg!(windows));
    if cfg!(windows) {
        kept.eq_ignore_ascii_case(&chosen)
    } else {
        kept == chosen
    }
}

/// The bytes of `path` with exactly those spelling differences the filesystem
/// itself ignores removed, and nothing else.
fn comparable_for(path: &Path, windows: bool) -> Vec<u8> {
    let bytes = path.as_os_str().as_encoded_bytes();
    if !windows {
        // A backslash is part of the folder name on POSIX.
        let end = bytes
            .iter()
            .rposition(|&b| b != b'/')
            .map_or(bytes.len().min(1), |i| i + 1);
        return bytes[..end].to_vec();
    }
    let mut out = match bytes.strip_prefix(br"\\?\") {
        Some(rest)
            if rest
                .get(..4)
                .is_some_and(|head| head.eq_ignore_ascii_case(br"UNC\")) =>
        {
            let mut unc = br"\\".to_vec();
            unc.extend_from_slice(&rest[4..]);
            unc
        }
        Some(rest) => rest.to_vec(),
        None => bytes.to_vec(),
    };
    while out.len() > 1 && matches!(out.last(), Some(b'\\' | b'/')) {
        // "C:\" is the root of a drive; "C:" alone is that drive's current
        // folder, so the separator is part of the meaning there.
        if out.len() == 3 && out[1] == b':' {
            break;
        }
        out.pop();
    }
    out
}

fn gateway_label(p: &ProfileMeta) -> String {
    let last = format!("{} · {}@{}:{}", p.name, p.username, p.host, p.port);
    match &p.gateway {
        Some(first) => format!("{}@{}:{} → {last}", first.username, first.host, first.port),
        None => last,
    }
}

fn eligible_gateway(p: &ProfileMeta, exclude: Option<&str>) -> bool {
    p.has_password
        && Some(p.id.as_str()) != exclude
        && p.gateway.as_ref().is_none_or(|first| {
            p.protocol == Protocol::Ssh && first.via.is_none() && Some(first.id.as_str()) != exclude
        })
}

pub(crate) struct ProfileForm {
    rdp_page: RdpPage,
    /// The grant page's own state: the folder picker, the profile the store was
    /// already asked about, and the write the page produced. Boxed because the
    /// details window keeps this form inside an enum where size matters.
    share: Box<ShareDraft>,
    /// A command produced by a page rather than by the Save button (the grant
    /// write); it takes the same one-command-per-frame path as Save.
    pending: Option<Box<Command>>,
    export: Box<crate::rdp_file::Export>,
    import: Box<crate::rdp_file::Import>,
    had_password: bool,
    focus_name: bool,
    draft: ProfileDraft,
    port: String,
    tags_text: String,
    original: Option<(String, u16, String, Protocol)>,
    original_gateway: Option<Box<ptsr_model::GatewayRef>>,
    mode: PasswordMode,
    account: Option<String>,
    password: Secret,
}
impl ProfileForm {
    /// Tests only: count the grant page's system dialog as running, so the page
    /// can be driven without opening a real window.
    #[cfg(test)]
    pub(crate) fn pretend_dialog(&mut self) {
        self.share.pick.pretend_dialog();
    }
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
                        tags: p.tags,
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
                    tags: Vec::new(),
                },
                None,
            ),
        };
        Self::from_draft(draft, original, had_password)
    }
    /// A new profile that inherits the settings of an existing one: the
    /// destination, the name and the password start empty.
    pub fn from_template(meta: &ProfileMeta) -> Self {
        Self::from_draft(plan::prefill_from(meta), None, false)
    }
    fn from_draft(
        draft: ProfileDraft,
        original: Option<(String, u16, String, Protocol)>,
        had_password: bool,
    ) -> Self {
        let tags_text = draft.tags.join(", ");
        Self {
            focus_name: true,
            had_password,
            rdp_page: RdpPage::General,
            share: Box::new(ShareDraft {
                pick: crate::picker::Selection::folder(),
                choosing: DriveAccess::WritableFolder,
                asked: None,
                shown: None,
                written: None,
                refused: None,
            }),
            pending: None,
            export: Default::default(),
            import: Default::default(),
            original_gateway: draft.gateway.clone(),
            port: draft.port.to_string(),
            tags_text,
            draft,
            original,
            mode: PasswordMode::Keep,
            account: None,
            password: Secret::default(),
        }
    }
    /// Applies what a `.rdp` file said, key by key. Only keys the file really
    /// carried are applied, the tab's own clipboard policy is never touched, and
    /// a size the tab cannot request leaves the chosen one in place.
    fn apply_import(&mut self, params: ptsr_model::rdp::file::Imported) {
        let set = |key: &str| params.applied.iter().any(|k| k == key);
        if let Some(host) = params.host {
            self.draft.host = host;
        }
        if let Some(port) = params.port {
            self.port = port.to_string();
        }
        if let Some(user) = params.username {
            self.draft.username = user;
        }
        if let Some(resolution) = params.resolution {
            self.draft.resolution = resolution;
        }
        let o = &mut self.draft.rdp_options;
        if let Some(depth) = params.depth {
            o.depth = depth;
        }
        if set("authentication level") {
            o.strict_name = params.options.strict_name;
        }
        // A preset masks the individual flags. Start from the settings the
        // user sees, but don't leave the preset for an address-only import.
        let mut effects = o.effective();
        let mut explicit = false;
        for (key, value, slot) in [
            (
                "disable wallpaper",
                params.options.wallpaper,
                &mut effects.wallpaper,
            ),
            (
                "disable full window drag",
                params.options.dragging,
                &mut effects.dragging,
            ),
            (
                "disable menu anims",
                params.options.animations,
                &mut effects.animations,
            ),
            ("disable themes", params.options.styles, &mut effects.styles),
            (
                "allow font smoothing",
                params.options.smoothing,
                &mut effects.smoothing,
            ),
            (
                "allow desktop composition",
                params.options.composition,
                &mut effects.composition,
            ),
        ] {
            if set(key) {
                *slot = value;
                explicit = true;
            }
        }
        if explicit {
            effects.link = ptsr_model::rdp::LinkProfile::Manual;
            *o = effects;
        }
    }
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        lang: Language,
        accounts: &[AccountMeta],
        profiles: &[ProfileMeta],
        share: &crate::state::RdpShare,
        drive: &crate::state::RdpDrive,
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
                    (RdpPage::Share, t("Локальная папка", "Local folder"), 132.),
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
                        && self.rdp_page != page
                    {
                        self.password.reveal_until = None;
                        if self.rdp_page == RdpPage::Share {
                            self.share.pick = crate::picker::Selection::folder();
                            self.share.choosing = DriveAccess::WritableFolder;
                        }
                        self.rdp_page = page;
                        // Re-entering the grant page asks the store again instead
                        // of showing what another window may have changed since.
                        self.share.asked = None;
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
                            // A user-chosen port survives a protocol switch; only a
                            // foreign default (or an empty field) is replaced.
                            let typed = self.port.trim().parse::<u16>().ok();
                            self.port = plan::autofill_port(typed, self.draft.protocol).to_string();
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
                        field(ui, t("Метки", "Tags"), &mut self.tags_text).on_hover_text(t(
                            "Через запятую или пробел, до 16 меток. Фильтр в списке: #метка",
                            "Comma or space separated, up to 16 tags. Sidebar filter: #tag",
                        ));
                        field(
                            ui,
                            t("Удалённый хост *", "Remote host *"),
                            &mut self.draft.host,
                        );
                        field(ui, t("Порт *", "Port *"), &mut self.port);
                        if !plan::shows(self.draft.protocol, plan::FormField::Username) {
                            return;
                        }
                        field(
                            ui,
                            t("Пользователь *", "Username *"),
                            &mut self.draft.username,
                        );
                        if plan::shows(self.draft.protocol, plan::FormField::SshGateway) {
                            ui.label(t("SSH-шлюз", "SSH gateway"));
                            let direct = t("Напрямую", "Direct");
                            let label = gateway_label;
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
                                            && eligible_gateway(p, self.draft.id.as_deref())
                                    }) {
                                        ui.selectable_value(
                                            &mut self.draft.gateway,
                                            Some(ptsr_model::GatewayRef::from_profile(p)),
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
                ui.checkbox(
                    &mut self.draft.rdp_options.dual_monitor,
                    t(
                        "Запросить два виртуальных монитора рядом",
                        "Request two virtual monitors side by side",
                    ),
                );
                if self.draft.rdp_options.dual_monitor {
                    ui.strong(t(
                        "Запрос: 2 × (1024 × 768), фиксированный размер 2048 × 768",
                        "Request: 2 × (1024 × 768), fixed desktop 2048 × 768",
                    ));
                    ui.small(t(
                        "Без поддержки на сервере возможен один широкий экран.",
                        "The server may provide one wide display instead.",
                    ));
                } else {
                    ui.strong(t(
                        "Разрешение удалённого рабочего стола",
                        "Remote desktop resolution",
                    ));
                    egui::ComboBox::from_id_salt("rdp-resolution")
                        .selected_text(self.draft.resolution.label())
                        .show_ui(ui, |ui| {
                            for r in ptsr_model::rdp::Resolution::ALL {
                                ui.selectable_value(&mut self.draft.resolution, r, r.label());
                            }
                        });
                }
                use ptsr_model::rdp::Depth::*;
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
                use ptsr_model::rdp::LinkProfile;
                ui.strong(t("Канал при следующем входе", "Connection on next login"));
                ui.horizontal_wrapped(|ui| {
                    for (mode, label) in [
                        (LinkProfile::Manual, t("Вручную", "Manual")),
                        (LinkProfile::Low, t("Экономный", "Low bandwidth")),
                        (LinkProfile::Lan, t("Локальная сеть", "LAN")),
                    ] {
                        ui.selectable_value(&mut o.link, mode, label);
                    }
                });
                let mut preview = o.effective();
                let manual = o.link == LinkProfile::Manual;
                ui.add_enabled_ui(manual, |ui| {
                    let o = if manual { &mut *o } else { &mut preview };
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
                });
                ui.small(t(
                    "Сервер может ограничить эффекты своей политикой.",
                    "Server policy may restrict effects.",
                ));
                ui.separator();
                ui.strong(t("Обмен текстом", "Text sharing"));
                ui.checkbox(
                    &mut o.clipboard.to_remote,
                    t(
                        "Из системного буфера в сеанс",
                        "System clipboard to session",
                    ),
                );
                ui.checkbox(
                    &mut o.clipboard.to_local,
                    t("Из сеанса в системный буфер", "Session to system clipboard"),
                );
                use ptsr_model::rdp::clipboard::Caution;
                let note = match o.clipboard.caution() {
                    Some(Caution::NotAdvertised) => t("Канал выключен", "Channel off"),
                    Some(Caution::LocalPasteBlocked) => t("Только в сеанс", "To session only"),
                    Some(Caution::RemotePasteBlocked) => t("Только из сеанса", "From session only"),
                    None => t("Оба направления", "Both directions"),
                };
                ui.small(note);
                ui.small(t(
                    "В выбранных направлениях текст до 256 КиБ передаётся автоматически, без запроса. Входящий текст заменяет содержимое системного буфера.",
                    "Text up to 256 KiB transfers automatically in the selected directions without asking. Incoming text replaces the system clipboard contents.",
                ));
                ui.small(t(
                    "Текущий сеанс не изменится. При переподключении действуют новые запреты. Чтобы расширить доступ, войдите вручную.",
                    "The current session is unchanged. Reconnecting applies new restrictions. To allow more access, sign in manually.",
                ));
            } else if self.rdp_page == RdpPage::Share {
                ui.strong(t("Доступ к файлу или папке", "File or folder access"));
                let drive_name = ptsr_model::rdp::RDP_SHARE_DOS_NAME;
                ui.label(t(
                    "Текущий сеанс не изменится. Автоподключение только ограничивает доступ. Чтобы дать больше прав или сменить файл или папку, войдите вручную.",
                    "The current session is unchanged. Automatic retries can only restrict access. To grant more access or switch files or folders, sign in manually.",
                ));
                match self.draft.id.clone() {
                    None => {
                        ui.small(t(
                            "Сначала сохраните профиль: согласие привязано к его идентификатору.",
                            "Save the profile first: the grant belongs to its identifier.",
                        ));
                    }
                    Some(id) => {
                        // A grant can change under this page: another window
                        // revokes the folder or picks another one, and the next
                        // read comes back different. That is named instead of
                        // quietly swapping what is on screen, so nobody believes
                        // the folder they chose is still shared. The answer to
                        // this page's own write is not somebody else's change.
                        let read_refused = self.share.refused == Some(ShareDispatch::Read);
                        let answered = share.describes(&id);
                        let known = !read_refused && answered && !share.unknown();
                        let mut changed: Option<(&'static str, &'static str)> = None;
                        if known {
                            if self.share.written.as_deref() == Some(id.as_str()) {
                                self.share.written = None;
                            } else if let Some((_, before, access)) = self
                                .share
                                .shown
                                .as_ref()
                                .filter(|(profile, _, _)| profile == &id)
                                && (before.as_ref() != share.root() || *access != share.access)
                            {
                                changed = Some(match (before.is_some(), share.root()) {
                                    (true, None) => (
                                        "Согласие отозвано в другом окне: папка больше не передаётся.",
                                        "The grant was revoked in another window: the folder is no longer shared.",
                                    ),
                                    (true, Some(_)) => (
                                        "Согласие изменено в другом окне: показана папка, которую хранит хранилище.",
                                        "The grant was changed in another window: the folder shown is the one the store holds.",
                                    ),
                                    _ => (
                                        "Папка выдана в другом окне: показана та, что записана в согласии.",
                                        "The folder was granted in another window: the one shown is the granted folder.",
                                    ),
                                });
                            }
                            self.share.shown =
                                Some((id.clone(), share.root().cloned(), share.access));
                        }
                        if self.share.refused == Some(ShareDispatch::Write) {
                            warning(
                                ui,
                                t(
                                    "Изменение не отправлено. Повторите действие.",
                                    "Change not sent. Try again.",
                                ),
                            );
                        }
                        if read_refused {
                            warning(
                                ui,
                                t(
                                    "Запрос папки не отправлен. Нажмите «Обновить».",
                                    "Folder request not sent. Click Refresh.",
                                ),
                            );
                            if let Some(root) = share.root().filter(|_| answered) {
                                ui.label(t("Последняя известная папка:", "Last known folder:"));
                                ui.monospace(root.display().to_string());
                            }
                        } else if !answered {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(t("Чтение согласия…", "Reading the grant…"));
                            });
                        } else if !known {
                            ui.label(t("Статус папки неизвестен.", "Folder status unknown."));
                            if let Some(root) = share.root() {
                                ui.label(t("Последняя известная папка:", "Last known folder:"));
                                ui.monospace(root.display().to_string());
                            }
                            if let Some(error) = share.error() {
                                warning(ui, error);
                            }
                        } else {
                            match share.root() {
                                Some(root) => {
                                    if share.access == Some(DriveAccess::ReadOnlyFolder) {
                                        ui.strong(t(
                                            "Разрешена папка, только чтение",
                                            "Folder shared, read only",
                                        ));
                                    } else if share.access == Some(DriveAccess::WritableFolder) {
                                        ui.strong(t(
                                            "Разрешена папка, чтение и запись",
                                            "Folder shared, read and write",
                                        ));
                                    } else if share.access == Some(DriveAccess::SingleFile) {
                                        ui.strong(t(
                                            "Разрешён один файл, только чтение",
                                            "One file shared, read only",
                                        ));
                                    }
                                    ui.horizontal(|ui| {
                                        ui.label(format!("{} {drive_name}", t("Диск", "Drive")));
                                        ui.monospace(root.display().to_string());
                                    });
                                }
                                None => {
                                    ui.label(t(
                                        "Диск не передаётся: папка не выбрана.",
                                        "No disk is shared: no folder is chosen.",
                                    ));
                                }
                            }
                            if let Some(error) = share.error() {
                                ui.small(t("Без изменений.", "Unchanged."));
                                warning(ui, error);
                            }
                            // Said out loud, not implied: the folder changed
                            // while this page was open.
                            if let Some((ru, en)) = changed {
                                ui.small(t(ru, en));
                            }
                            // What the last session measured, never what the folder
                            // setting suggests: a grant and a confirmed channel are
                            // two different facts.
                            match drive.outcome(&id, share.root()) {
                                Some(crate::state::DriveOutcome::Attached) => {
                                    let status = t(
                                        "Последний сеанс: сервер подтвердил канал диска, ресурс был доступен как диск",
                                        "Last session: the server confirmed the drive channel. The share was available as drive",
                                    );
                                    ui.small(format!("{status} {drive_name}."));
                                }
                                Some(crate::state::DriveOutcome::Unconfirmed(state)) => warning(
                                    ui,
                                    &format!(
                                        "{} [{state}]",
                                        t(
                                            "Последний сеанс: сервер не подтвердил канал диска, ресурс остался недоступным.",
                                            "Last session: the server did not confirm the drive channel, so the share stayed unavailable.",
                                        )
                                    ),
                                ),
                                // Whether the channel was measured is only shown
                                // together with a folder the page can point at:
                                // after a revoke there is nothing to promise, and
                                // the line above already says no disk is shared.
                                None if share.root().is_some() => {
                                    ui.small(t(
                                        "Состояние канала появится после первого сеанса с этим разрешением.",
                                        "The channel state appears after the first session with this grant.",
                                    ));
                                }
                                None => {}
                            }
                        }
                        let folder = DriveAccess::WritableFolder;
                        let file = DriveAccess::SingleFile;
                        let read_only = DriveAccess::ReadOnlyFolder;
                        if self.share.choosing == folder {
                            ui.horizontal_wrapped(|ui| {
                                for (mode, label) in [
                                    (file, t("Один файл (только чтение)", "One file (read only)")),
                                    (read_only, t("Папка (только чтение)", "Folder (read only)")),
                                ] {
                                    if ui
                                        .add_enabled(
                                            known && !self.share.pick.waiting(),
                                            Button::new(label),
                                        )
                                        .clicked()
                                    {
                                        self.share.choosing = mode;
                                        self.share.pick = if mode == file {
                                            Default::default()
                                        } else {
                                            crate::picker::Selection::folder()
                                        };
                                    }
                                }
                            });
                        }
                        let mode = self.share.choosing;
                        ui.label(match mode {
                            DriveAccess::SingleFile => t("Сервер сможет только читать этот файл, без доступа к папке.", "The server can only read this file, not its folder."),
                            DriveAccess::ReadOnlyFolder => t("Сервер сможет просматривать папку и читать файлы, но не изменять их.", "The server can list the folder and read files but cannot change them."),
                            DriveAccess::WritableFolder => t("Папка (чтение и запись)", "Folder (read and write)"),
                        });
                        ui.add_enabled_ui(known, |ui| {
                            self.share.pick.ui(ui, lang, None, known);
                        });
                        let path = self.share.pick.path().filter(|_| known);
                        // The normal folder picker grants write access. Never promote
                        // a read-only grant on picker return or while typing a path.
                        let confirm = mode != folder
                            || matches!(
                                share.access,
                                Some(DriveAccess::ReadOnlyFolder | DriveAccess::SingleFile)
                            );
                        if confirm {
                            let label = match mode {
                                DriveAccess::SingleFile => t("Разрешить чтение", "Allow reading"),
                                DriveAccess::ReadOnlyFolder => {
                                    t("Разрешить только чтение", "Allow read-only access")
                                }
                                DriveAccess::WritableFolder => {
                                    t("Разрешить чтение и запись", "Allow reading and writing")
                                }
                            };
                            ui.horizontal(|ui| {
                                if ui.add_enabled(path.is_some(), Button::new(label)).clicked()
                                    && let Some(root) = path
                                {
                                    self.share.written = Some(id.clone());
                                    self.pending = Some(Box::new(match mode {
                                        DriveAccess::SingleFile => Command::SetRdpFile {
                                            request: 0,
                                            profile: id.clone(),
                                            path: root,
                                        },
                                        DriveAccess::ReadOnlyFolder => {
                                            Command::SetRdpReadOnlyFolder {
                                                request: 0,
                                                profile: id.clone(),
                                                root,
                                            }
                                        }
                                        DriveAccess::WritableFolder => Command::SetRdpShare {
                                            request: 0,
                                            profile: id.clone(),
                                            root,
                                        },
                                    }));
                                } else if !ui
                                    .button(if mode == file {
                                        t("Отменить выбор файла", "Cancel file selection")
                                    } else {
                                        t("Отменить выбор папки", "Cancel folder selection")
                                    })
                                    .clicked()
                                {
                                    return;
                                }
                                self.share.pick = crate::picker::Selection::folder();
                                self.share.choosing = folder;
                            });
                        } else if let Some(root) = path {
                            self.share.pick = crate::picker::Selection::folder();
                            if !same_folder(share.root().map(PathBuf::as_path), &root) {
                                self.share.written = Some(id.clone());
                                self.pending = Some(Box::new(Command::SetRdpShare {
                                    request: 0,
                                    profile: id.clone(),
                                    root,
                                }));
                            }
                        }
                        ui.horizontal(|ui| {
                            let has_folder = share.root().is_some();
                            let dialog_running = self.share.pick.waiting();
                            let refresh = refresh_offered(
                                answered || read_refused,
                                dialog_running,
                                self.pending.is_some(),
                            );
                            if ui
                                .add_enabled(
                                    revoke_offered(
                                        known,
                                        has_folder,
                                        dialog_running,
                                        self.pending.is_some(),
                                    ),
                                    Button::new(t("Отозвать", "Revoke")),
                                )
                                .clicked()
                            {
                                self.share.written = Some(id.clone());
                                self.share.pick = crate::picker::Selection::folder();
                                self.share.choosing = folder;
                                self.pending = Some(Box::new(Command::ClearRdpShare {
                                    request: 0, // Assigned by Workspace on dispatch.
                                    profile: id.clone(),
                                }));
                            }
                            if ui
                                .add_enabled(refresh, Button::new(t("Обновить", "Refresh")))
                                .clicked()
                            {
                                self.share.pick = crate::picker::Selection::folder();
                                self.share.choosing = folder;
                                self.share.asked = None;
                            }
                        });
                        // Said out loud instead of leaving a grey button without a
                        // reason: the revoke is unavailable only while the system
                        // dialog of this very page is running.
                        if self.share.pick.waiting() && share.root().is_some() {
                            ui.small(t(
                                "Пока открыт системный диалог выбора, отзыв недоступен: сначала отмените или завершите выбор.",
                                "The grant cannot be revoked while the system folder dialog is open: cancel or finish the choice first.",
                            ));
                        }
                        // The same honesty for the only read on this page: a
                        // refresh during a choice or a write would hide the
                        // folder the person just picked. With an answer on
                        // screen this is exactly the gate's negation.
                        if known && (self.share.pick.waiting() || self.pending.is_some()) {
                            ui.small(t(
                                "«Обновить» недоступно, пока идёт выбор папки или не завершена запись согласия: повторное чтение скрыло бы выбранное.",
                                "Refresh is unavailable while a folder is being chosen or the grant write has not finished: a second read would hide the folder you picked.",
                            ));
                        }
                    }
                }
                ui.small(t(
                    "Разрешение сохраняется в профиле до замены или отзыва и касается только выбранного файла или папки.",
                    "The profile keeps this grant until replaced or revoked. It covers only the selected file or folder.",
                ));
            } else if self.rdp_page == RdpPage::Export {
                if let Some(params) = self.import.ui(ui, lang) {
                    self.apply_import(params);
                }
                ui.small(t(
                    "Параметры оформления из файла переключают профиль канала на «Вручную».",
                    "Importing visual effects switches the connection preset to Manual.",
                ));
                ui.separator();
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
        // A page command (the grant write) leaves through the same path as Save:
        // one command per frame, so a save and a grant write never interleave.
        if let Some(command) = self.pending.take() {
            return Some(*command);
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
        let sharing_blocked = self.original.is_some()
            && binding_changed
            && self.draft.protocol == Protocol::Rdp
            && self.draft.rdp_options.clipboard.advertised();
        if sharing_blocked {
            warning(ui, lang.rdp_text_change_refused());
        }
        if binding_changed && self.mode == PasswordMode::Keep {
            ui.label(t(
                "Изменён адрес, шлюз или пользователь: прежний пароль не будет перенесён.",
                "The endpoint, gateway or username changed: the previous password will not be carried over.",
            ));
        }
        let valid = !sharing_blocked
            && !self.draft.name.trim().is_empty()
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
            // Stored tags can contain spaces or commas. Their display text is
            // not reversible, so only parse it when the user changes the field.
            if self.tags_text != draft.tags.join(", ") {
                draft.tags = crate::app::parse_tags(&self.tags_text);
            }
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

    /// The profile whose folder grant this form still has to ask about. Asked
    /// once per opening of the page (and again after "Refresh"), so the read is
    /// not repeated every frame, and never for a profile that is not saved yet.
    pub fn share_pending(&mut self) -> Option<String> {
        if self.draft.protocol != Protocol::Rdp || self.rdp_page != RdpPage::Share {
            // Leaving the page drops the read: coming back asks the store again
            // instead of showing what another window may have changed since.
            self.share.asked = None;
            return None;
        }
        let id = self.draft.id.clone()?;
        if self.share.asked.as_deref() == Some(id.as_str()) {
            return None;
        }
        self.share.asked = Some(id.clone());
        self.share.refused = None;
        Some(id)
    }

    pub fn share_read_refused(&mut self) {
        self.share.refused = Some(ShareDispatch::Read);
    }

    pub fn share_write_dispatched(&mut self, sent: bool) {
        self.share.refused = (!sent).then_some(ShareDispatch::Write);
        if !sent {
            self.share.written = None;
        }
    }

    /// The workspace refused the read because the answer for this profile is
    /// still out. Ask again on the next frame instead of leaving the page
    /// waiting for an answer it never sent; the read that is in flight finishes
    /// first, and the retry then shows whatever the store says at that point.
    pub fn share_retry(&mut self, profile: &str) {
        if self.share.asked.as_deref() == Some(profile) {
            self.share.asked = None;
        }
    }
}

/// Edit several saved connections at once. The dialog only collects a patch;
/// `forms::plan::apply_group` validates and applies it to fresh drafts, and the
/// store writes them in one transaction, so cancelling (or any error) leaves
/// every profile untouched.
pub(crate) struct GroupEditForm {
    drafts: Vec<ProfileDraft>,
    saved_passwords: Vec<bool>,
    folder: String,
    tags: String,
    port: String,
    /// Jump-host candidates: (profile id, reference, label). Empty when the
    /// selection mixes protocols or offers no connection with a saved password.
    gateways: Vec<(String, Box<ptsr_model::GatewayRef>, String)>,
    gateway: Option<String>,
    mixed: bool,
    preview: Option<Result<GroupPreview, plan::GroupEditError>>,
    refused: bool,
}

#[derive(Default)]
struct GroupPreview {
    changed: Vec<ProfileDraft>,
    folders: usize,
    tags: usize,
    ports: usize,
    gateways: usize,
}

fn draft_of(p: &ProfileMeta) -> ProfileDraft {
    ProfileDraft {
        icon: p.icon,
        resolution: p.resolution,
        rdp_options: p.rdp_options,
        gateway: p.gateway.clone(),
        id: Some(p.id.clone()),
        name: p.name.clone(),
        folder: p.folder.clone(),
        protocol: p.protocol,
        host: p.host.clone(),
        port: p.port,
        username: p.username.clone(),
        tags: p.tags.clone(),
    }
}

impl GroupEditForm {
    pub fn new(selected: &[ProfileMeta], all: &[ProfileMeta]) -> Self {
        let Some(first) = selected.first() else {
            return Self {
                drafts: Vec::new(),
                saved_passwords: Vec::new(),
                folder: String::new(),
                tags: String::new(),
                port: String::new(),
                gateways: Vec::new(),
                gateway: None,
                mixed: false,
                preview: None,
                refused: false,
            };
        };
        let mixed = selected.iter().any(|p| p.protocol != first.protocol);
        let uniform = first.protocol;
        let gateways = if mixed || matches!(uniform, Protocol::Telnet) {
            // A jump host is an SSH/RDP field; on a mixed group it would silently
            // apply to Telnet profiles that cannot use it.
            Vec::new()
        } else {
            all.iter()
                .filter(|p| {
                    p.protocol == uniform
                        && eligible_gateway(p, None)
                        && !selected.iter().any(|s| {
                            s.id == p.id || p.gateway.as_ref().is_some_and(|first| first.id == s.id)
                        })
                })
                .map(|p| {
                    (
                        p.id.clone(),
                        ptsr_model::GatewayRef::from_profile(p),
                        gateway_label(p),
                    )
                })
                .collect()
        };
        Self {
            saved_passwords: selected.iter().map(|p| p.has_password).collect(),
            drafts: selected.iter().map(draft_of).collect(),
            folder: String::new(),
            tags: String::new(),
            port: String::new(),
            gateways,
            gateway: None,
            mixed,
            preview: None,
            refused: false,
        }
    }

    /// The patch the fields describe. Port text that is not a usable port is an
    /// error rather than a silent "leave unchanged".
    fn patch(&self) -> Result<plan::GroupPatch, plan::GroupEditError> {
        let port = match self.port.trim() {
            "" => None,
            text => Some(match text.parse::<u16>() {
                Ok(0) | Err(_) => return Err(plan::GroupEditError::InvalidPort),
                Ok(port) => port,
            }),
        };
        let gateway = self
            .gateway
            .as_ref()
            .and_then(|id| self.gateways.iter().find(|(gid, _, _)| gid == id))
            .map(|(_, reference, _)| reference.clone());
        // Match the store's folder spelling before counting changes.
        let folder = self.folder.trim();
        let parts: Vec<_> = folder
            .split(['/', '\\'])
            .filter(|s| !s.is_empty())
            .collect();
        if folder.chars().count() > 2048
            || parts.len() > 32
            || (!folder.is_empty() && parts.is_empty())
            || parts.iter().any(|s| !folder_segment_ok(s))
        {
            return Err(plan::GroupEditError::InvalidFolder);
        }
        Ok(plan::GroupPatch {
            folder: Some(parts.join("/")),
            tags_add: crate::app::parse_tags(&self.tags),
            port,
            gateway,
        })
    }

    /// Drafts to save: the group patch applied atomically to every draft.
    fn plan(&self) -> Result<Vec<ProfileDraft>, plan::GroupEditError> {
        plan::apply_group(&self.drafts, &self.patch()?)
    }

    fn build_preview(&self) -> Result<GroupPreview, plan::GroupEditError> {
        let mut preview = GroupPreview::default();
        for ((old, saved), new) in self
            .drafts
            .iter()
            .zip(&self.saved_passwords)
            .zip(self.plan()?)
        {
            if *old == new {
                continue;
            }
            // Store::save_profiles keeps credentials bound to the old destination.
            if *saved && (old.port != new.port || old.gateway != new.gateway) {
                return Err(plan::GroupEditError::ConsentRequired);
            }
            preview.folders += usize::from(old.folder != new.folder);
            preview.tags += usize::from(old.tags != new.tags);
            preview.ports += usize::from(old.port != new.port);
            preview.gateways += usize::from(old.gateway != new.gateway);
            preview.changed.push(new);
        }
        Ok(preview)
    }

    pub(crate) fn send_refused(&mut self) {
        self.refused = true;
    }

    fn error_text(err: plan::GroupEditError, lang: Language) -> &'static str {
        match err {
            plan::GroupEditError::InvalidFolder => {
                lang.text("Проверьте путь папки.", "Check the folder path.")
            }
            plan::GroupEditError::TextSharingActive => lang.text(
                "Порт или шлюз нельзя изменить для всей группы. В каждом затронутом профиле RDP отключите оба направления в разделе «Взаимодействие → Обмен текстом». Повторите правку, затем разрешите обмен заново.",
                "The group port or gateway change is blocked. In each affected RDP profile, turn off both directions under Experience → Text sharing. Retry the group edit, then enable sharing again.",
            ),
            plan::GroupEditError::ConsentRequired => lang.text(
                "Меняйте порт или шлюз профиля с сохранённым паролем отдельно.",
                "Edit the port or gateway separately for a profile with a saved password.",
            ),
            plan::GroupEditError::Empty => {
                lang.text("Ни одна сессия не выбрана.", "No session is selected.")
            }
            plan::GroupEditError::InvalidTag => lang.text(
                "Метка не может быть пустой или состоять только из #.",
                "A tag cannot be empty or consist only of #.",
            ),
            plan::GroupEditError::InvalidPort => lang.text(
                "Порт должен быть числом от 1 до 65535.",
                "The port must be a number from 1 to 65535.",
            ),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_fields(&mut self, folder: &str, tags: &str, port: &str) {
        self.folder = folder.to_owned();
        self.tags = tags.to_owned();
        self.port = port.to_owned();
        self.preview = None;
    }

    #[cfg(test)]
    pub(crate) fn gateway_candidates(&self) -> usize {
        self.gateways.len()
    }

    /// Test hook: pick the jump host at `index` as the patch gateway.
    #[cfg(test)]
    pub(crate) fn choose_gateway(&mut self, index: usize) -> bool {
        let Some((id, _, _)) = self.gateways.get(index) else {
            return false;
        };
        self.gateway = Some(id.clone());
        self.preview = None;
        true
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, lang: Language) -> Option<Command> {
        let t = |a, b| lang.text(a, b);
        ui.heading(format!(
            "{}: {}",
            t("Групповая правка", "Group edit"),
            self.drafts.len()
        ));
        let shown = self
            .drafts
            .iter()
            .take(6)
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        ui.label(shown);
        if self.drafts.len() > 6 {
            ui.small(format!("{} +{}", t("и ещё", "and"), self.drafts.len() - 6));
        }
        ui.small(t(
            "Пустое поле не меняет значение. Пароли и адреса узлов не затрагиваются.",
            "Empty fields keep current values. Passwords and host names are untouched.",
        ));
        if self.mixed {
            ui.small(t(
                "Разные протоколы: порт общий, выбор шлюза недоступен.",
                "Mixed protocols: the port applies to all, the gateway cannot be changed.",
            ));
        }
        let mut edited = false;
        let previous_gateway = self.gateway.clone();
        egui::Grid::new("group-edit-fields")
            .num_columns(2)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                edited |= field(ui, t("Папка", "Folder"), &mut self.folder)
                    .on_hover_text(t(
                        "Пусто — оставить прежнюю",
                        "Empty keeps the current folder",
                    ))
                    .changed();
                edited |= field(ui, t("Добавить метки", "Add tags"), &mut self.tags)
                    .on_hover_text(t(
                        "Через запятую или пробел; добавляются к существующим",
                        "Comma or space separated; added to the existing tags",
                    ))
                    .changed();
                edited |= field(ui, t("Порт", "Port"), &mut self.port)
                    .on_hover_text(t(
                        "Пусто — оставить прежний",
                        "Empty keeps the current port",
                    ))
                    .changed();
                if !self.gateways.is_empty() {
                    ui.label(t("Шлюз", "Gateway"));
                    let direct = t("Не менять", "Leave unchanged");
                    let current = self
                        .gateway
                        .as_ref()
                        .and_then(|id| {
                            self.gateways
                                .iter()
                                .find(|(gid, _, _)| gid == id)
                                .map(|(_, _, label)| label.clone())
                        })
                        .unwrap_or_else(|| direct.into());
                    ComboBox::from_id_salt("group-edit-gateway")
                        .selected_text(current)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.gateway, None, direct);
                            for (id, _, label) in &self.gateways {
                                ui.selectable_value(
                                    &mut self.gateway,
                                    Some(id.clone()),
                                    label.as_str(),
                                );
                            }
                        });
                    ui.end_row();
                }
            });
        // Derive the preview after all controls, including edits in the Apply frame.
        // Idle repaints reuse it; submission moves this exact vector into the queue.
        if edited || previous_gateway != self.gateway || self.preview.is_none() {
            self.preview = Some(self.build_preview());
        }
        if self.refused {
            warning(
                ui,
                t(
                    "Изменения не отправлены. Повторите попытку.",
                    "Changes not sent. Please retry.",
                ),
            );
        }
        let enabled = match self.preview.as_ref()? {
            Err(err) => {
                warning(ui, Self::error_text(*err, lang));
                false
            }
            Ok(p) if p.changed.is_empty() => {
                ui.label(t("Нет изменений", "No changes"));
                false
            }
            Ok(p) => {
                ui.strong(format!(
                    "{}: {} {} {}",
                    t("Изменятся профили", "Profiles to change"),
                    p.changed.len(),
                    t("из", "of"),
                    self.drafts.len()
                ));
                ui.label(format!(
                    "{}: {} · {}: {} · {}: {} · {}: {}",
                    t("Папка", "Folder"),
                    p.folders,
                    t("Метки", "Tags"),
                    p.tags,
                    t("Порт", "Port"),
                    p.ports,
                    t("Шлюз", "Gateway"),
                    p.gateways
                ));
                true
            }
        };
        if ui
            .add_enabled(enabled, Button::new(t("Применить", "Apply")))
            .clicked()
            && enabled
        {
            let drafts = self.preview.take()?.ok()?.changed;
            return Some(Command::SaveGroup { drafts });
        }
        None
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

/// Editing state of the key manager dialog. It never holds key bytes, a
/// passphrase or an agent handle: the fields only describe a file the user
/// already owns, and the path is stored, not opened.
#[derive(Default)]
pub(crate) struct KeysForm {
    pub label: String,
    /// Index into [`KEY_ALGORITHMS`].
    pub algorithm: usize,
    pub fingerprint: String,
    pub path: String,
    pub comment: String,
    /// Entry loaded into the fields; `None` means the fields describe a new one.
    pub selected: Option<u64>,
}

/// Algorithms the manager offers, in display order. The list is closed on
/// purpose: an unknown algorithm is refused by the model, never guessed.
pub(crate) const KEY_ALGORITHMS: [ptsr_model::keys::Algorithm; 5] = [
    ptsr_model::keys::Algorithm::Ed25519,
    ptsr_model::keys::Algorithm::EcdsaP256,
    ptsr_model::keys::Algorithm::EcdsaP384,
    ptsr_model::keys::Algorithm::Rsa2048,
    ptsr_model::keys::Algorithm::Rsa4096,
];

impl KeysForm {
    /// Loads one saved entry into the fields for editing.
    pub fn edit(&mut self, entry: &ptsr_model::keys::KeyEntry) {
        self.label = entry.label.clone();
        self.algorithm = KEY_ALGORITHMS
            .iter()
            .position(|a| *a == entry.algorithm)
            .unwrap_or(0);
        self.fingerprint = entry.fingerprint.clone();
        self.path = entry.path.clone();
        self.comment = entry.comment.clone();
        self.selected = Some(entry.id);
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// The SSH and RDP lists share a view, never a request or a response.
#[derive(Default)]
pub(crate) struct TrustForm {
    pub ssh: bool,
    /// Show the full SHA-256 values instead of eight-plus-four.
    pub full: bool,
    /// The exact row awaiting the second click. It holds the address and the
    /// fingerprint the person saw, so a refreshed list can never move the
    /// confirmation onto a different certificate.
    pub confirm: Option<(String, u16, String)>,
}

/// Lives only as long as this instance of the security center.
#[derive(Default)]
pub(crate) enum DriveStop {
    #[default]
    Idle,
    Confirm {
        targets: std::collections::BTreeMap<ptsr_model::PaneId, DriveAccess>,
        stale: bool,
    },
    NotSent(usize),
}

pub(crate) enum Dialog {
    About,
    Tools(crate::tools::Tool),
    Profile(ProfileForm),
    /// Batch edit of the multi-selected connections.
    GroupEdit(GroupEditForm),
    Accounts,
    Account(AccountForm),
    Settings(Settings),
    DeleteProfile(ProfileMeta),
    DeleteAccount(AccountMeta),
    Promote {
        id: String,
        name: String,
    },
    Folder(String),
    FolderTags {
        path: String,
        text: String,
    },
    /// Rename only the last segment; children and sessions move with the folder.
    RenameFolder {
        path: String,
        name: String,
    },
    /// Freeze the subtree when the user requests deletion, not when they confirm.
    DeleteFolder {
        expected: ptsr_model::FolderDeletion,
        stale: bool,
    },
    PrintOnce(ProfileMeta),
    SoundOnce(ProfileMeta),
    SavePrint {
        pane: ptsr_model::PaneId,
        selection: crate::picker::Selection,
        failed: bool,
    },
    Telnet(ProfileMeta),
    RestoredTelnet {
        pane: ptsr_model::PaneId,
        profile: ProfileMeta,
    },
    DeleteRemote {
        pane: u64,
        dir: String,
        name: String,
        is_dir: bool,
    },
    /// Change the permissions of one entry the listing showed. `shown` is the
    /// whole mode from that row (type bits included) and `input` is the octal
    /// the person is typing; nothing is sent until the value parses.
    Mode {
        pane: u64,
        dir: String,
        name: String,
        shown: u32,
        input: String,
    },
    Transfer {
        pane: u64,
        dir: String,
        name: Option<String>,
        local: crate::picker::Selection,
    },
    /// Confirmed upload of the names a comparison reported as existing only
    /// locally. `rows` holds one name each with its checkbox; nothing is sent
    /// until the person presses the button, and only ticked names are sent.
    Sync {
        pane: u64,
        comparison: u64,
        path: String,
        local: std::path::PathBuf,
        rows: Vec<(String, bool)>,
    },
    /// Explicit consent for a content-free session journal of one SSH pane.
    Journal {
        pane: u64,
        generation: u64,
        consent: bool,
    },
    /// Saved SSH key descriptions: list, add, rename, comment, remove, default.
    Keys(KeysForm),
    /// Pinned RDP certificates: list with masked fingerprints and a two-step
    /// revoke. The store refuses a stale row, so the window only proposes.
    Trust(TrustForm),
    Security(DriveStop),
    Drafts,
    DraftDestination {
        name: String,
        picker: crate::picker::Selection,
    },
    ConfirmDraft {
        name: String,
        destination: PathBuf,
    },
}

impl Dialog {
    pub(crate) fn delete_folder(book: &ptsr_model::Snapshot, path: &str) -> Self {
        Self::DeleteFolder {
            expected: ptsr_model::FolderDeletion::capture(book, path),
            stale: false,
        }
    }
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
    /// Send the names the person ticked in the synchronisation dialog. The
    /// workspace re-checks each one against the comparison it still holds, so
    /// the dialog only proposes.
    Sync {
        pane: u64,
        comparison: u64,
        names: Vec<String>,
    },
    /// Start recording the pane's session; the consent checkbox was ticked.
    JournalStart(u64),
    /// Stop recording and close the journal file.
    JournalStop(u64),
    Settings(Settings),
    ConnectOnce,
    WritePrint(PathBuf),
    ConnectTelnet(ProfileMeta),
    /// One edit of the saved tunnel rules; applied by the workspace, which
    /// persists the list only after the store delivered its record.
    Forwards(ForwardsEdit),
    /// One edit of the saved key descriptions; persisted the same way.
    Keys(crate::state::KeyEdit),
    /// Propose one revoke of a pinned RDP certificate. The workspace sends it
    /// and the store decides; nothing is written by the dialog itself.
    ForgetPin {
        host: String,
        port: u16,
        fingerprint: String,
    },
}

/// What the tunnel dialog may change in the saved rule list. Nothing here
/// starts a session: the dialog sends `Command::LocalTunnel` separately.
pub(crate) enum ForwardsEdit {
    Add(ptsr_model::ForwardRule),
    Remove(String),
    ToggleAuto(String),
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
                    ui.checkbox(
                        &mut form.confirm_all_ssh_pastes,
                        t(
                            "Всегда подтверждать вставку в SSH",
                            "Always confirm SSH paste",
                        ),
                    )
                    .on_hover_text(t(
                        "Переносы строк и табуляция всегда требуют подтверждения.",
                        "Line breaks and tabs always require confirmation.",
                    ));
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
/// `file_name` ignores trailing separators and `/.`. Require the actual
/// spelling to end in that name, without lossy conversion of native paths.
pub(crate) fn has_file_leaf(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        path.as_os_str()
            .as_encoded_bytes()
            .ends_with(name.as_encoded_bytes())
    })
}

pub(crate) fn valid_local(path: &str) -> Option<PathBuf> {
    // Never trim a typed filename into a different document.
    if path.chars().any(char::is_control) || crate::state::has_windows_path_alias(path) {
        return None;
    }
    let p = PathBuf::from(path);
    (p.is_absolute() && has_file_leaf(&p)).then_some(p)
}
/// A folder the grant page may redirect, typed by hand. The system dialog
/// already answers with a drive root for a folder, so a root typed by hand has
/// to be accepted as well: it has no file name, but it is a real directory.
pub(crate) fn valid_local_folder(path: &str) -> Option<PathBuf> {
    if crate::state::has_windows_path_alias(path) {
        return None;
    }
    let p = PathBuf::from(path);
    let root = p
        .components()
        .next_back()
        .is_some_and(|c| c == std::path::Component::RootDir);
    (p.is_absolute() && (root || p.file_name().is_some()) && !path.chars().any(char::is_control))
        .then_some(p)
}
pub(crate) fn warning(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).color(if ui.visuals().dark_mode {
        Color32::LIGHT_RED
    } else {
        Color32::from_rgb(160, 28, 28)
    }));
}

#[cfg(test)]
mod group_edit_tests {
    use super::*;

    fn meta(
        id: &str,
        name: &str,
        protocol: Protocol,
        port: u16,
        has_password: bool,
    ) -> ProfileMeta {
        ProfileMeta {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            tags: Vec::new(),
            id: id.into(),
            name: name.into(),
            folder: "Сеансы".into(),
            protocol,
            host: "fixture.invalid".into(),
            port,
            username: "fixture".into(),
            has_password,
        }
    }

    #[test]
    fn empty_selection_is_refused_before_anything_is_built() {
        let form = GroupEditForm::new(&[], &[]);
        assert_eq!(form.gateway_candidates(), 0);
        assert_eq!(form.plan(), Err(plan::GroupEditError::Empty));
    }

    #[test]
    fn port_text_outside_one_to_65535_is_an_error_not_a_silent_skip() {
        let selected = [meta("p1", "Первый", Protocol::Ssh, 22, true)];
        for text in ["0", "65536", "70000", "-1", "22a", "0x16", "  -"] {
            let mut form = GroupEditForm::new(&selected, &selected);
            form.set_fields("", "", text);
            assert_eq!(
                form.plan(),
                Err(plan::GroupEditError::InvalidPort),
                "port text {text:?} must be refused"
            );
        }
        // The boundaries themselves are accepted, and surrounding blanks are trimmed.
        for (text, expected) in [("1", 1), ("65535", 65535), ("  2222  ", 2222)] {
            let mut form = GroupEditForm::new(&selected, &selected);
            form.set_fields("", "", text);
            let drafts = form.plan().expect("valid port");
            assert_eq!(drafts[0].port, expected, "port text {text:?}");
        }
    }

    #[test]
    fn blank_fields_leave_every_draft_byte_identical() {
        let selected = [
            meta("p1", "Первый", Protocol::Ssh, 22, true),
            meta("p2", "Второй", Protocol::Rdp, 3389, false),
        ];
        let mut form = GroupEditForm::new(&selected, &selected);
        form.set_fields("", "", "");
        let fresh = GroupEditForm::new(&selected, &selected);
        assert_eq!(form.plan().unwrap().len(), 2);
        let drafted = form.plan().unwrap();
        let expected = fresh.plan().unwrap();
        assert_eq!(drafted, expected);
        // Nothing in the dialog rewrote the source metadata.
        assert_eq!(selected[0].folder, "Сеансы");
        assert!(selected[0].tags.is_empty());
    }

    #[test]
    fn plan_applies_the_patch_to_every_selected_profile() {
        let selected = [
            meta("p1", "Первый", Protocol::Ssh, 22, true),
            meta("p2", "Второй", Protocol::Ssh, 2022, true),
        ];
        let mut form = GroupEditForm::new(&selected, &selected);
        form.set_fields(" Сеансы/Лаб ", "#Смена, база", "2200");
        let drafts = form.plan().expect("valid group patch");
        assert_eq!(drafts.len(), 2);
        for (index, draft) in drafts.iter().enumerate() {
            let source = &selected[index];
            assert_eq!(draft.id.as_deref(), Some(source.id.as_str()));
            assert_eq!(draft.name, source.name);
            assert_eq!(draft.username, source.username);
            assert_eq!(draft.host, source.host);
            assert_eq!(draft.folder, "Сеансы/Лаб");
            assert_eq!(draft.port, 2200);
            assert_eq!(draft.tags, vec!["смена".to_string(), "база".to_string()]);
        }
    }

    #[test]
    fn gateway_candidates_need_one_protocol_and_a_saved_password() {
        let ssh = meta("p1", "Первый", Protocol::Ssh, 22, true);
        let ssh_with_password = meta("p2", "Шлюз", Protocol::Ssh, 22, true);
        let ssh_without = meta("p3", "Без пароля", Protocol::Ssh, 22, false);
        let rdp = meta("p4", "RDP", Protocol::Rdp, 3389, true);
        let telnet = meta("p5", "Telnet", Protocol::Telnet, 23, false);

        let all = [
            ssh.clone(),
            ssh_with_password.clone(),
            ssh_without.clone(),
            rdp.clone(),
            telnet.clone(),
        ];
        // Uniform SSH: the other SSH profile with a saved password is offered once.
        let form = GroupEditForm::new(std::slice::from_ref(&ssh), &all);
        assert_eq!(form.gateway_candidates(), 1);
        // A mixed selection offers no jump host at all: it would not apply to every entry.
        let form = GroupEditForm::new(&[ssh.clone(), rdp.clone()], &all);
        assert_eq!(form.gateway_candidates(), 0);
        // Telnet has no jump-host field.
        let form = GroupEditForm::new(&[telnet], &all);
        assert_eq!(form.gateway_candidates(), 0);
        // Uniform RDP with a second RDP profile carrying a password: still one candidate.
        let other_rdp = meta("p6", "RDP-шлюз", Protocol::Rdp, 3389, true);
        let all_rdp = [rdp.clone(), other_rdp];
        let form = GroupEditForm::new(std::slice::from_ref(&rdp), &all_rdp);
        assert_eq!(form.gateway_candidates(), 1);
        // A selected profile never offers itself.
        let form = GroupEditForm::new(&[ssh_with_password], &[ssh_without]);
        assert_eq!(form.gateway_candidates(), 0);
    }

    #[test]
    fn a_chosen_gateway_reaches_every_draft() {
        let selected = [
            meta("p1", "Первый", Protocol::Rdp, 3389, true),
            meta("p2", "Второй", Protocol::Rdp, 3390, true),
        ];
        let gateway = meta("gw", "Шлюз", Protocol::Rdp, 3389, true);
        let mut form = GroupEditForm::new(&selected, &[selected.as_slice(), &[gateway]].concat());
        assert_eq!(form.gateway_candidates(), 1);
        assert!(form.choose_gateway(0));
        assert!(!form.choose_gateway(9));

        let drafts = form.plan().expect("gateway patch");
        assert_eq!(drafts.len(), 2);
        for draft in &drafts {
            let applied = draft.gateway.as_deref().expect("gateway applied");
            assert_eq!(applied.id, "gw");
            assert_eq!(applied.host, "fixture.invalid");
        }
        // The selected metadata keeps no gateway: only the drafts carry the patch.
        assert!(selected.iter().all(|p| p.gateway.is_none()));
    }
}

#[cfg(test)]
mod template_form_tests {
    use super::*;

    fn template() -> ProfileMeta {
        ProfileMeta {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            tags: vec!["prod".into()],
            id: "template-1".into(),
            name: "Образец".into(),
            folder: "Сеансы".into(),
            protocol: Protocol::Ssh,
            host: "fixture.invalid".into(),
            port: 2222,
            username: "qa".into(),
            has_password: true,
        }
    }

    #[test]
    fn template_form_does_not_reuse_the_destination_or_the_password() {
        let form = ProfileForm::from_template(&template());
        // No `original` binding: saving creates a new profile instead of
        // overwriting the template.
        assert_eq!(form.original, None);
        assert!(!form.had_password, "the password is never inherited");
        assert_eq!(form.draft.id, None);
        assert_eq!(form.draft.name, "");
        assert_eq!(form.draft.host, "");
        // The settings are inherited.
        assert_eq!(form.draft.username, "qa");
        assert_eq!(form.draft.port, 2222);
        assert_eq!(form.port, "2222");
        assert_eq!(form.draft.folder, "Сеансы");
        assert_eq!(form.draft.tags, vec!["prod".to_string()]);
        assert_eq!(form.tags_text, "prod");
    }

    /// The "Local folder" page asks the store once per opening instead of every
    /// frame, and never for a profile that has no identifier yet.
    #[test]
    fn the_grant_page_asks_the_store_once_per_opening_and_only_for_a_saved_rdp_profile() {
        let mut form = ProfileForm::new(None, String::new());
        form.draft.protocol = Protocol::Rdp;
        form.rdp_page = RdpPage::Share;
        assert_eq!(form.share_pending(), None, "an unsaved profile has no id");
        form.draft.id = Some("p1".into());
        assert_eq!(form.share_pending().as_deref(), Some("p1"));
        assert_eq!(form.share_pending(), None, "the same opening asks once");
        form.rdp_page = RdpPage::General;
        assert_eq!(form.share_pending(), None, "other pages never read it");
        form.rdp_page = RdpPage::Share;
        assert_eq!(
            form.share_pending().as_deref(),
            Some("p1"),
            "coming back asks again"
        );
        form.draft.protocol = Protocol::Ssh;
        assert_eq!(form.share_pending(), None, "SSH has no RDP drive");
    }
}

#[cfg(test)]
mod rdp_import_tests {
    use super::*;
    use ptsr_model::rdp::{Depth, Resolution, file};

    fn form() -> ProfileForm {
        let mut form = ProfileForm::new(None, String::new());
        form.draft.protocol = Protocol::Rdp;
        form
    }

    #[test]
    fn imported_effect_overrides_preset_without_resetting_other_effects() {
        use ptsr_model::rdp::LinkProfile::{Lan, Low, Manual};
        for (link, key) in [(Lan, "disable wallpaper"), (Low, "allow font smoothing")] {
            let mut form = form();
            form.draft.rdp_options.link = link;
            let before = form.draft.rdp_options;
            form.apply_import(file::parse(b"full address:s:localhost").unwrap());
            assert_eq!(form.draft.rdp_options, before);
            let text = format!("full address:s:localhost\r\n{key}:i:1");
            form.apply_import(file::parse(text.as_bytes()).unwrap());
            let mut expected = before.effective();
            expected.link = Manual;
            expected.wallpaper = false;
            expected.smoothing = true;
            assert_eq!(form.draft.rdp_options.effective(), expected);
        }
    }

    #[test]
    fn an_imported_file_changes_only_the_keys_it_carried() {
        let mut form = form();
        let before = form.draft.rdp_options;
        let params = file::parse(
            b"full address:s:rdp.example:3390\r\ndesktopwidth:i:1920\r\ndesktopheight:i:1080\r\n\
              session bpp:i:24\r\ndisable wallpaper:i:1\r\nredirectclipboard:i:1\r\n",
        )
        .unwrap();
        form.apply_import(params);
        assert_eq!(form.draft.host, "rdp.example");
        assert_eq!(form.port, "3390");
        assert_eq!(form.draft.resolution, Resolution::FullHd);
        assert_eq!(form.draft.rdp_options.depth, Depth::Bpp24);
        assert!(!form.draft.rdp_options.wallpaper);
        assert_eq!(
            form.draft.rdp_options.styles, before.styles,
            "keys the file did not carry keep their value"
        );
        assert_eq!(
            form.draft.rdp_options.clipboard, before.clipboard,
            "redirectclipboard is listed as not applied and never switches the tab's channel on"
        );
        assert!(
            form.draft.username.is_empty(),
            "an absent username is not invented"
        );
    }

    #[test]
    fn a_size_the_tab_cannot_request_keeps_the_chosen_one_and_the_name_comes_through() {
        let mut form = form();
        let chosen = form.draft.resolution;
        let params = file::parse(
            b"full address:s:10.1.2.3\r\nusername:s:qa\r\ndesktopwidth:i:1366\r\n\
              desktopheight:i:768\r\n",
        )
        .unwrap();
        assert_eq!(params.port, Some(3389), "the format's default port");
        form.apply_import(params);
        assert_eq!(form.draft.resolution, chosen);
        assert_eq!(form.draft.username, "qa");
        assert_eq!(form.port, "3389");
    }
}
/// The "Local folder" page driven as a page, not as a state object: a real
/// egui pass over its own widgets, with the system dialog replaced by the answer
/// it would have returned. This is the closest evidence available without a
/// window: the product's own page code decides what leaves for the backend.
#[cfg(test)]
mod rdp_share_page_tests {
    use super::*;
    use crate::state::{RdpDrive, RdpShare};

    fn grant_form() -> ProfileForm {
        let mut form = ProfileForm::new(None, String::new());
        form.draft.protocol = Protocol::Rdp;
        form.draft.id = Some("p1".into());
        form.draft.name = "s".into();
        form.draft.host = "h".into();
        form.draft.username = "u".into();
        form.port = "3389".into();
        form.rdp_page = RdpPage::Share;
        form
    }

    /// One egui pass over the page, collecting whatever it sent.
    fn frame(form: &mut ProfileForm, share: &RdpShare) -> Vec<Command> {
        let drive = RdpDrive::default();
        let mut sent = Vec::new();
        egui::__run_test_ui(|ui| {
            if let Some(command) = form.ui(ui, Language::Ru, &[], &[], share, &drive) {
                sent.push(command);
            }
        });
        sent
    }

    fn written_root(command: &Command, profile: &str) -> Option<std::path::PathBuf> {
        match command {
            Command::SetRdpShare {
                profile: id, root, ..
            } if id == profile => Some(root.clone()),
            _ => None,
        }
    }

    #[test]
    fn grant_rejected_choice_is_not_a_pending_write_or_replayed() {
        let mut form = grant_form();
        let share = RdpShare::answered("p1".into(), Some("old".into()), None);
        assert_eq!(form.share_pending().as_deref(), Some("p1"));
        form.share.pick.inject(std::env::temp_dir());
        let sent = frame(&mut form, &share);
        assert!(matches!(sent.as_slice(), [Command::SetRdpShare { .. }]));
        form.share_write_dispatched(false);
        assert!(form.share.written.is_none());
        for _ in 0..3 {
            assert!(form.share_pending().is_none());
            assert!(frame(&mut form, &share).is_empty());
            assert!(form.share.refused == Some(ShareDispatch::Write));
        }
        form.share.pick.inject(std::env::temp_dir());
        assert_eq!(frame(&mut form, &share).len(), 1);
        form.share_write_dispatched(true);
        assert!(form.share.refused.is_none());
    }

    /// An already outstanding request defers the read until a later frame.
    #[test]
    fn a_read_deferred_by_an_inflight_request_can_be_asked_again() {
        let mut form = grant_form();
        assert_eq!(form.share_pending().as_deref(), Some("p1"));
        assert!(
            form.share_pending().is_none(),
            "asked once, not every frame"
        );
        form.share_retry("p1");
        assert_eq!(
            form.share_pending().as_deref(),
            Some("p1"),
            "the refused read is retried"
        );
        form.share_retry("p2");
        assert!(
            form.share_pending().is_none(),
            "a retry for another profile leaves this one asked"
        );
    }

    /// The owner's criterion for this page: one choice, one write. Two choices
    /// in a row give two writes, and the same answer is never sent twice.
    #[test]
    fn a_choice_on_the_grant_page_sends_exactly_one_write() {
        let mut form = grant_form();
        let share = RdpShare::answered("p1".into(), None, None);
        let dir = std::env::temp_dir();
        form.share.pick.inject(dir.clone());
        let first = frame(&mut form, &share);
        assert_eq!(first.len(), 1, "one answer, one command");
        assert_eq!(
            written_root(&first[0], "p1").as_deref(),
            Some(dir.as_path()),
            "the page must send the folder it was given"
        );
        assert!(
            frame(&mut form, &share).is_empty(),
            "the same choice must not be sent twice"
        );
        form.share.pick.inject(dir.clone());
        let second = frame(&mut form, &share);
        assert_eq!(second.len(), 1, "a second choice sends exactly one more");
        assert_eq!(
            written_root(&second[0], "p1").as_deref(),
            Some(dir.as_path())
        );
    }

    /// Choosing the folder that is already in effect is not a new consent: the
    /// page must not write it again. A second write would drop the page back to
    /// "Reading the grant…" for an answer it already shows, and a store that
    /// cannot be written at that moment (a read-only volume, a file held by a
    /// backup) would answer with a refusal for a folder that is still shared.
    #[test]
    fn choosing_the_folder_already_in_effect_sends_nothing() {
        let mut form = grant_form();
        let kept = std::env::temp_dir();
        let share = RdpShare::answered("p1".into(), Some(kept.clone()), None);
        form.share.pick.inject(kept.clone());
        assert!(
            frame(&mut form, &share).is_empty(),
            "a folder that is still in effect must not be written again"
        );
        let other = kept.join("ptsr-other-folder");
        form.share.pick.inject(other.clone());
        let sent = frame(&mut form, &share);
        assert_eq!(
            sent.len(),
            1,
            "a different folder is still exactly one write"
        );
        assert_eq!(
            written_root(&sent[0], "p1").as_deref(),
            Some(other.as_path()),
            "the different folder is what the store is asked about"
        );
    }

    /// The comparison itself, on the spellings a folder dialog and the store
    /// can disagree about — and only on those.
    #[test]
    fn folder_spelling_respects_the_platform_separator() {
        let plain = Path::new("/data/work");
        let literal = Path::new(r"/data/work\");
        assert_ne!(comparable_for(plain, false), comparable_for(literal, false));
        assert_eq!(
            comparable_for(plain, false),
            comparable_for(Path::new("/data/work///"), false)
        );
        assert_eq!(
            comparable_for(Path::new(r"/data/work\/"), false),
            br"/data/work\"
        );
        assert_eq!(comparable_for(Path::new("/"), false), b"/");
        assert_eq!(comparable_for(plain, true), comparable_for(literal, true));
        assert_eq!(same_folder(Some(plain), literal), cfg!(windows));
    }

    #[test]
    fn one_folder_has_one_spelling_on_the_page() {
        let verbatim = Path::new(r"\\?\C:\Work\");
        assert_eq!(
            same_folder(Some(verbatim), Path::new(r"\\?\C:\Work")),
            cfg!(windows)
        );
        assert_eq!(
            same_folder(Some(verbatim), Path::new(r"C:\work")),
            cfg!(windows),
            "case is ignored only where the filesystem ignores it"
        );
        assert_eq!(
            same_folder(
                Some(Path::new(r"\\?\UNC\Server\Share\")),
                Path::new(r"\\Server\Share")
            ),
            cfg!(windows)
        );
        assert!(!same_folder(
            Some(Path::new(r"C:\Work")),
            Path::new(r"C:\Work2")
        ));
        assert!(
            !same_folder(Some(Path::new(r"C:\")), Path::new(r"C:")),
            "a drive root is not that drive's current folder"
        );
        assert!(!same_folder(None, Path::new(r"C:\Work")));
    }

    /// A refusal by default: while the store has not answered for this profile
    /// the page sends nothing, even if a path is already in hand. The choice is
    /// kept, not thrown away, and leaves exactly once when that answer arrives.
    #[test]
    fn an_answer_for_another_profile_sends_nothing_and_keeps_the_choice() {
        let mut form = grant_form();
        let other = RdpShare::answered("p2".into(), None, None);
        let dir = std::env::temp_dir();
        form.share.pick.inject(dir.clone());
        assert!(
            frame(&mut form, &other).is_empty(),
            "a path for a profile whose grant is not on screen never becomes a write"
        );
        let own = RdpShare::answered("p1".into(), None, None);
        let held = frame(&mut form, &own);
        assert_eq!(
            held.len(),
            1,
            "the kept choice leaves once the answer matches"
        );
        assert_eq!(written_root(&held[0], "p1").as_deref(), Some(dir.as_path()));
        assert!(frame(&mut form, &own).is_empty(), "and never twice");
    }

    /// The gate behind the revoke button: each of the four inputs alone can
    /// close it, so neither a running dialog nor a queued write sneaks a
    /// second command into the same page.
    #[test]
    fn the_revoke_is_offered_only_with_a_folder_no_dialog_and_no_queued_write() {
        assert!(revoke_offered(true, true, false, false), "the plain case");
        assert!(
            !revoke_offered(true, true, true, false),
            "a revoke must not race the system dialog"
        );
        assert!(
            !revoke_offered(true, true, false, true),
            "one frame carries one command"
        );
        assert!(
            !revoke_offered(true, false, false, false),
            "nothing to revoke"
        );
        assert!(
            !revoke_offered(false, true, false, false),
            "the grant of another profile is not on this page"
        );
    }

    /// The gate behind "Refresh": it is the only read this page may start, and a
    /// read marks the answer pending, so it is offered only with an answer on
    /// screen and neither a running dialog nor a queued write.
    #[test]
    fn the_refresh_is_offered_only_with_an_answer_no_dialog_and_no_queued_write() {
        assert!(refresh_offered(true, false, false), "the plain case");
        assert!(
            !refresh_offered(true, true, false),
            "a read must not race the system dialog"
        );
        assert!(
            !refresh_offered(true, false, true),
            "a read must not race a queued write"
        );
        assert!(
            !refresh_offered(false, false, false),
            "there is nothing to refresh without an answer"
        );
    }
}
