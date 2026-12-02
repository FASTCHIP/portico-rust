use std::{path::Path, process::ExitCode};

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() == 1 && (args[0] == "--help" || args[0] == "-h") {
        println!(
            "portico-rdp negotiate-loopback PORT\nRDP security negotiation on 127.0.0.1 only; no TLS, credentials or desktop session."
        );
        println!(
            "portico-rdp tls-loopback PORT PROFILE_DIR\nRDP TLS verification on 127.0.0.1 only; no credentials or desktop session."
        );
        return ExitCode::SUCCESS;
    }
    let tls = args.len() == 3 && args[0] == "tls-loopback";
    if !tls && (args.len() != 2 || args[0] != "negotiate-loopback") {
        if args.first().is_some_and(|arg| arg == "tls-loopback") {
            eprintln!("Usage: portico-rdp tls-loopback PORT PROFILE_DIR");
        } else {
            eprintln!("Usage: portico-rdp negotiate-loopback PORT");
        }
        return ExitCode::from(2);
    }
    let Some(port) = args[1]
        .to_str()
        .and_then(|v| v.parse::<u16>().ok())
        .filter(|p| *p != 0)
    else {
        eprintln!("Expected a non-zero TCP port (1–65535)");
        return ExitCode::from(2);
    };
    if tls {
        return match portico_rdp::with_verified_loopback_tls(port, Path::new(&args[2]), |session| {
            session.mode()
        }) {
            Ok(mode) => {
                println!(
                    "RDP_TLS_VERIFIED endpoint=127.0.0.1:{port} mode={mode} certificate=pinned authenticated=false"
                );
                ExitCode::SUCCESS
            }
            Err(err @ portico_rdp::Error::CertificateRejected(_)) => {
                eprintln!("RDP_TLS_REJECTED {err}");
                ExitCode::FAILURE
            }
            Err(err) => {
                eprintln!("{err}");
                ExitCode::FAILURE
            }
        };
    }
    match portico_rdp::negotiate_loopback(port) {
        Ok(mode) => {
            println!("RDP_NEGOTIATED endpoint=127.0.0.1:{port} mode={mode} authenticated=false");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}
