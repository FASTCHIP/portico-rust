//! Канал перенаправления устройств RDP (MS-RDPDR): раскладки PDU на проводе.
//!
//! Первоисточник — имплементация, interoperable с Windows: FreeRDP 3.30.0
//! (`channels/rdpdr/server/rdpdr_main.c`, `channels/rdpdr/client/irp.c`,
//! `include/freerdp/channels/rdpdr.h`, `include/freerdp/settings_types.h`).
//! Модуль описывает только байты: ни буфера обмена ОС, ни устройств, ни дисков
//! здесь нет — что делать с разобранным PDU, решает вызывающая сторона.
//!
//! Заголовок любого PDU — 4 байта: Component (2) + PacketId (2); полей Length,
//! ClientId и Reserved в заголовке нет ([MS-RDPEFS] 2.2.1.1, Shared Header;
//! в терминах этого модуля — `HEADER_LEN`). Коды пакетов — ASCII-мнемоники.

/// Длина заголовка PDU: Component (2 байта) + PacketId (2 байта).
pub const HEADER_LEN: usize = 4;
/// `RDPDR_CTYP_CORE` — ядро канала (байты `72 44`).
pub const COMPONENT_CORE: u16 = 0x4472;
/// `RDPDR_CTYP_PRN` — печатный компонент (байты `52 50`).
pub const COMPONENT_PRN: u16 = 0x5052;

/// Коды пакетов ядра — ASCII-мнемоники (`include/freerdp/channels/rdpdr.h:73-88`).
pub const PKT_SERVER_ANNOUNCE: u16 = 0x496E;
pub const PKT_CLIENT_ID_CONFIRM: u16 = 0x4343;
pub const PKT_CLIENT_NAME: u16 = 0x434E;
pub const PKT_DEVICE_LIST_ANNOUNCE: u16 = 0x4441;
pub const PKT_DEVICE_REPLY: u16 = 0x6472;
pub const PKT_DEVICE_IO_REQUEST: u16 = 0x4952;
pub const PKT_DEVICE_IO_COMPLETION: u16 = 0x4943;
pub const PKT_SERVER_CAPABILITY: u16 = 0x5350;
pub const PKT_CLIENT_CAPABILITY: u16 = 0x4350;
pub const PKT_DEVICE_LIST_REMOVE: u16 = 0x444D;
pub const PKT_USER_LOGGED_ON: u16 = 0x554C;

/// `MajorFunction` (`enum IRP_MJ`, `include/freerdp/channels/rdpdr.h`).
pub const IRP_CREATE: u32 = 0x0000_0000;
pub const IRP_CLOSE: u32 = 0x0000_0002;
pub const IRP_READ: u32 = 0x0000_0003;
pub const IRP_WRITE: u32 = 0x0000_0004;
pub const IRP_DIRECTORY_CONTROL: u32 = 0x0000_000C;
pub const IRP_DEVICE_CONTROL: u32 = 0x0000_000E;

/// `MinorFunction` для `IRP_MJ_DIRECTORY_CONTROL` (`enum IRP_MN`, там же).
pub const IRP_MN_QUERY_DIRECTORY: u32 = 0x0000_0001;
pub const IRP_MN_NOTIFY_CHANGE_DIRECTORY: u32 = 0x0000_0002;

/// `FILE_INFORMATION_CLASS`, который канал отдаёт в `IRP_MN_QUERY_DIRECTORY`
/// (`FILE_DIRECTORY_INFORMATION`, MS-FSCC 2.4.10).
pub const FILE_DIRECTORY_INFORMATION: u32 = 0x0000_0001;

/// Типы устройств (`include/freerdp/settings_types.h:459-466`).
pub const DTYP_SERIAL: u32 = 0x0000_0001;
pub const DTYP_PARALLEL: u32 = 0x0000_0002;
pub const DTYP_PRINT: u32 = 0x0000_0004;
pub const DTYP_FILESYSTEM: u32 = 0x0000_0008;
pub const DTYP_SMARTCARD: u32 = 0x0000_0020;

/// `PreferredDosName` в записи списка устройств: ровно 8 байт.
pub const DOS_NAME_LEN: usize = 8;
/// Фиксированная часть записи DeviceListAnnounce без имени: 4+4+8+4 = 20 байт.
pub const DEVICE_ENTRY_FIXED_LEN: usize = 20;
/// IRP-заголовок: DeviceId, FileId, CompletionId, MajorFunction, MinorFunction
/// — пять UINT32 (20 байт после заголовка канала).
pub const IRP_HEADER_LEN: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// Байтов не хватило на объявленное поле или заголовок.
    Truncated,
    /// Объявленное количество не совпало с фактическим содержимым.
    LengthMismatch,
}

