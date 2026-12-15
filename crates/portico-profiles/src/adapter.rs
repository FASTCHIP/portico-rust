//! File-picker boundary for metadata interchange. No default paths, registry reads or transport.
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Read,
    path::Path,
};

use portico_model::{ProfileDraft, Protocol};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{Error, MetadataExport, Result, Store, data::*};

const MAX_FILE: u64 = 16 * 1024 * 1024;
const LEGACY_FORMAT: &str = "portico-sessions-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportFormat {
    NativeJson,
    PorticoJson,
    MobaBookmarks,
    PuttyReg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    NativeJson,
    PorticoJson,
}

/// These fields are display data, not commands or shell arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<portico_model::SessionIcon>,
    #[serde(skip_serializing_if = "portico_model::rdp::Resolution::is_default")]
    pub resolution: portico_model::rdp::Resolution,
    #[serde(skip_serializing_if = "portico_model::rdp::Options::is_default")]
    pub rdp_options: portico_model::rdp::Options,
    pub name: String,
    pub folder: String,
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
    pub username: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl From<SessionFields> for ImportRow {
    fn from(f: SessionFields) -> Self {
        Self {
            icon: f.icon,
            resolution: f.resolution,
            rdp_options: f.rdp_options,
            name: f.name,
            folder: f.folder,
            protocol: f.protocol.into(),
            host: f.host,
            port: f.port,
            username: f.username,
            tags: f.tags,
        }
    }
}

impl ImportRow {
    fn fields(&self) -> Result<SessionFields> {
        SessionFields::from_draft(ProfileDraft {
            icon: self.icon,
            resolution: self.resolution,
            rdp_options: self.rdp_options,
            gateway: None,
            id: None,
            name: self.name.clone(),
            folder: self.folder.clone(),
            protocol: self.protocol,
            host: self.host.clone(),
            port: self.port,
            username: self.username.clone(),
            tags: self.tags.clone(),
        })
    }
}

/// Immutable preview: selection uses zero-based indexes into `rows()`, not file line numbers.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ImportPreview {
    rows: Vec<ImportRow>,
    folders: BTreeSet<String>,
    skipped: usize,
}

impl ImportPreview {
    pub fn rows(&self) -> &[ImportRow] {
        &self.rows
    }

    pub fn source_folders(&self) -> &BTreeSet<String> {
        &self.folders
    }

    pub fn skipped(&self) -> usize {
        self.skipped
    }

    fn push(&mut self, row: SessionFields) -> Result<()> {
        if self.rows.len() == MAX_ROWS {
            return Err(Error::Limit);
        }
        row.validate()?;
        self.rows.push(row.into());
        Ok(())
    }

    fn add_folder(&mut self, raw: &str) -> Result<()> {
        let folder = folder_path(raw)?;
        if !folder.is_empty() {
            self.folders.insert(folder);
        }
        if self.folders.len() > MAX_ROWS {
            return Err(Error::Limit);
        }
        Ok(())
    }
}

fn selected_path(path: &Path) -> Result<()> {
    let name = path.file_name().and_then(|s| s.to_str());
    if !path.is_absolute()
        || name.is_none_or(|name| {
            let name = name.trim_end_matches(['.', ' ']);
            ["profiles-v1.json", "ssh-pins-v1.json", "profiles.lock"]
                .iter()
                .any(|reserved| name.eq_ignore_ascii_case(reserved))
                || (cfg!(windows) && name.contains(':'))
        })
    {
        return Err(Error::InvalidInput("selected file path"));
    }
    Ok(())
}

