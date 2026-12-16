//! Текстовый канал буфера обмена RDP (MS-RDPECLIP, только `CF_UNICODETEXT`).
//!
//! Здесь нет доступа к буферу обмена операционной системы: модуль описывает
//! политику направлений, кодек PDU и автомат обмена. По умолчанию канал
//! выключен в обе стороны и ни один байт не уходит и не принимается.

pub const MAX_TEXT_BYTES: usize = 256 * 1024;

/// `CF_UNICODETEXT` — единственный формат, который поддерживает канал.
pub const FORMAT_TEXT: u32 = 13;

pub const MSG_MONITOR_READY: u16 = 0x0001;
pub const MSG_FORMAT_LIST: u16 = 0x0002;
pub const MSG_FORMAT_LIST_RESPONSE: u16 = 0x0003;
pub const MSG_FORMAT_DATA_REQUEST: u16 = 0x0004;
pub const MSG_FORMAT_DATA_RESPONSE: u16 = 0x0005;
pub const MSG_TEMP_DIRECTORY: u16 = 0x0006;
pub const MSG_CAPABILITIES: u16 = 0x0007;
/// `0x0008` — это File Contents Request, а не подтверждение возможностей:
/// отдельного PDU подтверждения в MS-RDPECLIP нет (§1.3.2.1).
pub const MSG_FILE_CONTENTS_REQUEST: u16 = 0x0008;

/// Единственный набор возможностей, который разбирается по смыслу.
pub const CAPSTYPE_GENERAL: u16 = 0x0001;
pub const CAPS_GENERAL_LEN: u16 = 0x000C;
pub const CAPS_VERSION_1: u32 = 1;
/// Значения флагов по MS-RDPECLIP §2.2.2.1.1.1; младший бит не определён
/// и в объявлении не используется.
pub const CB_USE_LONG_FORMAT_NAMES: u32 = 0x0000_0002;
pub const CB_STREAM_FILECLIP_ENABLED: u32 = 0x0000_0004;
pub const CB_FILECLIP_NO_FILE_PATHS: u32 = 0x0000_0008;
pub const CB_CAN_LOCK_CLIPDATA: u32 = 0x0000_0010;
pub const MAX_CAPS_SETS: usize = 8;
pub const MAX_CAPS_PAYLOAD: usize = 512;

pub const FLAG_OK: u16 = 0x0001;
pub const FLAG_FAIL: u16 = 0x0002;

const HEADER_LEN: usize = 8;

/// Блок имени в записи списка форматов: 32 байта по MS-RDPECLIP §2.2.2.2
/// (16 символов UTF-16LE), даже если имя не передаётся.
pub const FORMAT_NAME_BLOCK_LEN: usize = 32;
/// Полная запись списка форматов при коротких именах: `formatId` (4 Б) + блок имени.
pub const FORMAT_ENTRY_LEN: usize = 4 + FORMAT_NAME_BLOCK_LEN;

/// Направления обмена. По умолчанию оба выключены.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(default)]
pub struct Policy {
    pub to_remote: bool,
    pub to_local: bool,
}

impl Policy {
    /// Канал вообще объявляется серверу только если разрешено хотя бы одно направление.
    pub fn advertised(self) -> bool {
        self.to_remote || self.to_local
    }

    /// Можно ли отдать локальный текст удалённой стороне.
    pub fn offer_for_local_copy(self, text_len: usize, limit: usize) -> Offer {
        if !self.to_remote {
            Offer::None
        } else if text_len == 0 || text_len > limit {
            Offer::Refuse
        } else {
            Offer::TextOnly
        }
    }

    /// Можно ли принять текст от удалённой стороны.
    pub fn accept_remote_text(self, bytes: usize, limit: usize) -> Result<(), Refusal> {
        if !self.to_local {
            Err(Refusal::DirectionOff)
        } else if bytes == 0 {
            Err(Refusal::Empty)
        } else if bytes > limit {
            Err(Refusal::TooLarge)
        } else {
            Ok(())
        }
    }

    pub fn describe(self) -> &'static str {
        match (self.to_remote, self.to_local) {
            (false, false) => "выключен",
            (true, false) => "только в удалённый",
            (false, true) => "только из удалённого",
            (true, true) => "в обе стороны",
        }
    }

    /// Что именно ограничивает политика. `None` — оба направления разрешены.
    ///
    /// Отдельно от [`describe`](Self::describe), потому что форма профиля
    /// подписывает состояния на двух языках и не должна пересчитывать флаги
    /// по-своему.
    pub fn caution(self) -> Option<Caution> {
        match (self.to_remote, self.to_local) {
            (false, false) => Some(Caution::NotAdvertised),
            (true, false) => Some(Caution::LocalPasteBlocked),
            (false, true) => Some(Caution::RemotePasteBlocked),
            (true, true) => None,
        }
    }

    pub fn answer_remote_request(
        self,
        format: u32,
        text_len: Option<usize>,
        limit: usize,
    ) -> Answer {
        if !self.to_remote {
            return Answer::Refuse(Refusal::DirectionOff);
        }
        if format != FORMAT_TEXT {
            return Answer::Refuse(Refusal::UnsupportedFormat(format));
        }
        match text_len {
            None | Some(0) => Answer::Refuse(Refusal::Empty),
            Some(len) if len > limit => Answer::Refuse(Refusal::TooLarge),
            Some(len) => Answer::Send(len),
        }
    }
}

/// Ограничение, которое вводит политика. Подпись на языке интерфейса даёт форма.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caution {
    /// Оба направления выключены: канал не объявляется, байтов нет.
    NotAdvertised,
    /// Вставка из удалённого сеанса в PTSR запрещена политикой.
    LocalPasteBlocked,
    /// Вставка в удалённом сеансе из PTSR запрещена политикой.
    RemotePasteBlocked,
}