/// Запись DeviceListAnnounceRequest (`rdpdr_main.c:1417-1436`):
/// DeviceType (4), DeviceId (4), PreferredDosName (8), DeviceDataLength (4), данные.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceAnnounce {
    pub device_type: u32,
    pub device_id: u32,
    /// Ровно 8 байт, дополнено нулями; байты выше `0x7F` на проводе заменяются на `'_'`.
    pub preferred_dos_name: [u8; DOS_NAME_LEN],
    pub device_data: Vec<u8>,
}

/// Тело IRP_FILE_OPEN (IRP_MJ_CREATE) после 20-байтового IRP-заголовка.
/// Порядок и размеры — `channels/rdpdr/server/rdpdr_main.c:2510-2523`:
/// DesiredAccess (4), AllocationSize (8 — два UINT32), FileAttributes (4),
/// SharedAccess (4), CreateDisposition (4), CreateOptions (4),
/// PathLength (4, в байтах), путь UTF-16LE.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileOpenRequest {
    pub desired_access: u32,
    pub allocation_size: u64,
    pub file_attributes: u32,
    pub shared_access: u32,
    pub create_disposition: u32,
    pub create_options: u32,
    /// Ровно PathLength байт UTF-16LE, как объявлено в пакете.
    pub path: Vec<u8>,
}

/// PDU канала RDP. Тела, которые модуль не разбирает до конца, остаются
/// непрозрачными байтами; неизвестные коды — `Other`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pdu {
    /// ServerAnnounceRequest (сервер → клиент): VersionMajor, VersionMinor, ClientId.
    ServerAnnounceRequest {
        version_major: u16,
        version_minor: u16,
        client_id: u32,
    },
    /// ClientIdConfirm: ответ клиента на announce и подтверждение сервера после
    /// ClientName. Один и тот же расклад: VersionMajor, VersionMinor, ClientId.
    ClientIdConfirm {
        version_major: u16,
        version_minor: u16,
        client_id: u32,
    },
    /// ClientNameRequest: UnicodeFlag (младший бит — флаг, остальные игнорируются),
    /// CodePage (обязан быть 0), ComputerNameLen (в байтах, с завершающим NUL),
    /// имя UTF-16LE.
    ClientNameRequest {
        unicode_flag: u32,
        code_page: u32,
        computer_name: Vec<u8>,
    },
    /// DeviceListAnnounceRequest: DeviceCount, затем записи устройств.
    DeviceListAnnounceRequest { devices: Vec<DeviceAnnounce> },
    /// DeviceReply (сервер → клиент): DeviceId, ResultCode.
    DeviceReply { device_id: u32, result_code: u32 },
    /// IRP_DEVICE_IOREQUEST: IRP-заголовок плюс тело (разбирается отдельно,
    /// например `parse_file_open`).
    IoRequest {
        device_id: u32,
        file_id: u32,
        completion_id: u32,
        major_function: u32,
        minor_function: u32,
        body: Vec<u8>,
    },
    /// IRP_DEVICE_IOCOMPLETION: DeviceId, CompletionId, IoStatus — 12 байт
    /// после заголовка канала (`rdpdr_utils.c:272-287`).
    IoCompletion {
        device_id: u32,
        completion_id: u32,
        status: i32,
    },
    /// UserLoggedOn — тело пустое.
    UserLoggedOn,
    /// Любой другой пакет: код и сырое тело.
    Other { packet_id: u16, body: Vec<u8> },
}

fn put_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.bytes.len() - self.pos < n {
            return Err(DecodeError::Truncated);
        }
        let slice = &self.bytes[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }
    fn u16(&mut self) -> Result<u16, DecodeError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32, DecodeError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn i32(&mut self) -> Result<i32, DecodeError> {
        Ok(self.u32()? as i32)
    }
    fn rest(&mut self) -> Vec<u8> {
        let slice = self.bytes[self.pos..].to_vec();
        self.pos = self.bytes.len();
        slice
    }
}

