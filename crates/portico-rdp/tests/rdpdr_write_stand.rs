#![cfg(feature = "desktop-session")]
//! Независимый стенд записи 7.2: удалённый партнёр MS-RDPDR кладёт байты в
//! папку, выбранную в профиле, и проверяется диск, а не ответ канала.
//!
//! Стенд говорит проводным форматом продукта (модель `rdpdr`), но ожидаемые
//! байты записаны здесь литералами, поэтому совпадение не выводится из логики
//! записи реализации. Проверяются обе стороны обмена и запреты: запись за
//! пределы папки отклоняется и ничего не создаёт, запись сверх квоты
//! отклоняется целиком и не оставляет части файла.
//!
//! Честная граница: это не настоящий сервер FreeRDP, а собственный пир на
//! loopback; совместимость с FreeRDP остаётся отдельным критерием.

use ironrdp_svc::SvcProcessor;
use portico_rdp::session::rdpdr::{
    Drive, Rdpdr, STATUS_ACCESS_DENIED, STATUS_QUOTA_EXCEEDED, STATUS_SUCCESS,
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
const IRP_WRITE: u32 = 0x0000_0004;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_OPEN_IF: u32 = 0x0000_0003;
const DTYP_FILESYSTEM: u32 = 0x0000_0008;
const DOS_NAME: &str = "P:";
const CLIENT_ID: u32 = 0x0BAD_F00D;

/// Столько байт всего разрешено каналу за сеанс в этом стенде: пять байт
/// записи, пять байт чтения и один байт остатка, которого хватает ровно на
/// одну байтовую посылку. Чтение и запись тратят один и тот же счётчик.
const BUDGET: u64 = 11;
/// Первая посылка: три байта по смещению 0.
const FIRST: [u8; 3] = [0x10, 0x20, 0x30];
/// Вторая посылка: два байта по смещению 3.
const SECOND: [u8; 2] = [0x00, 0xFF];
/// Посылка сверх квоты: три байта по смещению 3, из них два уже в бюджете.
const OVER: [u8; 3] = [0xAA, 0xBB, 0xCC];
/// Последний оставшийся байт квоты: он обязан пройти ровно один раз.
const TAIL: [u8; 1] = [0x77];
/// Что обязано оказаться на диске: ровно эти пять байт, ничего из OVER,
/// затем единственный принятый байт остатка.
const ON_DISK: [u8; 6] = [0x10, 0x20, 0x30, 0x00, 0xFF, 0x77];
/// Пять байт записи и пять байт чтения: после них остаток — один байт.
const SPENT_BEFORE_TAIL: u64 = 10;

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

fn announce_body() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&0x000Cu16.to_le_bytes());
    out.extend_from_slice(&CLIENT_ID.to_le_bytes());
    out
}

/// Возможности сервера без RDPDR_USER_LOGGEDON: устройство объявляется сразу.
fn server_capability_body() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&1u16.to_le_bytes()); // numCapabilities
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // общий набор
    out.extend_from_slice(&44u16.to_le_bytes());
    out.extend_from_slice(&2u32.to_le_bytes());
    let mut body = [0u8; 36];
    body[12..16].copy_from_slice(&0x0000_001Du32.to_le_bytes()); // create/close/read/write
    out.extend_from_slice(&body);
    out
}

fn file_open_body(access: u32, disposition: u32, path: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&access.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0x80u32.to_le_bytes());
    out.extend_from_slice(&0x7u32.to_le_bytes());
    out.extend_from_slice(&disposition.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    let mut utf16 = Vec::new();
    for unit in path.encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(&(utf16.len() as u32).to_le_bytes());
    out.extend_from_slice(&utf16);
    out
}

/// Тело IRP_MJ_WRITE: Length (4), Offset (8), 20 байт padding, данные.
fn write_body(data: &[u8], offset: u64) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(&[0u8; 20]);
    out.extend_from_slice(data);
    out
}

fn read_body(length: u32, offset: u64) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&length.to_le_bytes());
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(&[0u8; 20]);
    out
}

fn irp(device_id: u32, file_id: u32, completion_id: u32, major: u32, body: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(20 + body.len());
    payload.extend_from_slice(&device_id.to_le_bytes());
    payload.extend_from_slice(&file_id.to_le_bytes());
    payload.extend_from_slice(&completion_id.to_le_bytes());
    payload.extend_from_slice(&major.to_le_bytes());
    payload.extend_from_slice(&0u32.to_le_bytes());
    payload.extend_from_slice(body);
    core(PKT_DEVICE_IO_REQUEST, &payload)
}

fn send_chunked(stream: &mut TcpStream, bytes: &[u8]) {
    for byte in bytes {
        stream.write_all(&[*byte]).expect("stand write");
    }
    stream.flush().expect("stand flush");
}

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

/// (device, completion_id, status, тело ответа).
fn completion(bytes: &[u8]) -> (u32, u32, u32, Vec<u8>) {
    let device = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    let completion_id = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    let status = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
    (device, completion_id, status, bytes[16..].to_vec())
}