impl Caution {
    pub fn describe(self) -> &'static str {
        match self {
            Self::NotAdvertised => "канал не объявляется: ни один байт не уходит и не принимается",
            Self::LocalPasteBlocked => "вставка из удалённого сеанса запрещена политикой",
            Self::RemotePasteBlocked => "вставка в удалённом сеансе запрещена политикой",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offer {
    None,
    TextOnly,
    Refuse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Send(usize),
    Refuse(Refusal),
}

impl Answer {
    pub fn is_send(self) -> bool {
        matches!(self, Self::Send(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    DirectionOff,
    UnsupportedFormat(u32),
    TooLarge,
    Empty,
    NotReady,
    Pending,
}

impl Refusal {
    pub fn describe(self) -> String {
        match self {
            Self::DirectionOff => "направление выключено".to_owned(),
            Self::UnsupportedFormat(id) => format!("формат {id} не поддерживается"),
            Self::TooLarge => format!("текст больше лимита {MAX_TEXT_BYTES} байт"),
            Self::Empty => "пустой текст".to_owned(),
            Self::NotReady => "канал ещё не согласовал формат".to_owned(),
            Self::Pending => "предыдущий запрос ещё не отвечен".to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextError {
    TooLarge,
    OddLength,
    LoneSurrogate,
    EmbeddedNul,
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    Truncated,
    LengthMismatch,
    BadRequestLen,
    BadFormatList,
    BadCapabilities,
}

/// Набор возможностей ровно в том виде, в каком он пришёл по каналу:
/// тип и тело без четырёхбайтового заголовка набора (`type` + `length`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapSet {
    pub kind: u16,
    pub body: Vec<u8>,
}

impl CapSet {
    /// Общий набор возможностей: версия и флаги.
    pub fn general(version: u32, flags: u32) -> Self {
        let mut body = Vec::with_capacity(8);
        body.extend_from_slice(&version.to_le_bytes());
        body.extend_from_slice(&flags.to_le_bytes());
        Self {
            kind: CAPSTYPE_GENERAL,
            body,
        }
    }

    /// `(версия, флаги)`, если это общий набор ожидаемой длины.
    pub fn general_flags(&self) -> Option<(u32, u32)> {
        if self.kind != CAPSTYPE_GENERAL || self.body.len() != 8 {
            return None;
        }
        let version = u32::from_le_bytes([self.body[0], self.body[1], self.body[2], self.body[3]]);
        let flags = u32::from_le_bytes([self.body[4], self.body[5], self.body[6], self.body[7]]);
        Some((version, flags))
    }

    /// Длина набора вместе с заголовком; для набора с разобранным телом она
    /// обязана совпадать с заявленной в самом PDU.
    fn encoded_len(&self) -> usize {
        4 + self.body.len()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Msg {
    MonitorReady,
    FormatList(Vec<u32>),
    FormatListResponse(bool),
    FormatDataRequest(u32),
    FormatDataResponse(bool, Vec<u8>),
    Capabilities(Vec<CapSet>),
    Other { kind: u16, body: Vec<u8> },
}

/// Собирает PDU: заголовок `msgType u16 | msgFlags u16 | dataLen u32` и тело.
fn build(msg_type: u16, flags: u16, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + body.len());
    out.extend_from_slice(&msg_type.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&u32::try_from(body.len()).unwrap_or(u32::MAX).to_le_bytes());
    out.extend_from_slice(body);
    out
}

pub fn monitor_ready() -> Vec<u8> {
    build(MSG_MONITOR_READY, FLAG_OK, &[])
}

/// Список форматов клиента. Запись — всегда 36 байт: `formatId` и блок имени
/// (32 байта нулей, то есть «имя не передаётся»). Четырёхбайтовая запись
/// неприемлема: сервер делит `dataLen` на размер записи, и на 4-байтовом теле
/// получает ноль форматов, после чего отказывается от канала (FreeRDP 3.30.0
/// `cliprdr_read_format_list`: `cap = capacity/36`, `calloc(0)` → ошибка 12).
pub fn format_list(formats: &[u32]) -> Vec<u8> {
    let mut body = Vec::with_capacity(formats.len() * FORMAT_ENTRY_LEN);
    for id in formats {
        body.extend_from_slice(&id.to_le_bytes());
        body.extend_from_slice(&[0u8; FORMAT_NAME_BLOCK_LEN]);
    }
    // `msgFlags` списка форматов не несёт ответа: там допустим только
    // `CB_ASCII_NAMES` (0x0004), а мы имена не передаём.
    build(MSG_FORMAT_LIST, 0, &body)
}

pub fn format_list_response(ok: bool) -> Vec<u8> {
    build(
        MSG_FORMAT_LIST_RESPONSE,
        if ok { FLAG_OK } else { FLAG_FAIL },
        &[],
    )
}

pub fn format_data_request(format: u32) -> Vec<u8> {
    build(MSG_FORMAT_DATA_REQUEST, FLAG_OK, &format.to_le_bytes())
}

pub fn format_data_response(ok: bool, data: &[u8]) -> Vec<u8> {
    build(
        MSG_FORMAT_DATA_RESPONSE,
        if ok { FLAG_OK } else { FLAG_FAIL },
        data,
    )
}

/// Тело PDU возможностей: число наборов и сами наборы с их заголовками.
/// В тело попадают только целиком поместившиеся наборы, и число наборов
/// всегда совпадает с их фактическим количеством.
fn caps_body(sets: &[CapSet]) -> Vec<u8> {
    // `cCapabilitiesSets` (2 Б) и обязательное `pad1` (2 Б, значение не используется):
    // первый набор начинается только со смещения 4 (§2.2.2.1).
    let mut body = Vec::with_capacity(4);
    body.extend_from_slice(&0u16.to_le_bytes());
    body.extend_from_slice(&0u16.to_le_bytes());
    let mut count = 0u16;
    for set in sets.iter().take(MAX_CAPS_SETS) {
        let len = set.encoded_len();
        if len > usize::from(u16::MAX) || body.len() + len > MAX_CAPS_PAYLOAD {
            break;
        }
        body.extend_from_slice(&set.kind.to_le_bytes());
        body.extend_from_slice(&(len as u16).to_le_bytes());
        body.extend_from_slice(&set.body);
        count += 1;
    }
    body[0..2].copy_from_slice(&count.to_le_bytes());
    body
}

/// PDU возможностей клиента (msgType 0x0007). Поле `msgFlags` у этих двух
/// PDU не используется и должно быть нулевым, а не `CB_RESPONSE_OK`.
pub fn capabilities(sets: &[CapSet]) -> Vec<u8> {
    build(MSG_CAPABILITIES, 0, &caps_body(sets))
}

/// Разбирает тело PDU возможностей строго: число наборов, длины, отсутствие
/// перекрытий и хвоста. Неизвестные наборы сохраняются как есть.
fn decode_caps(body: &[u8]) -> Result<Vec<CapSet>, DecodeError> {
    if body.len() < 4 || body.len() > MAX_CAPS_PAYLOAD {
        return Err(DecodeError::BadCapabilities);
    }
    let count = usize::from(u16::from_le_bytes([body[0], body[1]]));
    // bytes 2..4 — `pad1`: читается по смещению 4 независимо от его значения.
    // Ноль наборов — бессмысленный PDU: трактовать его как «всё разрешено» нельзя.
    if count == 0 || count > MAX_CAPS_SETS {
        return Err(DecodeError::BadCapabilities);
    }
    let mut sets = Vec::with_capacity(count);
    let mut at = 4;
    while at < body.len() {
        if sets.len() == count {
            // Наборов больше, чем заявлено.
            return Err(DecodeError::BadCapabilities);
        }
        let rest = body.get(at..).ok_or(DecodeError::BadCapabilities)?;
        if rest.len() < 4 {
            return Err(DecodeError::BadCapabilities);
        }
        let kind = u16::from_le_bytes([rest[0], rest[1]]);
        let len = usize::from(u16::from_le_bytes([rest[2], rest[3]]));
        if len < 4 || len > rest.len() {
            return Err(DecodeError::BadCapabilities);
        }
        sets.push(CapSet {
            kind,
            body: rest[4..len].to_vec(),
        });
        at += len;
    }
    if at != body.len() || sets.len() != count {
        return Err(DecodeError::BadCapabilities);
    }
    Ok(sets)
}

/// Разбирает тело списка форматов.
///
/// При коротких именах (`CB_USE_LONG_FORMAT_NAMES` не согласован, а мы его не
/// объявляем) запись занимает ровно 36 байт: `formatId` и 32-байтовый блок
/// имени. Разбивать такое тело по четыре байта нельзя — из одной записи
/// получилось бы девять «форматов», восемь из которых взяты из блока имени.
/// Тело, не кратное 36 байтам, но кратное четырём, принимается как устаревшая
/// четырёхбайтовая форма: от неё отказывается собеседник, а не мы, поэтому
/// терпим её на приём, но никогда не отправляем.
fn decode_format_list(body: &[u8]) -> Result<Vec<u32>, DecodeError> {
    if body.is_empty() {
        return Ok(Vec::new());
    }
    if body.len().is_multiple_of(FORMAT_ENTRY_LEN) {
        return Ok(body
            .as_chunks::<FORMAT_ENTRY_LEN>()
            .0
            .iter()
            .map(|entry| u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]))
            .collect());
    }
    if body.len().is_multiple_of(4) && body.len() < FORMAT_ENTRY_LEN {
        return Ok(body
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect());
    }
    Err(DecodeError::BadFormatList)
}

pub fn decode(bytes: &[u8]) -> Result<Msg, DecodeError> {
    if bytes.len() < HEADER_LEN {
        return Err(DecodeError::Truncated);
    }
    let kind = u16::from_le_bytes([bytes[0], bytes[1]]);
    let flags = u16::from_le_bytes([bytes[2], bytes[3]]);
    let declared = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let declared = usize::try_from(declared).map_err(|_| DecodeError::LengthMismatch)?;
    let body = bytes.get(HEADER_LEN..).ok_or(DecodeError::Truncated)?;
    if declared != body.len() {
        return Err(DecodeError::LengthMismatch);
    }
    let ok = flags & FLAG_FAIL == 0;
    let msg = match kind {
        MSG_MONITOR_READY => {
            // У Monitor Ready `dataLen` обязан быть нулевым: тело — мусор,
            // который нельзя молча принимать за валидный PDU.
            if !body.is_empty() {
                return Err(DecodeError::LengthMismatch);
            }
            Msg::MonitorReady
        }
        MSG_FORMAT_LIST => Msg::FormatList(decode_format_list(body)?),
        MSG_FORMAT_LIST_RESPONSE => Msg::FormatListResponse(ok),
        MSG_FORMAT_DATA_REQUEST => {
            if body.len() != 4 {
                return Err(DecodeError::BadRequestLen);
            }
            Msg::FormatDataRequest(u32::from_le_bytes([body[0], body[1], body[2], body[3]]))
        }
        MSG_FORMAT_DATA_RESPONSE => Msg::FormatDataResponse(ok, body.to_vec()),
        MSG_CAPABILITIES => Msg::Capabilities(decode_caps(body)?),
        other => Msg::Other {
            kind: other,
            body: body.to_vec(),
        },
    };
    Ok(msg)
}

/// Локальный текст → байты `CF_UNICODETEXT`: UTF-16LE, LF → CRLF, без завершающего NUL.
pub fn text_to_utf16le(local: &str, limit: usize) -> Result<Vec<u8>, TextError> {
    if local.is_empty() {
        return Err(TextError::Empty);
    }
    let mut units = 0usize;
    let mut previous_cr = false;
    for ch in local.chars() {
        units += ch.len_utf16();
        if ch == '\n' && !previous_cr {
            // Одиночный LF превращается в CRLF, то есть в две единицы.
            units += 1;
        }
        previous_cr = ch == '\r';
    }
    let bytes = units.saturating_mul(2);
    if bytes > limit {
        return Err(TextError::TooLarge);
    }
    let mut out = Vec::with_capacity(bytes);
    let mut previous_cr = false;
    for ch in local.chars() {
        if ch == '\n' && !previous_cr {
            out.extend_from_slice(&u16::from(b'\r').to_le_bytes());
        }
        let mut buf = [0u16; 2];
        for unit in ch.encode_utf16(&mut buf) {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        previous_cr = ch == '\r';
    }
    Ok(out)
}

/// Байты `CF_UNICODETEXT` → локальный текст: CRLF → LF, один завершающий NUL отбрасывается.
pub fn text_from_utf16le(bytes: &[u8], limit: usize) -> Result<String, TextError> {
    if bytes.len() > limit {
        return Err(TextError::TooLarge);
    }
    if !bytes.len().is_multiple_of(2) {
        return Err(TextError::OddLength);
    }
    let mut units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    if units.last() == Some(&0) {
        units.pop();
    }
    if units.contains(&0) {
        return Err(TextError::EmbeddedNul);
    }
    if units.is_empty() {
        return Err(TextError::Empty);
    }
    let text = String::from_utf16(&units).map_err(|_| TextError::LoneSurrogate)?;
    Ok(text.replace("\r\n", "\n"))
}

/// Состояние канала на стороне клиента: только байты, без буфера обмена ОС.
#[derive(Debug)]
pub struct Channel {
    policy: Policy,
    limit: usize,
    outgoing: Option<Vec<u8>>,
    incoming: Option<String>,
    ready: bool,
    formats_ok: bool,
    caps_sent: bool,
    server_caps: Option<Vec<CapSet>>,
    request_pending: bool,
}

impl Channel {
    pub fn new(policy: Policy) -> Self {
        Self {
            policy,
            limit: MAX_TEXT_BYTES,
            outgoing: None,
            incoming: None,
            ready: false,
            formats_ok: false,
            caps_sent: false,
            server_caps: None,
            request_pending: false,
        }
    }

    pub fn policy(&self) -> Policy {
        self.policy
    }

    pub fn set_policy(&mut self, policy: Policy) {
        self.policy = policy;
    }

    /// Revoke both directions on an existing channel, including data in flight.
    pub fn stop_text(&mut self) {
        self.policy = Policy::default();
        self.outgoing = None;
        self.incoming = None;
        self.formats_ok = false;
        self.request_pending = false;
    }

    pub fn ready(&self) -> bool {
        self.ready
    }

    /// Что нужно отправить сразу после объявления канала серверу.
    ///
    /// По MS-RDPECLIP §1.3.2.1 инициатор — сервер: он присылает свои
    /// возможности и Monitor Ready, и только после этого клиент объявляет
    /// свои. Поэтому открытие канала не порождает ни одного байта, а
    /// Monitor Ready в обратную сторону не отправляется никогда.
    pub fn start(&mut self) -> Vec<Vec<u8>> {
        Vec::new()
    }

    /// Отправлены ли уже собственные возможности (после серверного Monitor Ready).
    pub fn caps_sent(&self) -> bool {
        self.caps_sent
    }

    /// Общий набор возможностей сервера, если он их объявил.
    pub fn server_general(&self) -> Option<(u32, u32)> {
        self.server_caps
            .as_ref()
            .and_then(|sets| sets.iter().find_map(CapSet::general_flags))
    }

    /// Объявление нового локального текста уже после готовности канала.
    ///
    /// Сервер узнаёт о смене содержимого только из Format List, поэтому без
    /// этого шага [`offer`](Self::offer) после Monitor Ready не доходил бы до
    /// удалённой стороны. Пустой ответ — канал не готов или направление
    /// выключено: байтов нет.
    pub fn announce(&mut self) -> Vec<Vec<u8>> {
        if !self.ready || !self.policy.to_remote || self.outgoing.is_none() {
            return Vec::new();
        }
        vec![format_list(&[FORMAT_TEXT])]
    }

    /// Локальный текст, который надо предложить удалённой стороне.
    pub fn offer(&mut self, text: &str) -> Result<(), Refusal> {
        let bytes = text_to_utf16le(text, self.limit).map_err(|e| match e {
            TextError::Empty => Refusal::Empty,
            _ => Refusal::TooLarge,
        })?;
        match self.policy.offer_for_local_copy(bytes.len(), self.limit) {
            Offer::TextOnly => {
                self.outgoing = Some(bytes);
                Ok(())
            }
            Offer::Refuse => Err(Refusal::Empty),
            Offer::None => Err(Refusal::DirectionOff),
        }
    }

    /// Забирает принятый от удалённой стороны текст. Отдаётся один раз.
    pub fn take_incoming(&mut self) -> Option<String> {
        self.incoming.take()
    }

    /// Есть ли уже отправленный и ещё не отвеченный запрос данных.
    pub fn awaiting_reply(&self) -> bool {
        self.request_pending
    }

    /// Запрос текста у удалённой стороны: единственный способ получить его,
    /// потому что сервер присылает данные только в ответ на Format Data Request.
    pub fn request_text(&mut self) -> Result<Vec<u8>, Refusal> {
        if !self.policy.to_local {
            return Err(Refusal::DirectionOff);
        }
        if !self.ready || !self.formats_ok {
            return Err(Refusal::NotReady);
        }
        if self.request_pending {
            return Err(Refusal::Pending);
        }
        self.request_pending = true;
        Ok(format_data_request(FORMAT_TEXT))
    }

    /// Разбирает PDU сервера и возвращает точные байты ответов.
    ///
    /// Неизвестные и неполные PDU не отвечаются и не меняют состояние.
    pub fn on_message(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        let Ok(msg) = decode(bytes) else {
            return Vec::new();
        };
        // An established channel must still reject requests explicitly after
        // revocation. A channel never advertised has nothing to answer.
        if !self.policy.advertised() && !self.ready {
            return Vec::new();
        }
        match msg {
            Msg::MonitorReady => {
                // Повторный Monitor Ready не отвечается: иначе две стороны,
                // соединённые напрямую, бесконечно слали бы друг другу PDU.
                if self.ready {
                    return Vec::new();
                }
                self.ready = true;
                self.caps_sent = true;
                // Ответ на серверный Monitor Ready — собственные возможности
                // (msgType 0x0007), а не Monitor Ready и не выдуманное
                // подтверждение 0x0008.
                let mut out = vec![capabilities(&[CapSet::general(CAPS_VERSION_1, 0)])];
                if self.policy.to_remote && self.outgoing.is_some() {
                    out.push(format_list(&[FORMAT_TEXT]));
                }
                out
            }
            Msg::FormatList(formats) => {
                if !self.policy.to_local {
                    return vec![format_list_response(false)];
                }
                self.formats_ok = formats.contains(&FORMAT_TEXT);
                // Новый список форматов означает новое содержимое: прежний
                // неотвеченный запрос больше не актуален, иначе «из удалённого»
                // замолчало бы после одной потерянной пары PDU.
                self.request_pending = false;
                let mut out = vec![format_list_response(true)];
                // Текст сервер отдаёт только по запросу (MS-RDPECLIP §2.2.4), а
                // приложения-приёмника у нас нет: без этих байтов направление
                // «из удалённого» не работало бы вовсе.
                if let Ok(request) = self.request_text() {
                    out.push(request);
                }
                out
            }
            Msg::FormatDataRequest(format) => {
                let text = self.outgoing.clone();
                let answer = self.policy.answer_remote_request(
                    format,
                    text.as_ref().map(Vec::len),
                    self.limit,
                );
                let reply = match answer {
                    Answer::Send(_) => {
                        format_data_response(true, text.as_deref().unwrap_or_default())
                    }
                    Answer::Refuse(_) => format_data_response(false, &[]),
                };
                vec![reply]
            }
            Msg::FormatDataResponse(ok, data) => {
                self.request_pending = false;
                if !ok || !self.formats_ok {
                    return Vec::new();
                }
                if self
                    .policy
                    .accept_remote_text(data.len(), self.limit)
                    .is_err()
                {
                    return Vec::new();
                }
                match text_from_utf16le(&data, self.limit) {
                    Ok(text) => {
                        self.incoming = Some(text);
                        Vec::new()
                    }
                    Err(_) => Vec::new(),
                }
            }
            Msg::Capabilities(sets) => {
                // Возможности сервера запоминаются и ничем не подтверждаются:
                // отдельного PDU подтверждения в протоколе нет.
                self.server_caps = Some(sets);
                Vec::new()
            }
            Msg::FormatListResponse(_) | Msg::Other { .. } => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn both() -> Policy {
        Policy {
            to_remote: true,
            to_local: true,
        }
    }

    #[test]
    fn policy_is_off_by_default_and_describes_each_state() {
        let p = Policy::default();
        assert!(!p.advertised());
        assert_eq!(p.describe(), "выключен");
        assert_eq!(
            Policy {
                to_remote: true,
                to_local: false
            }
            .describe(),
            "только в удалённый"
        );
        assert_eq!(
            Policy {
                to_remote: false,
                to_local: true
            }
            .describe(),
            "только из удалённого"
        );
        assert_eq!(both().describe(), "в обе стороны");
        assert!(both().advertised());
    }

    #[test]
    fn header_is_two_u16_then_u32_length() {
        let pdu = format_data_request(FORMAT_TEXT);
        assert_eq!(pdu.len(), 12);
        assert_eq!(&pdu[0..2], &[0x04, 0x00]);
        assert_eq!(&pdu[2..4], &[0x01, 0x00]);
        assert_eq!(&pdu[4..8], &[0x04, 0x00, 0x00, 0x00]);
        assert_eq!(&pdu[8..12], &[13, 0x00, 0x00, 0x00]);
        assert_eq!(decode(&pdu), Ok(Msg::FormatDataRequest(13)));
    }

    #[test]
    fn format_list_roundtrips_and_rejects_ragged_body() {
        let pdu = format_list(&[FORMAT_TEXT, 1, 0x1234]);
        assert_eq!(
            decode(&pdu),
            Ok(Msg::FormatList(vec![FORMAT_TEXT, 1, 0x1234]))
        );
        // Тело не кратно записи: длина в заголовке честная, но разбор обязан отказать.
        let mut ragged = pdu.clone();
        ragged.push(0);
        let declared = u32::try_from(ragged.len() - 8).unwrap();
        ragged[4..8].copy_from_slice(&declared.to_le_bytes());
        assert_eq!(decode(&ragged), Err(DecodeError::BadFormatList));
        assert_eq!(decode(&format_list(&[])), Ok(Msg::FormatList(vec![])));
    }

    #[test]
    fn a_format_list_entry_is_the_id_and_the_thirty_two_byte_name_block() {
        // MS-RDPECLIP §2.2.2.2: запись — formatId (4 Б) + formatName (32 Б).
        let pdu = format_list(&[FORMAT_TEXT]);
        assert_eq!(pdu.len(), HEADER_LEN + FORMAT_ENTRY_LEN);
        assert_eq!(&pdu[0..2], &[0x02, 0x00]);
        // Ответ в msgFlags списка не пишется: там допустим только CB_ASCII_NAMES.
        assert_eq!(&pdu[2..4], &[0x00, 0x00]);
        assert_eq!(&pdu[4..8], &[36, 0x00, 0x00, 0x00]);
        assert_eq!(&pdu[8..12], &[13, 0x00, 0x00, 0x00]);
        assert!(pdu[12..].iter().all(|b| *b == 0), "блок имени нулевой");
        assert_eq!(decode(&pdu), Ok(Msg::FormatList(vec![FORMAT_TEXT])));
    }

    #[test]
    fn a_peers_single_record_is_one_format_and_not_nine() {
        // Ровно такие байты присылает сервер FreeRDP: 8 байт заголовка + 36 запись.
        let mut pdu = vec![0x02, 0x00, 0x00, 0x00, 36, 0x00, 0x00, 0x00];
        pdu.extend_from_slice(&FORMAT_TEXT.to_le_bytes());
        pdu.extend_from_slice(&[0u8; FORMAT_NAME_BLOCK_LEN]);
        assert_eq!(decode(&pdu), Ok(Msg::FormatList(vec![FORMAT_TEXT])));
        // Запись с непустым именем («UnicodeText\0» в UTF-16LE) тоже даёт один формат.
        let mut named = vec![0x02, 0x00, 0x00, 0x00, 36, 0x00, 0x00, 0x00];
        named.extend_from_slice(&FORMAT_TEXT.to_le_bytes());
        for unit in "UnicodeText".encode_utf16() {
            named.extend_from_slice(&unit.to_le_bytes());
        }
        named.extend_from_slice(&[0, 0]);
        named.resize(HEADER_LEN + FORMAT_ENTRY_LEN, 0);
        assert_eq!(decode(&named), Ok(Msg::FormatList(vec![FORMAT_TEXT])));
    }

    #[test]
    fn responses_and_monitor_ready_roundtrip() {
        assert_eq!(decode(&monitor_ready()), Ok(Msg::MonitorReady));
        assert_eq!(
            decode(&format_list_response(true)),
            Ok(Msg::FormatListResponse(true))
        );
        assert_eq!(
            decode(&format_list_response(false)),
            Ok(Msg::FormatListResponse(false))
        );
        assert_eq!(
            decode(&format_data_response(true, &[1, 0, 2, 0])),
            Ok(Msg::FormatDataResponse(true, vec![1, 0, 2, 0]))
        );
        assert_eq!(
            decode(&format_data_response(true, &[])),
            Ok(Msg::FormatDataResponse(true, vec![]))
        );
        assert_eq!(
            decode(&format_data_response(false, &[])),
            Ok(Msg::FormatDataResponse(false, vec![]))
        );
    }

    #[test]
    fn unknown_type_is_preserved_not_guessed() {
        // 0x0007 и 0x0008 — уже разобранные capabilities, поэтому берём чужой тип.
        let pdu = build(0x0009, FLAG_OK, &[0x01, 0x00, 0x00, 0x00]);
        assert_eq!(
            decode(&pdu),
            Ok(Msg::Other {
                kind: 0x0009,
                body: vec![0x01, 0x00, 0x00, 0x00]
            })
        );
    }

    #[test]
    fn declared_length_must_match_body_exactly() {
        let pdu = format_data_request(FORMAT_TEXT);
        let mut short = pdu.clone();
        short[4..8].copy_from_slice(&3u32.to_le_bytes());
        assert_eq!(decode(&short), Err(DecodeError::LengthMismatch));
        let mut long = pdu.clone();
        long[4..8].copy_from_slice(&5u32.to_le_bytes());
        assert_eq!(decode(&long), Err(DecodeError::LengthMismatch));
        let mut no_body = pdu[..8].to_vec();
        no_body[4..8].copy_from_slice(&4u32.to_le_bytes());
        assert_eq!(decode(&no_body), Err(DecodeError::LengthMismatch));
        assert_eq!(decode(&pdu[..7]), Err(DecodeError::Truncated));
    }

    #[test]
    fn every_truncation_and_extension_is_rejected_without_panic() {
        let pdu = format_data_response(true, &[0x41, 0x00, 0x42, 0x00]);
        for len in 0..pdu.len() {
            let cut = &pdu[..len];
            let decoded = decode(cut);
            assert!(decoded.is_err(), "усечение {len} должно быть отклонено");
            if len < HEADER_LEN {
                assert_eq!(decoded, Err(DecodeError::Truncated));
            } else {
                assert_eq!(decoded, Err(DecodeError::LengthMismatch));
            }
        }
        let mut extra = pdu.clone();
        extra.push(0);
        assert_eq!(decode(&extra), Err(DecodeError::LengthMismatch));
        for byte in 0u8..=255 {
            let junk = vec![byte; 12];
            let _ = decode(&junk);
        }
    }

    #[test]
    fn request_body_must_be_exactly_four_bytes() {
        let mut pdu = format_data_request(FORMAT_TEXT);
        pdu.extend_from_slice(&[0, 0, 0, 0]);
        pdu[4..8].copy_from_slice(&8u32.to_le_bytes());
        assert_eq!(decode(&pdu), Err(DecodeError::BadRequestLen));
    }

    #[test]
    fn text_to_utf16le_normalises_line_endings_without_doubling_crlf() {
        assert_eq!(
            text_to_utf16le("a\nb", MAX_TEXT_BYTES).unwrap(),
            vec![0x61, 0, 0x0d, 0, 0x0a, 0, 0x62, 0]
        );
        let crlf = text_to_utf16le("a\r\nb", MAX_TEXT_BYTES).unwrap();
        assert_eq!(crlf, vec![0x61, 0, 0x0d, 0, 0x0a, 0, 0x62, 0]);
        assert_eq!(
            text_to_utf16le("a\rb", MAX_TEXT_BYTES).unwrap(),
            vec![0x61, 0, 0x0d, 0, 0x62, 0]
        );
        assert_eq!(text_to_utf16le("", MAX_TEXT_BYTES), Err(TextError::Empty));
    }

    #[test]
    fn text_rejects_oversized_input_before_allocating() {
        let limit = 8;
        assert!(text_to_utf16le("abcd", limit).is_ok());
        assert_eq!(text_to_utf16le("abcde", limit), Err(TextError::TooLarge));
        // LF расширяется до CRLF и упирается в лимит раньше.
        assert_eq!(text_to_utf16le("abc\n", limit), Err(TextError::TooLarge));
        assert_eq!(text_from_utf16le(&[0; 10], limit), Err(TextError::TooLarge));
        assert_eq!(
            text_from_utf16le(&[0x41, 0x00, 0x42, 0x00, 0x43, 0x00, 0x44, 0x00], limit),
            Ok("ABCD".to_owned())
        );
    }

    #[test]
    fn text_from_utf16le_handles_crlf_and_trailing_nul() {
        let bytes = text_to_utf16le("одна\nдве", MAX_TEXT_BYTES).unwrap();
        assert_eq!(
            text_from_utf16le(&bytes, MAX_TEXT_BYTES).unwrap(),
            "одна\nдве"
        );
        let mut with_nul = bytes.clone();
        with_nul.extend_from_slice(&[0, 0]);
        assert_eq!(
            text_from_utf16le(&with_nul, MAX_TEXT_BYTES).unwrap(),
            "одна\nдве"
        );
        let mut two_nuls = with_nul.clone();
        two_nuls.extend_from_slice(&[0, 0]);
        assert_eq!(
            text_from_utf16le(&two_nuls, MAX_TEXT_BYTES),
            Err(TextError::EmbeddedNul)
        );
        assert_eq!(
            text_from_utf16le(&[0x0d, 0, 0x0a, 0, 0x0d, 0, 0x0a, 0], MAX_TEXT_BYTES),
            Ok("\n\n".to_owned())
        );
        assert_eq!(
            text_from_utf16le(&[0x0d, 0, 0x61, 0], MAX_TEXT_BYTES),
            Ok("\ra".to_owned())
        );
    }

    #[test]
    fn text_rejects_odd_length_lone_surrogate_and_embedded_nul() {
        assert_eq!(
            text_from_utf16le(&[0x41, 0x00, 0x42], MAX_TEXT_BYTES),
            Err(TextError::OddLength)
        );
        assert_eq!(
            text_from_utf16le(&[0x00, 0xd8, 0x41, 0x00], MAX_TEXT_BYTES),
            Err(TextError::LoneSurrogate)
        );
        assert_eq!(
            text_from_utf16le(&[0x41, 0x00, 0x00, 0x00, 0x42, 0x00], MAX_TEXT_BYTES),
            Err(TextError::EmbeddedNul)
        );
        assert_eq!(
            text_from_utf16le(&[0x00, 0x00], MAX_TEXT_BYTES),
            Err(TextError::Empty)
        );
        assert_eq!(
            text_from_utf16le(&[], MAX_TEXT_BYTES),
            Err(TextError::Empty)
        );
    }

    #[test]
    fn emoji_outside_bmp_survives_both_ways() {
        let text = "привет 🙂 мир";
        let bytes = text_to_utf16le(text, MAX_TEXT_BYTES).unwrap();
        assert_eq!(bytes.len(), text.encode_utf16().count() * 2);
        assert_eq!(text_from_utf16le(&bytes, MAX_TEXT_BYTES).unwrap(), text);
    }

    #[test]
    fn exhausted_limits_are_reported_per_direction() {
        let p = Policy {
            to_remote: false,
            to_local: true,
        };
        assert_eq!(p.offer_for_local_copy(4, 100), Offer::None);
        assert_eq!(
            p.answer_remote_request(FORMAT_TEXT, Some(4), 100),
            Answer::Refuse(Refusal::DirectionOff)
        );
        assert_eq!(p.accept_remote_text(4, 100), Ok(()));
        let q = Policy {
            to_remote: true,
            to_local: false,
        };
        assert_eq!(q.offer_for_local_copy(4, 100), Offer::TextOnly);
        assert_eq!(q.offer_for_local_copy(0, 100), Offer::Refuse);
        assert_eq!(q.offer_for_local_copy(101, 100), Offer::Refuse);
        assert_eq!(q.accept_remote_text(4, 100), Err(Refusal::DirectionOff));
    }

    #[test]
    fn answer_priorities_and_bounds() {
        let p = both();
        assert_eq!(
            p.answer_remote_request(1, Some(4), 100),
            Answer::Refuse(Refusal::UnsupportedFormat(1))
        );
        assert_eq!(
            p.answer_remote_request(FORMAT_TEXT, None, 100),
            Answer::Refuse(Refusal::Empty)
        );
        assert_eq!(
            p.answer_remote_request(FORMAT_TEXT, Some(0), 100),
            Answer::Refuse(Refusal::Empty)
        );
        assert_eq!(
            p.answer_remote_request(FORMAT_TEXT, Some(100), 100),
            Answer::Send(100)
        );
        assert_eq!(
            p.answer_remote_request(FORMAT_TEXT, Some(101), 100),
            Answer::Refuse(Refusal::TooLarge)
        );
        assert!(p.answer_remote_request(FORMAT_TEXT, Some(1), 100).is_send());
        // DirectionOff приоритетнее неподдерживаемого формата.
        assert_eq!(
            Policy::default().answer_remote_request(42, Some(4), 100),
            Answer::Refuse(Refusal::DirectionOff)
        );
    }

    #[test]
    fn disabled_channel_sends_nothing_at_all() {
        let mut ch = Channel::new(Policy::default());
        assert!(ch.start().is_empty());
        assert!(!ch.ready());
        assert!(ch.on_message(&monitor_ready()).is_empty());
        assert!(ch.on_message(&format_list(&[FORMAT_TEXT])).is_empty());
        assert_eq!(ch.offer("текст"), Err(Refusal::DirectionOff));
        assert!(ch.on_message(&format_data_request(FORMAT_TEXT)).is_empty());
        assert!(ch.take_incoming().is_none());
    }

    #[test]
    fn server_monitor_ready_gets_client_capabilities() {
        let mut ch = Channel::new(both());
        assert_eq!(
            ch.on_message(&monitor_ready()),
            vec![capabilities(&[CapSet::general(CAPS_VERSION_1, 0)])]
        );
        assert!(ch.ready());
        assert!(ch.caps_sent());
    }

    #[test]
    fn remote_copy_is_not_delivered_when_direction_is_off() {
        let mut ch = Channel::new(Policy {
            to_remote: true,
            to_local: false,
        });
        assert_eq!(
            ch.on_message(&format_list(&[FORMAT_TEXT])),
            vec![format_list_response(false)]
        );
        let payload = text_to_utf16le("секрет", MAX_TEXT_BYTES).unwrap();
        assert!(
            ch.on_message(&format_data_response(true, &payload))
                .is_empty()
        );
        assert!(ch.take_incoming().is_none());
    }

    #[test]
    fn local_text_is_sent_only_when_requested_and_once() {
        let mut ch = Channel::new(both());
        ch.offer("привет").unwrap();
        let replies = ch.on_message(&format_data_request(FORMAT_TEXT));
        assert_eq!(replies.len(), 1);
        let expected = text_to_utf16le("привет", MAX_TEXT_BYTES).unwrap();
        assert_eq!(replies[0], format_data_response(true, &expected));
        // Отказ для неподдерживаемого формата: тело пустое, флаг FAIL.
        assert_eq!(
            ch.on_message(&format_data_request(1)),
            vec![format_data_response(false, &[])]
        );
        assert!(ch.take_incoming().is_none());
    }

    #[test]
    fn remote_paste_through_both_directions_is_exposed_once() {
        let mut ch = Channel::new(both());
        assert_eq!(
            ch.on_message(&monitor_ready()),
            vec![capabilities(&[CapSet::general(CAPS_VERSION_1, 0)])]
        );
        assert_eq!(
            ch.on_message(&format_list(&[FORMAT_TEXT])),
            vec![format_list_response(true), format_data_request(FORMAT_TEXT)]
        );
        let payload = text_to_utf16le("строка 1\nстрока 2", MAX_TEXT_BYTES).unwrap();
        assert!(
            ch.on_message(&format_data_response(true, &payload))
                .is_empty()
        );
        assert_eq!(ch.take_incoming().as_deref(), Some("строка 1\nстрока 2"));
        assert!(ch.take_incoming().is_none());
    }

    #[test]
    fn failed_or_unsolicited_data_is_ignored() {
        let mut ch = Channel::new(both());
        let payload = text_to_utf16le("x", MAX_TEXT_BYTES).unwrap();
        // Без объявленного формата данные не принимаются.
        assert!(
            ch.on_message(&format_data_response(true, &payload))
                .is_empty()
        );
        ch.on_message(&format_list(&[FORMAT_TEXT]));
        assert!(
            ch.on_message(&format_data_response(false, &payload))
                .is_empty()
        );
        assert!(
            ch.on_message(&format_data_response(true, &[0x41]))
                .is_empty()
        );
        assert!(ch.take_incoming().is_none());
    }

    #[test]
    fn format_list_without_text_is_answered_without_arming() {
        let mut ch = Channel::new(both());
        assert_eq!(
            ch.on_message(&format_list(&[1, 2])),
            vec![format_list_response(true)]
        );
        let payload = text_to_utf16le("x", MAX_TEXT_BYTES).unwrap();
        assert!(
            ch.on_message(&format_data_response(true, &payload))
                .is_empty()
        );
        assert!(ch.take_incoming().is_none());
    }

    #[test]
    fn oversized_and_empty_local_text_are_refused() {
        let mut ch = Channel::new(both());
        assert_eq!(ch.offer(""), Err(Refusal::Empty));
        let big = "a".repeat(MAX_TEXT_BYTES / 2 + 1);
        assert_eq!(ch.offer(&big), Err(Refusal::TooLarge));
        assert_eq!(
            ch.on_message(&format_data_request(FORMAT_TEXT)),
            vec![format_data_response(false, &[])]
        );
    }

    #[test]
    fn exact_limit_is_accepted_and_one_byte_more_is_not() {
        // 262144 байта = ровно половина лимита в символах ASCII.
        let exact = "a".repeat(clipboard_limit_half());
        let bytes = text_to_utf16le(&exact, MAX_TEXT_BYTES).unwrap();
        assert_eq!(bytes.len(), MAX_TEXT_BYTES);
        assert_eq!(
            text_from_utf16le(&bytes, MAX_TEXT_BYTES).unwrap().len(),
            exact.len()
        );
        let over = "a".repeat(clipboard_limit_half() + 1);
        assert_eq!(
            text_to_utf16le(&over, MAX_TEXT_BYTES),
            Err(TextError::TooLarge)
        );
        let mut one_more = bytes.clone();
        one_more.extend_from_slice(&[0x62, 0]);
        assert_eq!(
            text_from_utf16le(&one_more, MAX_TEXT_BYTES),
            Err(TextError::TooLarge)
        );
        let mut channel = Channel::new(both());
        assert_eq!(channel.offer(&over), Err(Refusal::TooLarge));
        assert!(channel.offer(&exact).is_ok());
    }

    fn clipboard_limit_half() -> usize {
        MAX_TEXT_BYTES / 2
    }

    #[test]
    fn policy_can_be_switched_off_at_runtime() {
        let mut ch = Channel::new(both());
        ch.offer("текст").unwrap();
        ch.set_policy(Policy::default());
        // Выключенный канал не отвечает вовсе: тело не уходит в сокет.
        assert!(ch.on_message(&format_data_request(FORMAT_TEXT)).is_empty());
        assert_eq!(ch.policy(), Policy::default());
    }

    #[test]
    fn capabilities_pdus_have_the_exact_ms_rdpeclip_layout() {
        // 8 байт заголовка + cCapabilitiesSets(2) + pad1(2) + общий набор(12):
        // dataLen = 16, первый набор начинается со смещения 12 от PDU.
        let expected = vec![
            7, 0, 0, 0, 16, 0, 0, 0, 1, 0, 0, 0, 1, 0, 12, 0, 1, 0, 0, 0, 0, 0, 0, 0,
        ];
        assert_eq!(
            capabilities(&[CapSet::general(CAPS_VERSION_1, 0)]),
            expected
        );
        assert_eq!(
            decode(&expected),
            Ok(Msg::Capabilities(vec![CapSet::general(1, 0)]))
        );
    }

    #[test]
    fn microsoft_server_capabilities_example_decodes() {
        // MS-RDPECLIP §4.1.1: msgType 7, dataLen 16, один общий набор длины 12,
        // версия 2, generalFlags 0x000E.
        let example = [
            7u8, 0, 0, 0, 16, 0, 0, 0, 1, 0, 0, 0, 1, 0, 12, 0, 2, 0, 0, 0, 14, 0, 0, 0,
        ];
        let msg = decode(&example).expect("MS example must decode");
        match msg {
            Msg::Capabilities(sets) => {
                assert_eq!(sets.len(), 1);
                assert_eq!(sets[0].general_flags(), Some((2, 0x000E)));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn file_contents_request_is_not_a_capabilities_ack() {
        let mut pdu = vec![8u8, 0, 0, 0, 24, 0, 0, 0];
        pdu.extend_from_slice(&[0u8; 24]);
        match decode(&pdu) {
            Ok(Msg::Other { kind, .. }) => assert_eq!(kind, MSG_FILE_CONTENTS_REQUEST),
            other => panic!("0x0008 must stay an unknown/file PDU, got {other:?}"),
        }
    }

    #[test]
    fn monitor_ready_with_a_body_is_rejected() {
        // MS-RDPECLIP §2.2.1.1: у Monitor Ready dataLen = 0. Иначе это мусор,
        // который нельзя принимать за валидный PDU (найдено пробой волны 45).
        let mut pdu = vec![1u8, 0, 0, 0, 2, 0, 0, 0];
        pdu.extend_from_slice(&[0xFF, 0xEE]);
        assert_eq!(decode(&pdu), Err(DecodeError::LengthMismatch));
        // Нулевое тело по-прежнему принимается, и повторный PDU разбирается.
        assert_eq!(decode(&monitor_ready()), Ok(Msg::MonitorReady));
    }

    #[test]
    fn capabilities_roundtrip_keeps_unknown_sets_verbatim() {
        let sets = vec![
            CapSet::general(2, CB_STREAM_FILECLIP_ENABLED | CB_USE_LONG_FORMAT_NAMES),
            CapSet {
                kind: 0x00fe,
                body: vec![1, 2, 3, 4, 5],
            },
        ];
        let bytes = capabilities(&sets);
        let decoded = decode(&bytes).expect("capabilities decode");
        assert_eq!(decoded, Msg::Capabilities(sets));
        if let Msg::Capabilities(sets) = decoded {
            assert_eq!(capabilities(&sets), bytes, "lossless re-encode");
        }
    }

    #[test]
    fn general_set_reports_version_and_flags() {
        let set = CapSet::general(2, CB_CAN_LOCK_CLIPDATA | CB_FILECLIP_NO_FILE_PATHS);
        // 0x0010 | 0x0008 — маски MS-RDPECLIP §2.2.2.1.1.1.
        assert_eq!(set.general_flags(), Some((2, 0x18)));
        assert_eq!(
            CapSet {
                kind: 0x0002,
                body: vec![0; 8]
            }
            .general_flags(),
            None
        );
        assert_eq!(
            CapSet::general(1, 0).encoded_len(),
            usize::from(CAPS_GENERAL_LEN)
        );
    }

    #[test]
    fn capability_set_count_and_lengths_are_checked_strictly() {
        let with_body = |body: Vec<u8>| {
            let mut pdu = vec![7u8, 0, 0, 0];
            pdu.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
            pdu.extend_from_slice(&body);
            pdu
        };
        // Заявлено два набора, пришёл один.
        let mut one_set = vec![1u8, 0];
        one_set.extend_from_slice(&CapSet::general(1, 0).kind.to_le_bytes());
        one_set.extend_from_slice(&CAPS_GENERAL_LEN.to_le_bytes());
        one_set.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0]);
        let mut two_declared = one_set.clone();
        two_declared[0] = 2;
        assert_eq!(
            decode(&with_body(two_declared)),
            Err(DecodeError::BadCapabilities)
        );
        // lengthCapability меньше заголовка набора.
        assert_eq!(
            decode(&with_body(vec![1, 0, 1, 0, 3, 0, 1, 0])),
            Err(DecodeError::BadCapabilities)
        );
        // lengthCapability больше остатка тела.
        assert_eq!(
            decode(&with_body(vec![1, 0, 1, 0, 255, 255])),
            Err(DecodeError::BadCapabilities)
        );
        // Хвост после последнего набора.
        let mut trailing = one_set.clone();
        trailing.push(99);
        assert_eq!(
            decode(&with_body(trailing)),
            Err(DecodeError::BadCapabilities)
        );
        // Пустое тело и тело без набора.
        assert_eq!(
            decode(&with_body(vec![])),
            Err(DecodeError::BadCapabilities)
        );
        assert_eq!(
            decode(&with_body(vec![0, 0])),
            Err(DecodeError::BadCapabilities)
        );
        // Больше восьми наборов и тело сверх 512 байт.
        let mut nine = vec![9u8, 0];
        nine.extend_from_slice(&[0; 10]);
        assert_eq!(decode(&with_body(nine)), Err(DecodeError::BadCapabilities));
        assert_eq!(
            decode(&with_body(vec![0; MAX_CAPS_PAYLOAD + 2])),
            Err(DecodeError::BadCapabilities)
        );
    }

    #[test]
    fn every_truncation_of_a_capabilities_pdu_is_refused_without_panic() {
        let valid = capabilities(&[CapSet::general(2, 0xF)]);
        for len in 0..valid.len() {
            assert!(
                decode(&valid[..len]).is_err(),
                "truncation {len} must not decode"
            );
        }
        assert!(decode(&valid).is_ok());
        // 512 нулевых байт — не PDU возможностей.
        assert!(decode(&vec![0u8; MAX_CAPS_PAYLOAD]).is_err());
    }

    #[test]
    fn encoded_capabilities_are_always_consistent_with_their_own_count() {
        // Даже при переполнении лимита число наборов совпадает с их количеством.
        let many: Vec<CapSet> = (0..32)
            .map(|i| CapSet {
                kind: 0x0100 + i,
                body: vec![7; 64],
            })
            .collect();
        let bytes = capabilities(&many);
        let decoded = decode(&bytes).expect("consistent header");
        let Msg::Capabilities(sets) = decoded else {
            panic!("expected capabilities");
        };
        assert!(sets.len() <= MAX_CAPS_SETS);
        assert!(bytes.len() - HEADER_LEN <= MAX_CAPS_PAYLOAD);
    }

    #[test]
    fn server_capabilities_are_recorded_and_never_acknowledged() {
        let server = capabilities(&[CapSet::general(2, CB_CAN_LOCK_CLIPDATA)]);
        let mut ch = Channel::new(both());
        // Серверные возможности ничем не подтверждаются: ответа нет.
        assert!(ch.on_message(&server).is_empty());
        assert_eq!(ch.server_general(), Some((2, CB_CAN_LOCK_CLIPDATA)));
        // И повторное объявление ничего не порождает.
        assert!(ch.on_message(&server).is_empty());

        let mut off = Channel::new(Policy::default());
        assert!(off.on_message(&server).is_empty());
        assert_eq!(off.server_general(), None);
    }

    #[test]
    fn client_declares_capabilities_only_after_server_monitor_ready() {
        let mut ch = Channel::new(both());
        // Открытие канала не отправляет ничего: инициатор — сервер.
        assert!(ch.start().is_empty());
        assert!(!ch.caps_sent());
        let first = ch.on_message(&monitor_ready());
        assert_eq!(
            first,
            vec![capabilities(&[CapSet::general(CAPS_VERSION_1, 0)])]
        );
        assert!(ch.caps_sent());
        assert!(ch.ready());
    }

    #[test]
    fn repeated_monitor_ready_is_not_answered_again() {
        let mut ch = Channel::new(both());
        assert_eq!(ch.on_message(&monitor_ready()).len(), 1);
        assert!(ch.on_message(&monitor_ready()).is_empty());
        assert!(ch.ready());
    }

    #[test]
    fn monitor_ready_is_never_sent_by_the_client() {
        let mut ch = Channel::new(both());
        ch.offer("текст").unwrap();
        let mut all = ch.start();
        all.extend(ch.on_message(&monitor_ready()));
        all.extend(ch.on_message(&monitor_ready()));
        all.extend(ch.announce());
        for pdu in all {
            assert_ne!(
                u16::from_le_bytes([pdu[0], pdu[1]]),
                MSG_MONITOR_READY,
                "client must never send Monitor Ready"
            );
        }
    }

    #[test]
    fn paste_request_needs_direction_ready_and_format() {
        let mut off = Channel::new(Policy::default());
        assert_eq!(off.request_text(), Err(Refusal::DirectionOff));

        let mut early = Channel::new(both());
        assert_eq!(early.request_text(), Err(Refusal::NotReady));

        // Готовность без согласованного формата — всё ещё отказ.
        early.on_message(&monitor_ready());
        assert_eq!(early.request_text(), Err(Refusal::NotReady));

        // Список с текстом сразу несёт запрос данных: направление «из
        // удалённого» не ждёт отдельного действия приложения.
        assert_eq!(
            early.on_message(&format_list(&[FORMAT_TEXT])),
            vec![format_list_response(true), format_data_request(FORMAT_TEXT)]
        );
        assert!(early.awaiting_reply());
        assert_eq!(early.request_text(), Err(Refusal::Pending));
    }

    #[test]
    fn a_remote_list_arms_exactly_one_request_and_a_new_list_rearms_it() {
        let mut ch = Channel::new(both());
        ch.on_message(&monitor_ready());
        let first = ch.on_message(&format_list(&[FORMAT_TEXT]));
        let requests = first
            .iter()
            .filter(|pdu| u16::from_le_bytes([pdu[0], pdu[1]]) == MSG_FORMAT_DATA_REQUEST)
            .count();
        assert_eq!(requests, 1, "один список — один запрос данных");
        // Повтор того же списка до ответа: старый запрос снимается, новый идёт.
        let second = ch.on_message(&format_list(&[FORMAT_TEXT]));
        assert_eq!(second.len(), 2);
        assert!(ch.awaiting_reply());
        // Список без текста запроса не порождает и снимает прежнюю готовность.
        let third = ch.on_message(&format_list(&[1, 2]));
        assert_eq!(third, vec![format_list_response(true)]);
        assert!(!ch.awaiting_reply());
        assert_eq!(ch.request_text(), Err(Refusal::NotReady));
    }

    #[test]
    fn answer_clears_the_pending_request_even_when_refused() {
        let mut ch = Channel::new(both());
        ch.on_message(&monitor_ready());
        ch.on_message(&format_list(&[FORMAT_TEXT]));
        ch.on_message(&format_data_response(false, &[]));
        assert!(!ch.awaiting_reply());
        assert!(ch.take_incoming().is_none());

        ch.request_text().expect("повторный запрос после отказа");
        let ok = text_to_utf16le("ok", MAX_TEXT_BYTES).unwrap();
        ch.on_message(&format_data_response(true, &ok));
        assert_eq!(ch.take_incoming().as_deref(), Some("ok"));
    }

    #[test]
    fn paste_request_does_not_send_when_only_outgoing_is_allowed() {
        let mut ch = Channel::new(Policy {
            to_remote: true,
            to_local: false,
        });
        ch.on_message(&monitor_ready());
        assert_eq!(ch.request_text(), Err(Refusal::DirectionOff));
        assert!(!ch.awaiting_reply());
    }

    #[test]
    fn announce_sends_one_format_list_only_when_ready_and_allowed() {
        let mut ch = Channel::new(both());
        ch.offer("текст").expect("offer");
        // Канал ещё не готов: объявлять нечего.
        assert!(ch.announce().is_empty());

        ch.on_message(&monitor_ready());
        assert_eq!(ch.announce(), vec![format_list(&[FORMAT_TEXT])]);

        // Направление «в удалённый» выключено — объявления нет.
        ch.set_policy(Policy {
            to_remote: false,
            to_local: true,
        });
        assert!(ch.announce().is_empty());

        // Без локального текста объявлять тоже нечего.
        let mut empty = Channel::new(both());
        empty.on_message(&monitor_ready());
        assert!(empty.announce().is_empty());
    }

    #[test]
    fn caution_names_exactly_the_blocked_direction() {
        assert_eq!(
            Policy {
                to_remote: false,
                to_local: false
            }
            .caution(),
            Some(Caution::NotAdvertised)
        );
        assert_eq!(
            Policy {
                to_remote: true,
                to_local: false
            }
            .caution(),
            Some(Caution::LocalPasteBlocked)
        );
        assert_eq!(
            Policy {
                to_remote: false,
                to_local: true
            }
            .caution(),
            Some(Caution::RemotePasteBlocked)
        );
        assert_eq!(
            Policy {
                to_remote: true,
                to_local: true
            }
            .caution(),
            None
        );
    }

    #[test]
    fn caution_wording_matches_the_flag_it_explains() {
        let off = Caution::NotAdvertised.describe();
        assert!(off.contains("не объявляется"), "{off}");
        let local = Caution::LocalPasteBlocked.describe();
        assert!(local.contains("из удалённого сеанса запрещена"), "{local}");
        let remote = Caution::RemotePasteBlocked.describe();
        assert!(remote.contains("в удалённом сеансе запрещена"), "{remote}");
        // Ни одно предупреждение не обещает передачу файлов или изображений.
        for text in [off, local, remote] {
            assert!(!text.contains("файл"), "{text}");
            assert!(!text.contains("изображ"), "{text}");
        }
    }
}
