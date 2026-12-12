//! QA-only seed for an isolated, marked loopback profile; never distributed.
use anyhow::{Context, Result, bail};
use portico_model::{Language, PasswordChange, ProfileDraft, Protocol, SecretText, Settings};
use portico_profiles::Store;
use std::path::PathBuf;

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let home = PathBuf::from(args.next().context("new QA home")?);
    let port: u16 = args
        .next()
        .and_then(|v| v.into_string().ok())
        .context("own loopback port")?
        .parse()?;
    if port == 0
        || args.next().is_some()
        || !home.is_absolute()
        || std::fs::read(home.join("PORTICO-QA-OWNED"))? != b"Portico SSH interactive QA\n"
        || home.join("profile").exists()
    {
        bail!("Refusing an existing profile or an unmarked QA home");
    }
    let mut store = Store::open(&home.join("profile"))?;
    store.save_settings(Settings {
        language: Language::En,
        ..Settings::default()
    })?;
    // Deliberate saved-credential decoy: the interactive path must not use it even
    // when the peer advertises password/publickey after rejecting a wrong answer.
    let decoy = store.create_account(
        "QA SSH decoy".into(),
        "interactive-fixture".into(),
        SecretText::new("fixture-only-unused-decoy".into()),
    )?;
    store.save_profile(
        ProfileDraft {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            id: None,
            name: "QA Interactive Loopback".into(),
            folder: String::new(),
            protocol: Protocol::Ssh,
            host: "127.0.0.1".into(),
            port,
            username: "interactive-fixture".into(),
            tags: Vec::new(),
        },
        PasswordChange::FromAccount(decoy.id),
    )?;
    Ok(())
}
