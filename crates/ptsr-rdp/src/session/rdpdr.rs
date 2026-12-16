//! Статический канал `rdpdr`: перенаправленный диск либо виртуальный принтер.
//!
//! Канал объявляется серверу только вместе с устройством: пока оно не задано,
//! `start` не пишет ни байта, а обработчик не создаётся вовсе. Все расклады —
//! по первоисточнику FreeRDP 3.30.0: рукопожатие
//! `channels/rdpdr/client/rdpdr_main.c:1272-1360,1447-1530,1780-1900`,
//! наборы возможностей `channels/rdpdr/client/rdpdr_capabilities.c:39-68,253-322`,
//! запись IRP `channels/rdpdr/client/irp.c:100-133`, обслуживание файла
//! `channels/drive/client/drive_main.c:200-380`.
//!
//! Границы: канал отдаёт только файлы внутри корня, не создаёт каталогов, не
//! обслуживает `DEVICE_CONTROL` и не отменяет IRP. Всё, что не объявлено в
//! наборе возможностей, сервер присылать не должен — и получает отказ.

use super::printer::{self, Printer};
use super::reader::{self, Reader};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use ironrdp_pdu::gcc::{ChannelName, ChannelOptions};
use ironrdp_svc::{SvcClientProcessor, SvcMessage, SvcProcessor};
use ptsr_model::rdp::rdpdr::{self, DeviceAnnounce, Pdu};

/// Имя канала в GCC Client Network Data: ровно пять значащих байт и NUL.
pub const CHANNEL_NAME: ChannelName = ChannelName::new(*b"rdpdr\0\0\0");

/// `RDPDR_CTYP_CORE` и коды пакетов, которых нет в модели: наборы возможностей
/// клиента модель не разбирает, потому что их отправляет только клиент.
const PKT_SERVER_CAPABILITY: u16 = rdpdr::PKT_SERVER_CAPABILITY;
const PKT_CLIENT_CAPABILITY: u16 = rdpdr::PKT_CLIENT_CAPABILITY;
const CAP_GENERAL_TYPE: u16 = 0x0001;
const CAP_PRINTER_TYPE: u16 = 2;
const CAP_SMARTCARD_TYPE: u16 = 5;
const CAP_DRIVE_TYPE: u16 = 0x0004;
const GENERAL_CAPABILITY_VERSION_02: u32 = 0x0002;
const DRIVE_CAPABILITY_VERSION_02: u32 = 0x0002;
/// Длина общего заголовка набора возможностей: тип, длина, версия.
const CAPSET_HEADER_LEN: u16 = 8;
/// Тело общего набора версии 2 — 36 байт после заголовка.
const GENERAL_CAPSET_BODY: u16 = 36;
/// Объявляем только те IRP, которые действительно обслуживаем:
/// CREATE (0x1), CLOSE (0x4), READ (0x8), WRITE (0x10) и
/// DIRECTORY_CONTROL (0x1000) — без последнего сервер не вправе перечислять
/// каталоги вовсе (`RDPDR_IRP_MJ_DIRECTORY_CONTROL`,
/// `include/freerdp/channels/rdpdr.h:179`).
const IO_CODE_1: u32 = 0x0000_101D;
/// extendedPDU: `RDPDR_USER_LOGGEDON_PDU` — сервер вправе сообщить о входе
/// пользователя; без этого бита он вправе не присылать `PAKID_CORE_USER_LOGGEDON`
/// вовсе (`rdpdr_check_extended_pdu_flag`, rdpdr_main.c:1762-1767).
const EXTENDED_PDU: u32 = 0x0000_0004;

pub const STATUS_SUCCESS: u32 = 0x0000_0000;
pub const STATUS_UNSUCCESSFUL: u32 = 0xC000_0001;
pub const STATUS_INVALID_HANDLE: u32 = 0xC000_0008;
pub const STATUS_ACCESS_DENIED: u32 = 0xC000_0022;
pub const STATUS_OBJECT_NAME_NOT_FOUND: u32 = 0xC000_0034;
pub const STATUS_OBJECT_NAME_COLLISION: u32 = 0xC000_0035;
pub const STATUS_INVALID_PARAMETER: u32 = 0xC000_000D;
/// Квота объёма исчерпана: отказ приходит целиком, без частичного тела.
pub const STATUS_QUOTA_EXCEEDED: u32 = 0xC000_0044;
/// Файл открыт другим дескриптором в несовместимом режиме совместного доступа.
pub const STATUS_SHARING_VIOLATION: u32 = 0xC000_0043;
/// Элементы каталога исчерпаны: так заканчивается перечисление, и по этому
/// статусу независимый сервер прекращает повторные запросы.
pub const STATUS_NO_MORE_FILES: u32 = 0x8000_0006;

const FILE_SUPERSEDE: u32 = 0x0000_0000;
const FILE_OPEN: u32 = 0x0000_0001;
const FILE_CREATE: u32 = 0x0000_0002;
const FILE_OPEN_IF: u32 = 0x0000_0003;
const FILE_OVERWRITE: u32 = 0x0000_0004;
const FILE_OVERWRITE_IF: u32 = 0x0000_0005;

const FILE_OPENED: u8 = 0x01;
const FILE_CREATED: u8 = 0x02;
const FILE_OVERWRITTEN: u8 = 0x03;
const FILE_SUPERSEDED: u8 = 0x00;

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_READ_DATA: u32 = 0x0000_0001;
const FILE_WRITE_DATA: u32 = 0x0000_0002;
/// `SharedAccess` запроса CREATE: что дескриптор разрешает другим.
const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
const FILE_SHARE_DELETE: u32 = 0x0000_0004;
/// `DELETE` в `DesiredAccess`.
const FILE_DELETE: u32 = 0x0001_0000;

/// Тело IRP_MJ_READ: Length (4), Offset (8), затем 20 байт padding.
const READ_BODY_LEN: usize = 12;
/// Тело IRP_MJ_WRITE: Length (4), Offset (8), 20 байт padding, затем данные.
const WRITE_PREFIX_LEN: usize = 32;
/// Предел одного чтения: длину задаёт сервер, поэтому она недоверенная.
/// Настоящий сервер дробит чтения мельче, а без предела один пакет с
/// `Length = 0xFFFF_FFFF` требовал бы 4 ГиБ памяти клиента.
pub const MAX_READ_BYTES: usize = 1024 * 1024;

/// Класс элемента перечисления, который канал отдаёт: `FILE_DIRECTORY_INFORMATION`.
pub const FILE_DIRECTORY_INFORMATION_ENTRY_LEN: usize = 64;
/// `FILE_ATTRIBUTE_DIRECTORY` — единственный атрибут, который канал выставляет
/// сам, когда ОС его не сообщает.
pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
/// `FILE_ATTRIBUTE_NORMAL` для обычного файла без атрибутов.
pub const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
/// Предел маски имени: сама маска длиннее имени файла ничего не находит, но
/// пришла с провода, поэтому её длина проверяется.
const MAX_MASK_LEN: usize = 255;
/// Предел пути запроса каталога в байтах UTF-16: 4096 байт — 2048 символов.
const MAX_QUERY_PATH_BYTES: usize = 4096;

/// Отказ в настройке диска: причина видна, путь не печатается.
#[derive(Debug)]
pub enum ConfigError {
    MissingRoot(io::Error),
    NotADirectory,
    /// Имя тома на проводе — ровно буква и двоеточие, например `P:`.
    BadDosName,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MissingRoot(_) => "каталог перенаправления недоступен",
            Self::NotADirectory => "корень перенаправления не каталог",
            Self::BadDosName => "имя тома не в формате «X:»",
        })
    }
}

impl std::error::Error for ConfigError {}

fn access_wants_read(access: u32) -> bool {
    access & (GENERIC_READ | FILE_READ_DATA) != 0
}

fn access_wants_write(access: u32) -> bool {
    access & (GENERIC_WRITE | FILE_WRITE_DATA) != 0
}

/// `DELETE` в `DesiredAccess`: дескриптор, открытый на удаление, тоже
/// участвует в арбитраже совместного доступа.
fn access_wants_delete(access: u32) -> bool {
    access & FILE_DELETE != 0
}

/// Права доступа и совместного доступа в одних битах: `FILE_SHARE_*`
/// описывают ровно те же три вида доступа, поэтому сравнение идёт по маске.
fn access_bits(access: u32) -> u32 {
    let mut bits = 0;
    if access_wants_read(access) {
        bits |= FILE_SHARE_READ;
    }
    if access_wants_write(access) {
        bits |= FILE_SHARE_WRITE;
    }
    if access_wants_delete(access) {
        bits |= FILE_SHARE_DELETE;
    }
    bits
}

/// Нарушен ли режим совместного доступа между двумя дескрипторами одного
/// файла. Проверка идёт в обе стороны: чужой `SharedAccess` обязан разрешать
/// мои права, а мой — чужие. Иначе один дескриптор усекал и перезаписывал
/// байты другого, который ещё читает.
fn sharing_conflict(desired: u32, shared: u32, peer_desired: u32, peer_shared: u32) -> bool {
    // Конфликт — именно недостающее разрешение, а не совпавшее: `FILE_SHARE_READ`
    // у соседа разрешает чтение, а не запрещает его.
    access_bits(desired) & !peer_shared != 0 || access_bits(peer_desired) & !shared != 0
}

/// Ключ, по которому сравниваются дескрипторы одного файла: канонический
/// путь, если файл уже есть (регистр и сокращения приводит ОС), иначе
/// канонический родитель вместе с именем.
fn share_key(path: &Path) -> PathBuf {
    if let Ok(real) = fs::canonicalize(path) {
        return real;
    }
    match (
        path.parent()
            .and_then(|parent| fs::canonicalize(parent).ok()),
        path.file_name(),
    ) {
        (Some(parent), Some(name)) => parent.join(name),
        _ => path.to_path_buf(),
    }
}

/// Зарезервированные имена DOS-устройств (`CON`, `NUL`, `COM1`…) открываются
/// как устройство, а не как файл каталога: Windows разбирает их в любом
/// каталоге, в любом регистре и даже с расширением или хвостовыми точками.
fn is_dos_device(part: &str) -> bool {
    let trimmed = part.trim_end_matches([' ', '.']);
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let bytes = upper.as_bytes();
    bytes.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && bytes[3].is_ascii_digit()
        && bytes[3] != b'0'
}

/// Открытый дескриптор вместе с правами, с которыми он был открыт: канал не
/// доверяет ОС в проверке режима и отказывает сам, до обращения к файлу.
struct OpenFile {
    handle: Handle,
    read: bool,
    write: bool,
    /// Канонический путь файла: по нему сравниваются дескрипторы в арбитраже
    /// совместного доступа, а не по номеру.
    path: PathBuf,
    /// Права, с которыми дескриптор открыт, и что он разрешает другим.
    desired: u32,
    shared: u32,
    /// Сеанс канала, в котором выдан номер: после повторного рукопожатия
    /// номер прежнего сеанса не обслуживается.
    generation: u64,
}

/// Что стоит за номером дескриптора. Каталог отдаётся только чтением и
/// перечислением: байт в нём нет, а запись в перенаправленный каталог канал
/// не делает вовсе.
enum Handle {
    File(File),
    SingleDir {
        pending: bool,
    },
    /// Курсор перечисления — в куче: `ReadDir` занимает сотни байт, а файловых
    /// дескрипторов у канала тысячи, и раздувать каждый незачем.
    Dir(Box<DirCursor>),
}

/// Текущее перечисление каталога: сам каталог, маска и поток записей.
/// Поток читается по одной записи на запрос, поэтому каталог с сотнями тысяч
/// имён не занимает память целиком.
struct DirCursor {
    /// Каталог перечисления: по нему начинается заново `InitialQuery`.
    path: PathBuf,
    /// Маска DOS из запроса (`*`, `*.txt`, `data?.bin`); регистр не важен.
    mask: String,
    stream: Option<fs::ReadDir>,
}

/// Перенаправленный диск: один корень, один идентификатор устройства.
pub struct Drive {
    root: PathBuf,
    read_only: bool,
    // В этом режиме root — путь самого файла, не каталог. Все запросы
    // обслуживаются через открытый дескриптор, без обхода родителя.
    single: Option<Box<(String, File)>>,
    device_id: u32,
    dos_name: [u8; rdpdr::DOS_NAME_LEN],
    next_file_id: u32,
    files: BTreeMap<u32, OpenFile>,
    /// Номер текущего сеанса канала. Растёт при каждом повторном объявлении
    /// сервера, чтобы номера дескрипторов прежнего сеанса нельзя было принять
    /// за живые.
    generation: u64,
    /// Необязательный предел объёма, который канал вправе передать за время
    /// жизни устройства, в байтах в обе стороны. `None` — без предела.
    budget: Option<u64>,
    /// Сколько байт уже прошло через канал. Счётчик живёт на устройстве, а не
    /// на дескрипторе: закрытие и повторное открытие файла его не сбрасывают.
    spent: u64,
}

impl fmt::Debug for Drive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Путь и дескрипторы не печатаются: в отчётах остаётся только счётчик.
        f.debug_struct("Drive")
            .field("device_id", &self.device_id)
            .field("open_files", &self.files.len())
            .finish_non_exhaustive()
    }
}

impl Drive {
    /// Заводит диск на существующем каталоге. Имя тома — одна латинская буква
    /// и двоеточие: так его записывает `drive_main.c` в `PreferredDosName`.
    pub fn new(root: impl Into<PathBuf>, dos_name: &str) -> Result<Self, ConfigError> {
        let root = root.into();
        let canonical = fs::canonicalize(&root).map_err(ConfigError::MissingRoot)?;
        if !canonical.is_dir() {
            return Err(ConfigError::NotADirectory);
        }
        Self::configured(canonical, dos_name, None)
    }

    /// Open only the canonical folder recorded at consent time, with no write handles.
    pub fn read_only_folder(root: PathBuf, dos_name: &str) -> Result<Self, ConfigError> {
        let mut drive = Self::new(&root, dos_name)?;
        if drive.root != root {
            return Err(ConfigError::MissingRoot(io::ErrorKind::InvalidInput.into()));
        }
        drive.read_only = true;
        Ok(drive)
    }

    /// Виртуальный корень с одним файлом из сохранённого канонического пути.
    /// Новый сеанс никогда не переосмысливает этот путь как ссылку или папку.
    pub fn single_file(path: PathBuf, dos_name: &str) -> Result<Self, ConfigError> {
        let invalid = || ConfigError::MissingRoot(io::ErrorKind::InvalidInput.into());
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(invalid)?;
        if !path.is_absolute()
            || name.contains([':', '/', '\\', '?', '*'])
            || name.ends_with([' ', '.'])
            || is_dos_device(name)
            || fs::canonicalize(&path).map_err(ConfigError::MissingRoot)? != path
            || !fs::symlink_metadata(&path)
                .map_err(ConfigError::MissingRoot)?
                .is_file()
        {
            return Err(invalid());
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
        }
        let file = options.open(&path).map_err(ConfigError::MissingRoot)?;
        if !file.metadata().map_err(ConfigError::MissingRoot)?.is_file()
            || fs::canonicalize(&path).map_err(ConfigError::MissingRoot)? != path
        {
            return Err(invalid());
        }
        let single = Box::new((name.to_owned(), file));
        Self::configured(path, dos_name, Some(single))
    }

    fn configured(
        canonical: PathBuf,
        dos_name: &str,
        single: Option<Box<(String, File)>>,
    ) -> Result<Self, ConfigError> {
        let mut dos = [0u8; rdpdr::DOS_NAME_LEN];
        let bytes = dos_name.as_bytes();
        if bytes.len() != 2 || !bytes[0].is_ascii_uppercase() || bytes[1] != b':' {
            return Err(ConfigError::BadDosName);
        }
        dos[..2].copy_from_slice(bytes);
        Ok(Self {
            root: canonical,
            read_only: single.is_some(),
            single,
            device_id: 1,
            dos_name: dos,
            next_file_id: 1,
            files: BTreeMap::new(),
            generation: 1,
            budget: None,
            spent: 0,
        })
    }

    /// Новый сеанс канала (повторное `ServerAnnounceRequest`): номера
    /// дескрипторов прежнего сеанса больше не существуют, а файлы за ними
    /// закрываются — иначе диск держит чужой файл открытым, а запоздавший
    /// запрос по старому номеру обслуживается как живой. Счётчик объёма
    /// остаётся на устройстве: переподключение не удваивает предел.
    fn restart(&mut self) {
        self.files.clear();
        // Номер сеанса исчерпан — это не повод выдать новый сеанс под старым
        // номером: `saturating_add` оставлял поколение на `u64::MAX`, и
        // дескриптор, выданный после рукопожатия, было не отличить от
        // дескриптора прежнего сеанса. Ноль не выдаётся ни одному дескриптору,
        // поэтому исчерпанный диск отказывает всем номерам (fail closed).
        self.generation = self.generation.checked_add(1).unwrap_or(0);
    }

    /// Каталог, который перенаправляет этот диск. Только чтение: корень не
    /// меняется после создания диска, поэтому и отдаётся по ссылке.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Задаёт предел объёма канала. Ноль — законный предел: канал тогда не
    /// передаёт ни байта, а любой запрос чтения или записи получает отказ.
    #[must_use]
    pub fn with_budget(mut self, bytes: u64) -> Self {
        self.budget = Some(bytes);
        self
    }

    /// Остаток предела в байтах; `None` — предел не задан.
    pub fn budget_remaining(&self) -> Option<u64> {
        self.budget.map(|budget| budget.saturating_sub(self.spent))
    }

    pub fn device_id(&self) -> u32 {
        self.device_id
    }

    pub fn open_files(&self) -> usize {
        self.files.len()
    }

    /// Запись для Client Device List Announce: тип FILESYSTEM, пустые данные.
    pub fn announce(&self) -> DeviceAnnounce {
        DeviceAnnounce {
            device_type: rdpdr::DTYP_FILESYSTEM,
            device_id: self.device_id,
            preferred_dos_name: self.dos_name,
            device_data: Vec::new(),
        }
    }

    /// Переводит путь с провода в путь внутри корня. Абсолютные пути, буквы
    /// дисков и `..` — отказ: канал не выходит за корень даже на чтение.
    fn resolve(&self, raw: &[u8]) -> Result<PathBuf, u32> {
        if raw.len() & 1 == 1 {
            return Err(STATUS_INVALID_PARAMETER);
        }
        let mut units = Vec::with_capacity(raw.len() / 2);
        let mut index = 0;
        while index + 1 < raw.len() {
            units.push(u16::from_le_bytes([raw[index], raw[index + 1]]));
            index += 2;
        }
        // Путь на проводе — строка UTF-16 с завершающим NUL, и `PathLength`
        // включает этот NUL (MS-RDPEFS 2.2.3.1.1). Убираем ровно один
        // терминатор: NUL внутри имени остаётся отказом, иначе `a\0b` и `b`
        // открывали бы один и тот же файл.
        if units.last() == Some(&0) {
            units.pop();
        }
        if units.contains(&0) {
            return Err(STATUS_INVALID_PARAMETER);
        }
        let text = String::from_utf16(&units).map_err(|_| STATUS_INVALID_PARAMETER)?;
        let mut parts: Vec<&str> = Vec::new();
        for piece in text.split(['\\', '/']) {
            if piece.is_empty() || piece == "." {
                continue;
            }
            // Хвостовые точка и пробел — не часть имени: стеки NTFS схлопывают
            // `data.` и `data ` в `data`, и такой путь открыл бы чужой файл.
            if piece == ".."
                || piece.contains(':')
                || piece.ends_with(['.', ' '])
                || is_dos_device(piece)
            {
                return Err(STATUS_ACCESS_DENIED);
            }
            parts.push(piece);
        }
        let mut path = self.root.clone();
        for part in &parts {
            path.push(part);
        }
        // Повторная проверка по уже канонизированному пути: симлинк или
        // сокращение не должны вывести за корень. Сам корень — своя граница:
        // его открывают как каталог, а родитель корня уже вне диска.
        let boundary = if path == self.root {
            path.as_path()
        } else {
            path.parent().unwrap_or(&self.root)
        };
        if let Ok(real_parent) = fs::canonicalize(boundary) {
            if !real_parent.starts_with(&self.root) {
                return Err(STATUS_ACCESS_DENIED);
            }
        } else {
            return Err(STATUS_OBJECT_NAME_NOT_FOUND);
        }
        Ok(path)
    }

