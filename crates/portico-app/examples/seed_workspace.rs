//! QA-only seed for the real-window smoke. This example is not part of the application ZIP.
use anyhow::{Context, Result, bail};
use portico_model::{PasswordChange, ProfileDraft, Protocol, SecretText};
use portico_profiles::Store;
use std::path::PathBuf;
fn main() -> Result<()> {
    let mut a = std::env::args_os().skip(1);
    let root = PathBuf::from(a.next().context("new QA directory")?);
    let port: u16 = a
        .next()
        .and_then(|v| v.into_string().ok())
        .context("own loopback port")?
        .parse()?;
    if port == 0
        || a.next().is_some()
        || !root.is_absolute()
        || std::fs::read(root.join("PORTICO-QA-OWNED"))? != b"Portico desktop fixture\n"
        || root.join("profile").exists()
    {
        bail!("Refusing a nonempty or unmarked QA directory");
    }
    let mut store = Store::open(&root.join("profile"))?;
    let account = store.create_account(
        "QA Book".into(),
        "synthetic".into(),
        SecretText::new("fixture-only".into()),
    )?;
    store.save_profile(
        ProfileDraft {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            id: None,
            name: "QA Loopback".into(),
            folder: String::new(),
            protocol: Protocol::Ssh,
            host: "127.0.0.1".into(),
            port,
            username: "synthetic".into(),
            tags: Vec::new(),
        },
        PasswordChange::FromAccount(account.id),
    )?;
    println!("seeded disposable account and one loopback profile");
    Ok(())
}
