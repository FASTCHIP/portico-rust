//! Native, user-operated terminal. No executable selection from saved/imported data.
pub mod style;
pub mod telnet;
use anyhow::{Context, Result, bail};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::io::{Read, Write};
use std::path::Path;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct TerminalSize {
    cols: u16,
    rows: u16,
}
impl TerminalSize {
    pub fn new(cols: u16, rows: u16) -> Result<Self> {
        if !(1..=1024).contains(&cols) || !(1..=512).contains(&rows) {
            bail!("invalid terminal dimensions");
        }
        Ok(Self { cols, rows })
    }
    pub fn cols(self) -> u16 {
        self.cols
    }
    pub fn rows(self) -> u16 {
        self.rows
    }
    fn native(self) -> PtySize {
        PtySize {
            rows: self.rows,
            cols: self.cols,
            pixel_width: 0,
            pixel_height: 0,
        }
    }
}
#[derive(Debug, Copy, Clone, Default)]
pub enum LocalShell {
    #[default]
    PlatformDefault,
    #[cfg(windows)]
    Cmd,
}

fn command(shell: LocalShell, directory: Option<&Path>) -> Result<CommandBuilder> {
    #[cfg(windows)]
    let mut cmd = {
        let system =
            std::env::var_os("SystemRoot").context("Windows system directory unavailable")?;
        let directory = Path::new(&system).join("System32");
        let (program, flags): (_, &[&str]) = match shell {
            LocalShell::PlatformDefault => (
                directory.join("WindowsPowerShell/v1.0/powershell.exe"),
                &["-NoLogo", "-NoProfile"],
            ),
            LocalShell::Cmd => (directory.join("cmd.exe"), &["/D", "/Q"]),
        };
        let mut cmd = CommandBuilder::new(program);
        for &flag in flags {
            cmd.arg(flag);
        }
        cmd
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let LocalShell::PlatformDefault = shell;
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-i");
        cmd
    };
    // Do not leak credentials belonging to the parent process (SSH_AUTH_SOCK,
    // tokens, proxy credentials, CARGO_REGISTRY_TOKEN, etc.) into a terminal.
    cmd.env_clear();
    for key in [
        "SystemRoot",
        "WINDIR",
        "SystemDrive",
        "ComSpec",
        "OS",
        "PATHEXT",
        "PATH",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "ProgramData",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "TMPDIR",
        "USERNAME",
        "USER",
        "LANG",
        "LC_CTYPE",
        "LC_ALL",
        "XDG_RUNTIME_DIR",
    ] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("TERM", "xterm-256color");
    if let Some(dir) = directory {
        if !dir.is_dir() {
            bail!("terminal directory is unavailable");
        }
        cmd.cwd(dir);
    }
    Ok(cmd)
}
/// The application owns this PTY's child only. Reading can run on a separate thread.
pub struct LocalPty {
    master: Box<dyn MasterPty + Send>,
    child: Option<Box<dyn Child + Send + Sync>>,
    input: Option<Box<dyn Write + Send>>,
    output: Option<Box<dyn Read + Send>>,
}
impl LocalPty {
    pub fn open(shell: LocalShell, size: TerminalSize, directory: Option<&Path>) -> Result<Self> {
        let cmd = command(shell, directory)?;
        let pty = native_pty_system()
            .openpty(size.native())
            .context("open native PTY")?;
        // Acquire fallible endpoints before spawning; an error cannot orphan a child.
        let reader = pty.master.try_clone_reader().context("open PTY output")?;
        let writer = pty.master.take_writer().context("open PTY input")?;
        let child = pty.slave.spawn_command(cmd).context("start local shell")?;
        drop(pty.slave);
        Ok(Self {
            master: pty.master,
            child: Some(child),
            input: Some(writer),
            output: Some(reader),
        })
    }
    pub fn take_output(&mut self) -> Result<Box<dyn Read + Send>> {
        self.output.take().context("terminal reader already taken")
    }
    /// Hand off the input pipe to the application's bounded blocking writer. The supervisor
    /// keeps the child and can terminate an unresponsive process independently of writes.
    pub fn take_input_writer(&mut self) -> Result<Box<dyn Write + Send>> {
        self.input.take().context("terminal input already taken")
    }
    pub fn write_input(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.len() > 1024 * 1024 {
            bail!("terminal input too large");
        }
        let writer = self.input.as_mut().context("local terminal is closed")?;
        writer.write_all(bytes)?;
        writer.flush()?;
        Ok(())
    }
    pub fn resize(&self, size: TerminalSize) -> Result<()> {
        if self.child.is_none() {
            bail!("local terminal is closed");
        }
        self.master.resize(size.native())
    }
    pub fn size(&self) -> Result<TerminalSize> {
        let size = self.master.get_size()?;
        TerminalSize::new(size.cols, size.rows)
    }
    pub fn try_exit(&mut self) -> Result<Option<u32>> {
        let child = self.child.as_mut().context("local terminal is closed")?;
        Ok(child.try_wait()?.map(|s| s.exit_code()))
    }
    pub fn close(&mut self) -> Result<()> {
        self.input.take();
        if let Some(child) = self.child.as_mut()
            && child.try_wait()?.is_none()
        {
            if let Err(err) = child.kill()
                && child.try_wait()?.is_none()
            {
                return Err(err.into());
            }
            child.wait()?;
        }
        self.child.take();
        self.output.take();
        Ok(())
    }
}
impl Drop for LocalPty {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