    // Отдельное пространство имён: ни одно имя от сервера не становится
    // локальным путём. Для ключа совместного доступа достаточно двух значений.
    fn open_single(&mut self, request: &rdpdr::FileOpenRequest) -> Result<(u32, u8), u32> {
        let (name, file) = self.single.as_deref().ok_or(STATUS_ACCESS_DENIED)?;
        let text = decode_utf16_path(&request.path)?;
        let leaf = text.strip_prefix(['\\', '/']).unwrap_or(&text);
        if leaf.contains(['\\', '/', ':']) || matches!(leaf, "." | "..") {
            return Err(STATUS_ACCESS_DENIED);
        }
        if !leaf.is_empty() && leaf != name {
            return Err(STATUS_OBJECT_NAME_NOT_FOUND);
        }
        let key = PathBuf::from(leaf);
        if self.files.values().any(|open| {
            open.path == key
                && sharing_conflict(
                    request.desired_access,
                    request.shared_access,
                    open.desired,
                    open.shared,
                )
        }) {
            return Err(STATUS_SHARING_VIOLATION);
        }
        let handle = if leaf.is_empty() {
            Handle::SingleDir { pending: true }
        } else {
            // Клоны делят смещение. read держит &mut Drive от seek до конца чтения.
            Handle::File(file.try_clone().map_err(map_io_error)?)
        };
        let id = self.next_file_id;
        self.next_file_id = id.wrapping_add(1).max(1);
        self.files.insert(
            id,
            OpenFile {
                handle,
                read: true,
                write: false,
                path: key,
                desired: request.desired_access,
                shared: request.shared_access,
                generation: self.generation,
            },
        );
        Ok((id, FILE_OPENED))
    }