fn read_selected(path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    selected_path(path)?;
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || crate::storage::reparse(&meta) {
        return Err(Error::InvalidInput("regular import file"));
    }
    if meta.len() > MAX_FILE {
        return Err(Error::Limit);
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: don't follow a substituted final component.
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || crate::storage::reparse(&meta) {
        return Err(Error::InvalidInput("regular import file"));
    }
    if meta.len() > MAX_FILE {
        return Err(Error::Limit);
    }
    let mut bytes = Zeroizing::new(Vec::new());
    // The limit is a hard I/O cap, not just a pre-open size check.
    (&file).take(meta.len()).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != meta.len() || file.metadata()?.len() != meta.len() {
        return Err(Error::InvalidInput("import file changed while reading"));
    }
    Ok(bytes)
}

/// Parse only the explicitly selected, absolute regular file (maximum 16 MiB).
/// The result retains no raw import content, IDs, options or credentials.
pub fn preview_import_file(path: &Path, format: ImportFormat) -> Result<ImportPreview> {
    let bytes = read_selected(path)?;
    let json = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    match format {
        ImportFormat::NativeJson => {
            let data: MetadataExport = decode_json(json)?;
            if data.format != EXPORT_FORMAT {
                return Err(Error::InvalidInput("import format"));
            }
            let mut out = ImportPreview::default();
            for folder in data.folders {
                out.add_folder(&folder)?;
            }
            for row in data.sessions {
                out.push(row)?;
            }
            Ok(out)
        }
        ImportFormat::PorticoJson => portico(json),
        ImportFormat::MobaBookmarks => moba(&text_file(&bytes, true)?),
        ImportFormat::PuttyReg => putty(&text_file(&bytes, false)?),
    }
}

impl Store {
    /// Atomically insert selected rows; repeated metadata does not change existing rows.
    /// Source-declared folders (including empty ones) are applied only on explicit opt-in.
    pub fn apply_import_preview(
        &mut self,
        preview: &ImportPreview,
        selected: &[usize],
        include_source_folders: bool,
    ) -> Result<usize> {
        if selected.len() > MAX_ROWS || selected.iter().any(|&i| i >= preview.rows.len()) {
            return Err(Error::InvalidInput("import selection"));
        }
        let mut seen = BTreeSet::new();
        let sessions = selected
            .iter()
            .filter(|&&i| seen.insert(i))
            .map(|&i| preview.rows[i].fields())
            .collect::<Result<_>>()?;
        self.import_metadata(MetadataExport {
            format: EXPORT_FORMAT.into(),
            folders: if include_source_folders {
                preview.folders.clone()
            } else {
                BTreeSet::new()
            },
            sessions,
        })
    }

    /// Write portable metadata to the explicitly selected new file. Never overwrite an existing file.
    pub fn export_metadata_file(&self, path: &Path, format: ExportFormat) -> Result<()> {
        selected_path(path)?;
        let native = self.export_metadata()?;
        let root = path.parent().ok_or(Error::InvalidInput("export path"))?;
        let file = path.file_name().ok_or(Error::InvalidInput("export path"))?;
        match format {
            ExportFormat::NativeJson => crate::storage::replace(root, file, &native, false)?,
            ExportFormat::PorticoJson => {
                let export = LegacyExport {
                    format: LEGACY_FORMAT,
                    folders: &native.folders,
                    sessions: native
                        .sessions
                        .iter()
                        .enumerate()
                        .map(|(i, f)| LegacyRow {
                            id: format!("sess-export-{i}"),
                            name: &f.name,
                            folder: &f.folder,
                            protocol: f.protocol,
                            cfg: LegacyTarget {
                                host: &f.host,
                                port: f.port,
                                username: &f.username,
                                auth: "password", // Required by legacy metadata validator; no password.
                            },
                        })
                        .collect(),
                };
                crate::storage::replace(root, file, &export, false)?
            }
        };
        Ok(())
    }
}

#[derive(Serialize)]
struct LegacyExport<'a> {
    format: &'static str,
    folders: &'a BTreeSet<String>,
    sessions: Vec<LegacyRow<'a>>,
}

#[derive(Serialize)]
struct LegacyRow<'a> {
    id: String,
    name: &'a str,
    folder: &'a str,
    protocol: ProtocolKey,
    cfg: LegacyTarget<'a>,
}

#[derive(Serialize)]
struct LegacyTarget<'a> {
    host: &'a str,
    port: u16,
    username: &'a str,
    auth: &'static str,
}

fn decode_json<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| Error::InvalidInput("session JSON"))
}

#[derive(Deserialize)]
struct SessionList {
    format: String,
    folders: Vec<String>,
    sessions: Vec<Session>,
}

#[derive(Deserialize)]
struct Session {
    name: String,
    folder: Option<String>,
    protocol: ProtocolKey,
    cfg: Target,
}