fn created_file_id(payload: &[u8]) -> u32 {
    assert_eq!(payload.len(), 5, "FileId и Information");
    u32::from_le_bytes(payload[0..4].try_into().unwrap())
}

/// Сколько байт записано по ответу канала: u32, padding и эхо записанного.
///
/// MS-RDPEFS 2.2.3.2.4: `DeviceWriteResponse` за пятью байтами несёт ещё
/// `Length` байт данных. Независимый сервер FreeRDP без них считает кадр
/// испорченным (`rdpdr_server_drive_write_file_callback`), поэтому эхо —
/// часть контракта канала, а не украшение.
fn written_bytes(payload: &[u8], expected: &[u8]) -> u32 {
    assert!(payload.len() >= 5, "written count and padding");
    assert_eq!(payload[4], 0, "padding byte");
    let written = u32::from_le_bytes(payload[0..4].try_into().unwrap());
    assert_eq!(written as usize, expected.len(), "written count");
    assert_eq!(&payload[5..], expected, "эхо записанных байт после padding");
    written
}

fn handshake(stream: &mut TcpStream, reader: &mut TcpStream) {
    send_chunked(stream, &frame(&core(PKT_SERVER_ANNOUNCE, &announce_body())));
    expect_frame(reader, PKT_CLIENT_ID_CONFIRM, "client id confirm");
    expect_frame(reader, PKT_CLIENT_NAME, "client name");
    let mut confirm = Vec::new();
    confirm.extend_from_slice(&COMPONENT_CORE.to_le_bytes());
    confirm.extend_from_slice(&PKT_CLIENT_ID_CONFIRM.to_le_bytes());
    confirm.extend_from_slice(&1u16.to_le_bytes());
    confirm.extend_from_slice(&0x000Cu16.to_le_bytes());
    confirm.extend_from_slice(&CLIENT_ID.to_le_bytes());
    send_chunked(stream, &frame(&confirm));
    send_chunked(
        stream,
        &frame(&core(PKT_SERVER_CAPABILITY, &server_capability_body())),
    );
    expect_frame(reader, PKT_CLIENT_CAPABILITY, "client capability");
    let announce = expect_frame(reader, PKT_DEVICE_LIST_ANNOUNCE, "device announce");
    let body = &announce[4..];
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
}