    /// IRP_MJ_CREATE: возвращает (FileId в ответе, Information) или статус.
    fn create(&mut self, request: &rdpdr::FileOpenRequest) -> Result<(u32, u8), u32> {
        // Apply the same allow-list to both read-only namespaces, before
        // resolving a name or opening a directory, creating or truncating a file.
        const FILE_GENERIC_READ: u32 = 0x0012_0089;
        const DELETE_ON_CLOSE: u32 = 0x1000;
        if self.read_only
            && (request.create_disposition != FILE_OPEN
                || !access_wants_read(request.desired_access)
                || request.desired_access & !(GENERIC_READ | FILE_GENERIC_READ) != 0
                || request.create_options & DELETE_ON_CLOSE != 0)
        {
            return Err(STATUS_ACCESS_DENIED);
        }
        if self.single.is_some() {
            return self.open_single(request);
        }
        let path = self.resolve(&request.path)?;
        let read = access_wants_read(request.desired_access);
        let write = access_wants_write(request.desired_access);
        if !read && !write {
            return Err(STATUS_INVALID_PARAMETER);
        }
        // Корень диска открывается только как каталог и только на чтение:
        // так его открывает сервер, чтобы перечислить содержимое. Файлом
        // корень не бывает, а записи в него канал не делает вовсе.
        if path == self.root && (write || !path.is_dir()) {
            return Err(STATUS_ACCESS_DENIED);
        }
        // Арбитраж совместного доступа — до любой работы с файлом: отказ не
        // должен ни усечь чужой открытый файл, ни выдать номер.
        let key = share_key(&path);
        let conflict = self
            .files
            .values()
            .filter(|open| open.path == key)
            .any(|open| {
                sharing_conflict(
                    request.desired_access,
                    request.shared_access,
                    open.desired,
                    open.shared,
                )
            });
        if conflict {
            return Err(STATUS_SHARING_VIOLATION);
        }
        let exists = path.exists();
        if exists && path.is_dir() {
            return self.open_directory(path, request, read, write);
        }
        let information = match request.create_disposition {
            FILE_OPEN => {
                if !exists {
                    return Err(STATUS_OBJECT_NAME_NOT_FOUND);
                }
                FILE_OPENED
            }
            FILE_CREATE => {
                if exists {
                    return Err(STATUS_OBJECT_NAME_COLLISION);
                }
                FILE_CREATED
            }
            FILE_OPEN_IF => {
                if exists {
                    FILE_OPENED
                } else {
                    FILE_CREATED
                }
            }
            FILE_OVERWRITE => {
                if !exists {
                    return Err(STATUS_OBJECT_NAME_NOT_FOUND);
                }
                FILE_OVERWRITTEN
            }
            FILE_OVERWRITE_IF => {
                if exists {
                    FILE_OVERWRITTEN
                } else {
                    FILE_CREATED
                }
            }
            FILE_SUPERSEDE => {
                if exists {
                    FILE_SUPERSEDED
                } else {
                    FILE_CREATED
                }
            }
            _ => return Err(STATUS_INVALID_PARAMETER),
        };
        if !exists && !write {
            // Создание требует права записи: иначе файл появился бы, а записать
            // в него было бы нельзя.
            return Err(STATUS_INVALID_PARAMETER);
        }
        let mut options = OpenOptions::new();
        options.read(read).write(write);
        // `exists` проверен выше и не атомарен: между проверкой и открытием
        // цель может появиться. Создание идёт только через `create_new`, чтобы
        // появившийся файл не был молча усечён или перезаписан; проигранная
        // гонка разбирается отдельно от планового исхода disposition.
        let (file, created) = if exists {
            (options.open(&path).map_err(map_io_error)?, false)
        } else {
            options.create_new(true);
            match options.open(&path) {
                Ok(file) => (file, true),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    if request.create_disposition == FILE_CREATE {
                        // Файл появился после проверки: FILE_CREATE требует
                        // именно нового файла, поэтому это коллизия, а не успех.
                        return Err(STATUS_OBJECT_NAME_COLLISION);
                    }
                    // Для остальных disposition появление цели законно:
                    // открываем её как существующую, без усечения.
                    let mut raced = OpenOptions::new();
                    raced.read(read).write(write);
                    (raced.open(&path).map_err(map_io_error)?, false)
                }
                Err(error) => return Err(map_io_error(error)),
            }
        };
        let information = if created { FILE_CREATED } else { information };
        if information == FILE_OVERWRITTEN || information == FILE_SUPERSEDED {
            // FILE_OVERWRITE требует усечения даже при открытии существующего
            // файла: иначе запись по смещению оставила бы хвост старой версии.
            file.set_len(0).map_err(map_io_error)?;
        }
        let file_id = self.next_file_id;
        self.next_file_id = self.next_file_id.wrapping_add(1).max(1);
        let generation = self.generation;
        self.files.insert(
            file_id,
            OpenFile {
                handle: Handle::File(file),
                read,
                write,
                path: key,
                desired: request.desired_access,
                shared: request.shared_access,
                generation,
            },
        );
        Ok((file_id, information))
    }

    /// CREATE на каталог: дескриптор нужен серверу, чтобы перечислять
    /// содержимое. Каталог не открывается как файл (ОС отказывает), поэтому
    /// канал заводит отдельный вид дескриптора и объявляет его тем же номером.
    fn open_directory(
        &mut self,
        path: PathBuf,
        request: &rdpdr::FileOpenRequest,
        read: bool,
        write: bool,
    ) -> Result<(u32, u8), u32> {
        if write {
            // Право записи на каталог обещало бы создание и удаление имён,
            // которых канал не делает: отказ, а не молча урезанный режим.
            return Err(STATUS_ACCESS_DENIED);
        }
        if !read {
            // Без FILE_LIST_DIRECTORY перечислять нечего: отказ до диска.
            return Err(STATUS_INVALID_PARAMETER);
        }
        match request.create_disposition {
            // Существующий каталог открывается только как существующий:
            // создание и усечение каталогов канал не поддерживает.
            FILE_OPEN | FILE_OPEN_IF => {}
            _ => return Err(STATUS_INVALID_PARAMETER),
        }
        let stream = fs::read_dir(&path).map_err(map_io_error)?;
        let file_id = self.next_file_id;
        self.next_file_id = self.next_file_id.wrapping_add(1).max(1);
        let generation = self.generation;
        self.files.insert(
            file_id,
            OpenFile {
                handle: Handle::Dir(Box::new(DirCursor {
                    path: path.clone(),
                    // До первого запроса действует маска «всё»: запрос без
                    // пути перечисляет каталог целиком.
                    mask: String::from("*"),
                    stream: Some(stream),
                })),
                read,
                write,
                path: share_key(&path),
                desired: request.desired_access,
                shared: request.shared_access,
                generation,
            },
        );
        Ok((file_id, FILE_OPENED))
    }

    fn take_file(&mut self, file_id: u32) -> Result<&mut OpenFile, u32> {
        let generation = self.generation;
        // Исчерпанное поколение не обслуживает ни один номер: иначе номер
        // нового сеанса совпал бы с номером прежнего.
        if generation == 0 {
            return Err(STATUS_INVALID_HANDLE);
        }
        match self.files.get_mut(&file_id) {
            Some(handle) if handle.generation == generation => Ok(handle),
            _ => Err(STATUS_INVALID_HANDLE),
        }
    }

    /// IRP_MJ_READ: длина прочитанного и сами байты; конец файла — ноль байт.
    fn read(&mut self, file_id: u32, body: &[u8]) -> (u32, Vec<u8>) {
        if body.len() < READ_BODY_LEN {
            return (STATUS_INVALID_PARAMETER, Vec::new());
        }
        let length = u32::from_le_bytes([body[0], body[1], body[2], body[3]]) as usize;
        let offset = u64::from_le_bytes([
            body[4], body[5], body[6], body[7], body[8], body[9], body[10], body[11],
        ]);
        if length > MAX_READ_BYTES {
            // Длина пришла с провода: отказ до выделения памяти.
            return (STATUS_INVALID_PARAMETER, Vec::new());
        }
        // Предел объёма — свойство устройства, а не дескриптора, поэтому он
        // проверяется до разбора дескриптора и до выделения буфера. Ответ на
        // запрос больше остатка — отказ целиком: короткое тело клиент прочитал
        // бы как конец файла и молча получил обрезанную копию.
        let remaining = self.budget.map(|budget| budget.saturating_sub(self.spent));
        if remaining.is_some_and(|remaining| length as u64 > remaining) {
            return (STATUS_QUOTA_EXCEEDED, Vec::new());
        }
        let handle = match self.take_file(file_id) {
            Ok(handle) => handle,
            Err(status) => return (status, Vec::new()),
        };
        if !handle.read {
            // Дескриптор открыт без права чтения: отказ до выделения и до диска.
            return (STATUS_ACCESS_DENIED, Vec::new());
        }
        let Handle::File(file) = &mut handle.handle else {
            // У каталога нет байт: чтение по его номеру — ошибка параметра.
            return (STATUS_INVALID_PARAMETER, Vec::new());
        };
        let mut data = vec![0u8; length];
        if let Err(error) = file.seek(SeekFrom::Start(offset)) {
            return (map_io_error(error), Vec::new());
        }
        let filled = match Self::read_until_eof(file, &mut data) {
            Ok(n) => n,
            Err(error) => return (map_io_error(error), Vec::new()),
        };
        // Тратится ровно то, что реально ушло в ответ, а не запрошенная длина.
        self.spent = self.spent.saturating_add(filled as u64);
        data.truncate(filled);
        (STATUS_SUCCESS, data)
    }

    fn read_until_eof(file: &mut impl Read, data: &mut [u8]) -> io::Result<usize> {
        let mut filled = 0;
        while filled < data.len() {
            match file.read(&mut data[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(filled)
    }

    /// IRP_MJ_WRITE: сколько байт принято; данные уже на диске к моменту ответа.
    fn write(&mut self, file_id: u32, body: &[u8]) -> (u32, usize) {
        if body.len() < WRITE_PREFIX_LEN {
            return (STATUS_INVALID_PARAMETER, 0);
        }
        let length = u32::from_le_bytes([body[0], body[1], body[2], body[3]]) as usize;
        let offset = u64::from_le_bytes([
            body[4], body[5], body[6], body[7], body[8], body[9], body[10], body[11],
        ]);
        let Some(data) = body.get(WRITE_PREFIX_LEN..WRITE_PREFIX_LEN + length) else {
            return (STATUS_INVALID_PARAMETER, 0);
        };
        // Тот же предел, что и на чтении: одна единица учёта на устройство.
        // Проверка идёт до диска, поэтому отказ не оставляет части файла.
        let remaining = self.budget.map(|budget| budget.saturating_sub(self.spent));
        if remaining.is_some_and(|remaining| data.len() as u64 > remaining) {
            return (STATUS_QUOTA_EXCEEDED, 0);
        }
        let handle = match self.take_file(file_id) {
            Ok(handle) => handle,
            Err(status) => return (status, 0),
        };
        if !handle.write {
            // Дескриптор открыт без права записи: отказ до диска, байты не тронуты.
            return (STATUS_ACCESS_DENIED, 0);
        }
        let Handle::File(file) = &mut handle.handle else {
            // Запись в каталог канал не делает: отказ до диска.
            return (STATUS_ACCESS_DENIED, 0);
        };
        if let Err(error) = file.seek(SeekFrom::Start(offset)) {
            return (map_io_error(error), 0);
        }
        let (status, written) = Self::write_counted(file, data);
        self.spent = self.spent.saturating_add(written as u64);
        (status, if status == STATUS_SUCCESS { written } else { 0 })
    }

    fn write_counted(file: &mut impl Write, data: &[u8]) -> (u32, usize) {
        // При ошибке сервер получит нулевую длину, но записанный префикс
        // уже израсходовал часть лимита устройства.
        let mut written = 0;
        while written < data.len() {
            match file.write(&data[written..]) {
                Ok(0) => return (map_io_error(io::ErrorKind::WriteZero.into()), written),
                Ok(n) => written += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return (map_io_error(e), written),
            }
        }
        (STATUS_SUCCESS, written)
    }

    fn close(&mut self, file_id: u32) -> u32 {
        if self.files.remove(&file_id).is_some() {
            STATUS_SUCCESS
        } else {
            STATUS_INVALID_HANDLE
        }
    }

    /// Каталог и маска из пути запроса. Путь с разделителем разрешается от
    /// корня диска тем же `resolve`, что и обычные открытия; путь из одной
    /// маски относится к каталогу самого дескриптора, как в Windows.
    fn plan_directory(&self, opened: &Path, raw: &[u8]) -> Result<(PathBuf, String), u32> {
        let text = decode_utf16_path(raw)?;
        let trimmed = text.trim_start_matches(['\\', '/']);
        if trimmed.is_empty() || trimmed == "." {
            return Ok((opened.to_path_buf(), String::from("*")));
        }
        let (dir_part, mask) = match trimmed.rfind(['\\', '/']) {
            Some(index) => (&trimmed[..index], &trimmed[index + 1..]),
            None => ("", trimmed),
        };
        let mask = if mask.is_empty() { "*" } else { mask };
        if mask.encode_utf16().count() > MAX_MASK_LEN || mask.contains([':', '\0']) {
            return Err(STATUS_INVALID_PARAMETER);
        }
        let dir = if dir_part.is_empty() {
            opened.to_path_buf()
        } else {
            self.resolve(&utf16_bytes(dir_part))?
        };
        match fs::metadata(&dir) {
            Ok(meta) if meta.is_dir() => Ok((dir, mask.to_string())),
            // Путь внутри корня, но не каталог: перечислять нечего.
            Ok(_) => Err(STATUS_INVALID_PARAMETER),
            Err(error) => Err(map_io_error(error)),
        }
    }

    /// `IRP_MJ_DIRECTORY_CONTROL` / `IRP_MN_QUERY_DIRECTORY`: ровно один элемент
    /// на ответ. Конец перечисления — `STATUS_NO_MORE_FILES` с пустым телом:
    /// по этому статусу независимый сервер прекращает повторные запросы
    /// (`rdpdr_server_drive_query_directory_callback2`, rdpdr_main.c:3041-3110),
    /// а на `STATUS_SUCCESS` с нулевой длиной он запросил бы снова.
    fn query_directory(&mut self, file_id: u32, body: &[u8]) -> (u32, Vec<u8>) {
        let request = rdpdr::parse_query_directory(body);
        let supported = request
            .as_ref()
            .is_ok_and(|r| r.fs_information_class == rdpdr::FILE_DIRECTORY_INFORMATION);
        let cursor = match self.files.get_mut(&file_id) {
            Some(open) if self.generation != 0 && open.generation == self.generation => {
                match &mut open.handle {
                    Handle::SingleDir { pending } => {
                        let invalid = || (STATUS_INVALID_PARAMETER, empty_enumeration());
                        let Some((name, file)) = self.single.as_deref() else {
                            return invalid();
                        };
                        let Ok(query) = request else {
                            *pending = false;
                            return invalid();
                        };
                        if !supported {
                            *pending = false;
                            return invalid();
                        }
                        if query.initial_query {
                            *pending = false;
                            let Ok(text) = decode_utf16_path(&query.path) else {
                                return invalid();
                            };
                            let mask = text.trim_start_matches(['\\', '/']);
                            if mask.contains(['\\', '/', ':'])
                                || mask == ".."
                                || mask.encode_utf16().count() > MAX_MASK_LEN
                            {
                                return invalid();
                            }
                            *pending = matches!(mask, "" | ".") || matches_mask(mask, name);
                        }
                        if !std::mem::take(pending) {
                            return (STATUS_NO_MORE_FILES, empty_enumeration());
                        }
                        return match file.metadata() {
                            Ok(meta) => (STATUS_SUCCESS, encode_directory_entry(name, &meta)),
                            Err(e) => (map_io_error(e), empty_enumeration()),
                        };
                    }
                    Handle::Dir(cursor) => cursor,
                    Handle::File(_) => return (STATUS_INVALID_PARAMETER, empty_enumeration()),
                }
            }
            // Ошибка класса имеет приоритет над ошибкой дескриптора.
            _ if !supported => return (STATUS_INVALID_PARAMETER, empty_enumeration()),
            _ => return (STATUS_INVALID_HANDLE, empty_enumeration()),
        };
        // Даже неудачный перезапуск завершает предыдущее перечисление.
        let Ok(request) = request else {
            // После четырёх байтов класса InitialQuery уже мог прийти, а путь ещё нет.
            if body.get(4).is_some_and(|&initial| initial != 0) {
                cursor.stream = None;
            }
            return (STATUS_INVALID_PARAMETER, empty_enumeration());
        };
        if request.initial_query {
            cursor.stream = None;
        }
        if !supported {
            return (STATUS_INVALID_PARAMETER, empty_enumeration());
        }
        let cursor = if request.initial_query {
            let opened = cursor.path.clone();
            let (path, mask) = match self.plan_directory(&opened, &request.path) {
                Ok(plan) => plan,
                Err(status) => return (status, empty_enumeration()),
            };
            let stream = match fs::read_dir(&path) {
                Ok(stream) => stream,
                Err(error) => return (map_io_error(error), empty_enumeration()),
            };
            let Some(OpenFile {
                handle: Handle::Dir(cursor),
                ..
            }) = self.files.get_mut(&file_id)
            else {
                return (STATUS_INVALID_HANDLE, empty_enumeration());
            };
            // Запрос с одной маской по-прежнему относится к исходному каталогу.
            cursor.mask = mask;
            cursor.stream = Some(stream);
            cursor
        } else {
            cursor
        };
        let DirCursor { mask, stream, .. } = &mut **cursor;
        next_directory_row(stream, |entry| {
            let Ok(name) = entry.file_name().into_string() else {
                return Ok(None);
            };
            if !matches_mask(mask, &name) {
                return Ok(None);
            }
            // DirEntry::metadata не идёт по ссылке.
            Ok(Some(encode_directory_entry(&name, &entry.metadata()?)))
        })
    }

    /// Один IRP: статус для заголовка completion плюс тело ответа.
    fn service(
        &mut self,
        major_function: u32,
        minor_function: u32,
        file_id: u32,
        body: &[u8],
    ) -> (u32, Vec<u8>) {
        match major_function {
            // MS-RDPEFS 2.2.3.2.1: `DeviceCreateResponse` несёт FileId и
            // Information всегда, даже при отказе. Пустое тело FreeRDP-сервер
            // считает испорченным кадром и рвёт канал
            // (`rdpdr_server_drive_open_file_callback` требует не меньше пяти
            // байт), поэтому отказ уходит с FileId 0.
            rdpdr::IRP_CREATE => {
                let (status, file_id, information) = match rdpdr::parse_file_open(body) {
                    Err(_) => (STATUS_INVALID_PARAMETER, 0, 0),
                    Ok(request) => match self.create(&request) {
                        Ok((new_id, information)) => (STATUS_SUCCESS, new_id, information),
                        Err(status) => (status, 0, 0),
                    },
                };
                let mut payload = Vec::with_capacity(5);
                payload.extend_from_slice(&file_id.to_le_bytes());
                payload.push(information);
                (status, payload)
            }
            rdpdr::IRP_READ => {
                let (status, data) = self.read(file_id, body);
                let mut payload = Vec::with_capacity(4 + data.len());
                payload.extend_from_slice(&(data.len() as u32).to_le_bytes());
                payload.extend_from_slice(&data);
                (status, payload)
            }
            rdpdr::IRP_WRITE => {
                let (status, written) = self.write(file_id, body);
                // MS-RDPEFS 2.2.3.2.4: за пятью байтами ответа сервер ждёт ещё
                // `Length` байт записанных данных и без них считает кадр
                // испорченным (`rdpdr_server_drive_write_file_callback`),
                // поэтому ответ несёт эхо записанного.
                let mut payload = Vec::with_capacity(5 + written);
                payload.extend_from_slice(&(written as u32).to_le_bytes());
                payload.push(0);
                if written != 0 {
                    payload.extend_from_slice(&body[WRITE_PREFIX_LEN..WRITE_PREFIX_LEN + written]);
                }
                (status, payload)
            }
            rdpdr::IRP_CLOSE => {
                let status = self.close(file_id);
                // MS-RDPEFS 2.2.3.2.5: `DeviceCloseResponse` тоже несёт FileId и
                // Information, и FreeRDP-сервер требует пять байт даже при
                // отказе (`rdpdr_server_drive_close_file_callback`).
                let mut payload = Vec::with_capacity(5);
                payload.extend_from_slice(&file_id.to_le_bytes());
                payload.push(0);
                (status, payload)
            }
            rdpdr::IRP_DIRECTORY_CONTROL => {
                if minor_function != rdpdr::IRP_MN_QUERY_DIRECTORY {
                    // NotifyChange канал не объявлял в наборе возможностей:
                    // ответ без тела, а не молчание.
                    return (STATUS_INVALID_PARAMETER, empty_enumeration());
                }
                self.query_directory(file_id, body)
            }
            _ => (STATUS_UNSUCCESSFUL, Vec::new()),
        }
    }
}

fn next_directory_row<T>(
    stream: &mut Option<impl Iterator<Item = io::Result<T>>>,
    row: impl Fn(T) -> io::Result<Option<Vec<u8>>>,
) -> (u32, Vec<u8>) {
    let status = loop {
        let entry = match stream.as_mut().and_then(Iterator::next) {
            Some(Ok(entry)) => entry,
            Some(Err(error)) => break map_io_error(error),
            None => break STATUS_NO_MORE_FILES,
        };
        match row(entry) {
            Ok(Some(bytes)) => return (STATUS_SUCCESS, bytes),
            Ok(None) => continue,
            // Только уже прочитанное имя могло исчезнуть перед metadata.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => break map_io_error(error),
        }
    };
    *stream = None;
    (status, empty_enumeration())
}

fn map_io_error(error: io::Error) -> u32 {
    match error.kind() {
        io::ErrorKind::NotFound => STATUS_OBJECT_NAME_NOT_FOUND,
        io::ErrorKind::PermissionDenied => STATUS_ACCESS_DENIED,
        io::ErrorKind::AlreadyExists => STATUS_OBJECT_NAME_COLLISION,
        io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData => STATUS_INVALID_PARAMETER,
        _ => STATUS_UNSUCCESSFUL,
    }
}

/// Пустой ответ на перечисление: `Length` ноль плюс один байт Padding. Так
/// отвечает и эталонный клиент при отказе (`drive_file_query_directory`,
/// `channels/drive/client/drive_file.c:1094-1099`), и сервер ждёт эти пять
/// байт даже при ошибке (`rdpdr_server_drive_query_directory_callback2`).
fn empty_enumeration() -> Vec<u8> {
    vec![0u8; 5]
}

/// Обратное к `decode_utf16_path`: строка в UTF-16LE без завершающего NUL,
/// чтобы отдать её `resolve` в том же виде, в каком она приходит с провода.
fn utf16_bytes(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

/// Путь с провода: UTF-16LE, `PathLength` в байтах, обычно с завершающим NUL.
/// Непарная длина, NUL внутри строки и слишком длинный путь — ошибка параметра:
/// это не путь, а мусор с провода.
fn decode_utf16_path(raw: &[u8]) -> Result<String, u32> {
    if !raw.len().is_multiple_of(2) || raw.len() > MAX_QUERY_PATH_BYTES {
        return Err(STATUS_INVALID_PARAMETER);
    }
    let mut units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    if units.contains(&0) {
        return Err(STATUS_INVALID_PARAMETER);
    }
    String::from_utf16(&units).map_err(|_| STATUS_INVALID_PARAMETER)
}

fn mask_char_eq(a: char, b: char) -> bool {
    if a == b || a.to_lowercase().eq(b.to_lowercase()) {
        return true;
    }
    // Например, ς и σ дают Σ. Не отождествлять разные лигатуры с одной развёрткой.
    let mut left = a.to_uppercase();
    let mut right = b.to_uppercase();
    left.next() == right.next() && left.next().is_none() && right.next().is_none()
}

/// Сопоставление имени с маской DOS: `*` — любая последовательность (в том
/// числе пустая), `?` — ровно один символ. `*.*` по правилу Windows значит
/// `*`. Сопоставление без учёта регистра не воспроизводит таблицу конкретного тома.
fn matches_mask(mask: &str, name: &str) -> bool {
    // U+0130 при приведении к нижнему регистру даёт два символа.
    // Маска должна считать исходные символы, а не результат преобразования.
    let mask: Vec<char> = if mask == "*.*" { "*" } else { mask }.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let (mut mi, mut ni) = (0usize, 0usize);
    let mut star = usize::MAX;
    let mut mark = 0usize;
    while ni < name.len() {
        if mi < mask.len() && mask[mi] == '*' {
            // Запоминаем звёздочку: если продолжение не сойдётся, вернёмся и
            // поглотим ещё один символ имени.
            star = mi;
            mi += 1;
            mark = ni;
        } else if mi < mask.len() && (mask[mi] == '?' || mask_char_eq(mask[mi], name[ni])) {
            mi += 1;
            ni += 1;
        } else if star != usize::MAX {
            mi = star + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while mi < mask.len() && mask[mi] == '*' {
        mi += 1;
    }
    mi == mask.len()
}

/// Атрибуты элемента: на Windows — как их отдаёт ОС; иначе только признак
/// каталога и `NORMAL`, потому что других атрибутов платформа не знает.
#[cfg(windows)]
fn attributes_of(meta: &fs::Metadata) -> u32 {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes()
}

#[cfg(not(windows))]
fn attributes_of(meta: &fs::Metadata) -> u32 {
    if meta.is_dir() {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    }
}

/// Четыре времени элемента в FILETIME (100 нс с 1601-01-01): создание,
/// обращение, запись и изменение. На Windows значения берутся из метаданных
/// как есть; иначе считаются из системного времени с поправкой эпох.
#[cfg(windows)]
fn times_of(meta: &fs::Metadata) -> (u64, u64, u64, u64) {
    use std::os::windows::fs::MetadataExt;
    let written = meta.last_write_time();
    (
        meta.creation_time(),
        meta.last_access_time(),
        written,
        written,
    )
}

#[cfg(any(not(windows), test))]
fn filetime(time: io::Result<std::time::SystemTime>) -> u64 {
    let Ok(time) = time else { return 0 };
    // Even Duration::MAX in nanoseconds fits in i128.
    let nanos = match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(delta) => delta.as_nanos() as i128,
        Err(before) => -(before.duration().as_nanos() as i128),
    };
    filetime_from_unix_nanos(nanos)
}

#[cfg(any(not(windows), test))]
fn filetime_from_unix_nanos(nanos: i128) -> u64 {
    // Round down to the preceding tick, including dates before 1970.
    const UNIX_EPOCH_TICKS: i128 = 116_444_736_000_000_000;
    u64::try_from(UNIX_EPOCH_TICKS + nanos.div_euclid(100)).unwrap_or(0)
}

#[cfg(not(windows))]
fn times_of(meta: &fs::Metadata) -> (u64, u64, u64, u64) {
    let written = filetime(meta.modified());
    (
        filetime(meta.created()),
        filetime(meta.accessed()),
        written,
        written,
    )
}

/// Запись `FILE_DIRECTORY_INFORMATION` (MS-FSCC 2.4.10) с префиксом `Length`:
/// NextEntryOffset (4), FileIndex (4), четыре времени (по 8), EndOfFile (8),
/// AllocationSize (8), FileAttributes (4), FileNameLength (4) и имя UTF-16LE.
/// В ответе ровно один элемент, поэтому `NextEntryOffset` нулевой — так же
/// пишет эталонный клиент (`drive_file_query_dir_info`, drive_file.c:913-946).
fn encode_directory_entry(name: &str, meta: &fs::Metadata) -> Vec<u8> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let name_len = units.len() * 2;
    let mut out = Vec::with_capacity(4 + FILE_DIRECTORY_INFORMATION_ENTRY_LEN + name_len);
    out.extend_from_slice(
        &((FILE_DIRECTORY_INFORMATION_ENTRY_LEN + name_len) as u32).to_le_bytes(),
    );
    out.extend_from_slice(&0u32.to_le_bytes()); // NextEntryOffset
    out.extend_from_slice(&0u32.to_le_bytes()); // FileIndex
    let (created, accessed, written, changed) = times_of(meta);
    for time in [created, accessed, written, changed] {
        out.extend_from_slice(&time.to_le_bytes());
    }
    // Каталог не имеет размера данных: размер остаётся нулевым, как у
    // `FindFirstFileW`.
    let size = if meta.is_dir() { 0 } else { meta.len() };
    out.extend_from_slice(&size.to_le_bytes()); // EndOfFile
    out.extend_from_slice(&size.to_le_bytes()); // AllocationSize
    out.extend_from_slice(&attributes_of(meta).to_le_bytes());
    out.extend_from_slice(&(name_len as u32).to_le_bytes());
    for unit in units {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

/// Ищет в общем наборе возможностей сервера бит `RDPDR_USER_LOGGEDON_PDU`.
///
/// Тело `PAKID_CORE_SERVER_CAPABILITY`: numCapabilities u16, Padding u16, затем
/// наборы по объявленному `CapabilityLength` (`rdpdr_capabilities.c:72-120`).
/// Тела версий 1 и 2 совпадают до extendedPDU: osType 0, osVersion 4, major 8,
/// minor 10, ioCode1 12, ioCode2 16, extendedPDU 20.
/// Повреждённый список (None) не равнозначен серверу без USER_LOGGEDON.
fn server_capabilities(body: &[u8], required: Option<u16>) -> Option<bool> {
    let mut found = false;
    let count = u16::from_le_bytes(body.get(..2)?.try_into().ok()?);
    let mut rest = body.get(4..)?;
    let mut logged_on = None;
    for _ in 0..count {
        let header = rest.get(..usize::from(CAPSET_HEADER_LEN))?;
        let kind = u16::from_le_bytes([header[0], header[1]]);
        let length = usize::from(u16::from_le_bytes([header[2], header[3]]));
        let (set, tail) = rest.split_at_checked(length)?;
        let data = set.get(header.len()..)?;
        if Some(kind) == required {
            if found || !data.is_empty() || header[4..] != 1u32.to_le_bytes() {
                return None;
            }
            found = true;
        }
        if kind == CAP_GENERAL_TYPE {
            let version = u32::from_le_bytes(header[4..].try_into().ok()?);
            // Версия 1 не содержит завершающего поля SpecialTypeDeviceCap.
            let expected = match version {
                1 => GENERAL_CAPSET_BODY - 4,
                GENERAL_CAPABILITY_VERSION_02 => GENERAL_CAPSET_BODY,
                _ => return None,
            };
            if logged_on.is_some() || data.len() != usize::from(expected) {
                return None;
            }
            let extended = u32::from_le_bytes(data.get(20..24)?.try_into().ok()?);
            logged_on = Some(extended & EXTENDED_PDU != 0);
        }
        rest = tail;
    }
    logged_on.filter(|_| rest.is_empty() && (required.is_none() || found))
}

/// Первый набор возможностей определяет, нужно ли ждать USER_LOGGEDON.
/// Повторные подтверждения не меняют условие до нового ServerAnnounce.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ServerCaps {
    Missing,
    AwaitLogon,
    Complete,
}

/// Диск объявляется один раз за рукопожатие.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum State {
    WaitAnnounce,
    WaitCapabilities,
    Ready,
}

enum Peripheral {
    Printer(Printer),
    Reader(Reader),
}

impl Peripheral {
    fn capability(&self) -> u16 {
        match self {
            Self::Printer(_) => CAP_PRINTER_TYPE,
            Self::Reader(_) => CAP_SMARTCARD_TYPE,
        }
    }
}

/// Обработчик клиентской стороны `rdpdr`.
pub struct Rdpdr {
    drive: Option<Box<Drive>>,
    peripheral: Option<Peripheral>,
    state: State,
    client_name: String,
    server_caps: ServerCaps,
    /// Сервер подтвердил Client ID (`haveClientId`): без него устройство
    /// объявлять нельзя даже при готовых возможностях (`rdpdr_main.c:1756`).
    server_client_id: bool,
}

impl Rdpdr {
    pub fn new(drive: Drive) -> Self {
        Self::with_devices(Some(drive), None)
    }
    pub fn printer(sink: Box<dyn super::PrintSink>) -> Self {
        Self::printer_with_drive(sink, None)
    }
    /// Keep the admitted drive and its existing access policy, not a reopened path.
    pub fn printer_with_drive(sink: Box<dyn super::PrintSink>, drive: Option<Drive>) -> Self {
        Self::with_devices(drive, Some(Peripheral::Printer(Printer::new(sink))))
    }
    pub fn reader(source: Box<dyn super::ReaderSource>) -> Self {
        Self::with_devices(None, Some(Peripheral::Reader(Reader::new(source))))
    }
    fn with_devices(drive: Option<Drive>, peripheral: Option<Peripheral>) -> Self {
        Self {
            drive: drive.map(Box::new),
            peripheral,
            state: State::WaitAnnounce,
            client_name: String::from("ptsr"),
            server_caps: ServerCaps::Missing,
            server_client_id: false,
        }
    }

    /// Имя компьютера в ClientNameRequest: короткое, без имени хоста.
    pub fn with_client_name(mut self, name: &str) -> Self {
        self.client_name = name.to_owned();
        self
    }

    pub fn state(&self) -> &'static str {
        match self.state {
            State::WaitAnnounce => "wait-announce",
            State::WaitCapabilities => "wait-capabilities",
            State::Ready => "ready",
        }
    }

    /// Whether the drive channel may serve files: its handshake with the server
    /// finished and the device is announced. Callers must not infer readiness
    /// from the fact that a drive was configured.
    pub fn ready(&self) -> bool {
        self.state == State::Ready
    }

    pub fn drive(&self) -> Option<&Drive> {
        self.drive.as_deref()
    }

    pub fn drive_mut(&mut self) -> Option<&mut Drive> {
        self.drive.as_deref_mut()
    }

    /// Close all file and directory handles before returning. Keep the other
    /// device alive; later disk IRPs still receive a typed failure completion.
    pub fn stop_drive(&mut self) {
        self.drive = None;
    }

    /// Общий набор возможностей и по одному на каждое устройство.
    fn capability_response(&self) -> Vec<u8> {
        let count = 1 + u16::from(self.drive.is_some()) + u16::from(self.peripheral.is_some());
        let mut out =
            Vec::with_capacity(8 + usize::from(GENERAL_CAPSET_BODY + count * CAPSET_HEADER_LEN));
        out.extend_from_slice(&rdpdr::COMPONENT_CORE.to_le_bytes());
        out.extend_from_slice(&PKT_CLIENT_CAPABILITY.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&CAP_GENERAL_TYPE.to_le_bytes());
        out.extend_from_slice(&(CAPSET_HEADER_LEN + GENERAL_CAPSET_BODY).to_le_bytes());
        out.extend_from_slice(&GENERAL_CAPABILITY_VERSION_02.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // osType, на приёме игнорируется
        out.extend_from_slice(&0u32.to_le_bytes()); // osVersion, обязан быть 0
        out.extend_from_slice(&1u16.to_le_bytes()); // protocolMajorVersion
        out.extend_from_slice(&0x000Cu16.to_le_bytes()); // protocolMinorVersion (RDP6X)
        let mut io = if self.drive.is_some() { IO_CODE_1 } else { 0 };
        io |= match self.peripheral {
            Some(Peripheral::Printer(_)) => 0x15, // CREATE, CLOSE and WRITE
            Some(Peripheral::Reader(_)) => 0x80,  // DEVICE_CONTROL
            None => 0,
        };
        out.extend_from_slice(&io.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // ioCode2
        out.extend_from_slice(&EXTENDED_PDU.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // extraFlags1
        out.extend_from_slice(&0u32.to_le_bytes()); // extraFlags2
        out.extend_from_slice(&0u32.to_le_bytes()); // SpecialTypeDeviceCap
        let mut append = |kind: u16, version: u32| {
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&CAPSET_HEADER_LEN.to_le_bytes());
            out.extend_from_slice(&version.to_le_bytes());
        };
        if self.drive.is_some() {
            append(CAP_DRIVE_TYPE, DRIVE_CAPABILITY_VERSION_02);
        }
        if let Some(device) = &self.peripheral {
            append(device.capability(), 1);
        }
        out
    }

    fn announce_devices(&self) -> Vec<u8> {
        let mut devices = Vec::with_capacity(2);
        if let Some(drive) = self.drive() {
            devices.push(drive.announce());
        }
        if let Some(device) = &self.peripheral {
            devices.push(match device {
                Peripheral::Printer(_) => printer::announce(),
                Peripheral::Reader(_) => reader::announce(),
            });
        }
        rdpdr::encode(&Pdu::DeviceListAnnounceRequest { devices })
    }

    /// Объявление устройства, когда готовы и подтверждение Client ID, и набор
    /// возможностей сервера (`tryAdvance`, `rdpdr_main.c:1754-1777`). Ровно один
    /// раз: после перехода в `Ready` повторные пакеты списка не порождают.
    fn try_advance(&mut self) -> Option<Vec<u8>> {
        if self.state != State::WaitCapabilities
            || self.server_caps != ServerCaps::Complete
            || !self.server_client_id
        {
            return None;
        }
        self.state = State::Ready;
        Some(self.announce_devices())
    }

    /// IRP сервера: ответ идёт только после обработки запроса выбранным устройством.
    fn io_request(
        &mut self,
        device_id: u32,
        file_id: u32,
        completion_id: u32,
        major_function: u32,
        minor_function: u32,
        body: &[u8],
    ) -> Vec<u8> {
        // A file and a print job may have the same FileId. Never retry an IRP
        // on a different device when the selected service denies it.
        let (status, payload) = match (self.state, &mut self.drive, &mut self.peripheral) {
            (State::Ready, Some(drive), _) if device_id == drive.device_id() => {
                drive.service(major_function, minor_function, file_id, body)
            }
            (State::Ready, _, Some(Peripheral::Reader(reader)))
                if device_id == reader::DEVICE && major_function == rdpdr::IRP_DEVICE_CONTROL =>
            {
                reader.service(minor_function, file_id, body)
            }
            (State::Ready, _, Some(Peripheral::Printer(p))) if device_id == printer::DEVICE => {
                p.service(major_function, minor_function, file_id, body)
            }
            _ => {
                // Do not touch the drive before announcement. Even a failed IRP
                // needs the operation-specific response fields.
                let payload = match major_function {
                    rdpdr::IRP_CREATE | rdpdr::IRP_WRITE => vec![0; 5],
                    rdpdr::IRP_READ | rdpdr::IRP_DEVICE_CONTROL => vec![0; 4],
                    rdpdr::IRP_CLOSE => {
                        let mut data = file_id.to_le_bytes().to_vec();
                        data.push(0);
                        data
                    }
                    rdpdr::IRP_DIRECTORY_CONTROL => empty_enumeration(),
                    _ => Vec::new(),
                };
                (STATUS_INVALID_HANDLE, payload)
            }
        };
        let mut bytes = rdpdr::encode(&Pdu::IoCompletion {
            device_id,
            completion_id,
            status: status as i32,
        });
        bytes.extend_from_slice(&payload);
        bytes
    }
}

impl fmt::Debug for Rdpdr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rdpdr")
            .field("state", &self.state())
            .field("drive", &self.drive().is_some())
            .finish_non_exhaustive()
    }
}

impl SvcProcessor for Rdpdr {
    fn channel_name(&self) -> ChannelName {
        CHANNEL_NAME
    }

    /// Канал объявляет себя инициализированным. [MS-RDPBCGR] 2.2.1.3.4.1
    /// называет этот бит неиспользуемым и требует от сервера его игнорировать,
    /// но mstsc и FreeRDP его ставят, а шлюзы сторонних производителей по нему
    /// решают, присоединять ли канал. IronRDP по умолчанию отдаёт пустую маску.
    fn channel_options(&self) -> ChannelOptions {
        ChannelOptions::INITIALIZED
    }

    /// Открытие канала не порождает байтов: первым говорит сервер
    /// (PAKID_CORE_SERVER_ANNOUNCE).
    fn start(&mut self) -> ironrdp_pdu::PduResult<Vec<SvcMessage>> {
        Ok(Vec::new())
    }

    fn process(&mut self, payload: &[u8]) -> ironrdp_pdu::PduResult<Vec<SvcMessage>> {
        let Ok(pdu) = rdpdr::decode(payload) else {
            // A broken IRP must not turn a partial print job into a successful CLOSE.
            if let Some(Peripheral::Printer(p)) = &mut self.peripheral {
                p.confirm(false);
            }
            return Ok(Vec::new());
        };
        let mut out: Vec<Vec<u8>> = Vec::new();
        match pdu {
            Pdu::ServerAnnounceRequest {
                version_major,
                version_minor,
                client_id,
            } => {
                self.state = State::WaitCapabilities;
                // Повторный announce начинает рукопожатие заново: прежние
                // подтверждения больше не действуют (`rdpdr_main.c:1804-1806`),
                // а диск переходит в новый сеанс — номера его дескрипторов
                // прежнего сеанса больше не обслуживаются.
                self.server_caps = ServerCaps::Missing;
                self.server_client_id = false;
                if let Some(drive) = self.drive_mut() {
                    drive.restart();
                }
                match &mut self.peripheral {
                    Some(Peripheral::Printer(p)) => p.confirm(false),
                    Some(Peripheral::Reader(reader)) => reader.confirm(false),
                    None => {}
                }
                out.push(rdpdr::encode(&Pdu::ClientIdConfirm {
                    version_major,
                    version_minor,
                    client_id,
                }));
                let mut name = Vec::with_capacity(self.client_name.len() * 2 + 2);
                for unit in self.client_name.encode_utf16() {
                    name.extend_from_slice(&unit.to_le_bytes());
                }
                name.extend_from_slice(&0u16.to_le_bytes());
                out.push(rdpdr::encode(&Pdu::ClientNameRequest {
                    unicode_flag: 1,
                    code_page: 0,
                    computer_name: name,
                }));
            }
            Pdu::ClientIdConfirm { .. } if self.state == State::WaitCapabilities => {
                self.server_client_id = true;
                out.extend(self.try_advance());
            }
            Pdu::Other { packet_id, body }
                if packet_id == PKT_SERVER_CAPABILITY && self.state != State::WaitAnnounce =>
            {
                let required = self.peripheral.as_ref().map(Peripheral::capability);
                let Some(wait_for_logon) = server_capabilities(&body, required) else {
                    return Ok(Vec::new());
                };
                out.push(self.capability_response());
                if self.server_caps == ServerCaps::Missing {
                    self.server_caps = if wait_for_logon {
                        ServerCaps::AwaitLogon
                    } else {
                        // Older servers never send USER_LOGGEDON.
                        ServerCaps::Complete
                    };
                }
                out.extend(self.try_advance());
            }
            Pdu::UserLoggedOn if self.server_caps == ServerCaps::AwaitLogon => {
                self.server_caps = ServerCaps::Complete;
                out.extend(self.try_advance());
            }
            Pdu::IoRequest {
                device_id,
                file_id,
                completion_id,
                major_function,
                minor_function,
                body,
                ..
            } => {
                out.push(self.io_request(
                    device_id,
                    file_id,
                    completion_id,
                    major_function,
                    minor_function,
                    &body,
                ));
            }
            Pdu::DeviceReply {
                device_id: reader::DEVICE,
                result_code,
            } if self.state == State::Ready => {
                if let Some(Peripheral::Reader(reader)) = &mut self.peripheral {
                    reader.confirm(result_code == STATUS_SUCCESS);
                }
            }
            Pdu::DeviceReply {
                device_id: printer::DEVICE,
                result_code,
            } if self.state == State::Ready => {
                if let Some(Peripheral::Printer(p)) = &mut self.peripheral {
                    p.confirm(result_code == STATUS_SUCCESS);
                }
            }
            _ => {}
        }
        Ok(out.into_iter().map(SvcMessage::from).collect())
    }
}

impl SvcClientProcessor for Rdpdr {}

ironrdp_svc::impl_as_any!(Rdpdr);

#[cfg(test)]
mod tests {
    use super::*;
    use ptsr_model::rdp::rdpdr::{FileOpenRequest, Pdu};
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn filetime_preserves_dates_before_unix_epoch() {
        use std::time::{Duration, UNIX_EPOCH};
        let epoch = 116_444_736_000_000_000;
        assert_eq!(filetime(Ok(UNIX_EPOCH)), epoch);
        assert_eq!(
            filetime(Ok(UNIX_EPOCH - Duration::from_secs(1))),
            epoch - 10_000_000
        );
        assert_eq!(
            filetime(Ok(UNIX_EPOCH + Duration::from_nanos(100))),
            epoch + 1
        );
        assert_eq!(filetime(Err(io::Error::other("metadata"))), 0);
        // Test sub-tick precision independently of the host clock.
        assert_eq!(filetime_from_unix_nanos(-101), epoch - 2);
        assert_eq!(filetime_from_unix_nanos(-1), epoch - 1);
        assert_eq!(filetime_from_unix_nanos(99), epoch);
        assert_eq!(filetime_from_unix_nanos(100), epoch + 1);
        let start = -i128::from(epoch) * 100;
        let end = start + i128::from(u64::MAX) * 100;
        assert_eq!(filetime_from_unix_nanos(start - 1), 0);
        assert_eq!(filetime_from_unix_nanos(start + 100), 1);
        assert_eq!(filetime_from_unix_nanos(end + 99), u64::MAX);
        assert_eq!(filetime_from_unix_nanos(end + 100), 0);
    }

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    /// Временный каталог под TMPDIR процесса, без системного TEMP.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let base = std::env::var_os("TMPDIR")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = base.join(format!("ptsr-rdpdr-{}-{unique}", std::process::id()));
            fs::create_dir_all(&path).expect("scratch dir");
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn drive(scratch: &Scratch) -> Drive {
        Drive::new(&scratch.0, "P:").expect("drive on scratch")
    }

    fn negotiate(channel: &mut Rdpdr) {
        channel.process(&server_announce()).unwrap();
        channel.process(&confirm_id()).unwrap();
        channel.process(&server_capability()).unwrap();
        assert!(channel.ready());
    }

    fn handler(scratch: &Scratch) -> Rdpdr {
        let mut channel = Rdpdr::new(drive(scratch));
        negotiate(&mut channel);
        channel
    }

    fn budgeted_handler(scratch: &Scratch, bytes: u64) -> Rdpdr {
        let mut channel = Rdpdr::new(drive(scratch).with_budget(bytes));
        negotiate(&mut channel);
        channel
    }

    fn bytes(message: &SvcMessage) -> Vec<u8> {
        message.encode_unframed_pdu().expect("SvcMessage encodes")
    }

    fn server_announce() -> Vec<u8> {
        rdpdr::encode(&Pdu::ServerAnnounceRequest {
            version_major: 1,
            version_minor: 0x000C,
            client_id: 0x1234_5678,
        })
    }

    fn server_capability() -> Vec<u8> {
        server_capability_with(0)
    }

    /// Общий набор возможностей версии 2, как его пишет сервер Windows:
    /// тип 1, длина 44, версия 2 и 36 байт тела. `extended_pdu` — то, что
    /// сервер объявляет в поле extendedPDU своего набора.
    fn server_capability_with(extended_pdu: u32) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&rdpdr::COMPONENT_CORE.to_le_bytes());
        out.extend_from_slice(&rdpdr::PKT_SERVER_CAPABILITY.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // numCapabilities
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&CAP_GENERAL_TYPE.to_le_bytes());
        out.extend_from_slice(
            &CAPSET_HEADER_LEN
                .wrapping_add(GENERAL_CAPSET_BODY)
                .to_le_bytes(),
        );
        out.extend_from_slice(&GENERAL_CAPABILITY_VERSION_02.to_le_bytes());
        let mut body = [0u8; GENERAL_CAPSET_BODY as usize];
        // osType 0, osVersion 4, major 8, minor 10, ioCode1 12, ioCode2 16,
        // extendedPDU 20.
        body[20..24].copy_from_slice(&extended_pdu.to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    fn create_request(path: &str, access: u32, disposition: u32) -> Vec<u8> {
        create_request_sharing(path, access, disposition, 0x7)
    }

    /// Тот же CREATE, но с правами совместного доступа с провода: открытие
    /// обязано их учитывать, а не игнорировать.
    fn create_request_sharing(path: &str, access: u32, disposition: u32, shared: u32) -> Vec<u8> {
        let mut utf16 = Vec::new();
        for unit in path.encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        rdpdr::encode_file_open(&FileOpenRequest {
            desired_access: access,
            allocation_size: 0,
            file_attributes: 0x80,
            shared_access: shared,
            create_disposition: disposition,
            create_options: 0,
            path: utf16,
        })
    }

    fn irp(major: u32, file_id: u32, completion_id: u32, body: &[u8]) -> Vec<u8> {
        rdpdr::encode(&Pdu::IoRequest {
            device_id: 1,
            file_id,
            completion_id,
            major_function: major,
            minor_function: 0,
            body: body.to_vec(),
        })
    }

    fn read_body(length: u32, offset: u64) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&length.to_le_bytes());
        body.extend_from_slice(&offset.to_le_bytes());
        body.extend_from_slice(&[0u8; 20]);
        body
    }

    fn write_body(data: &[u8], offset: u64) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&(data.len() as u32).to_le_bytes());
        body.extend_from_slice(&offset.to_le_bytes());
        body.extend_from_slice(&[0u8; 20]);
        body.extend_from_slice(data);
        body
    }

    /// Разбор ответа: DeviceId, CompletionId, статус и тело после заголовка.
    fn completion(bytes: &[u8]) -> (u32, u32, u32, Vec<u8>) {
        assert_eq!(
            bytes[0..2],
            rdpdr::COMPONENT_CORE.to_le_bytes(),
            "component"
        );
        assert_eq!(bytes[2..4], rdpdr::PKT_DEVICE_IO_COMPLETION.to_le_bytes());
        let device = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let completion_id = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let status = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        (device, completion_id, status, bytes[16..].to_vec())
    }

    fn created_file_id(payload: &[u8]) -> u32 {
        u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]])
    }

    #[test]
    fn channel_name_is_the_eight_byte_rdpdr_name() {
        let scratch = Scratch::new();
        let handler = Rdpdr::new(drive(&scratch));
        assert_eq!(handler.channel_name().as_bytes(), b"rdpdr\0\0\0");
    }

    #[test]
    fn opening_the_channel_sends_nothing() {
        let scratch = Scratch::new();
        let mut handler = Rdpdr::new(drive(&scratch));
        assert!(handler.start().unwrap().is_empty());
        assert_eq!(handler.state(), "wait-announce");
    }

    #[test]
    fn ready_is_reported_only_after_the_capability_handshake() {
        let scratch = Scratch::new();
        let mut handler = Rdpdr::new(drive(&scratch));
        assert!(!handler.ready(), "waiting for the server announce");
        handler.process(&server_announce()).unwrap();
        handler
            .process(&rdpdr::encode(&Pdu::ClientIdConfirm {
                version_major: 1,
                version_minor: 0x000C,
                client_id: 0x1234_5678,
            }))
            .unwrap();
        assert!(!handler.ready(), "capabilities not exchanged yet");
        handler.process(&server_capability()).unwrap();
        assert!(handler.ready(), "handshake finished");
    }

    #[test]
    fn server_announce_is_answered_with_client_id_confirm_and_name() {
        let scratch = Scratch::new();
        let mut handler = Rdpdr::new(drive(&scratch));
        let replies = handler.process(&server_announce()).unwrap();
        assert_eq!(replies.len(), 2);

        let confirm = bytes(&replies[0]);
        let mut expected = Vec::new();
        expected.extend_from_slice(&rdpdr::COMPONENT_CORE.to_le_bytes());
        expected.extend_from_slice(&rdpdr::PKT_CLIENT_ID_CONFIRM.to_le_bytes());
        expected.extend_from_slice(&1u16.to_le_bytes());
        expected.extend_from_slice(&0x000Cu16.to_le_bytes());
        expected.extend_from_slice(&0x1234_5678u32.to_le_bytes());
        assert_eq!(confirm, expected);

        let name = bytes(&replies[1]);
        assert_eq!(name[2..4], rdpdr::PKT_CLIENT_NAME.to_le_bytes());
        assert_eq!(u32::from_le_bytes([name[4], name[5], name[6], name[7]]), 1);
        assert_eq!(
            u32::from_le_bytes([name[8], name[9], name[10], name[11]]),
            0
        );
        let len = u32::from_le_bytes([name[12], name[13], name[14], name[15]]) as usize;
        assert_eq!(len, "ptsr".len() * 2 + 2);
        assert_eq!(
            &name[16..],
            "ptsr\0"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<u8>>()
        );
    }

    #[test]
    fn paired_printer_requires_its_own_capability_and_confirmation() {
        struct Sink;
        impl super::super::PrintSink for Sink {
            fn accept(&mut self, _: &[u8]) -> bool {
                panic!("no completed print job")
            }
        }
        let scratch = Scratch::new();
        let path = scratch.0.join("read.txt");
        fs::write(&path, b"sample").unwrap();
        let file = Drive::single_file(path.canonicalize().unwrap(), "P:").unwrap();
        let mut channel = Rdpdr::printer_with_drive(Box::new(Sink), Some(file));
        let mut caps = server_capability();
        caps[4] = 2;
        caps.extend_from_slice(&[2, 0, 8, 0, 1, 0, 0, 0]);
        let create = create_request("", GENERIC_WRITE, FILE_OPEN);
        for round in 0..2 {
            channel.process(&server_announce()).unwrap();
            channel.process(&confirm_id()).unwrap();
            assert!(channel.process(&server_capability()).unwrap().is_empty());
            assert!(!channel.ready());
            let replies = channel.process(&caps).unwrap();
            assert_eq!(replies.len(), 2);
            let response = bytes(&replies[0]);
            assert_eq!(response[4..6], 3u16.to_le_bytes());
            assert_eq!(response[28..32], IO_CODE_1.to_le_bytes());
            assert_eq!(
                &response[52..],
                &[4, 0, 8, 0, 2, 0, 0, 0, 2, 0, 8, 0, 1, 0, 0, 0]
            );
            let list = rdpdr::decode(&bytes(&replies[1])).unwrap();
            assert_eq!(
                list,
                Pdu::DeviceListAnnounceRequest {
                    devices: vec![channel.drive().unwrap().announce(), printer::announce()]
                }
            );
            assert_eq!(channel.process(&caps).unwrap().len(), 1);
            let confirm = |device_id| {
                rdpdr::encode(&Pdu::DeviceReply {
                    device_id,
                    result_code: 0,
                })
            };
            channel.process(&confirm(1)).unwrap();
            let open = |channel: &mut Rdpdr| {
                let result =
                    channel.io_request(printer::DEVICE, 0, 17, rdpdr::IRP_CREATE, 0, &create);
                let (device, completion_id, status, _) = completion(&result);
                assert_eq!((device, completion_id), (printer::DEVICE, 17));
                status
            };
            // A drive reply cannot confirm the printer, even after a restart.
            assert_eq!(open(&mut channel), STATUS_INVALID_HANDLE);
            channel.process(&confirm(printer::DEVICE)).unwrap();
            if round == 1 {
                assert_eq!(open(&mut channel), STATUS_SUCCESS);
            }
        }
    }

    #[test]
    fn capability_request_is_answered_with_general_and_drive_capsets() {
        let scratch = Scratch::new();
        let mut handler = Rdpdr::new(drive(&scratch));
        handler.process(&server_announce()).unwrap();
        // Порядок сервера: Client ID Confirm → набор возможностей. Только после
        // обоих событий уходит список устройств (`rdpdr_main.c:1756`).
        handler
            .process(&rdpdr::encode(&Pdu::ClientIdConfirm {
                version_major: 1,
                version_minor: 0x000C,
                client_id: 0x1234_5678,
            }))
            .unwrap();
        let replies = handler.process(&server_capability()).unwrap();
        // Сервер не объявил USER_LOGGEDON — значит, его не будет: устройство
        // объявляется сразу после обмена возможностями, как для RDP 5.1
        // (rdpdr_main.c:1422-1431).
        assert_eq!(replies.len(), 2);
        assert_eq!(handler.state(), "ready");
        let caps = bytes(&replies[0]);
        assert_eq!(caps[0..2], rdpdr::COMPONENT_CORE.to_le_bytes());
        assert_eq!(caps[2..4], PKT_CLIENT_CAPABILITY.to_le_bytes());
        assert_eq!(u16::from_le_bytes([caps[4], caps[5]]), 2, "два набора");
        assert_eq!(u16::from_le_bytes([caps[6], caps[7]]), 0, "pad");
        // Общий набор: тип 1, длина 44, версия 2.
        assert_eq!(u16::from_le_bytes([caps[8], caps[9]]), CAP_GENERAL_TYPE);
        assert_eq!(
            u16::from_le_bytes([caps[10], caps[11]]),
            CAPSET_HEADER_LEN + GENERAL_CAPSET_BODY
        );
        assert_eq!(
            u32::from_le_bytes([caps[12], caps[13], caps[14], caps[15]]),
            2
        );
        // Смещения тела общего набора: osType 16, osVersion 20, major 24,
        // minor 26, ioCode1 28, ioCode2 32, extendedPDU 36.
        assert_eq!(
            u32::from_le_bytes([caps[36], caps[37], caps[38], caps[39]]),
            EXTENDED_PDU,
            "клиент объявляет, что понимает PAKID_CORE_USER_LOGGEDON"
        );
        // Дисковый набор идёт последним: 8 байт заголовка без тела.
        assert_eq!(
            caps.len(),
            8 + usize::from(CAPSET_HEADER_LEN + GENERAL_CAPSET_BODY) + 8
        );
        let drive_cap = &caps[caps.len() - 8..];
        assert_eq!(
            u16::from_le_bytes([drive_cap[0], drive_cap[1]]),
            CAP_DRIVE_TYPE
        );
        assert_eq!(u16::from_le_bytes([drive_cap[2], drive_cap[3]]), 8);
        assert_eq!(
            u32::from_le_bytes([drive_cap[4], drive_cap[5], drive_cap[6], drive_cap[7]]),
            DRIVE_CAPABILITY_VERSION_02
        );
    }

    /// Сервер вправе прислать набор возможностей раньше своего Client ID
    /// Confirm; FreeRDP объявляет устройство только при `haveClientId` И
    /// `haveServerCaps` (`rdpdr_main.c:1756`), поэтому до подтверждения список
    /// устройств уходить не должен.
    #[test]
    fn capabilities_before_client_id_confirm_do_not_announce_the_device() {
        let scratch = Scratch::new();
        let mut handler = Rdpdr::new(drive(&scratch));
        handler.process(&server_announce()).unwrap();
        let replies = handler.process(&server_capability()).unwrap();
        assert_eq!(replies.len(), 1, "только наборы возможностей клиента");
        assert_eq!(
            bytes(&replies[0])[2..4],
            PKT_CLIENT_CAPABILITY.to_le_bytes()
        );
        assert_ne!(handler.state(), "ready", "без Client ID Confirm не готово");
        let confirm = rdpdr::encode(&Pdu::ClientIdConfirm {
            version_major: 1,
            version_minor: 0x000C,
            client_id: 0x1234_5678,
        });
        let replies = handler.process(&confirm).unwrap();
        assert_eq!(replies.len(), 1, "после подтверждения уходит устройство");
        assert_eq!(
            bytes(&replies[0])[2..4],
            rdpdr::PKT_DEVICE_LIST_ANNOUNCE.to_le_bytes()
        );
        assert_eq!(handler.state(), "ready");
        let again = handler.process(&confirm).unwrap();
        assert!(again.is_empty(), "устройство объявляется один раз");
    }

    /// `PAKID_CORE_USER_LOGGEDON` до набора возможностей сервера — не повод
    /// объявлять устройство: FreeRDP в этом случае пишет `Wrong state` и
    /// ничего не отправляет (`rdpdr_main.c:1862-1869`).
    #[test]
    fn user_logged_on_without_server_capabilities_is_ignored() {
        let scratch = Scratch::new();
        let mut handler = Rdpdr::new(drive(&scratch));
        handler.process(&server_announce()).unwrap();
        let replies = handler.process(&rdpdr::encode(&Pdu::UserLoggedOn)).unwrap();
        assert!(
            replies.is_empty(),
            "без набора возможностей сервера вход не объявляет диск"
        );
        assert_ne!(handler.state(), "ready");
    }

    /// Сервер, объявивший `RDPDR_USER_LOGGEDON_PDU`, пришлёт вход — и до него
    /// устройство не объявляется: Windows ждёт список после входа.
    #[test]
    fn a_server_that_announces_user_logged_on_gets_the_device_after_logon() {
        let scratch = Scratch::new();
        let mut handler = Rdpdr::new(drive(&scratch));
        handler.process(&server_announce()).unwrap();
        handler
            .process(&rdpdr::encode(&Pdu::ClientIdConfirm {
                version_major: 1,
                version_minor: 0x000C,
                client_id: 0x1234_5678,
            }))
            .unwrap();
        let replies = handler
            .process(&server_capability_with(EXTENDED_PDU))
            .unwrap();
        assert_eq!(replies.len(), 1, "до входа устройство не объявляется");
        assert_eq!(handler.state(), "wait-capabilities");
        let replies = handler.process(&rdpdr::encode(&Pdu::UserLoggedOn)).unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(
            bytes(&replies[0])[2..4],
            rdpdr::PKT_DEVICE_LIST_ANNOUNCE.to_le_bytes(),
            "после входа уходит именно объявление устройства"
        );
        assert_eq!(handler.state(), "ready");
    }

    fn confirm_id() -> Vec<u8> {
        rdpdr::encode(&Pdu::ClientIdConfirm {
            version_major: 1,
            version_minor: 0x000C,
            client_id: 0x1234_5678,
        })
    }

    #[test]
    fn negotiated_logon_survives_repeated_confirm_in_both_orders() {
        let scratch = Scratch::new();
        let mut channel = Rdpdr::new(drive(&scratch));
        let logon = rdpdr::encode(&Pdu::UserLoggedOn);
        for confirm_first in [false, true] {
            channel.process(&server_announce()).unwrap();
            assert!(channel.process(&logon).unwrap().is_empty());
            if confirm_first {
                assert!(channel.process(&confirm_id()).unwrap().is_empty());
            }
            let caps = channel
                .process(&server_capability_with(EXTENDED_PDU))
                .unwrap();
            assert_eq!(caps.len(), 1);
            assert_eq!(bytes(&caps[0])[2..4], PKT_CLIENT_CAPABILITY.to_le_bytes());
            for _ in 0..2 {
                assert!(channel.process(&confirm_id()).unwrap().is_empty());
                assert_eq!(channel.state(), "wait-capabilities");
            }
            // A duplicate capability packet cannot cancel the negotiated wait.
            assert_eq!(channel.process(&server_capability()).unwrap().len(), 1);
            assert!(!channel.ready());
            let replies = channel.process(&logon).unwrap();
            assert_eq!(replies.len(), 1);
            assert_eq!(
                bytes(&replies[0])[2..4],
                rdpdr::PKT_DEVICE_LIST_ANNOUNCE.to_le_bytes()
            );
            assert!(channel.ready());
            assert!(channel.process(&logon).unwrap().is_empty());
            assert!(channel.process(&confirm_id()).unwrap().is_empty());
        }
        channel.process(&server_announce()).unwrap();
        channel
            .process(&server_capability_with(EXTENDED_PDU))
            .unwrap();
        channel.process(&server_announce()).unwrap();
        assert!(channel.process(&confirm_id()).unwrap().is_empty());
        assert_eq!(channel.process(&server_capability()).unwrap().len(), 2);
        assert!(channel.ready());
    }

    #[test]
    fn capability_framing_invalid_list_is_not_a_legacy_server() {
        let scratch = Scratch::new();
        let mut channel = Rdpdr::new(drive(&scratch));
        channel.process(&server_announce()).unwrap();
        channel.process(&confirm_id()).unwrap();
        let caps = server_capability();
        for end in 4..caps.len() {
            assert!(
                channel.process(&caps[..end]).unwrap().is_empty(),
                "prefix {end}"
            );
            assert!(!channel.ready());
        }
        let login = rdpdr::encode(&Pdu::UserLoggedOn);
        assert!(channel.process(&login).unwrap().is_empty());
        assert_eq!(
            channel
                .process(&server_capability_with(EXTENDED_PDU))
                .unwrap()
                .len(),
            1
        );
        assert!(!channel.ready());
        assert_eq!(channel.process(&login).unwrap().len(), 1);
        assert!(channel.ready());
    }

    #[test]
    fn capability_framing_validates_all_sets_before_announcement() {
        let scratch = Scratch::new();
        let caps = server_capability();
        let general = &caps[8..];
        let other = &[0xff, 0xff, 8, 0, 1, 0, 0, 0];
        let packet = |count: u8, sets: &[&[u8]]| {
            let mut out = caps[..8].to_vec();
            out[4] = count;
            out.extend(sets.concat());
            out
        };
        let mut short = general[..40].to_vec();
        short[2] = 40;
        let mut legacy = short.clone();
        legacy[4] = 1;
        let mut old = Rdpdr::new(drive(&scratch));
        old.process(&server_announce()).unwrap();
        old.process(&confirm_id()).unwrap();
        assert_eq!(old.process(&packet(1, &[&legacy])).unwrap().len(), 2);
        assert!(old.ready());
        for bad in [
            packet(0, &[]),
            packet(1, &[other]),
            packet(2, &[general]),
            packet(2, &[general, general]),
            packet(1, &[general, other]),
            packet(2, &[general, &other[..7]]),
            packet(2, &[general, &[0; 8]]),
            packet(2, &[&short, other]),
        ] {
            let mut channel = Rdpdr::new(drive(&scratch));
            channel.process(&server_announce()).unwrap();
            assert!(channel.process(&bad).unwrap().is_empty());
            assert!(channel.process(&confirm_id()).unwrap().is_empty());
            assert!(!channel.ready());
            let valid = packet(3, &[other, general, other]);
            assert_eq!(channel.process(&valid).unwrap().len(), 2);
            assert!(channel.ready());
        }
    }

    #[test]
    fn negotiated_logon_requires_announce_but_can_precede_confirm() {
        let scratch = Scratch::new();
        let mut channel = Rdpdr::new(drive(&scratch));
        let caps = server_capability_with(EXTENDED_PDU);
        let login = rdpdr::encode(&Pdu::UserLoggedOn);
        for packet in [&confirm_id(), &caps, &login] {
            assert!(channel.process(packet).unwrap().is_empty());
            assert_eq!(channel.state(), "wait-announce");
        }
        channel.process(&server_announce()).unwrap();
        assert_eq!(channel.process(&caps).unwrap().len(), 1);
        assert!(channel.process(&login).unwrap().is_empty());
        assert!(!channel.ready());
        assert_eq!(channel.process(&confirm_id()).unwrap().len(), 1);
        assert!(channel.ready());
    }

    #[test]
    fn negotiated_logon_blocks_file_open_until_announcement_and_after_restart() {
        let scratch = Scratch::new();
        std::fs::write(scratch.0.join("demo"), b"ok").unwrap();
        let mut channel = Rdpdr::new(drive(&scratch));
        let open = irp(
            rdpdr::IRP_CREATE,
            0,
            7,
            &create_request("\\demo", GENERIC_READ, FILE_OPEN),
        );
        let denied = |channel: &mut Rdpdr| {
            let replies = channel.process(&open).unwrap();
            assert_eq!(replies.len(), 1);
            let (device, id, status, payload) = completion(&bytes(&replies[0]));
            assert_eq!((device, id, status), (1, 7, STATUS_INVALID_HANDLE));
            assert_eq!(payload, [0; 5]);
            assert_eq!(channel.drive().unwrap().open_files(), 0);
        };
        denied(&mut channel);
        channel.process(&server_announce()).unwrap();
        channel.process(&confirm_id()).unwrap();
        channel
            .process(&server_capability_with(EXTENDED_PDU))
            .unwrap();
        denied(&mut channel);
        channel.process(&rdpdr::encode(&Pdu::UserLoggedOn)).unwrap();
        assert_eq!(
            completion(&bytes(&channel.process(&open).unwrap()[0])).2,
            STATUS_SUCCESS
        );
        assert_eq!(channel.drive().unwrap().open_files(), 1);
        channel.process(&server_announce()).unwrap();
        denied(&mut channel);
    }

    #[test]
    fn user_logged_on_announces_the_drive_with_a_fixed_eight_byte_name() {
        let scratch = Scratch::new();
        let mut handler = Rdpdr::new(drive(&scratch));
        handler.process(&server_announce()).unwrap();
        // Вход приходит после набора возможностей сервера: без него FreeRDP
        // считает состояние ошибочным и устройство не объявляет.
        handler
            .process(&rdpdr::encode(&Pdu::ClientIdConfirm {
                version_major: 1,
                version_minor: 0x000C,
                client_id: 0x1234_5678,
            }))
            .unwrap();
        handler
            .process(&server_capability_with(EXTENDED_PDU))
            .unwrap();
        let replies = handler.process(&rdpdr::encode(&Pdu::UserLoggedOn)).unwrap();
        assert_eq!(replies.len(), 1);
        let announce = bytes(&replies[0]);
        assert_eq!(
            announce[2..4],
            rdpdr::PKT_DEVICE_LIST_ANNOUNCE.to_le_bytes()
        );
        assert_eq!(
            u32::from_le_bytes([announce[4], announce[5], announce[6], announce[7]]),
            1
        );
        assert_eq!(
            u32::from_le_bytes([announce[8], announce[9], announce[10], announce[11]]),
            rdpdr::DTYP_FILESYSTEM
        );
        assert_eq!(
            u32::from_le_bytes([announce[12], announce[13], announce[14], announce[15]]),
            1
        );
        assert_eq!(&announce[16..24], b"P:\0\0\0\0\0\0");
        assert_eq!(
            u32::from_le_bytes([announce[24], announce[25], announce[26], announce[27]]),
            0,
            "диск без DeviceData"
        );
        assert_eq!(announce.len(), 28);
        assert_eq!(handler.state(), "ready");
    }

    #[test]
    fn create_read_returns_the_bytes_from_disk() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::write(scratch.0.join("probe.txt"), b"abcdef").unwrap();

        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            7,
            &create_request("\\probe.txt", GENERIC_READ, FILE_OPEN),
        );
        let replies = handler.process(&create).unwrap();
        assert_eq!(replies.len(), 1);
        let (device, completion_id, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!((device, completion_id, status), (1, 7, STATUS_SUCCESS));
        assert_eq!(payload.len(), 5, "FileId и Information");
        let file_id = created_file_id(&payload);
        assert_ne!(file_id, 0);

        let read = irp(rdpdr::IRP_READ, file_id, 8, &read_body(3, 2));
        let replies = handler.process(&read).unwrap();
        let (_, completion_id, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!((completion_id, status), (8, STATUS_SUCCESS));
        assert_eq!(
            u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]),
            3
        );
        assert_eq!(&payload[4..], b"cde");

        let close = irp(rdpdr::IRP_CLOSE, file_id, 9, &[]);
        let replies = handler.process(&close).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(
            (created_file_id(&payload), payload.len()),
            (file_id, 5),
            "ответ на закрытие: FileId и Information"
        );
        assert_eq!(handler.drive().unwrap().open_files(), 0);
    }

    /// Путь на проводе — строка UTF-16 с завершающим NUL, и `PathLength`
    /// включает этот NUL (MS-RDPEFS 2.2.3.1.1). Независимый сервер FreeRDP
    /// (`rdpdr_server_send_device_create_request`) присылает именно такую
    /// форму, поэтому канал обязан её принимать.
    #[test]
    fn a_nul_terminated_path_is_accepted() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::write(scratch.0.join("note.txt"), b"ok").unwrap();
        let mut utf16 = Vec::new();
        for unit in "\\note.txt".encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        utf16.extend_from_slice(&0u16.to_le_bytes());
        let body = rdpdr::encode_file_open(&FileOpenRequest {
            desired_access: GENERIC_READ,
            allocation_size: 0,
            file_attributes: 0x80,
            shared_access: 0x7,
            create_disposition: FILE_OPEN,
            create_options: 0,
            path: utf16,
        });
        let replies = handler
            .process(&irp(rdpdr::IRP_CREATE, 0, 11, &body))
            .unwrap();
        assert_eq!(replies.len(), 1);
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS, "завершающий NUL — не часть имени");
        assert_eq!(payload.len(), 5, "FileId и Information");
    }

    /// NUL внутри имени — не терминатор, а другой путь: такой запрос отклоняется.
    #[test]
    fn an_embedded_nul_is_refused() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::write(scratch.0.join("note.txt"), b"ok").unwrap();
        let mut utf16 = Vec::new();
        for unit in "\\no\0te.txt".encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        utf16.extend_from_slice(&0u16.to_le_bytes());
        let body = rdpdr::encode_file_open(&FileOpenRequest {
            desired_access: GENERIC_READ,
            allocation_size: 0,
            file_attributes: 0x80,
            shared_access: 0x7,
            create_disposition: FILE_OPEN,
            create_options: 0,
            path: utf16,
        });
        let replies = handler
            .process(&irp(rdpdr::IRP_CREATE, 0, 12, &body))
            .unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_INVALID_PARAMETER);
        assert_eq!(
            (created_file_id(&payload), payload.len()),
            (0, 5),
            "отказ несёт пять байт и пустой FileId"
        );
    }

    /// MS-RDPEFS 2.2.3.2.1: `DeviceCreateResponse` несёт FileId и Information
    /// всегда. Отказ с пустым телом FreeRDP-сервер считает испорченным кадром и
    /// рвёт канал (`rdpdr_server_drive_open_file_callback` требует пять байт),
    /// поэтому отказ сервера — тоже пять байт, с FileId 0.
    #[test]
    fn a_refused_open_still_carries_the_five_byte_response() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::write(scratch.0.join("secret.txt"), b"abc").unwrap();
        for (completion_id, body) in [
            (
                21,
                create_request("\\..\\escape.txt", GENERIC_READ, FILE_OPEN),
            ),
            (22, create_request("\\missing.txt", GENERIC_READ, FILE_OPEN)),
        ] {
            let replies = handler
                .process(&irp(rdpdr::IRP_CREATE, 0, completion_id, &body))
                .unwrap();
            let (_, _, status, payload) = completion(&bytes(&replies[0]));
            assert_ne!(status, STATUS_SUCCESS, "отказ {completion_id}");
            assert_eq!(
                (created_file_id(&payload), payload.len()),
                (0, 5),
                "отказ {completion_id}: пять байт и пустой FileId"
            );
        }
        assert_eq!(
            handler.drive().unwrap().open_files(),
            0,
            "отказы не заводят дескрипторов"
        );
    }

    /// Запрос чтения приходит с сервера, поэтому его длина — недоверенное
    /// число: без предела `vec![0u8; length]` выделял бы гигабайты по одному
    /// пакету. Отказ виден в статусе, предел не влияет на обычные чтения.
    #[test]
    fn a_read_larger_than_the_channel_bound_is_refused_before_allocating() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::write(scratch.0.join("small.bin"), b"abc").unwrap();

        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            21,
            &create_request("\\small.bin", GENERIC_READ, FILE_OPEN),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        let file_id = created_file_id(&payload);

        let oversized = irp(
            rdpdr::IRP_READ,
            file_id,
            22,
            &read_body(MAX_READ_BYTES as u32 + 1, 0),
        );
        let replies = handler.process(&oversized).unwrap();
        let (_, completion_id, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!((completion_id, status), (22, STATUS_INVALID_PARAMETER));
        assert_eq!(
            u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]),
            0,
            "отказ без данных"
        );

        let at_limit = irp(
            rdpdr::IRP_READ,
            file_id,
            23,
            &read_body(MAX_READ_BYTES as u32, 0),
        );
        let replies = handler.process(&at_limit).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(&payload[4..], b"abc", "предел не режет настоящие байты");
    }

    #[test]
    fn partial_write_counts_the_committed_prefix_even_on_failure() {
        struct Short {
            bytes: Vec<u8>,
            interrupted: bool,
            stop: Option<io::ErrorKind>,
        }
        impl Write for Short {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                if !self.bytes.is_empty() {
                    if !self.interrupted {
                        self.interrupted = true;
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    match self.stop {
                        Some(io::ErrorKind::WriteZero) => return Ok(0),
                        Some(err) => return Err(err.into()),
                        None => (),
                    }
                }
                let n = data.len().min(2);
                self.bytes.extend_from_slice(&data[..n]);
                Ok(n)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        for (stop, status, written) in [
            (
                Some(io::ErrorKind::PermissionDenied),
                STATUS_ACCESS_DENIED,
                2,
            ),
            (Some(io::ErrorKind::WriteZero), STATUS_UNSUCCESSFUL, 2),
            (None, STATUS_SUCCESS, 5),
        ] {
            let mut writer = Short {
                bytes: Vec::new(),
                interrupted: false,
                stop,
            };
            let result = Drive::write_counted(&mut writer, b"abcde");
            assert!(writer.interrupted);
            assert_eq!(writer.bytes, &b"abcde"[..written]);
            assert_eq!(result, (status, written));
        }
    }

    #[test]
    fn write_reaches_the_disk_and_reads_back() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::write(scratch.0.join("rw.bin"), b"0000").unwrap();

        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request("\\rw.bin", GENERIC_READ | GENERIC_WRITE, FILE_OPEN),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        let file_id = created_file_id(&payload);

        let write = irp(rdpdr::IRP_WRITE, file_id, 2, &write_body(b"XYZW", 0));
        let replies = handler.process(&write).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(
            u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]),
            4
        );
        // Эффект проверяется на диске, а не по ответу канала.
        assert_eq!(std::fs::read(scratch.0.join("rw.bin")).unwrap(), b"XYZW");

        // Запись по середине не должна дописывать в конец.
        let write = irp(rdpdr::IRP_WRITE, file_id, 3, &write_body(b"m", 2));
        handler.process(&write).unwrap();
        assert_eq!(std::fs::read(scratch.0.join("rw.bin")).unwrap(), b"XYmW");
    }

    /// MS-RDPEFS 2.2.3.2.4: `DeviceWriteResponse` — это Length, Padding и сами
    /// записанные байты. Независимый сервер FreeRDP
    /// (`rdpdr_server_drive_write_file_callback`) после пяти байт требует ещё
    /// `Length` байт и без них считает кадр испорченным: подтверждение записи
    /// до партнёра не доходило, хотя файл на диске менялся.
    #[test]
    fn a_write_response_echoes_the_bytes_the_peer_waits_for() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::write(scratch.0.join("echo.bin"), [0u8; 4]).unwrap();

        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request("\\echo.bin", GENERIC_READ | GENERIC_WRITE, FILE_OPEN),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        let file_id = created_file_id(&payload);

        let write = irp(rdpdr::IRP_WRITE, file_id, 2, &write_body(b"XYZW", 0));
        let replies = handler.process(&write).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(payload.len(), 9, "Length, Padding и записанные байты");
        assert_eq!(
            u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]),
            4
        );
        assert_eq!(payload[4], 0, "Padding");
        assert_eq!(&payload[5..], b"XYZW", "эхо записанных байт");

        // Отказ: пять байт с нулевой длиной — данных сервер не ждёт.
        let denied = irp(rdpdr::IRP_WRITE, 99, 3, &write_body(b"AB", 0));
        let replies = handler.process(&denied).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_INVALID_HANDLE);
        assert_eq!(
            (
                payload.len(),
                u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]])
            ),
            (5, 0),
            "отказ на запись: пять байт и пустые данные"
        );
    }

    /// Права совместного доступа с провода — часть контракта канала: пока
    /// дескриптор открыт, второй запрос обязан и спрашивать разрешение у
    /// первого, и сам объявлять, что он разрешает. Без этого два дескриптора
    /// на один файл усекали и перезаписывали байты друг под другом, а
    /// Windows на такой запрос отвечает `STATUS_SHARING_VIOLATION`.
    #[test]
    fn an_open_that_violates_the_share_mode_is_refused() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::write(scratch.0.join("shared.txt"), b"abc").unwrap();

        // Читатель разрешает читать другим, но запрещает запись.
        let reader = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request_sharing("\\shared.txt", GENERIC_READ, FILE_OPEN, FILE_SHARE_READ),
        );
        let replies = handler.process(&reader).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS, "первый читатель открывает файл");
        let reader_id = created_file_id(&payload);

        // Второй читатель законен: оба разрешают только чтение.
        let second = irp(
            rdpdr::IRP_CREATE,
            0,
            2,
            &create_request_sharing("\\shared.txt", GENERIC_READ, FILE_OPEN, FILE_SHARE_READ),
        );
        let replies = handler.process(&second).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS, "два читателя совместимы");
        let second_id = created_file_id(&payload);

        // Писатель отвергается: открытый читатель запись не разрешал.
        let writer = irp(
            rdpdr::IRP_CREATE,
            0,
            3,
            &create_request_sharing("\\shared.txt", GENERIC_READ | GENERIC_WRITE, FILE_OPEN, 0x7),
        );
        let replies = handler.process(&writer).unwrap();
        let (_, completion_id, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(
            (completion_id, status),
            (3, STATUS_SHARING_VIOLATION),
            "запись под открытым читателем запрещена"
        );
        assert_eq!(
            (created_file_id(&payload), payload.len()),
            (0, 5),
            "отказ не выдаёт номер дескриптора в теле ответа"
        );

        // Отказ не тронул ни живые дескрипторы, ни байты файла.
        assert_eq!(handler.drive().expect("drive").open_files(), 2);
        assert_eq!(std::fs::read(scratch.0.join("shared.txt")).unwrap(), b"abc");
        let read = irp(rdpdr::IRP_READ, reader_id, 4, &read_body(3, 0));
        let replies = handler.process(&read).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS, "читатель жив после отказа");
        assert_eq!(&payload[4..], b"abc");

        // Обратная сторона: новый дескриптор обязан разрешить доступ тому,
        // кто файл уже открыл. Монопольное открытие читателем не разрешено.
        let exclusive = irp(
            rdpdr::IRP_CREATE,
            0,
            5,
            &create_request_sharing("\\shared.txt", GENERIC_READ, FILE_OPEN, 0),
        );
        let replies = handler.process(&exclusive).unwrap();
        let (_, _, status, _) = completion(&bytes(&replies[0]));
        assert_eq!(
            status, STATUS_SHARING_VIOLATION,
            "новый режим обязан считаться с уже открытыми правами"
        );

        // Закрыли оба читателя — писатель проходит.
        for (file_id, completion_id) in [(reader_id, 6), (second_id, 7)] {
            let close = irp(rdpdr::IRP_CLOSE, file_id, completion_id, &[]);
            let replies = handler.process(&close).unwrap();
            let (_, _, status, _) = completion(&bytes(&replies[0]));
            assert_eq!(status, STATUS_SUCCESS);
        }
        assert_eq!(handler.drive().expect("drive").open_files(), 0);
        let replies = handler.process(&writer).unwrap();
        let (_, _, status, _) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS, "после закрытия запись разрешена");
        assert_eq!(std::fs::read(scratch.0.join("shared.txt")).unwrap(), b"abc");
    }

    #[test]
    fn stop_rdp_drive_denies_existing_and_new_reads_for_all_grants() {
        let scratch = Scratch::new();
        let root = scratch.0.canonicalize().unwrap();
        let path = root.join("one.txt");
        fs::write(&path, b"abc").unwrap();
        for drive in [
            Drive::new(root.clone(), "P:").unwrap(),
            Drive::read_only_folder(root.clone(), "P:").unwrap(),
            Drive::single_file(path.clone(), "P:").unwrap(),
        ] {
            let device = drive.device_id();
            let mut channel = Rdpdr::new(drive);
            negotiate(&mut channel);
            let open = create_request("\\one.txt", GENERIC_READ, FILE_OPEN);
            let mut request = |op, file, id, body: &[u8]| {
                let replies = channel.process(&irp(op, file, id, body)).unwrap();
                completion(&bytes(&replies[0]))
            };
            let (_, _, status, data) = request(rdpdr::IRP_CREATE, 0, 1, &open);
            assert_eq!(status, STATUS_SUCCESS);
            let file = created_file_id(&data);
            let read = read_body(3, 0);
            assert_eq!(&request(rdpdr::IRP_READ, file, 2, &read).3[4..], b"abc");
            channel.stop_drive();
            assert!(channel.drive().is_none());
            for (op, handle, id, body, len) in [
                (rdpdr::IRP_READ, file, 3, read, 4),
                (rdpdr::IRP_WRITE, file, 4, write_body(b"XYZ", 0), 5),
                (rdpdr::IRP_CREATE, 0, 5, open, 5),
            ] {
                let replies = channel.process(&irp(op, handle, id, &body)).unwrap();
                assert_eq!(
                    completion(&bytes(&replies[0])),
                    (device, id, STATUS_INVALID_HANDLE, vec![0; len])
                );
            }
            assert_eq!(fs::read(&path).unwrap(), b"abc");
        }
    }

    /// Повторное объявление канала — новый сеанс диска: номера дескрипторов,
    /// выданные клиенту до него, больше не существуют, и файлы за ними должны
    /// быть закрыты, иначе диск держит открытым чужой файл, а запоздавший
    /// `read` по старому номеру обслуживается как живой. Счётчик переданного
    /// объёма принадлежит устройству и смену сеанса переживает: иначе
    /// переподключение удваивало бы предел.
    #[test]
    fn a_restarted_channel_forgets_every_open_handle() {
        let scratch = Scratch::new();
        let mut handler = budgeted_handler(&scratch, 5);
        std::fs::write(scratch.0.join("keep.bin"), b"abc").unwrap();

        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request("\\keep.bin", GENERIC_READ, FILE_OPEN),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        let file_id = created_file_id(&payload);
        assert_eq!(handler.drive().expect("drive").open_files(), 1);

        let read = irp(rdpdr::IRP_READ, file_id, 2, &read_body(3, 0));
        let replies = handler.process(&read).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS, "до перезапуска дескриптор жив");
        assert_eq!(&payload[4..], b"abc");
        assert_eq!(
            handler.drive().expect("drive").budget_remaining(),
            Some(2),
            "три байта списаны за сеанс"
        );

        // Complete the new handshake so the stale read reaches the handle table.
        negotiate(&mut handler);
        let drive = handler.drive().expect("drive");
        assert_eq!(
            drive.open_files(),
            0,
            "перезапуск канала закрывает все дескрипторы"
        );
        assert_eq!(
            drive.budget_remaining(),
            Some(2),
            "счётчик объёма принадлежит устройству, а не сеансу"
        );

        let stale = irp(rdpdr::IRP_READ, file_id, 3, &read_body(1, 0));
        let replies = handler.process(&stale).unwrap();
        let (_, _, status, _) = completion(&bytes(&replies[0]));
        assert_eq!(
            status, STATUS_INVALID_HANDLE,
            "номер старого сеанса больше не обслуживается"
        );
        assert_eq!(
            handler.drive().expect("drive").budget_remaining(),
            Some(2),
            "отказ по старому номеру не тратит предел"
        );
    }

    #[test]
    fn a_read_on_a_write_only_handle_is_refused() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::write(scratch.0.join("wo.bin"), b"secret").unwrap();

        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request("\\wo.bin", GENERIC_WRITE, FILE_OPEN),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        let file_id = created_file_id(&payload);

        let read = irp(rdpdr::IRP_READ, file_id, 2, &read_body(6, 0));
        let replies = handler.process(&read).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(
            status, STATUS_ACCESS_DENIED,
            "дескриптор открыт только на запись: чтение должно быть отвергнуто"
        );
        assert_eq!(payload.len(), 4, "ответ несёт счётчик прочитанных байт");
        assert_eq!(
            u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]),
            0,
            "при отказе байты файла не уходят"
        );
    }

    #[test]
    fn a_write_on_a_read_only_handle_is_refused_and_bytes_stay() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::write(scratch.0.join("ro.bin"), b"keep").unwrap();

        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request("\\ro.bin", GENERIC_READ, FILE_OPEN),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        let file_id = created_file_id(&payload);

        let write = irp(rdpdr::IRP_WRITE, file_id, 2, &write_body(b"X", 0));
        let replies = handler.process(&write).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(
            status, STATUS_ACCESS_DENIED,
            "дескриптор открыт только на чтение: запись должна быть отвергнута"
        );
        assert_eq!(payload.len(), 5, "ответ несёт счётчик принятых байт");
        assert_eq!(
            u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]),
            0
        );
        assert_eq!(
            std::fs::read(scratch.0.join("ro.bin")).unwrap(),
            b"keep",
            "байты файла не изменились"
        );
    }

    #[test]
    fn a_path_outside_the_root_is_refused_and_nothing_is_created() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        let outside = scratch.0.parent().unwrap().join("ptsr-escape.txt");
        let _ = std::fs::remove_file(&outside);

        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request("\\..\\ptsr-escape.txt", GENERIC_WRITE, FILE_CREATE),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_ACCESS_DENIED);
        assert_eq!(
            (created_file_id(&payload), payload.len()),
            (0, 5),
            "отказ вне корня — пять байт и пустой FileId"
        );
        assert!(!outside.exists(), "файл вне корня не создан");

        // Буква диска и абсолютный путь — тот же отказ.
        let absolute = irp(
            rdpdr::IRP_CREATE,
            0,
            2,
            &create_request("C:\\Windows\\win.ini", GENERIC_READ, FILE_OPEN),
        );
        let replies = handler.process(&absolute).unwrap();
        let (_, _, status, _) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_ACCESS_DENIED);
    }

    #[test]
    fn opening_a_missing_file_is_refused_without_creating_it() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request("\\no-such.txt", GENERIC_READ, FILE_OPEN),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, _) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_OBJECT_NAME_NOT_FOUND);
        assert!(!scratch.0.join("no-such.txt").exists());
    }

    #[test]
    fn creating_an_existing_file_is_a_collision_not_a_truncation() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::write(scratch.0.join("keep.txt"), b"keep").unwrap();
        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request("\\keep.txt", GENERIC_WRITE, FILE_CREATE),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, _) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_OBJECT_NAME_COLLISION);
        assert_eq!(std::fs::read(scratch.0.join("keep.txt")).unwrap(), b"keep");
    }

    #[test]
    fn file_open_if_creates_a_missing_file_and_does_not_touch_an_existing_one() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);

        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request("\\new.txt", GENERIC_WRITE, FILE_OPEN_IF),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS, "отсутствующий файл создаётся");
        assert_eq!(payload[4], FILE_CREATED, "ответ сообщает о создании");
        assert_eq!(std::fs::read(scratch.0.join("new.txt")).unwrap(), b"");

        // Отрицательный контроль: существующий файл открывается как есть.
        std::fs::write(scratch.0.join("new.txt"), b"keep").unwrap();
        let again = irp(
            rdpdr::IRP_CREATE,
            0,
            2,
            &create_request("\\new.txt", GENERIC_WRITE, FILE_OPEN_IF),
        );
        let replies = handler.process(&again).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(payload[4], FILE_OPENED);
        assert_eq!(
            std::fs::read(scratch.0.join("new.txt")).unwrap(),
            b"keep",
            "открытие существующего файла не усекает его"
        );
    }

    #[test]
    fn file_overwrite_if_creates_then_truncates_by_the_planned_disposition() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);

        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request("\\ovr.txt", GENERIC_WRITE, FILE_OVERWRITE_IF),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(payload[4], FILE_CREATED, "нет файла — создаём");

        std::fs::write(scratch.0.join("ovr.txt"), b"stale-tail").unwrap();
        let again = irp(
            rdpdr::IRP_CREATE,
            0,
            2,
            &create_request("\\ovr.txt", GENERIC_WRITE, FILE_OVERWRITE_IF),
        );
        let replies = handler.process(&again).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(payload[4], FILE_OVERWRITTEN, "файл был — перезаписываем");
        assert_eq!(
            std::fs::read(scratch.0.join("ovr.txt")).unwrap(),
            b"",
            "перезапись усекает хвост старой версии"
        );
    }

    #[test]
    fn a_name_taken_before_the_request_is_never_clobbered_by_create() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        // Файл создан другим процессом между прошлым запросом и этим: проверка
        // существования в канале не должна стать разрешением на усечение.
        std::fs::write(scratch.0.join("raced.txt"), b"first-writer").unwrap();
        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request("\\raced.txt", GENERIC_WRITE, FILE_CREATE),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_OBJECT_NAME_COLLISION);
        assert_eq!(created_file_id(&payload), 0, "дескриптор не выдан");
        assert_eq!(
            std::fs::read(scratch.0.join("raced.txt")).unwrap(),
            b"first-writer",
            "байты первого писателя целы"
        );
    }

    #[test]
    fn read_past_the_end_returns_no_bytes_and_no_error() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::write(scratch.0.join("short.txt"), b"ab").unwrap();
        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request("\\short.txt", GENERIC_READ, FILE_OPEN),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, _, payload) = completion(&bytes(&replies[0]));
        let file_id = created_file_id(&payload);

        let read = irp(rdpdr::IRP_READ, file_id, 2, &read_body(16, 4096));
        let replies = handler.process(&read).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(
            u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]),
            0
        );
        assert_eq!(payload.len(), 4);
    }

    #[test]
    fn a_read_bigger_than_the_remaining_budget_is_refused_whole() {
        let scratch = Scratch::new();
        let mut handler = budgeted_handler(&scratch, 8);
        std::fs::write(scratch.0.join("sixteen.bin"), b"0123456789abcdef").unwrap();
        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request("\\sixteen.bin", GENERIC_READ, FILE_OPEN),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        let file_id = created_file_id(&payload);

        // Ровно остаток предела — разрешено, байты доходят.
        let read = irp(rdpdr::IRP_READ, file_id, 2, &read_body(4, 0));
        let replies = handler.process(&read).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(&payload[4..], b"0123");

        // Четыре из восьми уже прошли: шесть при остатке четыре — отказ целиком.
        // Короткий ответ клиент прочитал бы как конец файла и молча получил
        // обрезанную копию.
        let read = irp(rdpdr::IRP_READ, file_id, 3, &read_body(6, 4));
        let replies = handler.process(&read).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_QUOTA_EXCEEDED);
        assert_eq!(payload.len(), 4, "тело отказа — только счётчик байт");
        assert_eq!(
            u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]),
            0,
            "частичного тела при отказе нет"
        );

        // Отказ ничего не тратит: остаток по-прежнему четыре.
        let read = irp(rdpdr::IRP_READ, file_id, 4, &read_body(4, 4));
        let replies = handler.process(&read).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(&payload[4..], b"4567");

        // Нулевое чтение не превышает исчерпанный предел.
        let read = irp(rdpdr::IRP_READ, file_id, 5, &read_body(0, 8));
        let replies = handler.process(&read).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(payload.len(), 4);

        // Счётчик живёт на устройстве: закрытие и повторное открытие его не
        // сбрасывают, иначе предел обходился бы переоткрытием файла.
        let close = irp(rdpdr::IRP_CLOSE, file_id, 6, &[]);
        handler.process(&close).unwrap();
        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            7,
            &create_request("\\sixteen.bin", GENERIC_READ, FILE_OPEN),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        let file_id = created_file_id(&payload);
        let read = irp(rdpdr::IRP_READ, file_id, 8, &read_body(1, 0));
        let replies = handler.process(&read).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(
            status, STATUS_QUOTA_EXCEEDED,
            "переоткрытие не возвращает предел"
        );
        assert_eq!(
            u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]),
            0
        );
    }

    #[test]
    fn interrupted_read_keeps_the_prefix_but_does_not_hide_other_errors() {
        struct Reader(u8, io::ErrorKind);
        impl Read for Reader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.0 += 1;
                match self.0 {
                    1 | 3 => {
                        buf[0] = self.0;
                        Ok(1)
                    }
                    2 => Err(self.1.into()),
                    4 => Ok(0),
                    _ => panic!("read past EOF"),
                }
            }
        }
        let mut data = [0; 4];
        let mut reader = Reader(0, io::ErrorKind::PermissionDenied);
        assert_eq!(
            Drive::read_until_eof(&mut reader, &mut data)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(reader.0, 2);
        let mut reader = Reader(0, io::ErrorKind::Interrupted);
        let len = Drive::read_until_eof(&mut reader, &mut data).unwrap();
        assert_eq!(&data[..len], &[1, 3]);
        assert_eq!(reader.0, 4);
    }

    #[test]
    fn device_quota_counts_short_reads_across_files_and_directions() {
        let scratch = Scratch::new();
        let mut handler = budgeted_handler(&scratch, 5);
        let second = scratch.0.join("b.bin");
        std::fs::write(scratch.0.join("a.bin"), b"ab").unwrap();
        std::fs::write(&second, b"0000").unwrap();
        let mut request = |major, file, seq, body: &[u8], expected| {
            let replies = handler.process(&irp(major, file, seq, body)).unwrap();
            assert_eq!(replies.len(), 1);
            let (_, id, status, payload) = completion(&bytes(&replies[0]));
            assert_eq!((id, status), (seq, expected));
            payload
        };
        let mut open = |path: &str, seq| {
            let body = create_request(path, GENERIC_READ | GENERIC_WRITE, FILE_OPEN);
            created_file_id(&request(rdpdr::IRP_CREATE, 0, seq, &body, STATUS_SUCCESS))
        };
        let a = open("\\a.bin", 1);
        let b = open("\\b.bin", 2);
        assert_ne!(a, b);
        let read = request(rdpdr::IRP_READ, a, 3, &read_body(4, 0), STATUS_SUCCESS);
        assert_eq!(read, b"\x02\0\0\0ab");
        let refused = request(
            rdpdr::IRP_WRITE,
            b,
            4,
            &write_body(b"abcd", 0),
            STATUS_QUOTA_EXCEEDED,
        );
        assert_eq!(&refused[..4], &[0; 4]);
        assert_eq!(std::fs::read(&second).unwrap(), b"0000");
        let written = request(
            rdpdr::IRP_WRITE,
            b,
            5,
            &write_body(b"abc", 0),
            STATUS_SUCCESS,
        );
        assert_eq!(&written[..4], &3u32.to_le_bytes());
        assert_eq!(std::fs::read(&second).unwrap(), b"abc0");
        let refused = request(
            rdpdr::IRP_READ,
            a,
            6,
            &read_body(1, 0),
            STATUS_QUOTA_EXCEEDED,
        );
        assert_eq!(refused, [0; 4]);
    }

    #[test]
    fn a_write_bigger_than_the_remaining_budget_accepts_no_byte() {
        let scratch = Scratch::new();
        let mut handler = budgeted_handler(&scratch, 4);
        std::fs::write(scratch.0.join("q.bin"), b"").unwrap();
        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request("\\q.bin", GENERIC_READ | GENERIC_WRITE, FILE_OPEN),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        let file_id = created_file_id(&payload);

        let write = irp(rdpdr::IRP_WRITE, file_id, 2, &write_body(b"abcd", 0));
        let replies = handler.process(&write).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(
            u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]),
            4
        );
        assert_eq!(std::fs::read(scratch.0.join("q.bin")).unwrap(), b"abcd");

        // Остаток ноль: пятый байт отвергается до диска, файл не меняется.
        let write = irp(rdpdr::IRP_WRITE, file_id, 3, &write_body(b"e", 4));
        let replies = handler.process(&write).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_QUOTA_EXCEEDED);
        assert_eq!(
            u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]),
            0,
            "при отказе не принято ни байта"
        );
        assert_eq!(
            std::fs::read(scratch.0.join("q.bin")).unwrap(),
            b"abcd",
            "отказ по пределу не дописывает хвост"
        );

        // Пустая запись предела не превышает.
        let write = irp(rdpdr::IRP_WRITE, file_id, 4, &write_body(b"", 4));
        let replies = handler.process(&write).unwrap();
        let (_, _, status, _) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
    }

    #[test]
    fn a_drive_without_a_budget_never_refuses_for_size() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::write(scratch.0.join("free.bin"), b"0123456789abcdef").unwrap();
        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request("\\free.bin", GENERIC_READ, FILE_OPEN),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        let file_id = created_file_id(&payload);
        let read = irp(rdpdr::IRP_READ, file_id, 2, &read_body(16, 0));
        let replies = handler.process(&read).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(
            status, STATUS_SUCCESS,
            "без заданного предела канал не отказывает по объёму"
        );
        assert_eq!(&payload[4..], b"0123456789abcdef");
    }

    #[test]
    fn unknown_file_id_is_refused_without_panicking() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        let read = irp(rdpdr::IRP_READ, 99, 1, &read_body(4, 0));
        let replies = handler.process(&read).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_INVALID_HANDLE);
        assert_eq!(
            u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]),
            0,
            "длина прочитанного — ноль"
        );

        let close = irp(rdpdr::IRP_CLOSE, 99, 2, &[]);
        let replies = handler.process(&close).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_INVALID_HANDLE);
        assert_eq!(
            (created_file_id(&payload), payload.len()),
            (99, 5),
            "отказ на закрытие тоже пять байт"
        );
    }

    #[test]
    fn unannounced_irp_is_refused() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        // DEVICE_CONTROL мы не объявляли — ответ обязан быть отказом, а не пустотой.
        let control = irp(rdpdr::IRP_DEVICE_CONTROL, 1, 3, &[0u8; 8]);
        let replies = handler.process(&control).unwrap();
        assert_eq!(replies.len(), 1);
        let (_, _, status, _) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_UNSUCCESSFUL);
    }

    #[test]
    fn a_broken_pdu_does_not_break_the_channel() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        assert!(handler.process(&[0x72, 0x44]).unwrap().is_empty());
        assert!(handler.process(&[]).unwrap().is_empty());
        // После мусора рукопожатие всё ещё работает.
        assert_eq!(handler.process(&server_announce()).unwrap().len(), 2);
    }

    #[test]
    fn debug_does_not_print_the_root_path() {
        let scratch = Scratch::new();
        let handler = handler(&scratch);
        let printed = format!("{handler:?}");
        assert!(
            !printed.contains(&scratch.0.display().to_string()),
            "{printed}"
        );
        assert!(printed.contains("ready") || printed.contains("wait-announce"));
    }

    #[test]
    fn dos_name_must_be_a_letter_and_a_colon() {
        let scratch = Scratch::new();
        assert!(matches!(
            Drive::new(&scratch.0, "P"),
            Err(ConfigError::BadDosName)
        ));
        assert!(matches!(
            Drive::new(&scratch.0, "PP:"),
            Err(ConfigError::BadDosName)
        ));
        assert!(matches!(
            Drive::new(&scratch.0, "p:"),
            Err(ConfigError::BadDosName)
        ));
        assert!(Drive::new(&scratch.0, "Z:").is_ok());
    }

    #[test]
    fn missing_root_is_refused() {
        let scratch = Scratch::new();
        let absent = scratch.0.join("absent");
        assert!(matches!(
            Drive::new(&absent, "P:"),
            Err(ConfigError::MissingRoot(_))
        ));
    }

    /// Имя DOS-устройства внутри корня — не файл: `NUL`, `con.txt`, `COM1`
    /// открываются как устройство, а не как байты каталога. Канал обязан
    /// отказать до `open`, иначе чтение и запись уходят в устройство.
    #[test]
    fn dos_device_names_inside_the_root_are_refused() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::write(scratch.0.join("plain.bin"), b"abc").unwrap();
        for name in ["\\NUL", "\\con.txt", "\\COM1"] {
            let create = irp(
                rdpdr::IRP_CREATE,
                0,
                1,
                &create_request(name, GENERIC_READ, FILE_OPEN),
            );
            let replies = handler.process(&create).unwrap();
            let (_, _, status, payload) = completion(&bytes(&replies[0]));
            assert_eq!(status, STATUS_ACCESS_DENIED, "{name}: устройство, не файл");
            assert_eq!(
                (created_file_id(&payload), payload.len()),
                (0, 5),
                "{name}: отказ с пустым FileId"
            );
        }
        assert_eq!(
            handler.drive().unwrap().open_files(),
            0,
            "дескрипторы не заведены"
        );
    }

    /// Хвостовая точка или пробел в компоненте — не отдельное имя: NTFS и
    /// большинство стеков схлопывают `data.` и `data ` в `data`, поэтому путь
    /// с провода открыл бы чужой файл под видом нового имени. Отказ ожидается
    /// до открытия, для любого компонента и для обеих диспозиций.
    #[test]
    fn trailing_dot_or_space_in_a_component_is_refused() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::write(scratch.0.join("data"), b"secret").unwrap();
        for (name, disposition) in [
            ("\\data.", FILE_OPEN),
            ("\\data ", FILE_OPEN),
            ("\\data.", FILE_CREATE),
            ("\\sub\\data ", FILE_CREATE),
            // Отказ не должен зависеть от длины хвоста и от порядка знаков.
            ("\\data...", FILE_CREATE),
            ("\\data. ", FILE_CREATE),
            (". ", FILE_CREATE),
            ("\\sub\\data.", FILE_OPEN),
        ] {
            let create = irp(
                rdpdr::IRP_CREATE,
                0,
                1,
                &create_request(name, GENERIC_READ, disposition),
            );
            let replies = handler.process(&create).unwrap();
            let (_, _, status, payload) = completion(&bytes(&replies[0]));
            assert_eq!(
                status, STATUS_ACCESS_DENIED,
                "{name}: хвостовая точка/пробел"
            );
            assert_eq!(
                (created_file_id(&payload), payload.len()),
                (0, 5),
                "{name}: отказ с пустым FileId"
            );
        }
        assert_eq!(
            std::fs::read(scratch.0.join("data")).unwrap(),
            b"secret",
            "исходный файл не тронут"
        );
        let entries: Vec<String> = std::fs::read_dir(&scratch.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            entries,
            vec!["data".to_string()],
            "в корне только исходное имя"
        );
        assert_eq!(
            handler.drive().unwrap().open_files(),
            0,
            "дескрипторы не заведены"
        );
    }

    /// Обратный контроль к предыдущим воротам: точка в начале имени — обычное
    /// имя, а не хвост. Без него запрет «заканчивается на точку/пробел» мог бы
    /// незаметно расшириться до любого имени с точкой, и тест выше остался бы
    /// зелёным.
    #[test]
    fn a_leading_dot_is_a_normal_name() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            41,
            &create_request("\\.hidden", GENERIC_READ | GENERIC_WRITE, FILE_CREATE),
        );
        let replies = handler.process(&create).unwrap();
        let (_, completion_id, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!((completion_id, status), (41, STATUS_SUCCESS), "скрытое имя");
        let file_id = created_file_id(&payload);
        assert_ne!(file_id, 0);
        let close = irp(rdpdr::IRP_CLOSE, file_id, 42, &[]);
        let replies = handler.process(&close).unwrap();
        let (_, _, status, _) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(handler.drive().unwrap().open_files(), 0);
        let entries: Vec<String> = std::fs::read_dir(&scratch.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![".hidden".to_string()], "имя не схлопнуто");
    }
    /// Номер сеанса исчерпан: после насыщения поколения дескриптор прежнего
    /// сеанса не должен остаться обслуживаемым. `saturating_add` оставлял
    /// поколение на `u64::MAX`, то есть повторное рукопожатие не
    /// инвалидировало номера, а это единственная защита от запоздавшего IRP
    /// прежнего сеанса.
    #[test]
    fn a_saturated_generation_refuses_old_and_new_handles() {
        let scratch = Scratch::new();
        std::fs::write(scratch.0.join("keep.txt"), b"abc").unwrap();
        let mut drive = drive(&scratch);
        drive.generation = u64::MAX;
        let request =
            rdpdr::parse_file_open(&create_request(r"\keep.txt", GENERIC_READ, FILE_OPEN)).unwrap();
        let (old_id, _) = drive.create(&request).unwrap();
        drive.restart();
        assert_eq!(
            drive.open_files(),
            0,
            "перезапуск закрывает дескрипторы прежнего сеанса"
        );
        assert_eq!(
            drive.take_file(old_id).err(),
            Some(STATUS_INVALID_HANDLE),
            "номер прежнего сеанса не обслуживается и при исчерпанном поколении"
        );
        let (new_id, _) = drive.create(&request).unwrap();
        assert_eq!(
            drive.take_file(new_id).err(),
            Some(STATUS_INVALID_HANDLE),
            "исчерпанное поколение не выдаёт себя за живой сеанс"
        );
    }

    /// Тело запроса каталога в том виде, в каком его присылает независимый
    /// сервер (`rdpdr_server_send_device_query_directory_request`): путь
    /// UTF-16LE с завершающим NUL и `PathLength` в байтах.
    fn query_body(path: &str, initial: bool) -> Vec<u8> {
        let mut utf16 = Vec::new();
        for unit in path.encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        utf16.extend_from_slice(&0u16.to_le_bytes());
        rdpdr::encode_query_directory(&rdpdr::QueryDirectoryRequest {
            fs_information_class: rdpdr::FILE_DIRECTORY_INFORMATION,
            initial_query: initial,
            path: utf16,
        })
    }

    #[test]
    fn read_only_folder_grant_denies_mutating_opens_before_disk_io() {
        let t = Scratch::new();
        let path = t.0.join("one.txt");
        fs::write(&path, b"original").unwrap();
        let mut d = Drive::read_only_folder(t.0.canonicalize().unwrap(), "P:").unwrap();
        let request =
            |name, access, how| rdpdr::parse_file_open(&create_request(name, access, how)).unwrap();
        for how in [
            FILE_CREATE,
            FILE_OPEN_IF,
            FILE_SUPERSEDE,
            FILE_OVERWRITE,
            FILE_OVERWRITE_IF,
        ] {
            for name in ["one.txt", "new.txt"] {
                assert_eq!(
                    d.create(&request(name, GENERIC_READ, how)),
                    Err(STATUS_ACCESS_DENIED)
                );
            }
        }
        for flag in [GENERIC_WRITE, FILE_WRITE_DATA, FILE_DELETE, 4] {
            assert_eq!(
                d.create(&request("one.txt", GENERIC_READ | flag, FILE_OPEN)),
                Err(STATUS_ACCESS_DENIED)
            );
        }
        let mut read = request("one.txt", GENERIC_READ, FILE_OPEN);
        read.create_options = 0x1000;
        assert_eq!(d.create(&read), Err(STATUS_ACCESS_DENIED));
        assert_eq!(d.open_files(), 0);
        read.create_options = 0;
        let id = d.create(&read).unwrap().0;
        assert_eq!(
            d.write(id, &write_body(b"changed", 0)),
            (STATUS_ACCESS_DENIED, 0)
        );
        assert_eq!(d.read(id, &read_body(8, 0)).1, b"original");
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert!(!t.0.join("new.txt").exists());
    }

    #[test]
    fn single_file_grant_pins_bytes_and_lists_only_one_leaf() {
        let t = Scratch::new();
        let path = t.0.join("one.txt");
        fs::write(&path, b"original").unwrap();
        fs::write(t.0.join("other.txt"), b"neighbor").unwrap();
        let saved = path.canonicalize().unwrap();
        let mut d = Drive::single_file(saved.clone(), "P:").unwrap();
        fs::rename(&path, t.0.join("moved")).unwrap();
        assert!(Drive::single_file(saved.clone(), "P:").is_err());
        fs::create_dir(&path).unwrap();
        fs::write(path.join("one.txt"), b"wrong").unwrap();
        assert!(Drive::single_file(saved, "P:").is_err());
        let request =
            |name, access, how| rdpdr::parse_file_open(&create_request(name, access, how)).unwrap();
        let read = |name| request(name, GENERIC_READ, FILE_OPEN);
        for name in ["other.txt", "../one.txt", "dir/one.txt", "one.txt:data"] {
            assert!(d.create(&read(name)).is_err());
        }
        for how in [
            FILE_CREATE,
            FILE_OPEN_IF,
            FILE_SUPERSEDE,
            FILE_OVERWRITE,
            FILE_OVERWRITE_IF,
        ] {
            assert_eq!(
                d.create(&request("one.txt", GENERIC_READ, how)),
                Err(STATUS_ACCESS_DENIED)
            );
        }
        let mut delete = read("one.txt");
        delete.create_options = 0x1000;
        assert_eq!(d.create(&delete), Err(STATUS_ACCESS_DENIED));
        let a = d.create(&read("one.txt")).unwrap().0;
        let b = d.create(&read("one.txt")).unwrap().0;
        assert_eq!(d.read(a, &read_body(3, 5)).1, b"nal");
        assert_eq!(d.read(b, &read_body(3, 0)).1, b"ori");
        assert_eq!(
            d.write(a, &write_body(b"changed", 0)),
            (STATUS_ACCESS_DENIED, 0)
        );
        let root = d.create(&read("\\")).unwrap().0;
        assert_eq!(
            d.query_directory(root, &query_body("other*", true)).0,
            STATUS_NO_MORE_FILES
        );
        let (status, entry) = d.query_directory(root, &query_body("*.txt", true));
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(&entry[68..], &utf16_bytes("one.txt"));
        assert_eq!(
            d.query_directory(root, &query_body("", false)).0,
            STATUS_NO_MORE_FILES
        );
        assert_eq!(fs::read(t.0.join("moved")).unwrap(), b"original");
    }

    fn irp_minor(major: u32, minor: u32, file_id: u32, completion_id: u32, body: &[u8]) -> Vec<u8> {
        rdpdr::encode(&Pdu::IoRequest {
            device_id: 1,
            file_id,
            completion_id,
            major_function: major,
            minor_function: minor,
            body: body.to_vec(),
        })
    }

    /// Один элемент на ответ, конец перечисления — `NO_MORE_FILES` с пустым
    /// телом. Независимый сервер FreeRDP читает ответ именно так
    /// (`rdpdr_server_drive_query_directory_callback2`, rdpdr_main.c:3041-3110):
    /// Length (4), затем либо запись `FILE_DIRECTORY_INFORMATION`, либо один
    /// байт Padding при нулевой длине. Без каталога в списке объявленных IRP
    /// сервер не увидел бы возможности перечислять вовсе.
    #[test]
    fn a_directory_query_answers_one_entry_per_request_and_then_no_more_files() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::create_dir_all(scratch.0.join("folder")).unwrap();
        std::fs::write(scratch.0.join("folder").join("inside.txt"), b"xy").unwrap();

        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request(r"\folder", GENERIC_READ, FILE_OPEN),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS, "каталог открывается дескриптором");
        let dir_id = created_file_id(&payload);

        let first = irp_minor(
            rdpdr::IRP_DIRECTORY_CONTROL,
            rdpdr::IRP_MN_QUERY_DIRECTORY,
            dir_id,
            2,
            &query_body("*", true),
        );
        let replies = handler.process(&first).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS, "первый элемент");
        let length = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
        assert_eq!(length, payload.len() - 4, "Length покрывает запись целиком");
        assert_eq!(
            u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]),
            0,
            "по одному элементу на ответ: NextEntryOffset нулевой"
        );
        let name_len = u32::from_le_bytes([
            payload[4 + 60],
            payload[4 + 61],
            payload[4 + 62],
            payload[4 + 63],
        ]) as usize;
        let units: Vec<u16> = payload[4 + 64..4 + 64 + name_len]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        assert_eq!(String::from_utf16(&units).unwrap(), "inside.txt");

        let done = irp_minor(
            rdpdr::IRP_DIRECTORY_CONTROL,
            rdpdr::IRP_MN_QUERY_DIRECTORY,
            dir_id,
            3,
            &query_body("", false),
        );
        let replies = handler.process(&done).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        // WinPR nt.h: STATUS_NO_MORE_FILES, not STATUS_NO_MORE_ENTRIES.
        assert_eq!(status, 0x8000_0006, "элементы кончились");
        assert_eq!(payload, vec![0u8; 5], "нулевая длина и байт Padding");
    }

    /// Полное перечисление каталога по протоколу: первый запрос с путём, затем
    /// запросы без пути до `NO_MORE_FILES`. Возвращает имена в порядке ответов.
    fn collect_names(handler: &mut Rdpdr, dir_id: u32, path: &str) -> Vec<String> {
        let mut id = 100;
        let first = irp_minor(
            rdpdr::IRP_DIRECTORY_CONTROL,
            rdpdr::IRP_MN_QUERY_DIRECTORY,
            dir_id,
            id,
            &query_body(path, true),
        );
        let mut names = Vec::new();
        let mut replies = handler.process(&first).unwrap();
        loop {
            let (_, _, status, payload) = completion(&bytes(&replies[0]));
            if status != STATUS_SUCCESS {
                assert_eq!(status, STATUS_NO_MORE_FILES, "перечисление кончилось");
                break;
            }
            let name_len =
                u32::from_le_bytes([payload[64], payload[65], payload[66], payload[67]]) as usize;
            let units: Vec<u16> = payload[68..68 + name_len]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect();
            names.push(String::from_utf16(&units).unwrap());
            assert!(names.len() < 64, "перечисление не зациклилось");
            id += 1;
            let next = irp_minor(
                rdpdr::IRP_DIRECTORY_CONTROL,
                rdpdr::IRP_MN_QUERY_DIRECTORY,
                dir_id,
                id,
                &query_body("", false),
            );
            replies = handler.process(&next).unwrap();
        }
        names
    }

    fn open_dir(handler: &mut Rdpdr, path: &str) -> u32 {
        let create = irp(
            rdpdr::IRP_CREATE,
            0,
            1,
            &create_request(path, GENERIC_READ, FILE_OPEN),
        );
        let replies = handler.process(&create).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS, "дескриптор открыт");
        created_file_id(&payload)
    }

    #[test]
    fn directory_mask_limit_counts_utf16_units_without_the_directory_or_terminator() {
        let scratch = Scratch::new();
        let drive = drive(&scratch);
        std::fs::create_dir(drive.root().join("nested")).unwrap();
        for prefix in ["", "nested\\"] {
            for mask in [
                "a".repeat(255),
                "я".repeat(255),
                format!("{}?", "🦀".repeat(127)),
            ] {
                let plan = |suffix: &str| {
                    let raw = utf16_bytes(&format!("{prefix}{mask}{suffix}\0"));
                    drive.plan_directory(drive.root(), &raw)
                };
                let (dir, parsed) = plan("").unwrap();
                assert_eq!(parsed, mask);
                assert_eq!(dir, drive.root().join(prefix.trim_end_matches('\\')));
                assert_eq!(plan("x"), Err(STATUS_INVALID_PARAMETER));
            }
        }
    }

    #[test]
    fn directory_mask_counts_original_scalars_before_case_conversion() {
        assert!(matches_mask("?.TXT", "İ.txt"));
        assert!(!matches_mask("??.txt", "İ.txt"));
        assert!(matches_mask("??.txt", "i\u{307}.TXT"));
        assert!(matches_mask("*?Я", "aİя"));
        assert!(!matches_mask("i", "İ"));
    }

    #[test]
    fn directory_mask_matches_final_sigma_without_expanding_ligatures() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        for name in ["ος.txt", "οσ.bin", "ﬅ.txt"] {
            std::fs::write(scratch.0.join(name), b"x").unwrap();
        }
        let dir = open_dir(&mut handler, r"\");
        assert_eq!(collect_names(&mut handler, dir, "*Σ.TXT"), ["ος.txt"]);
        assert!(collect_names(&mut handler, dir, "ﬆ.txt").is_empty());
        for (a, b) in [("ς", "Σ"), ("ς", "σ"), ("ß", "ẞ")] {
            assert!(matches_mask(a, b) && matches_mask(b, a));
        }
        assert!(matches_mask("*Σ?", "aΣbcςİ"));
        for (a, b) in [("İ", "i"), ("ß", "S"), ("ß", "SS"), ("ﬅ", "ﬆ")] {
            assert!(!matches_mask(a, b) && !matches_mask(b, a));
        }
    }

    #[test]
    fn directory_mask_star_backtracks_even_over_a_literal_star() {
        assert!(matches_mask("*.*", "*readme"));
        assert!(matches_mask("**aB", "*aaB"));
        assert!(!matches_mask("*ab", "*abc"));
        assert!(matches_mask("*", ""));
    }

    /// Маска отбирает имена, повторный `initial` начинает перечисление заново,
    /// а подкаталог приходит с атрибутом каталога.
    #[test]
    fn a_directory_mask_filters_names_and_a_rewind_restarts_the_listing() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::write(scratch.0.join("note.txt"), b"abc").unwrap();
        std::fs::write(scratch.0.join("data.bin"), b"12").unwrap();
        std::fs::create_dir(scratch.0.join("nested")).unwrap();
        let dir_id = open_dir(&mut handler, r"\");

        let mut masked = collect_names(&mut handler, dir_id, "*.txt");
        masked.sort();
        assert_eq!(
            masked,
            vec![String::from("note.txt")],
            "маска отсекла прочее"
        );

        let mut all = collect_names(&mut handler, dir_id, "*");
        all.sort();
        assert_eq!(
            all,
            vec![
                String::from("data.bin"),
                String::from("nested"),
                String::from("note.txt"),
            ],
            "повторный initial перечисляет каталог заново"
        );
    }

    /// Дескриптор помнит каталог, который открыли, а не последнюю цель
    /// запроса: `initial` с путём `b\*` перечисляет `b`, но следующий
    /// `initial` с одной маской относится к открытому каталогу дескриптора.
    #[test]
    fn a_mask_only_query_after_a_subdirectory_target_lists_the_opened_directory() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::create_dir(scratch.0.join("a")).unwrap();
        std::fs::create_dir(scratch.0.join("b")).unwrap();
        std::fs::write(scratch.0.join("a").join("a.txt"), b"a").unwrap();
        std::fs::write(scratch.0.join("b").join("b.txt"), b"b").unwrap();
        let dir_id = open_dir(&mut handler, r"\a");

        let targeted = collect_names(&mut handler, dir_id, r"b\*");
        assert_eq!(
            targeted,
            vec![String::from("b.txt")],
            "путь запроса перечисляет названный каталог"
        );

        let reopened = collect_names(&mut handler, dir_id, "*");
        assert_eq!(
            reopened,
            vec![String::from("a.txt")],
            "запрос с одной маской перечисляет каталог дескриптора, а не прошлую цель"
        );
    }

    #[test]
    fn directory_iterator_failure_is_not_a_disappearing_child() {
        let mut stream = Some([Err(io::ErrorKind::NotFound.into()), Ok(1)].into_iter());
        assert_eq!(
            next_directory_row(&mut stream, |n| Ok(Some(vec![n]))),
            (STATUS_OBJECT_NAME_NOT_FOUND, empty_enumeration())
        );
        assert!(stream.is_none());
        assert_eq!(
            next_directory_row(&mut stream, |_| unreachable!()),
            (STATUS_NO_MORE_FILES, empty_enumeration())
        );
    }

    #[test]
    fn directory_metadata_only_skips_disappearing_children() {
        let mut stream = Some([Ok(0), Ok(1), Ok(2), Ok(3)].into_iter());
        let row = |n| match n {
            0 => Err(io::ErrorKind::NotFound.into()),
            2 => Err(io::ErrorKind::PermissionDenied.into()),
            _ => Ok(Some(vec![n])),
        };
        assert_eq!(
            next_directory_row(&mut stream, row),
            (STATUS_SUCCESS, vec![1])
        );
        assert_eq!(
            next_directory_row(&mut stream, row),
            (STATUS_ACCESS_DENIED, empty_enumeration())
        );
        assert!(stream.is_none());
    }

    #[test]
    fn directory_exhaustion_releases_the_stream_but_allows_restart() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        let path = scratch.0.join("items");
        std::fs::create_dir(&path).unwrap();
        let id = open_dir(&mut handler, r"\items");
        let drive = handler.drive_mut().unwrap();
        let streaming = |d: &Drive| {
            let Handle::Dir(cursor) = &d.files[&id].handle else {
                panic!("expected a directory")
            };
            cursor.stream.is_some()
        };
        let end = || (STATUS_NO_MORE_FILES, empty_enumeration());
        let next = query_body("", false);
        let start = query_body("*", true);
        assert_eq!(drive.query_directory(id, &start), end());
        assert!(!streaming(drive));
        std::fs::write(path.join("one.txt"), b"x").unwrap();
        let first = drive.query_directory(id, &start);
        assert_eq!(first.0, STATUS_SUCCESS);
        assert!(streaming(drive));
        for _ in 0..2 {
            for _ in 0..2 {
                assert_eq!(drive.query_directory(id, &next), end());
                assert!(!streaming(drive));
            }
            assert_eq!(drive.query_directory(id, &start), first);
            assert!(streaming(drive));
        }
        assert_eq!(drive.query_directory(id, &query_body("*.bin", true)), end());
        assert!(!streaming(drive));
        assert_eq!(drive.query_directory(id, &next), end());
    }

    #[test]
    fn unsupported_class_resets_only_an_initial_directory_query() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::create_dir(scratch.0.join("items")).unwrap();
        for name in ["items/a", "items/b"] {
            std::fs::write(scratch.0.join(name), b"x").unwrap();
        }
        let id = open_dir(&mut handler, r"\items");
        let mut query = |file, seq, initial, class: u32| {
            let mut body = query_body(if initial { "*" } else { "" }, initial);
            body[..4].copy_from_slice(&class.to_le_bytes());
            let request = irp_minor(
                rdpdr::IRP_DIRECTORY_CONTROL,
                rdpdr::IRP_MN_QUERY_DIRECTORY,
                file,
                seq,
                &body,
            );
            let replies = handler.process(&request).unwrap();
            let (_, _, status, payload) = completion(&bytes(&replies[0]));
            (status, payload)
        };
        let supported = rdpdr::FILE_DIRECTORY_INFORMATION;
        let invalid = || (STATUS_INVALID_PARAMETER, empty_enumeration());
        assert_eq!(query(u32::MAX, 1, true, 0), invalid());
        assert_eq!(query(u32::MAX, 2, true, supported).0, STATUS_INVALID_HANDLE);
        assert_eq!(query(id, 3, true, supported).0, STATUS_SUCCESS);
        assert_eq!(query(id, 4, false, 0), invalid());
        assert_eq!(query(id, 5, false, supported).0, STATUS_SUCCESS);
        assert_eq!(query(id, 6, true, supported).0, STATUS_SUCCESS);
        assert_eq!(query(id, 7, true, 0), invalid());
        assert_eq!(
            query(id, 8, false, supported),
            (STATUS_NO_MORE_FILES, empty_enumeration())
        );
        assert_eq!(query(id, 9, true, supported).0, STATUS_SUCCESS);
    }

    #[test]
    fn truncated_restart_only_discards_the_addressed_directory_stream() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::create_dir(scratch.0.join("items")).unwrap();
        for name in ["one", "two", "three", "four", "fresh"] {
            std::fs::write(scratch.0.join("items").join(name), b"x").unwrap();
        }
        let a = open_dir(&mut handler, r"\items");
        let b = open_dir(&mut handler, r"\items");
        assert_ne!(a, b);
        let first = query_body("*", true);
        let next = query_body("", false);
        let mut restart = first[..5].to_vec();
        restart[4] = 2;
        let mut query = |file, seq, body: &[u8]| {
            let request = irp_minor(
                rdpdr::IRP_DIRECTORY_CONTROL,
                rdpdr::IRP_MN_QUERY_DIRECTORY,
                file,
                seq,
                body,
            );
            let replies = handler.process(&request).unwrap();
            let (_, _, status, payload) = completion(&bytes(&replies[0]));
            (status, payload)
        };
        let invalid = || (STATUS_INVALID_PARAMETER, empty_enumeration());
        assert_eq!(query(a, 1, &first).0, STATUS_SUCCESS);
        assert_eq!(query(b, 2, &first).0, STATUS_SUCCESS);
        assert_eq!(query(a, 3, &first[..4]), invalid());
        assert_eq!(query(a, 4, &next).0, STATUS_SUCCESS);
        assert_eq!(query(a, 5, &next[..5]), invalid());
        assert_eq!(query(a, 6, &next).0, STATUS_SUCCESS);
        assert_eq!(query(u32::MAX, 7, &restart), invalid());
        assert_eq!(query(a, 8, &restart), invalid());
        assert_eq!(
            query(a, 9, &next),
            (STATUS_NO_MORE_FILES, empty_enumeration())
        );
        for seq in 10..14 {
            assert_eq!(query(b, seq, &next).0, STATUS_SUCCESS);
        }
        assert_eq!(query(b, 14, &next).0, STATUS_NO_MORE_FILES);
        assert_eq!(collect_names(&mut handler, a, "fresh"), ["fresh"]);
    }

    #[test]
    fn failed_directory_restart_discards_the_previous_stream() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        for folder in ["a", "b"] {
            std::fs::create_dir(scratch.0.join(folder)).unwrap();
        }
        for file in ["a/first", "a/second", "b/fresh"] {
            std::fs::write(scratch.0.join(file), b"x").unwrap();
        }
        let id = open_dir(&mut handler, r"\a");
        for bad in [r"missing\*", "bad:mask"] {
            let mut query = |seq, path: &str, initial| {
                let request = irp_minor(
                    rdpdr::IRP_DIRECTORY_CONTROL,
                    rdpdr::IRP_MN_QUERY_DIRECTORY,
                    id,
                    seq,
                    &query_body(path, initial),
                );
                let replies = handler.process(&request).unwrap();
                let (_, _, status, payload) = completion(&bytes(&replies[0]));
                (status, payload)
            };
            assert_eq!(query(1, "*", true).0, STATUS_SUCCESS);
            let failed = query(2, bad, true);
            assert_ne!(failed.0, STATUS_SUCCESS);
            assert_eq!(failed.1, empty_enumeration());
            assert_eq!(
                query(3, "", false),
                (STATUS_NO_MORE_FILES, empty_enumeration())
            );
            assert_eq!(collect_names(&mut handler, id, r"b\*"), ["fresh"]);
        }
    }

    /// Подкаталог виден с `FILE_ATTRIBUTE_DIRECTORY`, а не как файл.
    #[test]
    fn a_subdirectory_entry_carries_the_directory_attribute() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::create_dir(scratch.0.join("nested")).unwrap();
        let dir_id = open_dir(&mut handler, r"\");
        let query = irp_minor(
            rdpdr::IRP_DIRECTORY_CONTROL,
            rdpdr::IRP_MN_QUERY_DIRECTORY,
            dir_id,
            5,
            &query_body("nested", true),
        );
        let replies = handler.process(&query).unwrap();
        let (_, _, status, payload) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_SUCCESS);
        let attributes = u32::from_le_bytes([payload[60], payload[61], payload[62], payload[63]]);
        assert_eq!(
            attributes & FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_DIRECTORY,
            "каталог помечен атрибутом каталога"
        );
    }

    /// Побег из корня через путь запроса отклоняется тем же `resolve`, что и
    /// открытие: путь `..` не должен открыть каталог выше корня.
    #[test]
    fn a_directory_query_cannot_escape_the_root() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        let dir_id = open_dir(&mut handler, r"\");
        for path in [r"..\*", r"\..\*", r"sub\..\..\*"] {
            let query = irp_minor(
                rdpdr::IRP_DIRECTORY_CONTROL,
                rdpdr::IRP_MN_QUERY_DIRECTORY,
                dir_id,
                6,
                &query_body(path, true),
            );
            let replies = handler.process(&query).unwrap();
            let (_, _, status, payload) = completion(&bytes(&replies[0]));
            assert_eq!(status, STATUS_ACCESS_DENIED, "побег отклонён: {path}");
            assert_eq!(payload, vec![0u8; 5], "отказ без тела перечисления");
        }
    }

    /// Каталог не отдаёт байт: чтение по его номеру — ошибка параметра, запись
    /// отклоняется до диска. Запрос каталога по файловому дескриптору тоже
    /// отказ: у файла нет содержимого.
    #[test]
    fn a_directory_handle_refuses_byte_io_and_a_file_handle_refuses_listing() {
        let scratch = Scratch::new();
        let mut handler = handler(&scratch);
        std::fs::write(scratch.0.join("note.txt"), b"abc").unwrap();
        let dir_id = open_dir(&mut handler, r"\");

        let read = irp(rdpdr::IRP_READ, dir_id, 7, &read_body(4, 0));
        let replies = handler.process(&read).unwrap();
        let (_, _, status, _) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_INVALID_PARAMETER, "у каталога нет байт");

        let write = irp(rdpdr::IRP_WRITE, dir_id, 8, &write_body(b"AB", 0));
        let replies = handler.process(&write).unwrap();
        let (_, _, status, _) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_ACCESS_DENIED, "запись в каталог отклонена");

        let file_id = open_dir(&mut handler, r"\note.txt");
        let query = irp_minor(
            rdpdr::IRP_DIRECTORY_CONTROL,
            rdpdr::IRP_MN_QUERY_DIRECTORY,
            file_id,
            9,
            &query_body("*", true),
        );
        let replies = handler.process(&query).unwrap();
        let (_, _, status, _) = completion(&bytes(&replies[0]));
        assert_eq!(status, STATUS_INVALID_PARAMETER, "файл не перечисляется");
    }

    /// Набор возможностей клиента объявляет `RDPDR_IRP_MJ_DIRECTORY_CONTROL`:
    /// без этого бита сервер не вправе присылать запрос каталога вовсе.
    #[test]
    fn capabilities_announce_directory_control() {
        let scratch = Scratch::new();
        let mut handler = Rdpdr::new(drive(&scratch));
        handler.process(&server_announce()).unwrap();
        // Набор возможностей клиента уходит в ответ на набор сервера, как в
        // `capability_request_is_answered_with_general_and_drive_capsets`.
        handler
            .process(&rdpdr::encode(&Pdu::ClientIdConfirm {
                version_major: 1,
                version_minor: 0x000C,
                client_id: 0x1234_5678,
            }))
            .unwrap();
        let replies = handler.process(&server_capability()).unwrap();
        let caps = replies
            .iter()
            .map(bytes)
            .find(|reply| reply[2..4] == rdpdr::PKT_CLIENT_CAPABILITY.to_le_bytes())
            .expect("набор возможностей клиента");
        let io_code_1 = u32::from_le_bytes([caps[28], caps[29], caps[30], caps[31]]);
        assert_eq!(
            io_code_1 & 0x0000_1000,
            0x0000_1000,
            "бит DIRECTORY_CONTROL объявлен"
        );
    }
}