#[derive(Deserialize)]
struct Target {
    host: String,
    port: Port,
    username: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Port {
    Number(u16),
    Text(String),
}

fn portico(bytes: &[u8]) -> Result<ImportPreview> {
    let mut out = ImportPreview::default();
    let rows: Vec<Session> = if bytes.iter().find(|c| !c.is_ascii_whitespace()) == Some(&b'[') {
        decode_json(bytes)?
    } else {
        let doc: SessionList = decode_json(bytes)?;
        if doc.format != LEGACY_FORMAT {
            return Err(Error::InvalidInput("import format"));
        }
        if doc.folders.len() > MAX_ROWS {
            return Err(Error::Limit);
        }
        for folder in doc.folders {
            out.add_folder(&folder)?;
        }
        doc.sessions
    };
    for row in rows {
        let port = match row.cfg.port {
            Port::Number(port) => port,
            Port::Text(text) => decimal_port(&text).ok_or(Error::InvalidInput("port"))?,
        };
        out.push(SessionFields {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            name: row.name.trim().into(),
            folder: folder_path(row.folder.as_deref().unwrap_or(""))?,
            protocol: row.protocol,
            host: row.cfg.host.trim().into(),
            port,
            username: row.cfg.username.unwrap_or_default(),
            tags: Vec::new(),
        })?;
    }
    Ok(out)
}

fn decimal_port(s: &str) -> Option<u16> {
    let s = s.trim();
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn text_file(bytes: &[u8], allow_1251: bool) -> Result<Zeroizing<String>> {
    if let Some(raw) = bytes.strip_prefix(b"\xff\xfe") {
        let (words, tail) = raw.as_chunks::<2>();
        if !tail.is_empty() {
            return Err(Error::InvalidInput("UTF-16LE import text"));
        }
        let mut out = Zeroizing::new(String::new());
        for ch in char::decode_utf16(words.iter().copied().map(u16::from_le_bytes)) {
            out.push(ch.map_err(|_| Error::InvalidInput("UTF-16LE import text"))?);
        }
        return Ok(out);
    }
    let raw = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    if let Ok(text) = std::str::from_utf8(raw) {
        return Ok(Zeroizing::new(text.into()));
    }
    if allow_1251 {
        return Ok(Zeroizing::new(
            raw.iter()
                .map(|&b| match b {
                    0..=127 => char::from(b),
                    192..=255 => char::from_u32(0x410 + u32::from(b - 192)).unwrap_or('\u{fffd}'),
                    _ => CP1251[usize::from(b - 128)],
                })
                .collect(),
        ));
    }
    Err(Error::InvalidInput("import text encoding"))
}

const CP1251: [char; 64] = [
    'Ђ', 'Ѓ', '‚', 'ѓ', '„', '…', '†', '‡', '€', '‰', 'Љ', '‹', 'Њ', 'Ќ', 'Ћ', 'Џ', 'ђ', '‘', '’',
    '“', '”', '•', '–', '—', '\u{fffd}', '™', 'љ', '›', 'њ', 'ќ', 'ћ', 'џ', '\u{a0}', 'Ў', 'ў',
    'Ј', '¤', 'Ґ', '¦', '§', 'Ё', '©', 'Є', '«', '¬', '\u{ad}', '®', 'Ї', '°', '±', 'І', 'і', 'ґ',
    'µ', '¶', '·', 'ё', '№', 'є', '»', 'ј', 'Ѕ', 'ѕ', 'ї',
];

fn moba(text: &str) -> Result<ImportPreview> {
    // A group folder may follow its rows. Collect only sanitized rows until the next section.
    fn finish(
        out: &mut ImportPreview,
        start: usize,
        folder: Option<&str>,
        cloned_folder_bytes: &mut u64,
    ) -> Result<()> {
        if let Some(raw) = folder {
            let folder = folder_path(raw.trim())?;
            *cloned_folder_bytes += folder.len() as u64 * (out.rows.len() - start) as u64;
            if *cloned_folder_bytes > MAX_FILE {
                return Err(Error::Limit);
            }
            out.add_folder(&folder)?;
            for r in &mut out.rows[start..] {
                r.folder.clone_from(&folder);
            }
        }
        Ok(())
    }

    let mut out = ImportPreview::default();
    let (mut found, mut active, mut start, mut folder) = (false, false, 0, None);
    let mut cloned_folder_bytes = 0;
    for line in text.lines() {
        let header = line.trim();
        if let Some(section) = header.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
            if active {
                finish(&mut out, start, folder, &mut cloned_folder_bytes)?;
            }
            let (prefix, suffix) = section.split_once('_').unwrap_or((section, ""));
            active = prefix.eq_ignore_ascii_case("Bookmarks")
                && (section == prefix
                    || (!suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())));
            found |= active;
            start = out.rows.len();
            folder = None;
            continue;
        }
        if !active {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        if name.eq_ignore_ascii_case("SubRep") {
            if folder.is_none() {
                folder = Some(value);
            }
            continue;
        }
        let Some((icon, contents)) = value.strip_prefix('#').and_then(|s| s.split_once('#')) else {
            continue;
        };
        if icon.is_empty() || !icon.bytes().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let mut f = contents.split('#').next().unwrap_or_default().split('%');
        let (protocol, default_port) = match f.next() {
            Some("0" | "7") => (ProtocolKey::Ssh, 22),
            Some("1") => (ProtocolKey::Telnet, 23),
            Some("4") => (ProtocolKey::Rdp, 3389),
            _ => {
                out.skipped += 1;
                continue;
            }
        };
        let host = f.next().unwrap_or_default();
        let port = match f.next() {
            None | Some("") => default_port,
            Some(s) => decimal_port(s).unwrap_or_default(),
        };
        let row = SessionFields {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            name: name.trim().into(),
            folder: String::new(),
            protocol,
            host: host.trim().into(),
            port,
            username: f.next().unwrap_or_default().into(),
            tags: Vec::new(),
        };
        if row.validate().is_ok() {
            out.push(row)?;
        } else {
            out.skipped += 1;
        }
    }
    if !found {
        return Err(Error::InvalidInput("MobaXterm bookmarks section"));
    }
    if active {
        finish(&mut out, start, folder, &mut cloned_folder_bytes)?;
    }
    Ok(out)
}

#[derive(Default)]
struct PuttySession<'a> {
    name: &'a str,
    host: Option<String>,
    port: Option<u16>,
    username: Option<String>,
    protocol: Option<String>,
    invalid: bool,
}

