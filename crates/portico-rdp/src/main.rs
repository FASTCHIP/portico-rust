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
        println!(
            "portico-rdp credssp-loopback PORT PROFILE_DIR USER DOMAIN [--auth ntlm|kerberos]\nRDP TLS verification, then one CredSSP logon on 127.0.0.1.\nThe password is read from standard input, never from the argument list.\nDefault protocol is ntlm; kerberos is refused explicitly, never replaced by ntlm.\nNo desktop session."
        );
        return ExitCode::SUCCESS;
    }
    let tls = args.len() == 3 && args[0] == "tls-loopback";
    let credssp = (args.len() == 5 || args.len() == 7) && args[0] == "credssp-loopback";
    if !tls && !credssp && (args.len() != 2 || args[0] != "negotiate-loopback") {
        match args.first().and_then(|arg| arg.to_str()) {
            Some("tls-loopback") => {
                eprintln!("Usage: portico-rdp tls-loopback PORT PROFILE_DIR");
            }
            Some("credssp-loopback") => {
                eprintln!(
                    "Usage: portico-rdp credssp-loopback PORT PROFILE_DIR USER DOMAIN [--auth ntlm|kerberos]"
                );
            }
            _ => eprintln!("Usage: portico-rdp negotiate-loopback PORT"),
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
    if credssp {
        let (Some(user), Some(domain)) = (args[3].to_str(), args[4].to_str()) else {
            eprintln!("USER and DOMAIN must be valid UTF-8");
            return ExitCode::from(2);
        };
        let protocol = if args.len() == 7 {
            let (Some(flag), Some(name)) = (args[5].to_str(), args[6].to_str()) else {
                eprintln!("--auth needs a valid UTF-8 protocol name");
                return ExitCode::from(2);
            };
            match (flag, portico_rdp::Protocol::from_label(name)) {
                ("--auth", Some(protocol)) => protocol,
                _ => {
                    eprintln!(
                        "Usage: portico-rdp credssp-loopback PORT PROFILE_DIR USER DOMAIN [--auth ntlm|kerberos]"
                    );
                    return ExitCode::from(2);
                }
            }
        } else {
            portico_rdp::Protocol::Ntlm
        };
        let identity = portico_rdp::Identity {
            user: user.to_owned(),
            domain: domain.to_owned(),
            protocol,
        };
        return match portico_rdp::credssp_loopback(port, Path::new(&args[2]), &identity, || {
            portico_rdp::credssp::password_from_stdin().unwrap_or_default()
        }) {
            Ok(outcome) => {
                println!(
                    "RDP_CREDSSP_AUTHENTICATED endpoint=127.0.0.1:{port} mode={} protocol={} certificate=pinned authenticated=true desktop=false",
                    outcome.mode(),
                    protocol.label()
                );
                ExitCode::SUCCESS
            }
            Err(
                err @ portico_rdp::Error::Credssp(portico_rdp::CredsspError::ServerRejected(code)),
            ) => {
                eprintln!(
                    "{}",
                    portico_rdp::credssp::refused_line(port, protocol, code)
                );
                eprintln!("{err}");
                ExitCode::FAILURE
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