#[test]
fn a_remote_partner_writes_a_file_into_the_chosen_folder_and_the_bytes_land_on_disk() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "portico-rdpdr-write-stand-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let outside = dir
        .parent()
        .unwrap()
        .join(format!("portico-rdpdr-write-stand-escape-{nanos}.bin"));

    let drive = Drive::new(&dir, DOS_NAME).unwrap().with_budget(BUDGET);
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
            handshake(&mut stream, &mut reader);

            // 1. Новый файл открывается на чтение и запись.
            send_chunked(
                &mut stream,
                &frame(&irp(
                    1,
                    0,
                    21,
                    IRP_CREATE,
                    &file_open_body(GENERIC_READ | GENERIC_WRITE, FILE_OPEN_IF, "\\upload.bin"),
                )),
            );
            let (_, completion_id, status, payload) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "create upload.bin",
            ));
            assert_eq!((completion_id, status), (21, STATUS_SUCCESS), "create");
            let file_id = created_file_id(&payload);
            assert_ne!(file_id, 0, "file id");

            // 2. Три байта по смещению 0 принимаются целиком.
            send_chunked(
                &mut stream,
                &frame(&irp(1, file_id, 22, IRP_WRITE, &write_body(&FIRST, 0))),
            );
            let (_, completion_id, status, payload) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "first write",
            ));
            assert_eq!((completion_id, status), (22, STATUS_SUCCESS), "first write");
            assert_eq!(written_bytes(&payload, &FIRST), 3, "three bytes accepted");

            // 3. Два байта по смещению 3 дописываются за первыми тремя.
            send_chunked(
                &mut stream,
                &frame(&irp(1, file_id, 23, IRP_WRITE, &write_body(&SECOND, 3))),
            );
            let (_, completion_id, status, payload) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "second write",
            ));
            assert_eq!(
                (completion_id, status),
                (23, STATUS_SUCCESS),
                "second write"
            );
            assert_eq!(written_bytes(&payload, &SECOND), 2, "two bytes accepted");

            // 4. Чтение через тот же канал видит ровно эти пять байт.
            send_chunked(
                &mut stream,
                &frame(&irp(1, file_id, 24, IRP_READ, &read_body(5, 0))),
            );
            let (_, completion_id, status, payload) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "read back",
            ));
            assert_eq!((completion_id, status), (24, STATUS_SUCCESS), "read");
            assert_eq!(
                u32::from_le_bytes(payload[0..4].try_into().unwrap()),
                5,
                "read length"
            );
            assert_eq!(&payload[4..9], &ON_DISK[..5], "bytes read back");

            // 5. Три байта при остатке квоты в один отклоняются целиком:
            //    частичной записи быть не должно.
            send_chunked(
                &mut stream,
                &frame(&irp(1, file_id, 25, IRP_WRITE, &write_body(&OVER, 3))),
            );
            let (_, completion_id, status, payload) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "write beyond the budget",
            ));
            assert_eq!(
                (completion_id, status),
                (25, STATUS_QUOTA_EXCEEDED),
                "write beyond the quota"
            );
            assert_eq!(written_bytes(&payload, &[]), 0, "no byte accepted");

            // 6. Чтение двух байт при остатке в один отклоняется целиком:
            //    счётчик у чтения и записи общий, поэтому пять прочитанных
            //    байт уменьшили ту же квоту, что и запись.
            send_chunked(
                &mut stream,
                &frame(&irp(1, file_id, 26, IRP_READ, &read_body(2, 0))),
            );
            let (_, completion_id, status, payload) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "read beyond the budget",
            ));
            assert_eq!(
                (completion_id, status),
                (26, STATUS_QUOTA_EXCEEDED),
                "read beyond the quota"
            );
            assert_eq!(
                payload,
                vec![0u8; 4],
                "a refused read returns no byte, only the zero count"
            );

            // 7. Ровно оставшийся один байт проходит и тратит остаток до нуля.
            send_chunked(
                &mut stream,
                &frame(&irp(1, file_id, 27, IRP_WRITE, &write_body(&TAIL, 5))),
            );
            let (_, completion_id, status, payload) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "the last budgeted byte",
            ));
            assert_eq!(
                (completion_id, status),
                (27, STATUS_SUCCESS),
                "the remaining byte"
            );
            assert_eq!(written_bytes(&payload, &TAIL), 1, "one byte accepted");

            // 8. Следующий байт при исчерпанном счётчике не принимается.
            send_chunked(
                &mut stream,
                &frame(&irp(1, file_id, 28, IRP_WRITE, &write_body(b"!", 6))),
            );
            let (_, completion_id, status, payload) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "write after the budget is spent",
            ));
            assert_eq!(
                (completion_id, status),
                (28, STATUS_QUOTA_EXCEEDED),
                "nothing is left to spend"
            );
            assert_eq!(written_bytes(&payload, &[]), 0, "no byte accepted");

            // 9. Чтение при исчерпанном счётчике тоже не проходит.
            send_chunked(
                &mut stream,
                &frame(&irp(1, file_id, 29, IRP_READ, &read_body(1, 0))),
            );
            let (_, completion_id, status, payload) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "read after the budget is spent",
            ));
            assert_eq!(
                (completion_id, status),
                (29, STATUS_QUOTA_EXCEEDED),
                "the read shares the spent counter"
            );
            assert_eq!(
                payload,
                vec![0u8; 4],
                "a refused read returns no byte, only the zero count"
            );

            // 10. Запись за пределы папки отклоняется и файла не создаёт.
            send_chunked(
                &mut stream,
                &frame(&irp(
                    1,
                    0,
                    30,
                    IRP_CREATE,
                    &file_open_body(GENERIC_WRITE, FILE_OPEN_IF, "..\\escape.bin"),
                )),
            );
            let (_, completion_id, status, _) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "create outside the root",
            ));
            assert_eq!(
                (completion_id, status),
                (30, STATUS_ACCESS_DENIED),
                "a path outside the root"
            );

            // 11. Закрытие дескриптора.
            send_chunked(&mut stream, &frame(&irp(1, file_id, 31, IRP_CLOSE, &[])));
            let (_, completion_id, status, _) = completion(&expect_frame(
                &mut reader,
                PKT_DEVICE_IO_COMPLETION,
                "close",
            ));
            assert_eq!((completion_id, status), (31, STATUS_SUCCESS), "close");
            Ok(())
        })();
        let _ = tx.send(result);
    });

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

    match rx.recv_timeout(Duration::from_secs(15)) {
        Ok(Ok(())) => {
            stand.join().expect("stand thread must not panic");
        }
        Ok(Err(message)) => panic!("stand failed: {message}"),
        Err(_) => panic!("stand produced no result"),
    }

    // Главное доказательство записи: файл на диске, прочитанный тестом, а не
    // ответом канала.
    assert_eq!(
        std::fs::read(dir.join("upload.bin")).unwrap(),
        ON_DISK.to_vec(),
        "the disk holds exactly the accepted bytes"
    );
    assert_eq!(
        std::fs::metadata(dir.join("upload.bin")).unwrap().len(),
        6,
        "neither refusal left a byte"
    );
    assert_eq!(
        rdpdr.drive().unwrap().budget_remaining(),
        Some(BUDGET - SPENT_BEFORE_TAIL - 1),
        "one counter was spent by both directions"
    );
    assert!(
        !outside.exists(),
        "a refused create outside the root must not leave a file"
    );
    assert_eq!(
        rdpdr.drive().unwrap().open_files(),
        0,
        "no open handles left"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