impl PuttySession<'_> {
    fn append(self, out: &mut ImportPreview) -> Result<()> {
        let row = SessionFields {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            name: percent_decode(self.name).unwrap_or_default(),
            folder: String::new(),
            protocol: ProtocolKey::Ssh,
            host: self.host.unwrap_or_default(),
            port: self.port.unwrap_or(22),
            username: self.username.unwrap_or_default(),
            tags: Vec::new(),
        };
        if !self.invalid
            && self
                .protocol
                .as_deref()
                .is_none_or(|p| p.eq_ignore_ascii_case("ssh"))
            && row.validate().is_ok()
        {
            out.push(row)?;
        } else {
            out.skipped += 1;
        }
        Ok(())
    }
}

fn percent_decode(text: &str) -> Option<String> {
    let mut bytes = text.bytes();
    let mut decoded = Vec::new();
    while let Some(b) = bytes.next() {
        decoded.push(if b == b'%' {
            let hi = char::from(bytes.next()?).to_digit(16)?;
            let lo = char::from(bytes.next()?).to_digit(16)?;
            (hi * 16 + lo) as u8
        } else {
            b
        });
    }
    String::from_utf8(decoded).ok()
}

fn reg_string(value: &str) -> Option<String> {
    let mut chars = value.strip_prefix('"')?.strip_suffix('"')?.chars();
    let mut decoded = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next()? {
                c @ ('"' | '\\') => decoded.push(c),
                _ => return None,
            },
            '"' => return None,
            c => decoded.push(c),
        }
    }
    Some(decoded)
}

fn putty(text: &str) -> Result<ImportPreview> {
    const PREFIX: &str = "HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\";
    let mut lines = text.lines();
    if !matches!(
        lines.next().map(str::trim),
        Some("Windows Registry Editor Version 5.00" | "REGEDIT4")
    ) {
        return Err(Error::InvalidInput("PuTTY registry-export file"));
    }
    let mut out = ImportPreview::default();
    let mut found = false;
    let mut session: Option<PuttySession<'_>> = None;
    for line in lines.map(str::trim) {
        if let Some(header) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if let Some(row) = session.take() {
                row.append(&mut out)?;
            }
            if header
                .get(..PREFIX.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(PREFIX))
            {
                let name = &header[PREFIX.len()..];
                if !name.is_empty() && !name.contains('\\') {
                    found = true;
                    session = Some(PuttySession {
                        name,
                        ..PuttySession::default()
                    });
                }
            }
        } else if let Some(row) = session.as_mut()
            && let Some((key, value)) = line.split_once('=')
        {
            if key.eq_ignore_ascii_case("\"HostName\"") {
                row.host = reg_string(value);
                row.invalid |= row.host.is_none();
            } else if key.eq_ignore_ascii_case("\"UserName\"") {
                row.username = reg_string(value);
                row.invalid |= row.username.is_none();
            } else if key.eq_ignore_ascii_case("\"Protocol\"") {
                row.protocol = reg_string(value);
                row.invalid |= row.protocol.is_none();
            } else if key.eq_ignore_ascii_case("\"PortNumber\"") {
                row.port = value
                    .strip_prefix("dword:")
                    .filter(|s| s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                    .and_then(|s| u16::from_str_radix(s, 16).ok());
                row.invalid |= row.port.is_none();
            }
        }
    }
    if let Some(row) = session {
        row.append(&mut out)?;
    }
    if !found {
        return Err(Error::InvalidInput("PuTTY sessions section"));
    }
    Ok(out)
}
