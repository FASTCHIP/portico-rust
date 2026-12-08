//! Explicit metadata-only Windows .rdp export. Never launch a client or transfer a password.
use eframe::egui;
use portico_model::{
    Language,
    rdp::{Depth, Options, Resolution},
};
use std::{
    io::{self, Write},
    path::Path,
};
#[derive(Default)]
pub(crate) struct Export {
    path: crate::picker::Selection,
    clip: bool,
    printers: bool,
    mic: bool,
    card: bool,
    webauthn: bool,
    multi: bool,
    reconnect: bool,
    sound: bool,
    gw: String,
    result: Option<bool>,
}
impl Export {
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        l: Language,
        host: &str,
        port: &str,
        user: &str,
        display: (Resolution, Options),
    ) {
        let t = |a, b| l.text(a, b);
        ui.label(t("Для отдельного клиента Windows (файл .rdp). Эти устройства не передаются во встроенную вкладку.","For the separate Windows client (.rdp file). These devices are not forwarded into the built-in tab."));
        ui.horizontal_wrapped(|ui| {
            for (v, a, b) in [
                (&mut self.clip, "Буфер обмена", "Clipboard"),
                (&mut self.printers, "Принтеры", "Printers"),
                (&mut self.sound, "Звук на этом ПК", "Play sound locally"),
                (&mut self.mic, "Микрофон", "Microphone"),
                (&mut self.card, "Смарт-карты", "Smart cards"),
                (&mut self.webauthn, "WebAuthn", "WebAuthn"),
                (&mut self.multi, "Все мониторы", "All monitors"),
                (&mut self.reconnect, "Переподключение", "Auto-reconnect"),
            ] {
                ui.checkbox(v, t(a, b));
            }
        });
        ui.horizontal(|ui| {
            let label = ui.label(t("RD Gateway (необязательно)", "RD Gateway (optional)"));
            let mut gateway = ui.text_edit_singleline(&mut self.gw).labelled_by(label.id);
            crate::forms::plain_text_value(ui, &mut gateway, &mut self.gw);
        });
        self.path.ui(ui, l, Some("connection.rdp"), true);
        let path = self.path.path();
        if ui
            .add_enabled(
                path.is_some(),
                egui::Button::new(t(
                    "Записать новый .rdp без пароля",
                    "Write new password-free .rdp",
                )),
            )
            .clicked()
        {
            self.result = Some(
                self.bytes(host, port, user, display)
                    .and_then(|bytes| Self::save(path.as_deref().unwrap(), &bytes))
                    .is_ok(),
            );
        }
        if let Some(ok) = self.result {
            ui.label(if ok {
                t(
                    "Файл создан. Для всех параметров Windows: правый щелчок по файлу → Изменить.",
                    "File created. For all Windows settings, right-click the file and select Edit.",
                )
            } else {
                t(
                    "Не записано. Проверьте адрес, порт и новый локальный путь с расширением .rdp.",
                    "Not saved. Check host, port and a new local .rdp filename.",
                )
            });
        }
    }
    fn bytes(
        &self,
        host: &str,
        port: &str,
        user: &str,
        (res, opt): (Resolution, Options),
    ) -> io::Result<Vec<u8>> {
        let err = || io::Error::from(io::ErrorKind::InvalidInput);
        let host = host.trim();
        let user = user.trim();
        let gw = self.gw.trim();
        let valid_host = |v: &str| {
            !v.is_empty()
                && v.len() <= 253
                && (v.parse::<std::net::IpAddr>().is_ok()
                    || v.split('.').all(|s| {
                        !s.is_empty()
                            && s.len() <= 63
                            && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                    }))
        };
        if !valid_host(host)
            || !gw.is_empty() && !valid_host(gw)
            || user.len() > 512
            || user
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        {
            return Err(err());
        }
        let port = port
            .parse::<u16>()
            .ok()
            .filter(|x| *x != 0)
            .ok_or_else(err)?;
        let addr = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        let (w, h) = res.size();
        let mut s = format!(
            "full address:s:{addr}\r\nusername:s:{user}\r\ndesktopwidth:i:{w}\r\ndesktopheight:i:{h}\r\nscreen mode id:i:1\r\ngatewayhostname:s:{gw}\r\nenablecredsspsupport:i:1\r\nprompt for credentials:i:1\r\ndrivestoredirect:s:\r\ndevicestoredirect:s:\r\nusbdevicestoredirect:s:\r\n"
        );
        for (name, val) in [
            ("authentication level", if opt.strict_name { 1 } else { 2 }),
            ("gatewayusagemethod", u8::from(!gw.is_empty())),
            ("gatewayprofileusagemethod", 1),
            (
                "session bpp",
                match opt.depth {
                    Depth::Bpp16 => 16,
                    Depth::Bpp24 => 24,
                    _ => 32,
                },
            ),
            ("redirectclipboard", self.clip as u8),
            ("redirectprinters", self.printers as u8),
            ("redirectsmartcards", self.card as u8),
            ("redirectwebauthn", self.webauthn as u8),
            ("audiocapturemode", self.mic as u8),
            ("audiomode", if self.sound { 0 } else { 2 }),
            ("use multimon", self.multi as u8),
            ("autoreconnection enabled", self.reconnect as u8),
            ("disable wallpaper", !opt.wallpaper as u8),
            ("disable full window drag", !opt.dragging as u8),
            ("disable menu anims", !opt.animations as u8),
            ("disable themes", !opt.styles as u8),
            ("allow font smoothing", opt.smoothing as u8),
            ("allow desktop composition", opt.composition as u8),
        ] {
            s.push_str(&format!("{name}:i:{val}\r\n"));
        }
        Ok(std::iter::once(0xfeff)
            .chain(s.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect())
    }
    fn save(path: &Path, bytes: &[u8]) -> io::Result<()> {
        if !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("rdp"))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut t =
            tempfile::NamedTempFile::new_in(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        t.write_all(bytes)?;
        t.as_file().sync_all()?;
        t.persist_noclobber(path)?;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accessible_gateway_is_editable_without_writing_a_file() {
        use egui::accesskit::{Action, ActionData, ActionRequest, Role, TreeId};
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut export = Export::default();
        let mut draw = |events| {
            ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    export.ui(
                        ui,
                        Language::En,
                        "localhost",
                        "3389",
                        "qa",
                        Default::default(),
                    );
                },
            )
        };
        let output = draw(vec![]);
        let nodes = &output
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes;
        let (label, _) = nodes
            .iter()
            .find(|(_, n)| n.role() == Role::Label && n.value() == Some("RD Gateway (optional)"))
            .unwrap();
        let (id, field) = nodes
            .iter()
            .find(|(_, n)| n.role() == Role::TextInput && n.labelled_by().contains(label))
            .unwrap();
        assert!(field.supports_action(Action::SetValue));
        draw(vec![egui::Event::AccessKitActionRequest(ActionRequest {
            action: Action::SetValue,
            target_tree: TreeId::ROOT,
            target_node: *id,
            data: Some(ActionData::Value("gateway.invalid".into())),
        })]);
        assert_eq!(export.gw, "gateway.invalid");
        assert!(export.result.is_none());
    }
    #[test]
    fn each_resource_and_gateway_roundtrips_to_its_own_rdp_property() {
        let names = [
            "redirectclipboard",
            "redirectprinters",
            "audiocapturemode",
            "redirectsmartcards",
            "redirectwebauthn",
            "use multimon",
            "autoreconnection enabled",
            "audiomode",
            "gatewayusagemethod",
        ];
        for i in 0..=names.len() {
            let e = Export {
                clip: i == 0,
                printers: i == 1,
                mic: i == 2,
                card: i == 3,
                webauthn: i == 4,
                multi: i == 5,
                reconnect: i == 6,
                sound: i == 7,
                gw: if i == 8 {
                    "gateway.invalid".into()
                } else {
                    String::new()
                },
                ..Default::default()
            };
            let d = tempfile::tempdir().unwrap();
            let p = d.path().join("connection.rdp");
            Export::save(
                &p,
                &e.bytes("localhost", "3389", "tester", Default::default())
                    .unwrap(),
            )
            .unwrap();
            let bytes = std::fs::read(p).unwrap();
            assert_eq!(&bytes[..2], &[255, 254]);
            let units = bytes[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_le_bytes(*p))
                .collect::<Vec<_>>();
            let text = String::from_utf16(&units).unwrap();
            for (j, key) in names.iter().enumerate() {
                let want = if j == 7 {
                    if i == 7 { 0 } else { 2 }
                } else {
                    u8::from(i == j)
                };
                assert_eq!(
                    text.lines()
                        .filter(|l| l.starts_with(&format!("{key}:")))
                        .collect::<Vec<_>>(),
                    [format!("{key}:i:{want}")]
                );
            }
            assert!(
                text.lines()
                    .any(|l| l == format!("gatewayhostname:s:{}", e.gw))
            );
        }
    }
    #[test]
    fn export_is_opt_in_unicode_no_clobber_and_rejects_line_injection() {
        let dir = tempfile::tempdir().unwrap();
        let e = Export {
            clip: true,
            gw: "gateway.invalid".into(),
            ..Default::default()
        };
        let bytes = e
            .bytes("127.0.0.1", "3389", r"LAB\user", Default::default())
            .unwrap();
        let units = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .collect::<Vec<_>>();
        let s = String::from_utf16(&units).unwrap();
        for v in [
            "full address:s:127.0.0.1:3389",
            "redirectclipboard:i:1",
            "audiocapturemode:i:0",
            "gatewayusagemethod:i:1",
            "authentication level:i:2",
        ] {
            assert!(s.lines().any(|line| line == v));
        }
        assert!(!s.contains("password"));
        assert!(
            e.bytes("127.0.0.1", "3389", "X\r\nextra:i:1", Default::default())
                .is_err()
        );
        let p = dir.path().join("test.rdp");
        Export::save(&p, &bytes).unwrap();
        assert!(Export::save(&p, b"other").is_err());
        assert_eq!(std::fs::read(p).unwrap(), bytes);
    }
}
