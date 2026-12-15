#![cfg(feature = "desktop-session")]
//! Независимый стенд чтения 7.2: одноразовый локальный сервер на TCP
//! loopback играет удалённого партнёра MS-RDPDR, а наш канал обслуживает
//! выбранную папку. Ожидаемые байты записаны литералами в этом тесте и не
//! выводятся из логики чтения реализации. Стенд пишет по одному байту,
//! поэтому сборка кадров не зависит от границ отправки.
//!
//! Честная граница: стенд говорит проводным форматом продукта (модель
//! `rdpdr`), независимы в нём драйвер, транспорт и ожидания. Совместимость
//! с настоящим сервером FreeRDP — отдельный критерий, этот тест его не
//! заменяет.

use ironrdp_svc::SvcProcessor;
use portico_rdp::session::rdpdr::{
    Drive, Rdpdr, STATUS_ACCESS_DENIED, STATUS_INVALID_HANDLE, STATUS_OBJECT_NAME_NOT_FOUND,
    STATUS_SUCCESS,
};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const COMPONENT_CORE: u16 = 0x4472; // "rD"
const PKT_SERVER_ANNOUNCE: u16 = 0x496E; // "nI"
const PKT_CLIENT_ID_CONFIRM: u16 = 0x4343; // "CC"
const PKT_CLIENT_NAME: u16 = 0x434E; // "NC"
const PKT_SERVER_CAPABILITY: u16 = 0x5350; // "PS"
const PKT_CLIENT_CAPABILITY: u16 = 0x4350; // "PC"
const PKT_DEVICE_LIST_ANNOUNCE: u16 = 0x4441; // "AD"
const PKT_DEVICE_IO_REQUEST: u16 = 0x4952; // "RI"
const PKT_DEVICE_IO_COMPLETION: u16 = 0x4943; // "CI"
const IRP_CREATE: u32 = 0x0000_0000;
const IRP_CLOSE: u32 = 0x0000_0002;
const IRP_READ: u32 = 0x0000_0003;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_OPEN: u32 = 0x0000_0001;
const DTYP_FILESYSTEM: u32 = 0x0000_0008;
/// Имя тома, которое продукт записывает в профиль (`RDP_SHARE_DOS_NAME`).
const DOS_NAME: &str = "P:";
const CLIENT_ID: u32 = 0x1234_5678;

/// Байты синтетического файла в выбранной папке.
const FIXTURE: [u8; 8] = [0x00, 0x11, 0x22, 0x00, 0x80, 0xFF, 0x41, 0x55];
/// Ожидание для чтения offset=3 length=4: байты FIXTURE[3..7], записаны
/// вручную по раскладке, а не вычислены кодом из FIXTURE.
const EXPECTED_READ: [u8; 4] = [0x00, 0x80, 0xFF, 0x41];

/// Кадр продукта: длина u32 LE, затем PDU (component, packetId, тело).
fn frame(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    out
}

fn core(packet: u16, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(&COMPONENT_CORE.to_le_bytes());
    out.extend_from_slice(&packet.to_le_bytes());
    out.extend_from_slice(body);
    out
}

/// Тело ServerAnnounceRequest: VersionMajor, VersionMinor, ClientId.
fn announce_body() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&0x000Cu16.to_le_bytes());
    out.extend_from_slice(&CLIENT_ID.to_le_bytes());
    out
}

/// Тело ServerCapability: два набора, общий — версия 2, extendedPDU = 0,
/// то есть сервер не объявляет RDPDR_USER_LOGGEDON_PDU и устройство должно
/// объявиться сразу после обмена возможностями.
fn server_capability_body() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&2u16.to_le_bytes()); // numCapabilities
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // тип набора: общий
    out.extend_from_slice(&44u16.to_le_bytes()); // длина набора: 8 + 36
    out.extend_from_slice(&2u32.to_le_bytes()); // версия 2
    let mut body = [0u8; 36];
    // osType 0, osVersion 4, major 8, minor 10, ioCode1 12, ioCode2 16,
    // extendedPDU 20.
    body[12..16].copy_from_slice(&0x0000_001Du32.to_le_bytes()); // create/close/read/write
    out.extend_from_slice(&body);
    out.extend_from_slice(&4u16.to_le_bytes()); // drive
    out.extend_from_slice(&8u16.to_le_bytes());
    out.extend_from_slice(&2u32.to_le_bytes());
    out
}

