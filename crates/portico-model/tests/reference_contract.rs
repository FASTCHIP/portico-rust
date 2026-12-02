use portico_model::{Command, Event, Language, Protocol, SecretText, Settings, Theme};
#[test]
fn debug_cannot_emit_terminal_input_output_or_credentials() {
    let bytes = b"qa-only-no-value".to_vec();
    assert_eq!(
        format!(
            "{:?}",
            Command::Input {
                pane: 1,
                bytes: bytes.clone()
            }
        ),
        "Input"
    );
    assert_eq!(format!("{:?}", Event::Bytes { pane: 1, bytes }), "Bytes");
    assert_eq!(
        format!(
            "{:?}",
            Command::AnswerPassword {
                pane: 1,
                answer: SecretText::new("qa-only-no-value".to_owned())
            }
        ),
        "AnswerPassword"
    );
}
#[test]
fn defaults_match_reference_settings_and_theme() {
    let mut s = Settings::default();
    assert!(s.valid());
    assert_eq!(s.theme, Theme::Light);
    assert_eq!(s.language, Language::Ru);
    assert_eq!(s.terminal_font, "Consolas");
    assert_eq!((s.font_size, s.history, s.sidebar_width), (14, 10000, 280));
    assert!(s.ssh_metrics);
    assert!(!s.copy_on_select);
    assert_eq!(Theme::Light.palette().accent, 0x0451a5);
    assert_eq!(Theme::Dark.palette().accent, 0x3b8eea);
    assert_eq!(Theme::Dark.palette().panel, 0x1e1e1e);
    s.history = 12345;
    assert!(!s.valid());
    assert_eq!(
        [Protocol::Ssh, Protocol::Telnet, Protocol::Rdp].map(Protocol::default_port),
        [22, 23, 3389]
    );
}
