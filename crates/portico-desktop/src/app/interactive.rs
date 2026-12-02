use super::*;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
enum Action {
    Stay,
    Send,
    Cancel,
}

impl PorticoApp {
    // Inline in the selected tab: another tab may have its own draft and round.
    pub(super) fn interactive_login_ui(
        &mut self,
        ui: &mut Ui,
        lang: Language,
        (pane, round): (PaneId, u64),
        first: bool,
    ) -> bool {
        let Some(target) = self.ws.group(pane).and_then(|g| g.target.as_ref()).cloned() else {
            return false;
        };
        let Some(prompt) = self.ws.interactive_prompt(pane, round) else {
            return false;
        };
        let t = |a, b| lang.text(a, b);
        let action = ui
            .push_id(("ssh-interactive", pane, round), |ui| {
                Frame::group(ui.style())
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width().min(560.0));
                        ui.heading(t(
                            "Интерактивная аутентификация SSH",
                            "Interactive SSH authentication",
                        ));
                        ui.strong(t(
                            "Назначение из сохранённого профиля",
                            "Destination from saved profile",
                        ));
                        ui.label(format!(
                            "{} {}:{}",
                            t("Адрес:", "Address:"),
                            target.host,
                            target.port
                        ));
                        ui.label(format!("{} {}", t("Логин:", "Login:"), target.username));
                        ui.separator();
                        ui.strong(t("Непроверенный текст сервера", "Unverified server text"));
                        let height = (ui.available_height() - 34.0).max(44.0);
                        ScrollArea::vertical().max_height(height).show(ui, |ui| {
                            if !prompt.title.is_empty() {
                                ui.label(server_text(&prompt.title));
                            }
                            if !prompt.instructions.is_empty() {
                                ui.label(server_text(&prompt.instructions));
                            }
                            for (index, (label, secret)) in prompt.fields.iter_mut().enumerate() {
                                ui.push_id(index, |ui| {
                                    ui.label(server_text(label));
                                    secret.interactive_ui(ui, lang, first, index);
                                });
                            }
                            if prompt.fields.is_empty() {
                                ui.label(t(
                                    "Сервер не запрашивает ответы.",
                                    "The server is not asking for any answers.",
                                ));
                            }
                        });
                        ui.separator();
                        ui.horizontal(|ui| {
                            let send = ui.button(t("Отправить ответы", "Send answers"));
                            let cancel = ui.button(t("Отмена", "Cancel"));
                            if first && prompt.fields.is_empty() {
                                send.request_focus();
                            }
                            if cancel.clicked() {
                                Action::Cancel
                            } else if send.clicked() {
                                Action::Send
                            } else {
                                Action::Stay
                            }
                        })
                        .inner
                    })
                    .inner
            })
            .inner;
        match action {
            Action::Send => self.ws.answer_interactive(pane, round),
            Action::Cancel => self.ws.cancel_interactive(pane, round),
            Action::Stay => {}
        }
        // Even a submit/cancel frame owned its input, not a neighbouring terminal.
        true
    }
}

fn server_text(text: &str) -> String {
    // Keep multiline prompts, but do not render control or bidi-formatting characters.
    text.chars().filter(|&c| {
        matches!(c, '\n' | '\t') || (!c.is_control() && !matches!(c,
            '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        ))
    }).collect()
}