/// Тело IRP_FILE_OPEN после 20-байтового IRP-заголовка.
fn file_open_body(access: u32, disposition: u32, path: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&access.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // AllocationSize low
    out.extend_from_slice(&0u32.to_le_bytes()); // AllocationSize high
    out.extend_from_slice(&0x80u32.to_le_bytes()); // fileAttributes
    out.extend_from_slice(&0x7u32.to_le_bytes()); // sharedAccess
    out.extend_from_slice(&disposition.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // createOptions
    let mut utf16 = Vec::new();
    for unit in path.encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(&(utf16.len() as u32).to_le_bytes());
    out.extend_from_slice(&utf16);
    out
}

fn read_body(length: u32, offset: u64) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&length.to_le_bytes());
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(&[0u8; 20]); // padding, как в IRP_MJ_READ
    out
}

fn irp(device_id: u32, file_id: u32, completion_id: u32, major: u32, body: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(20 + body.len());
    payload.extend_from_slice(&device_id.to_le_bytes());
    payload.extend_from_slice(&file_id.to_le_bytes());
    payload.extend_from_slice(&completion_id.to_le_bytes());
    payload.extend_from_slice(&major.to_le_bytes());
    payload.extend_from_slice(&0u32.to_le_bytes()); // minorFunction
    payload.extend_from_slice(body);
    core(PKT_DEVICE_IO_REQUEST, &payload)
}

/// Посылка кадра по одному байту: получатель обязан собирать кадр сам.
fn send_chunked(stream: &mut TcpStream, bytes: &[u8]) {
    for byte in bytes {
        stream.write_all(&[*byte]).expect("stand write");
    }
    stream.flush().expect("stand flush");
}

/// Чтение одного кадра: 4 байта длины, затем ровно столько байт.
fn read_frame(reader: &mut TcpStream) -> std::io::Result<Option<Vec<u8>>> {
    let mut head = [0u8; 4];
    match reader.read_exact(&mut head) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let len = u32::from_le_bytes(head) as usize;
    assert!(
        len > 0 && len <= 64 * 1024,
        "implausible frame length {len}"
    );
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).expect("stand body read");
    Ok(Some(body))
}

fn expect_frame(reader: &mut TcpStream, packet: u16, what: &str) -> Vec<u8> {
    let bytes = read_frame(reader)
        .expect("stand frame read")
        .unwrap_or_else(|| panic!("stand expected {what}, the channel closed"));
    assert_eq!(
        &bytes[0..2],
        &COMPONENT_CORE.to_le_bytes(),
        "{what}: component"
    );
    assert_eq!(&bytes[2..4], &packet.to_le_bytes(), "{what}: packet id");
    bytes
}

/// Разбор DeviceListAnnounce: ровно одно устройство-диск.
fn check_device_announce(bytes: &[u8]) {
    let body = &bytes[4..];
    assert_eq!(
        u32::from_le_bytes(body[0..4].try_into().unwrap()),
        1,
        "one device"
    );
    assert_eq!(
        u32::from_le_bytes(body[4..8].try_into().unwrap()),
        DTYP_FILESYSTEM,
        "device type"
    );
    assert_eq!(
        u32::from_le_bytes(body[8..12].try_into().unwrap()),
        1,
        "device id"
    );
    let mut dos = [0u8; 8];
    dos.copy_from_slice(&body[12..20]);
    assert_eq!(&dos[0..2], b"P:", "dos name");
    assert!(dos[2..].iter().all(|b| *b == 0), "dos name is NUL-padded");
}

fn completion(bytes: &[u8]) -> (u32, u32, u32, Vec<u8>) {
    assert_eq!(
        &bytes[0..2],
        &COMPONENT_CORE.to_le_bytes(),
        "completion component"
    );
    assert_eq!(
        &bytes[2..4],
        &PKT_DEVICE_IO_COMPLETION.to_le_bytes(),
        "completion packet"
    );
    let device = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    let completion_id = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    let status = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
    (device, completion_id, status, bytes[16..].to_vec())
}

fn created_file_id(payload: &[u8]) -> u32 {
    assert_eq!(payload.len(), 5, "FileId и Information");
    u32::from_le_bytes(payload[0..4].try_into().unwrap())
}

