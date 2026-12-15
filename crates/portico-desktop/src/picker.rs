//! Windows shell open/save dialogs through the inbox WinForms STA host.
//! No shell command interpolation or Explorer process; the helper owns only the selection UI.
use eframe::egui;
use portico_model::Language;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Child,
};

type Result = std::io::Result<Option<PathBuf>>;

/// The native dialog is a separate process with its own window, and Windows
/// keeps this window disabled while that dialog lives. The page therefore owns
/// the process: it polls it once per frame and, when the person cancels, stops
/// it — closing the dialog instead of leaving a window the app still waits for.
struct Pending {
    child: Child,
    /// A whole directory was being chosen, so a drive root is a valid answer.
    folder: bool,
}

impl Pending {
    fn new(child: Child, folder: bool) -> Self {
        Self { child, folder }
    }

    /// The answer, once the dialog process has ended. The bytes are read only
    /// after it ended, so a half-written path can never be taken.
    fn poll(&mut self) -> Option<Result> {
        let status = match self.child.try_wait() {
            Ok(Some(status)) => status,
            Ok(None) => return None,
            Err(error) => {
                let _ = self.child.kill();
                let _ = self.child.wait();
                return Some(Err(std::io::Error::other(error)));
            }
        };
        let mut out = Vec::new();
        if let Some(stdout) = self.child.stdout.as_mut()
            && let Err(error) = stdout.read_to_end(&mut out)
        {
            return Some(Err(error));
        }
        Some(decode(status.success(), out, self.folder))
    }

    /// Stop the dialog the person cancelled. Returns whether a live process was
    /// stopped; a dialog that already finished is simply reaped.
    fn kill(&mut self) -> bool {
        let live = matches!(self.child.try_wait(), Ok(None));
        if live {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
        live
    }
}

#[derive(Default)]
pub(crate) struct Selection {
    manual: String,
    native: Option<PathBuf>,
    pending: Option<Pending>,
    failed: bool,
    /// A whole directory is being chosen (the RDP drive grant) instead of a file.
    folder: bool,
    /// Tests only: the system dialog counts as running without a window being
    /// opened. The product itself learns this from `pending` alone.
    test_dialog_open: bool,
}

impl Selection {
    /// A folder the profile may redirect. The dialog starts empty: the grant is
    /// never prefilled from a previous profile's choice.
    pub(crate) fn folder() -> Self {
        Self {
            folder: true,
            ..Self::default()
        }
    }

    /// A path that was already chosen elsewhere (the local folder pane): the
    /// dialog opens with it filled in and still needs the user's confirmation.
    pub(crate) fn chosen(path: PathBuf) -> Self {
        Self {
            manual: path.to_string_lossy().into_owned(),
            native: Some(path),
            pending: None,
            failed: false,
            folder: false,
            test_dialog_open: false,
        }
    }

    /// A proposed destination the user may edit before confirming. It is text
    /// only, so a stale path can never be sent as a silent overwrite.
    pub(crate) fn suggest(path: &Path) -> Self {
        Self {
            manual: path.to_string_lossy().into_owned(),
            native: None,
            pending: None,
            failed: false,
            folder: false,
            test_dialog_open: false,
        }
    }

    /// Whether the system dialog is still running, so an answer may still
    /// arrive. The grant page refuses to revoke while this is true: a revoke
    /// racing a late path would re-grant the folder that was just taken away.
    pub(crate) fn waiting(&self) -> bool {
        self.pending.is_some() || self.test_dialog_open
    }

    /// Tests only: treat the dialog as running instead of opening a window.
    #[cfg(test)]
    pub(crate) fn pretend_dialog(&mut self) {
        self.test_dialog_open = true;
    }

    fn apply_answer(&mut self, result: Result) {
        match result {
            Ok(Some(path)) => {
                self.manual = path.to_string_lossy().into_owned();
                self.native = Some(path);
                self.failed = false;
            }
            Ok(None) => {}
            Err(_) => {
                // A failed new choice must not confirm the previous target.
                self.manual.clear();
                self.native = None;
                self.failed = true;
            }
        }
    }

