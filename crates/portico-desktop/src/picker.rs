//! Windows shell open/save dialogs through the inbox WinForms STA host.
//! No shell command interpolation or Explorer process; the helper owns only the selection UI.
use eframe::egui;
use portico_model::Language;
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
};

type Result = std::io::Result<Option<PathBuf>>;

#[derive(Default)]
pub(crate) struct Selection {
    manual: String,
    native: Option<PathBuf>,
    pending: Option<Receiver<Result>>,
    failed: bool,
}

impl Selection {
    pub(crate) fn ui(
        &mut self,
        ui: &mut egui::Ui,
        lang: Language,
        save_as: Option<&str>,
        enabled: bool,
    ) {
        let t = |a, b| lang.text(a, b);
        if let Some(result) = self.pending.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Disconnected) => Some(Err(std::io::ErrorKind::BrokenPipe.into())),
            Err(TryRecvError::Empty) => None,
        }) {
            self.pending = None;
            match result {
                Ok(Some(path)) => {
                    self.manual = path.to_string_lossy().into_owned();
                    self.native = Some(path);
                }
                Ok(None) => {}
                Err(_) => self.failed = true,
            }
        }
        if AVAILABLE
            && ui
                .add_enabled(
                    enabled && self.pending.is_none(),
                    egui::Button::new(t("Обзор…", "Browse…")),
                )
                .clicked()
        {
            let (tx, rx) = mpsc::channel();
            let suggested = save_as.map(str::to_owned);
            self.failed = false;
            match std::thread::Builder::new()
                .name("portico-picker".into())
                .spawn(move || {
                    let _ = tx.send(pick(suggested.as_deref()));
                }) {
                Ok(_) => self.pending = Some(rx),
                Err(_) => self.failed = true,
            }
        }
        if self.pending.is_some() {
            ui.small(t(
                "Открыт системный выбор файла…",
                "Waiting for the system file dialog…",
            ));
        }
        if self.failed {
            crate::forms::warning(
                ui,
                t(
                    "Системный диалог недоступен. Введите путь вручную.",
                    "The system dialog is unavailable. Enter the path manually.",
                ),
            );
        }
        ui.add_enabled_ui(enabled && self.pending.is_none(), |ui| {
            egui::Grid::new("local-file").num_columns(2).show(ui, |ui| {
                if crate::forms::field(
                    ui,
                    t("Абсолютный локальный путь", "Absolute local path"),
                    &mut self.manual,
                )
                .changed()
                {
                    self.native = None;
                }
            });
        });
    }

    pub(crate) fn path(&self) -> Option<PathBuf> {
        if self.pending.is_some() {
            return None;
        }
        self.native
            .clone()
            .or_else(|| crate::forms::valid_local(&self.manual))
    }
}

pub(crate) const AVAILABLE: bool = cfg!(target_os = "windows");

fn pick(save_as: Option<&str>) -> Result {
    #[cfg(target_os = "windows")]
    {
        use std::{
            ffi::OsString,
            os::windows::{ffi::OsStringExt, process::CommandExt},
            process::Command,
        };
        let system = std::env::var_os("SystemRoot").ok_or(std::io::ErrorKind::NotFound)?;
        let host = PathBuf::from(system).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        // Static script; even names containing quotes/newlines are just environment data.
        const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -TypeDefinition 'public sealed class PorticoOwner : System.Windows.Forms.IWin32Window { public PorticoOwner(System.IntPtr hwnd) { Handle = hwnd; } public System.IntPtr Handle { get; private set; } }' -ReferencedAssemblies System.Windows.Forms
$p = Get-Process -Id ([int]$env:PORTICO_PICK_OWNER)
if ($p.MainWindowHandle -eq [IntPtr]::Zero) { exit 3 }
$owner = New-Object PorticoOwner -ArgumentList $p.MainWindowHandle
if ($env:PORTICO_PICK_SAVE -eq '1') {
    $dialog = New-Object Windows.Forms.SaveFileDialog
    $dialog.FileName = $env:PORTICO_PICK_NAME
    $dialog.OverwritePrompt = $true
    $dialog.AddExtension = $false
} else {
    $dialog = New-Object Windows.Forms.OpenFileDialog
    $dialog.CheckFileExists = $true
    $dialog.Multiselect = $false
}
try {
    $dialog.CheckPathExists = $true
    $dialog.RestoreDirectory = $true
    if ($dialog.ShowDialog($owner) -eq [Windows.Forms.DialogResult]::OK) {
        $bytes = [Text.Encoding]::Unicode.GetBytes($dialog.FileName)
        $stdout = [Console]::OpenStandardOutput()
        $stdout.Write($bytes, 0, $bytes.Length)
        $stdout.Flush()
    }
} finally { $dialog.Dispose() }
"#;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let output = Command::new(host)
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-Command",
                SCRIPT,
            ])
            .env("PORTICO_PICK_OWNER", std::process::id().to_string())
            .env(
                "PORTICO_PICK_SAVE",
                if save_as.is_some() { "1" } else { "0" },
            )
            .env("PORTICO_PICK_NAME", save_as.unwrap_or_default())
            .creation_flags(CREATE_NO_WINDOW)
            .output()?;
        if !output.status.success() || !output.stdout.len().is_multiple_of(2) {
            return Err(std::io::Error::other("Native file dialog failed"));
        }
        if output.stdout.is_empty() {
            return Ok(None);
        }
        let units: Vec<_> = output
            .stdout
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        let path = PathBuf::from(OsString::from_wide(&units));
        if !path.is_absolute() || path.file_name().is_none() {
            return Err(std::io::Error::other("Invalid file selection"));
        }
        Ok(Some(path))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = save_as;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}
