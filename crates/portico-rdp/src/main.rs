use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() == 1 && (args[0] == "--help" || args[0] == "-h") {
        println!(
            "portico-rdp negotiate-loopback PORT\nRDP security negotiation on 127.0.0.1 only; no TLS, credentials or desktop session."
        );
        return ExitCode::SUCCESS;
    }
    if args.len() != 2 || args[0] != "negotiate-loopback" {
        eprintln!("Usage: portico-rdp negotiate-loopback PORT");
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
