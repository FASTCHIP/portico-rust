use std::io::{self, BufRead, Read, Write};
use std::path::Path;
use std::process::ExitCode;

use portico_rdp_auth_proof::{Error, gate::Error as GateError, run};

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let Some((port, username)) = args.get(0..3).filter(|_| args.len() == 3).and_then(|a| {
        let port = a[0].to_str()?.parse::<u16>().ok().filter(|p| *p != 0)?;
        let user = a[2].to_str()?;
        if !user.starts_with("porticoqa")
            || user.len() != 19
            || !user[9..].bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        Some((port, user.to_owned()))
    }) else {
        eprintln!("Usage: portico-rdp-auth-proof PORT PROFILE_DIR SYNTHETIC_USER");
        return ExitCode::from(2);
    };
    let emit = |marker: &str| {
        let mut out = io::stdout().lock();
        writeln!(out, "{marker}")?;
        out.flush()
    };
    let read_secret = || {
        emit("RDP_SECRET_REQUEST")?;
        // Accept only the fixture's single bounded line, not flags or env vars.
        let mut secret = String::new();
        io::stdin().lock().take(41).read_line(&mut secret)?;
        if secret.len() != 41
            || !secret.ends_with('\n')
            || !secret.as_bytes()[..40].iter().all(u8::is_ascii_hexdigit)
        {
            return Err(io::Error::other("invalid disposable fixture secret"));
        }
        secret.pop();
        Ok(secret)
    };
    match run(port, Path::new(&args[1]), username, read_secret, emit) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let stage = match err {
                Error::Gate(GateError::CertificateRejected(_)) => "RDP_TLS_REJECTED",
                Error::Gate(_) => "RDP_GATE_FAILED",
                Error::Setup => "RDP_SETUP_FAILED",
                Error::Secret => "RDP_SECRET_FAILED",
                Error::Credssp => "RDP_CREDSSP_FAILED",
                Error::Connect => "RDP_CONNECT_FAILED",
                Error::Frame => "RDP_FRAME_FAILED",
                Error::Input => "RDP_INPUT_FAILED",
            };
            eprintln!("{stage}");
            ExitCode::FAILURE
        }
    }
}
