//! Fixture: create an ordinary gateway profile and disposable target account; no pins.
use anyhow::{Result, bail};
use portico_model::{Language, PasswordChange, ProfileDraft, Protocol, SecretText};
use portico_profiles::Store;
use std::path::PathBuf;
fn main() -> Result<()> {
    let mut a = std::env::args().skip(1);
    let home = PathBuf::from(a.next().unwrap_or_default());
    let port: u16 = a.next().unwrap_or_default().parse()?;
    if !home.is_absolute()
        || a.next().is_some()
        || port == 0
        || home.join("profile").exists()
        || std::fs::read(home.join("PORTICO-QA-OWNED"))? != b"Portico desktop fixture\n"
    {
        bail!("not a new marked QA directory")
    }
    let mut s = Store::open(&home.join("profile"))?;
    let mut settings = s.snapshot().settings;
    settings.language = Language::En;
    s.save_settings(settings)?;
    s.create_account(
        "Target QA account".into(),
        "synthetic".into(),
        SecretText::new("fixture-only".into()),
    )?;
    s.save_profile(
        ProfileDraft {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            id: None,
            name: "QA Gateway".into(),
            folder: String::new(),
            protocol: Protocol::Ssh,
            host: "127.0.0.1".into(),
            port,
            username: "jump-user".into(),
            tags: Vec::new(),
        },
        PasswordChange::New(SecretText::new("local-jump-only".into())),
    )?;
    Ok(())
}
