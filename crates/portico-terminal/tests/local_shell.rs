use portico_terminal::{LocalPty, LocalShell, TerminalSize};
use std::io::Read;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn invalid_terminal_size_fails_before_process_creation() {
    assert!(TerminalSize::new(0, 24).is_err());
    assert!(TerminalSize::new(80, 0).is_err());
    assert!(TerminalSize::new(u16::MAX, 1).is_err());
}

#[test]
fn interactive_shell_outputs_computed_value_and_resizes() {
    #[cfg(windows)]
    exercise_shell(
        LocalShell::Cmd,
        b"set /a PORTNUM=12*17\recho PORTICO_PTY_RESULT_%PORTNUM%\r",
    );
    #[cfg(not(windows))]
    exercise_shell(
        LocalShell::PlatformDefault,
        b"printf 'PORTICO_PTY_RESULT_%s\\n' $((12*17))\n",
    );
}
#[cfg(windows)]
#[test]
fn default_powershell_draws_its_prompt_and_executes_interactive_input() {
    exercise_shell(
        LocalShell::PlatformDefault,
        b"Write-Output ('PORTICO_PTY_RESULT_' + (12*17))\r",
    );
}
fn exercise_shell(shell: LocalShell, commands: &[u8]) {
    let scratch = tempfile::tempdir().unwrap();
    let mut pty = LocalPty::open(
        shell,
        TerminalSize::new(80, 24).unwrap(),
        Some(scratch.path()),
    )
    .unwrap();
    let mut reader = pty.take_output().unwrap();
    assert!(pty.take_output().is_err());
    let (tx, rx) = mpsc::channel();
    let reader_thread = thread::spawn(move || {
        let mut data = [0; 2048];
        loop {
            match reader.read(&mut data) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(data[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let new_size = TerminalSize::new(104, 35).unwrap();
    pty.resize(new_size).unwrap();
    assert_eq!(pty.size().unwrap(), new_size);
    let mut screen = vt100::Parser::new_with_callbacks(
        new_size.rows().try_into().unwrap(),
        new_size.cols().try_into().unwrap(),
        0,
        portico_model::terminal_replies::TerminalReplies::default(),
    );
    #[cfg(windows)]
    {
        let until = Instant::now() + Duration::from_secs(8);
        while !screen.screen().contents().contains('>') {
            let chunk = rx
                .recv_timeout(until.saturating_duration_since(Instant::now()))
                .expect("initial local shell prompt");
            screen.process(&chunk);
            let answers = screen.callbacks_mut().take();
            if !answers.is_empty() {
                pty.write_input(&answers).unwrap();
            }
        }
    }
    pty.write_input(commands).unwrap();
    let marker = format!("PORTICO_PTY_RESULT_{}", 12 * 17);
    assert!(!String::from_utf8_lossy(commands).contains(&marker));
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut transcript = Vec::new();
    while !transcript
        .windows(marker.len())
        .any(|x| x == marker.as_bytes())
    {
        let remain = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remain.is_zero(),
            "owned local PTY did not produce the computed marker"
        );
        let chunk = rx
            .recv_timeout(remain)
            .expect("owned local shell stopped before marker");
        screen.process(&chunk);
        let answers = screen.callbacks_mut().take();
        if !answers.is_empty() {
            pty.write_input(&answers).unwrap();
        }
        transcript.extend(chunk);
        assert!(transcript.len() < 256 * 1024);
    }
    #[cfg(windows)]
    pty.write_input(b"exit 7\r").unwrap();
    #[cfg(not(windows))]
    pty.write_input(b"exit 7\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(code) = pty.try_exit().unwrap() {
            assert_eq!(code, 7);
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    }
    pty.close().unwrap();
    pty.close().unwrap();
    drop(pty);
    drop(rx);
    reader_thread.join().unwrap();
}