/// Сериализация PDU в байты канала: заголовок Component/PacketId плюс тело.
pub fn encode(pdu: &Pdu) -> Vec<u8> {
    let mut out = Vec::new();
    match pdu {
        Pdu::ServerAnnounceRequest {
            version_major,
            version_minor,
            client_id,
        } => {
            put_u16(&mut out, COMPONENT_CORE);
            put_u16(&mut out, PKT_SERVER_ANNOUNCE);
            put_u16(&mut out, *version_major);
            put_u16(&mut out, *version_minor);
            put_u32(&mut out, *client_id);
        }
        Pdu::ClientIdConfirm {
            version_major,
            version_minor,
            client_id,
        } => {
            put_u16(&mut out, COMPONENT_CORE);
            put_u16(&mut out, PKT_CLIENT_ID_CONFIRM);
            put_u16(&mut out, *version_major);
            put_u16(&mut out, *version_minor);
            put_u32(&mut out, *client_id);
        }
        Pdu::ClientNameRequest {
            unicode_flag,
            code_page,
            computer_name,
        } => {
            put_u16(&mut out, COMPONENT_CORE);
            put_u16(&mut out, PKT_CLIENT_NAME);
            put_u32(&mut out, *unicode_flag);
            put_u32(&mut out, *code_page);
            put_u32(&mut out, computer_name.len() as u32);
            out.extend_from_slice(computer_name);
        }
        Pdu::DeviceListAnnounceRequest { devices } => {
            put_u16(&mut out, COMPONENT_CORE);
            put_u16(&mut out, PKT_DEVICE_LIST_ANNOUNCE);
            put_u32(&mut out, devices.len() as u32);
            for device in devices {
                put_u32(&mut out, device.device_type);
                put_u32(&mut out, device.device_id);
                out.extend_from_slice(&device.preferred_dos_name);
                put_u32(&mut out, device.device_data.len() as u32);
                out.extend_from_slice(&device.device_data);
            }
        }
        Pdu::DeviceReply {
            device_id,
            result_code,
        } => {
            put_u16(&mut out, COMPONENT_CORE);
            put_u16(&mut out, PKT_DEVICE_REPLY);
            put_u32(&mut out, *device_id);
            put_u32(&mut out, *result_code);
        }
        Pdu::IoRequest {
            device_id,
            file_id,
            completion_id,
            major_function,
            minor_function,
            body,
        } => {
            put_u16(&mut out, COMPONENT_CORE);
            put_u16(&mut out, PKT_DEVICE_IO_REQUEST);
            put_u32(&mut out, *device_id);
            put_u32(&mut out, *file_id);
            put_u32(&mut out, *completion_id);
            put_u32(&mut out, *major_function);
            put_u32(&mut out, *minor_function);
            out.extend_from_slice(body);
        }
        Pdu::IoCompletion {
            device_id,
            completion_id,
            status,
        } => {
            put_u16(&mut out, COMPONENT_CORE);
            put_u16(&mut out, PKT_DEVICE_IO_COMPLETION);
            put_u32(&mut out, *device_id);
            put_u32(&mut out, *completion_id);
            put_u32(&mut out, *status as u32);
        }
        Pdu::UserLoggedOn => {
            put_u16(&mut out, COMPONENT_CORE);
            put_u16(&mut out, PKT_USER_LOGGED_ON);
        }
        Pdu::Other { packet_id, body } => {
            put_u16(&mut out, COMPONENT_CORE);
            put_u16(&mut out, *packet_id);
            out.extend_from_slice(body);
        }
    }
    out
}