#[test]
fn a_selected_folder_serves_its_fixture_bytes_to_an_independent_reader() {
    // Одноразовая папка — аналог папки, выбранной в профиле; в ней только
    // синтетические файлы, реальные пути и профили сюда не попадают.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "portico-rdpdr-read-stand-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("fixture.bin"), FIXTURE).unwrap();
    std::fs::write(dir.join("writeonly.bin"), [0xAAu8; 8]).unwrap();

    // Тот же путь, что в продукте: rdp_share профиля → Drive::new(root, "P:").
    let drive = Drive::new(&dir, DOS_NAME).unwrap();
    let mut rdpdr = Rdpdr::new(drive);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel::<Result<(), String>>();

    let stand = thread::spawn(move || {
        let result: Result<(), String> = (move || {
            let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
                .map_err(|e| format!("connect: {e}"))?;
            stream
                .set_read_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            let mut reader = stream.try_clone().map_err(|e| format!("try_clone: {e}"))?;

            // 1. Рукопожатие: сервер объявляется, клиент отвечает подтверждением
            // и именем; сервер подтверждает после ClientName (haveClientId).
            send_chunked(
                &mut stream,
                &frame(&core(PKT_SERVER_ANNOUNCE, &announce_body())),
            );
            expect_frame(&mut reader, PKT_CLIENT_ID_CONFIRM, "client id confirm");
            expect_frame(&mut reader, PKT_CLIENT_NAME, "client name");
            let mut confirm = Vec::new();
            confirm.extend_from_slice(&COMPONENT_CORE.to_le_bytes());
            confirm.extend_from_slice(&PKT_CLIENT_ID_CONFIRM.to_le_bytes());
            confirm.extend_from_slice(&1u16.to_le_bytes());
            confirm.extend_from_slice(&0x000Cu16.to_le_bytes());
            confirm.extend_from_slice(&CLIENT_ID.to_le_bytes());
            send_chunked(&mut stream, &frame(&confirm));
            // На это подтверждение канал молчит: устройство ещё не готово.

            // 2. Возможности сервера без USER_LOGGEDON: устройство объявляется
            // сразу после обмена возможностями.
            send_chunked(
                &mut stream,
                &frame(&core(PKT_SERVER_CAPABILITY, &server_capability_body())),
            );
            expect_frame(&mut reader, PKT_CLIENT_CAPABILITY, "client capability");
            let announce = expect_frame(&mut reader, PKT_DEVICE_LIST_ANNOUNCE, "device announce");
            check_device_announce(&announce);

            // 3. CREATE \fixture.bin на чтение и READ offset=3 length=4.
            send_chunked(
                &mut stream,
                &frame(&irp(
                    1,
                    0,
                    11,
                    IRP_CREATE,
                    &file_open_body(GENERIC_READ, FILE_OPEN, "\\fixture.bin"),
                )),
            );
            let (device, completion_id, status, payload) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "create completion",
            ));
            assert_eq!(
                (device, completion_id, status),
                (1, 11, STATUS_SUCCESS),
                "create"
            );
            let fixture_id = created_file_id(&payload);
            assert_ne!(fixture_id, 0, "file id");

            send_chunked(
                &mut stream,
                &frame(&irp(1, fixture_id, 12, IRP_READ, &read_body(4, 3))),
            );
            let (device, completion_id, status, payload) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "read completion",
            ));
            assert_eq!(
                (device, completion_id, status),
                (1, 12, STATUS_SUCCESS),
                "read"
            );
            assert_eq!(
                u32::from_le_bytes(payload[0..4].try_into().unwrap()),
                4,
                "read length"
            );
            assert_eq!(&payload[4..8], &EXPECTED_READ, "read bytes at offset 3");

            // 4. Дескриптор только на запись: чтение по нему — отказ.
            send_chunked(
                &mut stream,
                &frame(&irp(
                    1,
                    0,
                    13,
                    IRP_CREATE,
                    &file_open_body(GENERIC_WRITE, FILE_OPEN, "\\writeonly.bin"),
                )),
            );
            let (device, completion_id, status, payload) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "write-handle create",
            ));
            assert_eq!(
                (device, completion_id, status),
                (1, 13, STATUS_SUCCESS),
                "write create"
            );
            let write_id = created_file_id(&payload);

            send_chunked(
                &mut stream,
                &frame(&irp(1, write_id, 14, IRP_READ, &read_body(4, 0))),
            );
            let (_, completion_id, status, _) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "read on a write-only handle",
            ));
            assert_eq!(
                (completion_id, status),
                (14, STATUS_ACCESS_DENIED),
                "denied read"
            );

            // 5. Пропущенный файл отклоняется, а не создаётся.
            send_chunked(
                &mut stream,
                &frame(&irp(
                    1,
                    0,
                    15,
                    IRP_CREATE,
                    &file_open_body(GENERIC_READ, FILE_OPEN, "\\missing.bin"),
                )),
            );
            let (_, completion_id, status, _) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "missing-file create",
            ));
            assert_eq!(
                (completion_id, status),
                (15, STATUS_OBJECT_NAME_NOT_FOUND),
                "missing file"
            );

            // 6. Закрытие обоих дескрипторов.
            send_chunked(&mut stream, &frame(&irp(1, fixture_id, 16, IRP_CLOSE, &[])));
            let (_, completion_id, status, _) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "first close",
            ));
            assert_eq!((completion_id, status), (16, STATUS_SUCCESS), "first close");
            send_chunked(&mut stream, &frame(&irp(1, write_id, 17, IRP_CLOSE, &[])));
            let (_, completion_id, status, _) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "second close",
            ));
            assert_eq!(
                (completion_id, status),
                (17, STATUS_SUCCESS),
                "second close"
            );

            Ok(())
        })();
        let _ = tx.send(result);
    });

    // Главная сторона: транспорт между сокетом и каналом продукта.
    let (mut stream, _) = listener.accept().expect("stand connects");
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    let pump = (|| -> std::io::Result<()> {
        loop {
            match read_frame(&mut stream)? {
                None => return Ok(()),
                Some(payload) => {
                    let replies = rdpdr.process(&payload).expect("process");
                    for message in replies {
                        let bytes = message.encode_unframed_pdu().expect("encode");
                        stream.write_all(&frame(&bytes))?;
                    }
                    stream.flush()?;
                }
            }
        }
    })();
    assert!(pump.is_ok(), "transport pump failed: {:?}", pump.err());

    let outcome = rx.recv_timeout(Duration::from_secs(15));
    let joined = stand.join();
    match outcome {
        Ok(Ok(())) => {
            joined.expect("stand thread must not panic");
        }
        Ok(Err(message)) => panic!("stand failed: {message}"),
        Err(_) => panic!(
            "stand produced no result: {}",
            joined.err().map(|e| format!("{e:?}")).unwrap_or_default()
        ),
    };

    // Доказательства после разговора: все дескрипторы закрыты, отказ в
    // CREATE не оставил файла.
    assert_eq!(
        rdpdr.drive().unwrap().open_files(),
        0,
        "no open handles left"
    );
    assert!(
        !dir.join("missing.bin").exists(),
        "a rejected create must not leave a file"
    );
    assert_eq!(
        std::fs::read(dir.join("fixture.bin")).unwrap(),
        FIXTURE,
        "the fixture is untouched by reads"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Один разговор стенда с каналом: рукопожатие, объявление диска, отказ
/// устаревшему дескриптору (если задан), CREATE/READ/CLOSE `fixture.bin`.
/// Возвращает идентификатор открытого в этом разговоре файла. Ожидаемые
/// байты взяты из литерала `EXPECTED_READ`, а не из логики чтения.
fn talk(addr: std::net::SocketAddr, base: u32, stale: Option<u32>) -> Result<u32, String> {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .map_err(|e| format!("connect: {e}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    let mut reader = stream.try_clone().map_err(|e| format!("try_clone: {e}"))?;

    send_chunked(
        &mut stream,
        &frame(&core(PKT_SERVER_ANNOUNCE, &announce_body())),
    );
    expect_frame(&mut reader, PKT_CLIENT_ID_CONFIRM, "client id confirm");
    expect_frame(&mut reader, PKT_CLIENT_NAME, "client name");
    let mut confirm = Vec::new();
    confirm.extend_from_slice(&COMPONENT_CORE.to_le_bytes());
    confirm.extend_from_slice(&PKT_CLIENT_ID_CONFIRM.to_le_bytes());
    confirm.extend_from_slice(&1u16.to_le_bytes());
    confirm.extend_from_slice(&0x000Cu16.to_le_bytes());
    confirm.extend_from_slice(&CLIENT_ID.to_le_bytes());
    send_chunked(&mut stream, &frame(&confirm));

    send_chunked(
        &mut stream,
        &frame(&core(PKT_SERVER_CAPABILITY, &server_capability_body())),
    );
    expect_frame(&mut reader, PKT_CLIENT_CAPABILITY, "client capability");
    let announce = expect_frame(&mut reader, PKT_DEVICE_LIST_ANNOUNCE, "device announce");
    check_device_announce(&announce);

    // Дескриптор прошлого соединения в новом сеансе не существует: ответ
    // должен быть отказом, а не чтением чужого файла.
    if let Some(old) = stale {
        send_chunked(
            &mut stream,
            &frame(&irp(1, old, base, IRP_READ, &read_body(4, 0))),
        );
        let (_, completion_id, status, _) = completion(&expect_frame(
            &mut reader,
            PKT_DEVICE_IO_COMPLETION,
            "stale-handle read",
        ));
        assert_eq!(
            (completion_id, status),
            (base, STATUS_INVALID_HANDLE),
            "stale handle must be refused"
        );
    }

    send_chunked(
        &mut stream,
        &frame(&irp(
            1,
            0,
            base + 1,
            IRP_CREATE,
            &file_open_body(GENERIC_READ, FILE_OPEN, "\\fixture.bin"),
        )),
    );
    let (_, completion_id, status, payload) = completion(&expect_frame(
        &mut reader,
        PKT_DEVICE_IO_COMPLETION,
        "create completion",
    ));
    assert_eq!(
        (completion_id, status),
        (base + 1, STATUS_SUCCESS),
        "create"
    );
    let file_id = created_file_id(&payload);

    send_chunked(
        &mut stream,
        &frame(&irp(1, file_id, base + 2, IRP_READ, &read_body(4, 3))),
    );
    let (_, completion_id, status, payload) = completion(&expect_frame(
        &mut reader,
        PKT_DEVICE_IO_COMPLETION,
        "read completion",
    ));
    assert_eq!((completion_id, status), (base + 2, STATUS_SUCCESS), "read");
    assert_eq!(
        u32::from_le_bytes(payload[0..4].try_into().unwrap()),
        4,
        "read length"
    );
    assert_eq!(&payload[4..8], &EXPECTED_READ, "read bytes at offset 3");

    send_chunked(
        &mut stream,
        &frame(&irp(1, file_id, base + 3, IRP_CLOSE, &[])),
    );
    let (_, completion_id, status, _) = completion(&expect_frame(
        &mut reader,
        PKT_DEVICE_IO_COMPLETION,
        "close completion",
    ));
    assert_eq!((completion_id, status), (base + 3, STATUS_SUCCESS), "close");
    Ok(file_id)
}

/// Переподключение после первого кадра: новое соединение заново объявляет тот
/// же диск и отдаёт те же байты, а дескриптор прошлого сеанса отвергается.
/// Папка — одноразовая, синтетическая; профиль и рабочие пути не участвуют.
#[test]
fn a_reconnect_announces_the_same_drive_and_refuses_the_old_handle() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "portico-rdpdr-reconnect-stand-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("fixture.bin"), FIXTURE).unwrap();

    let mut first_id = None;
    for (round, base) in [100u32, 200u32].into_iter().enumerate() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel::<Result<u32, String>>();
        let stale = first_id;
        let stand = thread::spawn(move || {
            let outcome = talk(addr, base, stale);
            let _ = tx.send(outcome);
        });
        // Продукт строит диск заново на каждый вход: грант читается из
        // хранилища, новый `Drive` — новый канал.
        let mut rdpdr = Rdpdr::new(Drive::new(&dir, DOS_NAME).unwrap());
        let (mut stream, _) = listener.accept().expect("stand connects");
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        let pump = (|| -> std::io::Result<()> {
            loop {
                match read_frame(&mut stream)? {
                    None => return Ok(()),
                    Some(payload) => {
                        let replies = rdpdr.process(&payload).expect("process");
                        for message in replies {
                            let bytes = message.encode_unframed_pdu().expect("encode");
                            stream.write_all(&frame(&bytes))?;
                        }
                        stream.flush()?;
                    }
                }
            }
        })();
        assert!(pump.is_ok(), "transport pump failed: {:?}", pump.err());
        let answer = rx.recv_timeout(Duration::from_secs(15));
        stand.join().expect("stand thread must not panic");
        let file_id = match answer {
            Ok(Ok(id)) => id,
            Ok(Err(message)) => panic!("round {round} failed: {message}"),
            Err(_) => panic!("round {round} produced no result"),
        };
        assert_ne!(file_id, 0, "round {round}: file id");
        assert_eq!(
            rdpdr.drive().unwrap().open_files(),
            0,
            "round {round}: every handle is closed at the end"
        );
        first_id = Some(file_id);
    }

    assert_eq!(
        std::fs::read(dir.join("fixture.bin")).unwrap(),
        FIXTURE,
        "two reconnects leave the folder untouched"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