    pub(crate) fn ui(
        &mut self,
        ui: &mut egui::Ui,
        lang: Language,
        save_as: Option<&str>,
        enabled: bool,
    ) {
        let t = |a, b| lang.text(a, b);
        let answer = self.pending.as_mut().and_then(Pending::poll);
        if let Some(result) = answer {
            self.pending = None;
            self.apply_answer(result);
        }
        let folder = self.folder;
        if AVAILABLE
            && ui
                .add_enabled(
                    enabled && self.pending.is_none(),
                    egui::Button::new(t("Обзор…", "Browse…")),
                )
                .clicked()
        {
            self.failed = false;
            match start(save_as, folder) {
                Ok(child) => self.pending = Some(Pending::new(child, folder)),
                Err(error) => self.apply_answer(Err(error)),
            }
        }
        if self.pending.is_some() {
            ui.horizontal(|ui| {
                ui.small(t(
                    "Открыт системный выбор файла…",
                    "Waiting for the system file dialog…",
                ));
                // The native dialog is a child process with its own window: if it
                // was sent behind this window, nothing on the page used to be
                // clickable any more. Cancelling drops the answer channel, so a
                // path that arrives afterwards can never become a command.
                if ui
                    .button(t("Отменить выбор", "Cancel the choice"))
                    .clicked()
                {
                    self.cancel();
                }
            });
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
        // The grant page redirects a folder, and the dialog it opens already
        // accepts a drive root; the same root typed by hand must pass too.
        let typed = if self.folder {
            crate::forms::valid_local_folder(&self.manual)
        } else {
            crate::forms::valid_local(&self.manual)
        };
        self.native.clone().or(typed)
    }

    /// Drop an answer that is still on its way and stop the dialog that would
    /// have produced it. The native dialog belongs to a separate process with
    /// its own window, and Windows keeps this window disabled while it lives;
    /// cancelling therefore ends that process instead of only ignoring its
    /// answer. Returns whether a live dialog was stopped.
    pub(crate) fn cancel(&mut self) -> bool {
        self.pending
            .take()
            .is_some_and(|mut pending| pending.kill())
    }

    /// Test-only: put an answer into the page as if the system dialog had just
    /// returned it, so a page test can drive the command it produces without
    /// opening a real window.
    #[cfg(test)]
    pub(crate) fn inject(&mut self, path: PathBuf) {
        self.native = Some(path);
        self.pending = None;
    }
}

pub(crate) const AVAILABLE: bool = cfg!(target_os = "windows");

/// Start the native dialog as a process this page owns. Its output is read only
/// after it ends, so a path is taken whole or not at all.
fn start(save_as: Option<&str>, folder: bool) -> std::io::Result<Child> {
    #[cfg(target_os = "windows")]
    {
        use std::{os::windows::process::CommandExt, process::Command, process::Stdio};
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
if ($env:PORTICO_PICK_FOLDER -eq '1') {
    $dialog = New-Object Windows.Forms.FolderBrowserDialog
    $dialog.Description = 'Choose the local folder this RDP profile may redirect'
    $dialog.ShowNewFolderButton = $false
    if ($env:PORTICO_PICK_NAME -ne '') { $dialog.SelectedPath = $env:PORTICO_PICK_NAME }
} elseif ($env:PORTICO_PICK_SAVE -eq '1') {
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
    if ($dialog -is [Windows.Forms.FileDialog]) {
        $dialog.CheckPathExists = $true
        $dialog.RestoreDirectory = $true
    }
    if ($dialog.ShowDialog($owner) -eq [Windows.Forms.DialogResult]::OK) {
        $chosen = $dialog.FileName
        if ($env:PORTICO_PICK_FOLDER -eq '1') { $chosen = $dialog.SelectedPath }
        $bytes = [Text.Encoding]::Unicode.GetBytes($chosen)
        $stdout = [Console]::OpenStandardOutput()
        $stdout.Write($bytes, 0, $bytes.Length)
        $stdout.Flush()
    }
} finally { $dialog.Dispose() }
"#;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new(host)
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
            .env("PORTICO_PICK_FOLDER", if folder { "1" } else { "0" })
            .env("PORTICO_PICK_NAME", save_as.unwrap_or_default())
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (save_as, folder);
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// What the dialog's own stdout says. Empty output with a successful exit means
/// the person closed the dialog without choosing anything.
fn decode(success: bool, stdout: Vec<u8>, folder: bool) -> Result {
    if !success || !stdout.len().is_multiple_of(2) {
        return Err(std::io::Error::other("Native file dialog failed"));
    }
    if stdout.is_empty() {
        return Ok(None);
    }
    #[cfg(target_os = "windows")]
    {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};
        let units: Vec<_> = stdout
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        let path = PathBuf::from(OsString::from_wide(&units));
        // A folder path may be a drive root, which has no file name; a file
        // selection still has to name one.
        if !path.is_absolute()
            || units.iter().any(|&unit| unit < 32)
            || (!folder && !crate::forms::has_file_leaf(&path))
        {
            return Err(std::io::Error::other("Invalid file selection"));
        }
        Ok(Some(path))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = stdout;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn native_choice_file_needs_a_literal_leaf_but_folders_allow_a_root() {
        let bytes = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect();
        for path in [
            r"C:\",
            r"C:\draft\",
            r"C:\draft\.",
            "C:/draft/",
            "C:/draft/.",
        ] {
            assert!(decode(true, bytes(path), false).is_err(), "{path}");
            assert_eq!(
                decode(true, bytes(path), true)
                    .unwrap()
                    .unwrap()
                    .as_os_str(),
                path
            );
        }
        let path = r"C:\копия🌐.txt";
        assert_eq!(decode(true, bytes(path), false).unwrap(), Some(path.into()));
        assert!(decode(true, vec![], false).unwrap().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn native_choice_refuses_embedded_controls_in_both_modes() {
        for folder in [true, false] {
            for path in ["C:\\a\0b", "C:\\a\nb"] {
                let bytes = path.encode_utf16().flat_map(u16::to_le_bytes).collect();
                assert!(decode(true, bytes, folder).is_err());
            }
        }
    }

    #[test]
    fn picker_error_invalidates_the_old_target_but_cancel_keeps_it() {
        let old = std::env::temp_dir().join("old");
        let next = std::env::temp_dir().join("next");
        for mut selection in [Selection::default(), Selection::folder()] {
            for native in [true, false] {
                if native {
                    selection.apply_answer(Ok(Some(old.clone())));
                } else {
                    selection.native = None;
                    selection.manual = old.to_string_lossy().into_owned();
                }
                selection.apply_answer(Ok(None));
                assert_eq!(selection.path().as_ref(), Some(&old));
                selection.apply_answer(Err(std::io::ErrorKind::InvalidData.into()));
                assert!(selection.failed);
                assert_eq!(selection.path(), None);
                assert!(selection.manual.is_empty() && selection.native.is_none());
                selection.apply_answer(Ok(None));
                assert_eq!(selection.path(), None);
                selection.manual = next.to_string_lossy().into_owned();
                assert_eq!(selection.path().as_ref(), Some(&next));
                selection.apply_answer(Ok(Some(old.clone())));
                assert!(!selection.failed);
                assert_eq!(selection.path().as_ref(), Some(&old));
            }
        }
    }

    #[test]
    fn a_path_chosen_in_the_local_pane_is_offered_as_it_is() {
        let path = std::env::temp_dir().join("portico-picker-chosen.txt");
        let selection = Selection::chosen(path.clone());
        assert_eq!(selection.path(), Some(path));
    }

    #[test]
    fn a_folder_selection_is_empty_until_the_person_picks_one() {
        let selection = Selection::folder();
        assert!(selection.folder);
        assert_eq!(selection.path(), None);
        assert!(selection.manual.is_empty());
    }

    #[test]
    fn a_typed_folder_path_is_accepted_only_when_it_is_absolute() {
        let mut selection = Selection::folder();
        selection.manual = "relative/dir".into();
        assert_eq!(selection.path(), None);
        let dir = std::env::temp_dir();
        selection.manual = dir.to_string_lossy().into_owned();
        assert_eq!(selection.path(), Some(dir));
    }

    /// The system dialog answers with a drive root for a folder, so the same
    /// root typed by hand must not be refused on the grant page: without it a
    /// whole disk could only be granted through the dialog.
    #[cfg(target_os = "windows")]
    #[test]
    fn a_drive_root_typed_by_hand_is_a_valid_folder_but_never_a_file() {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let root = format!("{drive}\\");
        let mut folder = Selection::folder();
        folder.manual = root.clone();
        assert_eq!(folder.path(), Some(PathBuf::from(&root)));
        let file = Selection {
            manual: root,
            ..Selection::default()
        };
        assert_eq!(file.path(), None, "a file selection still needs a name");
    }

    #[test]
    fn typed_folder_and_file_keep_the_exact_parent() {
        let base = std::env::temp_dir().join("Данные");
        let text = base.to_str().unwrap();
        let mut folder = Selection::folder();
        for bad in [format!("\t{text}"), format!("{text}\n"), format!(" {text}")] {
            folder.manual = bad;
            assert_eq!(folder.path(), None);
        }
        for suffix in [" ", ".", "./inner", " /inner"] {
            folder.manual = format!("{text}{suffix}");
            let path = PathBuf::from(&folder.manual);
            let file = Selection::suggest(&path.join("note"));
            if cfg!(windows) {
                assert_eq!(folder.path(), None);
                assert_eq!(file.path(), None);
            } else {
                assert_eq!(folder.path(), Some(path.clone()));
                assert_eq!(file.path(), Some(path.join("note")));
            }
        }
        folder.manual = format!("{text}/./part/../notes/");
        assert_eq!(folder.path(), Some(PathBuf::from(&folder.manual)));
    }

    #[test]
    fn typed_file_selection_never_silently_changes_the_destination() {
        let path = std::env::temp_dir().join("Отчёт 1.txt");
        let text = path.to_str().unwrap();
        let mut selection = Selection::suggest(&path);
        assert_eq!(selection.path().as_deref(), Some(path.as_path()));
        for suffix in ["/", "/.", "/..", "\t", "\r", "\n", "\tfile"] {
            selection.manual = format!("{text}{suffix}");
            assert_eq!(selection.path(), None, "suffix {suffix:?}");
        }
        selection.manual = format!("\t{text}");
        assert_eq!(selection.path(), None);
        for suffix in [" ", ".", "\\", "\\."] {
            selection.manual = format!("{text}{suffix}");
            #[cfg(windows)]
            assert_eq!(selection.path(), None, "suffix {suffix:?}");
            #[cfg(unix)]
            assert_eq!(
                selection.path().unwrap().as_os_str(),
                selection.manual.as_str()
            );
        }
    }

    #[test]
    fn a_suggested_destination_stays_text_until_the_user_confirms() {
        let path = std::env::temp_dir().join("portico-picker-suggest.bin");
        let selection = Selection::suggest(&path);
        assert!(selection.native.is_none());
        assert_eq!(selection.path(), Some(path));
    }

    /// A process that lives long enough to be a stand-in for the dialog: the
    /// page must stop it, not just forget it.
    fn dialog_like() -> Child {
        #[cfg(windows)]
        let mut command = {
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "ping -n 30 127.0.0.1 >nul"]);
            command
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut command = std::process::Command::new("sleep");
            command.arg("30");
            command
        };
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("a stand-in dialog starts")
    }

    #[test]
    fn a_cancelled_choice_stops_waiting_and_stops_the_dialog_process() {
        let mut selection = Selection::folder();
        selection.pending = Some(Pending::new(dialog_like(), true));
        assert_eq!(selection.path(), None, "nothing is chosen while waiting");
        assert!(selection.cancel(), "the live dialog is stopped");
        assert!(
            selection.pending.is_none(),
            "the answer channel must be gone, otherwise a late path becomes a command"
        );
        assert_eq!(selection.path(), None, "a cancelled choice chooses nothing");
        assert!(!selection.cancel(), "there is nothing left to cancel");
    }

    #[test]
    fn stopping_the_dialog_really_ends_its_process() {
        let mut pending = Pending::new(dialog_like(), true);
        assert!(pending.poll().is_none(), "a fresh dialog has no answer yet");
        assert!(pending.kill(), "a running dialog is stopped, not ignored");
        let status = pending
            .child
            .try_wait()
            .expect("the child can be inspected")
            .expect("the child ended");
        assert!(!status.success(), "a stopped dialog never chose anything");
    }

    #[test]
    fn a_dialog_that_closed_without_a_choice_answers_nothing() {
        let mut pending = Pending::new(
            {
                #[cfg(windows)]
                let mut command = {
                    let mut command = std::process::Command::new("cmd");
                    command.args(["/C", "exit 0"]);
                    command
                };
                #[cfg(not(windows))]
                let mut command = {
                    let mut command = std::process::Command::new("true");
                    command
                };
                command
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .expect("a stand-in dialog starts")
            },
            true,
        );
        let mut answer = None;
        for _ in 0..200 {
            if let Some(result) = pending.poll() {
                answer = Some(result);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        match answer.expect("the finished dialog is noticed") {
            Ok(None) => {}
            Ok(Some(path)) => panic!("an empty dialog chose {path:?}"),
            Err(error) => panic!("an empty dialog is not a failure: {error}"),
        }
    }
}