/// Строгий разбор одного PDU: короткий заголовок — `Truncated`, несовпадение
/// объявленных длин — `LengthMismatch`. Чужой Component и неизвестный код
/// возвращаются как `Other` с сырым телом.
pub fn decode(bytes: &[u8]) -> Result<Pdu, DecodeError> {
    let mut r = Reader::new(bytes);
    let component = r.u16()?;
    let packet_id = r.u16()?;
    if component != COMPONENT_CORE {
        return Ok(Pdu::Other {
            packet_id,
            body: r.rest(),
        });
    }
    match packet_id {
        PKT_SERVER_ANNOUNCE => Ok(Pdu::ServerAnnounceRequest {
            version_major: r.u16()?,
            version_minor: r.u16()?,
            client_id: r.u32()?,
        }),
        PKT_CLIENT_ID_CONFIRM => Ok(Pdu::ClientIdConfirm {
            version_major: r.u16()?,
            version_minor: r.u16()?,
            client_id: r.u32()?,
        }),
        PKT_CLIENT_NAME => {
            let unicode_flag = r.u32()?;
            let code_page = r.u32()?;
            let name_len = r.u32()? as usize;
            let name = r.take(name_len)?.to_vec();
            Ok(Pdu::ClientNameRequest {
                unicode_flag: unicode_flag & 1,
                code_page,
                computer_name: name,
            })
        }
        PKT_DEVICE_LIST_ANNOUNCE => {
            let count = r.u32()? as usize;
            let mut devices = Vec::with_capacity(count.min(64));
            for _ in 0..count {
                let device_type = r.u32()?;
                let device_id = r.u32()?;
                let name = r.take(DOS_NAME_LEN)?;
                let mut preferred_dos_name = [0_u8; DOS_NAME_LEN];
                preferred_dos_name.copy_from_slice(name);
                let data_len = r.u32()? as usize;
                let device_data = r.take(data_len)?.to_vec();
                devices.push(DeviceAnnounce {
                    device_type,
                    device_id,
                    preferred_dos_name,
                    device_data,
                });
            }
            if r.pos != bytes.len() {
                return Err(DecodeError::LengthMismatch);
            }
            Ok(Pdu::DeviceListAnnounceRequest { devices })
        }
        PKT_DEVICE_REPLY => Ok(Pdu::DeviceReply {
            device_id: r.u32()?,
            result_code: r.u32()?,
        }),
        PKT_DEVICE_IO_REQUEST => {
            let request = Pdu::IoRequest {
                device_id: r.u32()?,
                file_id: r.u32()?,
                completion_id: r.u32()?,
                major_function: r.u32()?,
                minor_function: r.u32()?,
                body: Vec::new(),
            };
            let mut filled = request;
            if let Pdu::IoRequest { body, .. } = &mut filled {
                *body = r.rest();
            }
            Ok(filled)
        }
        PKT_DEVICE_IO_COMPLETION => Ok(Pdu::IoCompletion {
            device_id: r.u32()?,
            completion_id: r.u32()?,
            status: r.i32()?,
        }),
        PKT_USER_LOGGED_ON => {
            if r.pos != bytes.len() {
                return Err(DecodeError::LengthMismatch);
            }
            Ok(Pdu::UserLoggedOn)
        }
        other => Ok(Pdu::Other {
            packet_id: other,
            body: r.rest(),
        }),
    }
}

/// Тело IRP_FILE_OPEN после 20-байтового IRP-заголовка: строгий разбор
/// в порядке, зафиксированном в `rdpdr_main.c:2510-2523`.
pub fn parse_file_open(body: &[u8]) -> Result<FileOpenRequest, DecodeError> {
    let mut r = Reader::new(body);
    let desired_access = r.u32()?;
    let allocation_low = r.u32()?;
    let allocation_high = r.u32()?;
    let file_attributes = r.u32()?;
    let shared_access = r.u32()?;
    let create_disposition = r.u32()?;
    let create_options = r.u32()?;
    let path_len = r.u32()? as usize;
    let path = r.take(path_len)?.to_vec();
    if r.pos != body.len() {
        return Err(DecodeError::LengthMismatch);
    }
    Ok(FileOpenRequest {
        desired_access,
        allocation_size: u64::from(allocation_low) | (u64::from(allocation_high) << 32),
        file_attributes,
        shared_access,
        create_disposition,
        create_options,
        path,
    })
}

/// Сериализация тела IRP_FILE_OPEN в том же порядке; AllocationSize уходит
/// двумя UINT32, младшим первым.
pub fn encode_file_open(request: &FileOpenRequest) -> Vec<u8> {
    let mut out = Vec::new();
    put_u32(&mut out, request.desired_access);
    put_u32(&mut out, request.allocation_size as u32);
    put_u32(&mut out, (request.allocation_size >> 32) as u32);
    put_u32(&mut out, request.file_attributes);
    put_u32(&mut out, request.shared_access);
    put_u32(&mut out, request.create_disposition);
    put_u32(&mut out, request.create_options);
    put_u32(&mut out, request.path.len() as u32);
    out.extend_from_slice(&request.path);
    out
}

