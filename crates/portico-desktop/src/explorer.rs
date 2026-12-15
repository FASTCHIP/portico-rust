//! A download and a later copy gesture are separate operations. Never start a
//! system drag from a transfer callback or make a remote file a move source.
use crate::state::{TransferRow, local_child, plain_folder};
use eframe::egui::{self, Ui};
use portico_model::{Language, TransferKind, TransferState, hdrop};
use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{ChildStdin, Command, Stdio},
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::Duration,
};
use tempfile::TempDir;

pub(crate) struct Export {
    folder: Arc<TempDir>,
    pub local: PathBuf,
    pub source: String,
    phase: Phase,
}
enum Phase {
    Submitted,
    Downloading(u64),
    Preparing(Receiver<Signal>),
    Ready(ChildStdin, Receiver<Signal>),
    Dragging(Receiver<Signal>),
    Finished,
    Retry,
}
enum Signal {
    Ready(ChildStdin),
    Copied,
    Cancelled,
}

impl Export {
    pub fn new(dir: &str, name: &str) -> Option<Self> {
        let folder = Arc::new(
            tempfile::Builder::new()
                .prefix("portico-export-")
                .tempdir()
                .ok()?,
        );
        let local = local_child(folder.path(), name)?;
        if !local.is_absolute() || local.to_str().is_none() {
            return None;
        }
        Some(Self {
            folder,
            local,
            source: format!("{}/{name}", dir.trim_end_matches('/')),
            phase: Phase::Submitted,
        })
    }
    pub fn bind(&mut self, id: u64, local: &Path, rows: &[TransferRow]) {
        if matches!(self.phase, Phase::Submitted)
            && self.local == local
            && rows.iter().any(|r| {
                r.id == id
                    && r.kind == TransferKind::Download
                    && r.state == TransferState::Queued
                    && self.local.file_name() == Some(r.name.as_ref())
            })
        {
            self.phase = Phase::Downloading(id);
        }
    }
    fn start(&mut self) {
        let (tx, rx) = mpsc::channel();
        let folder = self.folder.clone();
        let path = self.local.clone();
        self.phase = Phase::Preparing(rx);
        // A tab may close while the receiver still needs the file. The worker
        // owns the folder through the synchronous drop and process teardown.
        let _ = std::thread::Builder::new()
            .name("file-drop".into())
            .spawn(move || {
                let _ = serve(&path, &tx);
                drop(folder);
            });
    }
    /// False retires this offer. Dropping its pipe without the gesture byte
    /// makes an idle helper exit without calling DoDragDrop.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        lang: Language,
        rows: &[TransferRow],
        cancel: &mut Option<u64>,
        message: &mut String,
    ) -> bool {
        let t = |a, b| lang.text(a, b);
        if let Phase::Downloading(id) = self.phase {
            match rows.iter().find(|r| r.id == id).map(|r| r.state) {
                Some(TransferState::Done) => self.start(),
                Some(s) if s.active() => (),
                _ => return false,
            }
        }
        if let Phase::Preparing(rx) | Phase::Dragging(rx) = &self.phase {
            match rx.try_recv() {
                Ok(Signal::Ready(pipe)) => {
                    let Phase::Preparing(rx) = std::mem::replace(&mut self.phase, Phase::Retry)
                    else {
                        return false;
                    };
                    self.phase = Phase::Ready(pipe, rx);
                }
                Ok(Signal::Copied) => self.phase = Phase::Finished,
                Ok(Signal::Cancelled) => self.phase = Phase::Retry,
                Err(TryRecvError::Disconnected) => {
                    *message = t(
                        "Не удалось передать копию. Используйте «Скачать».",
                        "Cannot offer this copy. Use Download.",
                    )
                    .into();
                    return false;
                }
                Err(TryRecvError::Empty) => {
                    ui.ctx().request_repaint_after(Duration::from_millis(80))
                }
            }
        }
        ui.add(egui::Label::new(&self.source).truncate())
            .on_hover_text(&self.source);
        match &self.phase {
            Phase::Submitted => {
                ui.small(t("Запрошена временная копия", "Temporary copy requested"));
            }
            Phase::Downloading(id) => {
                if ui
                    .small_button(t("Отменить подготовку", "Cancel preparation"))
                    .clicked()
                {
                    *cancel = Some(*id);
                }
                return true;
            }
            Phase::Preparing(_) => {
                ui.small(t("Подготовка…", "Preparing…"));
            }
            Phase::Ready(..) => {
                let handle = ui
                    .push_id(&self.local, |ui| {
                        ui.add(
                            egui::Button::new(t("Перетащите в Проводник", "Drag to Explorer"))
                                .sense(egui::Sense::click_and_drag()),
                        )
                    })
                    .inner;
                if handle.drag_started_by(egui::PointerButton::Primary)
                    && ui.is_enabled()
                    && ui.input(|i| i.pointer.primary_down() && !i.key_pressed(egui::Key::Escape))
                {
                    let Phase::Ready(mut pipe, rx) =
                        std::mem::replace(&mut self.phase, Phase::Retry)
                    else {
                        return false;
                    };
                    if pipe.write_all(&[1]).is_ok() {
                        self.phase = Phase::Dragging(rx);
                    }
                    return true;
                }
            }
            Phase::Dragging(_) => {
                ui.small(t("Копирование…", "Copying…"));
                return true;
            }
            Phase::Retry => {
                if ui
                    .small_button(t("Перетащить снова", "Prepare again"))
                    .clicked()
                {
                    self.start();
                }
            }
            Phase::Finished => {
                ui.small(t("Копия передана", "Copy handed off"));
            }
        }
        !ui.small_button(t("Убрать копию", "Discard copy")).clicked()
    }
}

