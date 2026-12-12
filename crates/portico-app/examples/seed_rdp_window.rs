//! QA-only seed; the synthetic user and passwords arrive on stdin, never argv.
use anyhow::{Context, Result, ensure};
use portico_model::{Language, PasswordChange, ProfileDraft, Protocol, SecretText, Settings};
use portico_profiles::Store;
use std::io::{BufRead, Read};
use std::path::PathBuf;

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let root = PathBuf::from(args.next().context("missing disposable QA home")?);
    let port: u16 = args
        .next()
        .and_then(|v| v.into_string().ok())
        .context("missing loopback port")?
        .parse()?;
    ensure!(
        args.next().is_none()
            && port > 1024
            && root.is_absolute()
            && std::env::current_dir()? == root
            && ["HOME", "USERPROFILE"]
                .iter()
                .all(|key| std::env::var_os(key).is_some_and(|p| p == root.as_os_str()))
            && std::fs::read(root.join("PORTICO-QA-OWNED"))? == b"Portico RDP window fixture\n"
            && !root.join("profile").exists(),
        "refusing an existing profile or non-QA home"
    );
    let mut wire = std::io::stdin().lock().take(256).lines();
    let mut next = || wire.next().transpose()?.context("incomplete QA stdin");
    let user = next()?;
    let good = next()?;
    let wrong = next()?;
    let hex = |s: &str, n| {
        s.len() == n
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    ensure!(
        wire.next().is_none()
            && user.strip_prefix("porticoqa").is_some_and(|s| hex(s, 10))
            && good.len() == 20
            && good.bytes().all(|b| b.is_ascii_digit())
            && hex(&wrong, 40)
            && good != wrong,
        "refusing input outside the synthetic QA format"
    );
    let mut store = Store::open(&root.join("profile"))?;
    store.save_settings(Settings {
        language: Language::En,
        ..Settings::default()
    })?;
    for (name, password) in [
        ("QA RDP Good", PasswordChange::New(SecretText::new(good))),
        ("QA RDP Wrong", PasswordChange::New(SecretText::new(wrong))),
        ("QA RDP Prompt", PasswordChange::Clear),
    ] {
        store.save_profile(
            ProfileDraft {
                icon: None,
                resolution: Default::default(),
                rdp_options: Default::default(),
                gateway: None,
                id: None,
                name: name.into(),
                folder: String::new(),
                protocol: Protocol::Rdp,
                host: "127.0.0.1".into(),
                port,
                username: user.clone(),
                tags: Vec::new(),
            },
            password,
        )?;
    }
    Ok(())
}