/// Тело `IRP_MJ_DIRECTORY_CONTROL` / `IRP_MN_QUERY_DIRECTORY` после 20-байтового
/// IRP-заголовка: FsInformationClass (4), InitialQuery (1), PathLength (4),
/// Padding (23), путь UTF-16LE. Так его пишет независимый сервер
/// (`rdpdr_server_send_device_query_directory_request`,
/// `channels/rdpdr/server/rdpdr_main.c:2626-2678`), так же читает настоящий
/// клиент (`drive_process_irp_query_directory`,
/// `channels/drive/client/drive_main.c:641-660`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryDirectoryRequest {
    pub fs_information_class: u32,
    /// Первый запрос по дескриптору: перечисление начинается заново, путь
    /// задаёт каталог и маску. Ноль — следующий элемент того же перечисления,
    /// путь при этом пуст.
    pub initial_query: bool,
    /// Ровно PathLength байт UTF-16LE, как объявлено в пакете.
    pub path: Vec<u8>,
}

/// Длина неизменной части тела запроса: 4 + 1 + 4 + 23.
pub const QUERY_DIRECTORY_PREFIX_LEN: usize = 32;

/// Строгий разбор тела запроса каталога. Padding не проверяется на нули:
/// значение этих байт протоколом не задано, а длина уже зафиксирована.
pub fn parse_query_directory(body: &[u8]) -> Result<QueryDirectoryRequest, DecodeError> {
    let mut r = Reader::new(body);
    let fs_information_class = r.u32()?;
    let initial = r.take(1)?[0];
    let path_len = r.u32()? as usize;
    r.take(QUERY_DIRECTORY_PREFIX_LEN - 9)?;
    let path = r.take(path_len)?.to_vec();
    if r.pos != body.len() {
        return Err(DecodeError::LengthMismatch);
    }
    Ok(QueryDirectoryRequest {
        fs_information_class,
        initial_query: initial != 0,
        path,
    })
}