// A fixed STA bridge, like the native picker. Only binary data goes through
// stdin. No profile, command interpolation, clipboard or shell file action.
const READER: &str = r#"
$ErrorActionPreference = 'Stop'
$r = [IO.BinaryReader]::new([Console]::OpenStandardInput())
$n = $r.ReadInt32()
$b = $r.ReadBytes($n)
if ($b.Length -ne $n -or $n -lt 26 -or [BitConverter]::ToInt32($b,0) -ne 20 -or [BitConverter]::ToInt32($b,16) -ne 1 -or [BitConverter]::ToInt32($b,$n-4) -ne 0) { exit 3 }
$file = [Text.Encoding]::Unicode.GetString($b,20,$n-24)
if ($file.Contains([char]0) -or ![IO.File]::Exists($file)) { exit 3 }
"#;
#[cfg(not(test))]
const DESTINATION: &str = r#"
Add-Type -AssemblyName System.Windows.Forms
$files = [Collections.Specialized.StringCollection]::new()
[void]$files.Add($file)
$data = [Windows.Forms.DataObject]::new()
$data.SetFileDropList($files)
$source = [Windows.Forms.Control]::new()
try {
    $out = [Console]::OpenStandardOutput(); $out.WriteByte(1); $out.Flush()
    if ($r.BaseStream.ReadByte() -ne 1 -or [Windows.Forms.Control]::MouseButtons -ne [Windows.Forms.MouseButtons]::Left) { exit 2 }
    $copy = [Windows.Forms.DragDropEffects]::Copy
    if ($source.DoDragDrop($data,$copy) -ne $copy) { exit 2 }
} finally { $source.Dispose() }
exit 0
"#;
// Exercise the actual pipe and reader without loading Windows Forms. A
// separate process must be able to read the bytes, not just parse the name.
#[cfg(test)]
const DESTINATION: &str = r#"
$out = [Console]::OpenStandardOutput(); $out.WriteByte(1); $out.Flush()
if ($r.BaseStream.ReadByte() -ne 1) { exit 2 }
[IO.File]::Copy($file, $file + '.received', $false)
exit 0
"#;

fn serve(path: &Path, tx: &mpsc::Sender<Signal>) -> io::Result<()> {
    if !plain_folder(path.parent().ok_or(io::ErrorKind::InvalidInput)?)? {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // Open the reparse point itself; deny replacement and writes while the
    // recipient reads. Do not follow a link substituted for the download.
    let file = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .custom_flags(0x0020_0000)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & 0x400 != 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let payload = hdrop::encode(&[path.to_str().ok_or(io::ErrorKind::InvalidInput)?.into()])
        .map_err(|_| io::ErrorKind::InvalidInput)?;
    let system = PathBuf::from(std::env::var_os("SystemRoot").ok_or(io::ErrorKind::NotFound)?);
    let host = system.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut child = Command::new(host)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-STA",
            "-Command",
            &format!("{READER}{DESTINATION}"),
        ])
        .current_dir(system.join("System32"))
        .creation_flags(0x0800_0000)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let init = (|| -> io::Result<()> {
        let mut pipe = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
        pipe.write_all(&(payload.len() as u32).to_le_bytes())?;
        pipe.write_all(&payload)?;
        let mut ready = [0];
        child
            .stdout
            .take()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .read_exact(&mut ready)?;
        if ready != [1] {
            return Err(io::ErrorKind::InvalidData.into());
        }
        tx.send(Signal::Ready(pipe))
            .map_err(|_| io::ErrorKind::BrokenPipe.into())
    })();
    if init.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    init?;
    match status.code() {
        Some(0) => {
            let _ = tx.send(Signal::Copied);
        }
        Some(2) => {
            let _ = tx.send(Signal::Cancelled);
        }
        _ => (),
    }
    Ok(())
}
