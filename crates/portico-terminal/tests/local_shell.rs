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
        b"Write-Output ('PORTICO_PTY_RESULT_' + (12*17))\x0d",
    );
}

fn has_result_line(rendered: &str, marker: &str) -> bool {
    rendered.lines().any(|line| line.trim_end() == marker)
}

#[test]
fn result_is_a_rendered_line_not_command_echo_or_contiguous_pty_bytes() {
    let mut screen = vt100::Parser::default();
    let marker = "PORTICO_PTY_RESULT_204";
    screen.process(b"PS> echo PORTICO_PTY_RESULT_204\x0d\n");
    assert!(!has_result_line(&screen.screen().contents(), marker));
    // A redraw can split the result with cursor movements or style changes.
    screen.process(b"PORTICO_PTY_RESULT_205\x1b[D");
    screen.process(b"\x1b[32m4\x1b[0m\x0d\n");
    assert!(has_result_line(&screen.screen().contents(), marker));
}

fn exercise_shell(shell: LocalShell, commands: &[u8]) {
    let scratch = tempfile::tempdir().unwrap();
    let initial = TerminalSize::new(80, 24).unwrap();
    let mut pty = LocalPty::open(shell, initial, Some(scratch.path())).unwrap();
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
    let mut screen = vt100::Parser::new_with_callbacks(
        initial.rows().try_into().unwrap(),
        initial.cols().try_into().unwrap(),
        0,
        portico_model::terminal_replies::TerminalReplies::default(),
    );
    let marker = format!("PORTICO_PTY_RESULT_{}", 12 * 17);
    assert!(!String::from_utf8_lossy(commands).contains(&marker));
    // One bounded conversation. Keep answering terminal queries after resize
    // and during shutdown, just as a real terminal does on a cold CI runner.
    let deadline = Instant::now() + Duration::from_secs(45);
    let (mut sent, mut seen, mut exiting) = (false, false, false);
    let (mut received, mut answered) = (0, 0);
    loop {
        let drawn = screen.screen().contents();
        let ready = !cfg!(windows) || drawn.trim_end().ends_with('>');
        if !sent && ready {
            pty.resize(new_size).unwrap();
            assert_eq!(pty.size().unwrap(), new_size);
            screen.set_size(
                new_size.rows().try_into().unwrap(),
                new_size.cols().try_into().unwrap(),
            );
            pty.write_input(commands).unwrap();
            sent = true;
        }
        seen |= sent && has_result_line(&drawn, &marker);
        if seen && !exiting && ready {
            pty.write_input(if cfg!(windows) {
                b"exit 7\x0d"
            } else {
                b"exit 7\n"
            })
            .unwrap();
            exiting = true;
        }
        if exiting && let Some(code) = pty.try_exit().unwrap() {
            assert_eq!(code, 7);
            break;
        }
        let remain = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remain.is_zero(),
            "{shell:?} timed out: sent={sent} marker={seen} exit_sent={exiting} bytes={received} reply_bytes={answered}"
        );
        let wait = if exiting {
            remain.min(Duration::from_millis(50))
        } else {
            remain
        };
        match rx.recv_timeout(wait) {
            Ok(chunk) => {
                received += chunk.len();
                assert!(received < 256 * 1024);
                screen.process(&chunk);
                let reply = screen.callbacks_mut().take();
                if !reply.is_empty() {
                    answered += reply.len();
                    pty.write_input(&reply).unwrap();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                assert!(
                    exiting,
                    "{shell:?} closed before the computed result and exit command"
                );
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
    pty.close().unwrap();
    pty.close().unwrap();
    drop(pty);
    drop(rx);
    reader_thread.join().unwrap();
}