/// Сериализация тела запроса каталога в том же порядке, с нулевым padding.
pub fn encode_query_directory(request: &QueryDirectoryRequest) -> Vec<u8> {
    let mut out = Vec::with_capacity(QUERY_DIRECTORY_PREFIX_LEN + request.path.len());
    put_u32(&mut out, request.fs_information_class);
    out.push(u8::from(request.initial_query));
    put_u32(&mut out, request.path.len() as u32);
    out.extend_from_slice(&[0u8; 23]);
    out.extend_from_slice(&request.path);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn le16(v: u16) -> [u8; 2] {
        v.to_le_bytes()
    }

    fn announce_bytes(version_major: u16, version_minor: u16, client_id: u32) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&le16(COMPONENT_CORE));
        out.extend_from_slice(&le16(PKT_SERVER_ANNOUNCE));
        out.extend_from_slice(&le16(version_major));
        out.extend_from_slice(&le16(version_minor));
        out.extend_from_slice(&client_id.to_le_bytes());
        out
    }

    #[test]
    fn packet_codes_are_ascii_mnemonics_not_small_numbers() {
        assert_eq!(COMPONENT_CORE, u16::from_le_bytes(*b"rD"));
        assert_eq!(COMPONENT_PRN, u16::from_le_bytes(*b"RP"));
        assert_eq!(PKT_SERVER_ANNOUNCE, u16::from_le_bytes(*b"nI"));
        assert_eq!(PKT_CLIENT_ID_CONFIRM, u16::from_le_bytes(*b"CC"));
        assert_eq!(PKT_CLIENT_NAME, u16::from_le_bytes(*b"NC"));
        assert_eq!(PKT_DEVICE_LIST_ANNOUNCE, u16::from_le_bytes(*b"AD"));
        assert_eq!(PKT_DEVICE_REPLY, u16::from_le_bytes(*b"rd"));
        assert_eq!(PKT_DEVICE_IO_REQUEST, u16::from_le_bytes(*b"RI"));
        assert_eq!(PKT_DEVICE_IO_COMPLETION, u16::from_le_bytes(*b"CI"));
        assert_eq!(PKT_SERVER_CAPABILITY, u16::from_le_bytes(*b"PS"));
        assert_eq!(PKT_CLIENT_CAPABILITY, u16::from_le_bytes(*b"PC"));
        assert_eq!(PKT_DEVICE_LIST_REMOVE, u16::from_le_bytes(*b"MD"));
        assert_eq!(PKT_USER_LOGGED_ON, u16::from_le_bytes(*b"LU"));
    }

    #[test]
    fn header_is_component_and_packet_id_only() {
        // [MS-RDPEFS] 2.2.1.1: общий заголовок — ровно Component (2) + PacketId (2),
        // поля длины пакета в нём нет. Проверяем на двух разных кодах пакетов.
        assert_eq!(HEADER_LEN, 4, "заголовок RDPDR — четыре байта");
        for packet in [PKT_SERVER_ANNOUNCE, PKT_USER_LOGGED_ON] {
            let body = [0xA5, 0x5A];
            let bytes = encode(&Pdu::Other {
                packet_id: packet,
                body: body.to_vec(),
            });
            assert_eq!(&bytes[..2], b"rD", "Component идёт первым");
            assert_eq!(
                u16::from_le_bytes([bytes[2], bytes[3]]),
                packet,
                "PacketId идёт сразу за Component"
            );
            assert_eq!(&bytes[4..], &body, "тело начинается с пятого байта");
        }
        // Рамка с ведущим u32 PacketLength (8-байтовый вариант) не должна
        // разбираться как наш PDU: её первый u16 — не Component.
        let mut wrong = Vec::new();
        wrong.extend_from_slice(&8_u32.to_le_bytes());
        wrong.extend_from_slice(b"rD");
        wrong.extend_from_slice(&PKT_SERVER_ANNOUNCE.to_le_bytes());
        assert!(matches!(
            decode(&wrong),
            Ok(Pdu::Other { packet_id: 0, .. })
        ));
    }

    #[test]
    fn server_announce_encodes_to_the_exact_wire_bytes() {
        let bytes = encode(&Pdu::ServerAnnounceRequest {
            version_major: 1,
            version_minor: 0x0D,
            client_id: 0x0102_0304,
        });
        assert_eq!(
            bytes,
            announce_bytes(1, 0x0D, 0x0102_0304),
            "заголовок — 4 байта Component/PacketId, затем VersionMajor, VersionMinor, ClientId"
        );
        assert_eq!(bytes.len(), HEADER_LEN + 8);
        assert_eq!(
            decode(&bytes).unwrap(),
            Pdu::ServerAnnounceRequest {
                version_major: 1,
                version_minor: 0x0D,
                client_id: 0x0102_0304,
            }
        );
    }

    #[test]
    fn client_id_confirm_shares_the_announce_body_layout() {
        let bytes = encode(&Pdu::ClientIdConfirm {
            version_major: 1,
            version_minor: 5,
            client_id: 7,
        });
        let mut expected = announce_bytes(1, 5, 7);
        expected[2] = PKT_CLIENT_ID_CONFIRM as u8;
        expected[3] = (PKT_CLIENT_ID_CONFIRM >> 8) as u8;
        assert_eq!(bytes, expected);
        assert_eq!(
            decode(&bytes).unwrap(),
            Pdu::ClientIdConfirm {
                version_major: 1,
                version_minor: 5,
                client_id: 7,
            }
        );
    }

    #[test]
    fn client_name_request_carries_flag_code_page_and_utf16_name() {
        let name: Vec<u8> = "qa\0"
            .encode_utf16()
            .flat_map(|c| c.to_le_bytes())
            .collect();
        let bytes = encode(&Pdu::ClientNameRequest {
            unicode_flag: 1,
            code_page: 0,
            computer_name: name.clone(),
        });
        assert_eq!(bytes.len(), HEADER_LEN + 12 + name.len());
        assert_eq!(
            decode(&bytes).unwrap(),
            Pdu::ClientNameRequest {
                unicode_flag: 1,
                code_page: 0,
                computer_name: name,
            }
        );
    }

    #[test]
    fn client_name_flag_keeps_only_the_low_bit() {
        let mut bytes = encode(&Pdu::ClientNameRequest {
            unicode_flag: 1,
            code_page: 0,
            computer_name: vec![0x41, 0],
        });
        bytes[4..8].copy_from_slice(&0xFFFF_FFFF_u32.to_le_bytes());
        assert_eq!(
            decode(&bytes).unwrap(),
            Pdu::ClientNameRequest {
                unicode_flag: 1,
                code_page: 0,
                computer_name: vec![0x41, 0],
            },
            "старшие 31 бит UnicodeFlag игнорируются, как у сервера FreeRDP"
        );
    }

    #[test]
    fn device_list_entries_are_delimited_by_their_own_lengths() {
        let devices = vec![
            DeviceAnnounce {
                device_type: DTYP_FILESYSTEM,
                device_id: 1,
                preferred_dos_name: *b"QaDrive\0",
                device_data: vec![0xAA, 0xBB],
            },
            DeviceAnnounce {
                device_type: DTYP_SMARTCARD,
                device_id: 2,
                preferred_dos_name: [0; DOS_NAME_LEN],
                device_data: Vec::new(),
            },
        ];
        let bytes = encode(&Pdu::DeviceListAnnounceRequest {
            devices: devices.clone(),
        });
        assert_eq!(
            bytes.len(),
            HEADER_LEN + 4 + (20 + 2) + 20,
            "запись — 20 байт фиксированной части плюс собственные данные"
        );
        assert_eq!(
            decode(&bytes).unwrap(),
            Pdu::DeviceListAnnounceRequest { devices }
        );
    }

    #[test]
    fn device_list_count_must_match_the_entries() {
        let mut bytes = encode(&Pdu::DeviceListAnnounceRequest {
            devices: vec![DeviceAnnounce {
                device_type: DTYP_FILESYSTEM,
                device_id: 1,
                preferred_dos_name: [0; DOS_NAME_LEN],
                device_data: Vec::new(),
            }],
        });
        bytes[4..8].copy_from_slice(&2_u32.to_le_bytes());
        assert_eq!(decode(&bytes), Err(DecodeError::Truncated));
        let mut bytes = encode(&Pdu::DeviceListAnnounceRequest {
            devices: vec![
                DeviceAnnounce {
                    device_type: DTYP_FILESYSTEM,
                    device_id: 1,
                    preferred_dos_name: [0; DOS_NAME_LEN],
                    device_data: Vec::new(),
                },
                DeviceAnnounce {
                    device_type: DTYP_FILESYSTEM,
                    device_id: 2,
                    preferred_dos_name: [0; DOS_NAME_LEN],
                    device_data: Vec::new(),
                },
            ],
        });
        bytes[4..8].copy_from_slice(&1_u32.to_le_bytes());
        assert_eq!(decode(&bytes), Err(DecodeError::LengthMismatch));
    }

    #[test]
    fn device_reply_is_eight_bytes_of_ids() {
        let bytes = encode(&Pdu::DeviceReply {
            device_id: 3,
            result_code: 0,
        });
        assert_eq!(bytes.len(), HEADER_LEN + 8);
        assert_eq!(
            decode(&bytes).unwrap(),
            Pdu::DeviceReply {
                device_id: 3,
                result_code: 0,
            }
        );
    }

    #[test]
    fn io_request_keeps_its_body_opaque_and_round_trips() {
        let body = vec![1, 2, 3, 4, 5];
        let bytes = encode(&Pdu::IoRequest {
            device_id: 1,
            file_id: 0xFFFF_FFFF,
            completion_id: 9,
            major_function: IRP_CREATE,
            minor_function: 0,
            body: body.clone(),
        });
        assert_eq!(bytes.len(), HEADER_LEN + IRP_HEADER_LEN + body.len());
        assert_eq!(
            decode(&bytes).unwrap(),
            Pdu::IoRequest {
                device_id: 1,
                file_id: 0xFFFF_FFFF,
                completion_id: 9,
                major_function: IRP_CREATE,
                minor_function: 0,
                body,
            }
        );
    }

    #[test]
    fn io_completion_is_twelve_bytes_and_keeps_a_negative_status() {
        let bytes = encode(&Pdu::IoCompletion {
            device_id: 1,
            completion_id: 9,
            status: -1,
        });
        assert_eq!(bytes.len(), HEADER_LEN + 12);
        assert_eq!(
            decode(&bytes).unwrap(),
            Pdu::IoCompletion {
                device_id: 1,
                completion_id: 9,
                status: -1,
            }
        );
    }

    #[test]
    fn user_logged_on_has_an_empty_body() {
        let bytes = encode(&Pdu::UserLoggedOn);
        assert_eq!(bytes.len(), HEADER_LEN);
        assert_eq!(decode(&bytes).unwrap(), Pdu::UserLoggedOn);
        let mut extra = bytes.clone();
        extra.push(0);
        assert_eq!(decode(&extra), Err(DecodeError::LengthMismatch));
    }

    #[test]
    fn foreign_component_and_unknown_code_become_other() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&le16(COMPONENT_PRN));
        bytes.extend_from_slice(&le16(PKT_USER_LOGGED_ON));
        bytes.extend_from_slice(&[7, 8]);
        assert_eq!(
            decode(&bytes).unwrap(),
            Pdu::Other {
                packet_id: PKT_USER_LOGGED_ON,
                body: vec![7, 8],
            }
        );
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&le16(COMPONENT_CORE));
        bytes.extend_from_slice(&le16(0x1234));
        bytes.extend_from_slice(&[7, 8]);
        assert_eq!(
            decode(&bytes).unwrap(),
            Pdu::Other {
                packet_id: 0x1234,
                body: vec![7, 8],
            }
        );
    }

    #[test]
    fn short_header_is_truncated() {
        assert_eq!(decode(&[]), Err(DecodeError::Truncated));
        assert_eq!(decode(&[0x72]), Err(DecodeError::Truncated));
        assert_eq!(decode(&[0x72, 0x44, 0x6E]), Err(DecodeError::Truncated));
    }

    #[test]
    fn file_open_body_matches_the_server_field_order() {
        let mut expected = Vec::new();
        expected.extend_from_slice(&0x8000_0000_u32.to_le_bytes()); // DesiredAccess
        expected.extend_from_slice(&0_u32.to_le_bytes()); // AllocationSize low
        expected.extend_from_slice(&0_u32.to_le_bytes()); // AllocationSize high
        expected.extend_from_slice(&0x80_u32.to_le_bytes()); // FileAttributes
        expected.extend_from_slice(&3_u32.to_le_bytes()); // SharedAccess
        expected.extend_from_slice(&3_u32.to_le_bytes()); // CreateDisposition
        expected.extend_from_slice(&0_u32.to_le_bytes()); // CreateOptions
        let path: Vec<u8> = "qa\\file.txt\0"
            .encode_utf16()
            .flat_map(|c| c.to_le_bytes())
            .collect();
        expected.extend_from_slice(&(path.len() as u32).to_le_bytes()); // PathLength
        expected.extend_from_slice(&path);

        let parsed = parse_file_open(&expected).unwrap();
        assert_eq!(parsed.desired_access, 0x8000_0000);
        assert_eq!(parsed.allocation_size, 0);
        assert_eq!(parsed.file_attributes, 0x80);
        assert_eq!(parsed.shared_access, 3);
        assert_eq!(parsed.create_disposition, 3);
        assert_eq!(parsed.create_options, 0);
        assert_eq!(parsed.path, path);
        assert_eq!(encode_file_open(&parsed), expected);
    }

    #[test]
    fn file_open_allocation_size_survives_the_two_u32_halves() {
        let request = FileOpenRequest {
            desired_access: 0,
            allocation_size: 0x0000_0001_0000_0000,
            file_attributes: 0,
            shared_access: 0,
            create_disposition: 0,
            create_options: 0,
            path: vec![0; 4],
        };
        let bytes = encode_file_open(&request);
        assert_eq!(bytes[4..8], 0_u32.to_le_bytes(), "младшая половина первой");
        assert_eq!(bytes[8..12], 1_u32.to_le_bytes(), "старшая половина второй");
        let parsed = parse_file_open(&bytes).unwrap();
        assert_eq!(parsed.allocation_size, 0x0000_0001_0000_0000);
    }

    #[test]
    fn file_open_rejects_short_and_overlong_bodies() {
        let request = FileOpenRequest {
            desired_access: 0,
            allocation_size: 0,
            file_attributes: 0,
            shared_access: 0,
            create_disposition: 0,
            create_options: 0,
            path: vec![0x41, 0],
        };
        let bytes = encode_file_open(&request);
        assert_eq!(
            parse_file_open(&bytes[..bytes.len() - 1]),
            Err(DecodeError::Truncated)
        );
        let mut over = bytes.clone();
        over.push(0xFF);
        assert_eq!(parse_file_open(&over), Err(DecodeError::LengthMismatch));
        assert!(parse_file_open(&bytes[..31]).is_err());
    }

    #[test]
    fn query_directory_body_round_trips_and_rejects_bad_lengths() {
        let request = QueryDirectoryRequest {
            fs_information_class: FILE_DIRECTORY_INFORMATION,
            initial_query: true,
            path: vec![0x2A, 0, 0, 0],
        };
        let bytes = encode_query_directory(&request);
        assert_eq!(bytes.len(), QUERY_DIRECTORY_PREFIX_LEN + 4);
        assert_eq!(
            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            FILE_DIRECTORY_INFORMATION,
            "FsInformationClass идёт первым"
        );
        assert_eq!(bytes[4], 1, "InitialQuery сразу за классом");
        assert_eq!(parse_query_directory(&bytes).unwrap(), request);
        assert_eq!(
            parse_query_directory(&bytes[..bytes.len() - 1]),
            Err(DecodeError::Truncated)
        );
        let mut over = bytes.clone();
        over.push(0);
        assert_eq!(
            parse_query_directory(&over),
            Err(DecodeError::LengthMismatch)
        );
    }
}
