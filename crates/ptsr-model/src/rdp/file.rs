//! Reading a Windows `.rdp` file as an explicit source of tab parameters.
//!
//! The built-in tab takes its parameters from the saved profile. This module is
//! the second, equally explicit source: a local `.rdp` file the user picked.
//! Nothing is guessed from the file — every line is `key:type:value`, a key this
//! build applies is applied, a key it does not apply is named in
//! [`Imported::not_applied`], and a line whose shape is wrong stops the import
//! instead of being skipped.
//!
//! Two keys are refusals rather than settings, because applying them would
//! weaken the login this build performs:
//!
//! * `enablecredsspsupport:i:0` — a file may not turn NLA off, since there is no
//!   implicit fallback to an unverified logon;
//! * `authentication level:i:0` and a non-empty gateway — a connection whose
//!   certificate is not checked, and a gateway this build does not implement.
//!
//! The device redirection keys (`drivestoredirect`, `usbdevicestoredirect`,
//! `redirectclipboard`, …) are read but never applied: the tab has its own
//! policy and a file must not switch a channel on behind it.

/// A file larger than this is refused before it is decoded.
pub const MAX_BYTES: usize = 64 * 1024;

/// And this many lines is more than any real connection file carries.
pub const MAX_LINES: usize = 512;

/// Why a `.rdp` file could not be read as a parameter source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileError {
    /// The file is bigger than [`MAX_BYTES`].
    TooLarge,
    /// More lines than [`MAX_LINES`].
    TooManyLines,
    /// Not UTF-16LE with a BOM and not UTF-8: the bytes are not text.
    NotText,
    /// No `full address` line: nothing to connect to.
    NoAddress,
    /// The address is empty, too long or not a host name or an IP address.
    BadAddress,
    /// A line that is not `key:type:value`, with a 1-based line number.
    BadLine(usize),
    /// A type letter other than `s`, `i` or `b`.
    BadType(usize),
    /// The same applied key twice: two values, no way to choose between them.
    Duplicate(usize),
    /// A value the key cannot take, or a size given by one half only.
    BadValue(usize),
    /// The file switches NLA off.
    NlaDisabled,
    /// The file asks for a gateway, which this build does not implement.
    GatewayUnsupported,
    /// The file asks to connect without checking the server certificate.
    WeakAuthLevel,
}

impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge => write!(f, "файл больше {MAX_BYTES} байт"),
            Self::TooManyLines => write!(f, "в файле больше {MAX_LINES} строк"),
            Self::NotText => f.write_str("файл не является текстом UTF-16LE или UTF-8"),
            Self::NoAddress => f.write_str("в файле нет строки full address"),
            Self::BadAddress => f.write_str("недопустимый адрес в full address"),
            Self::BadLine(line) => write!(f, "строка {line}: ожидается key:type:value"),
            Self::BadType(line) => write!(f, "строка {line}: тип не s, i или b"),
            Self::Duplicate(line) => write!(f, "строка {line}: ключ повторён"),
            Self::BadValue(line) => write!(f, "строка {line}: недопустимое значение"),
            Self::NlaDisabled => {
                f.write_str("файл выключает NLA: вход без CredSSP этой версией не выполняется")
            }
            Self::GatewayUnsupported => {
                f.write_str("файл требует RD Gateway, который эта версия не поддерживает")
            }
            Self::WeakAuthLevel => {
                f.write_str("файл разрешает вход без проверки сертификата сервера")
            }
        }
    }
}

/// The same failure in the language of the form. The Russian text is the
/// [`Display`] one; English repeats the same reason, never a shorter one.
impl FileError {
    pub fn text(&self, lang: super::super::Language) -> String {
        use super::super::Language;
        if lang == Language::Ru {
            return self.to_string();
        }
        match self {
            Self::TooLarge => format!("the file is larger than {MAX_BYTES} bytes"),
            Self::TooManyLines => format!("the file has more than {MAX_LINES} lines"),
            Self::NotText => "the file is neither UTF-16LE nor UTF-8 text".to_owned(),
            Self::NoAddress => "the file has no full address line".to_owned(),
            Self::BadAddress => "full address does not hold a usable address".to_owned(),
            Self::BadLine(line) => format!("line {line}: expected key:type:value"),
            Self::BadType(line) => format!("line {line}: type is not s, i or b"),
            Self::Duplicate(line) => format!("line {line}: the key is repeated"),
            Self::BadValue(line) => format!("line {line}: the value is out of range"),
            Self::NlaDisabled => {
                "the file turns NLA off: this build does not log on without CredSSP".to_owned()
            }
            Self::GatewayUnsupported => {
                "the file requires RD Gateway, which this build does not support".to_owned()
            }
            Self::WeakAuthLevel => {
                "the file allows a logon without checking the server certificate".to_owned()
            }
        }
    }
}

/// What a file said. Absent fields mean "the file did not set it", never
/// "the file set it to the default".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Imported {
    /// Host from `full address`, without the port.
    pub host: Option<String>,
    /// Port from `full address`; the file format itself defaults it to 3389.
    pub port: Option<u16>,
    /// `username`, verbatim.
    pub username: Option<String>,
    /// Size from `desktopwidth`/`desktopheight` when it is one of the sizes the
    /// tab can request; `None` when the file asks for any other size.
    pub resolution: Option<super::Resolution>,
    /// The raw size the file asked for, even when the tab cannot request it.
    pub desktop: Option<(u32, u32)>,
    /// `session bpp`.
    pub depth: Option<super::Depth>,
    /// Experience and login flags the file did set, on top of their defaults.
    pub options: super::Options,
    /// Keys this build applied, in file order.
    pub applied: Vec<String>,
    /// Keys the file carried but this build did not apply, listed once each.
    pub not_applied: Vec<String>,
}

/// Reads `bytes` as a `.rdp` file. Every failure names the line or the reason,
/// so the form can show it without guessing.
pub fn parse(bytes: &[u8]) -> Result<Imported, FileError> {
    let text = decode(bytes)?;
    let mut out = Imported {
        options: super::Options::default(),
        ..Imported::default()
    };
    let mut width = None;
    let mut height = None;
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        if number > MAX_LINES {
            return Err(FileError::TooManyLines);
        }
        let line = line.trim_end_matches('\r').trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, ':');
        let (Some(key), Some(kind), Some(value)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(FileError::BadLine(number));
        };
        let key = key.trim();
        if key.is_empty() {
            return Err(FileError::BadLine(number));
        }
        if !matches!(kind, "s" | "i" | "b") {
            return Err(FileError::BadType(number));
        }
        let value = value.trim();
        if kind != "s" && (value.is_empty() || value.len() > 64) {
            return Err(FileError::BadValue(number));
        }
        let applied = match key {
            "full address" => {
                let (host, port) = address(value).ok_or({
                    if kind == "s" {
                        FileError::BadAddress
                    } else {
                        FileError::BadValue(number)
                    }
                })?;
                out.host = Some(host);
                out.port = Some(port);
                true
            }
            "username" => {
                if kind != "s" || value.len() > 512 || value.chars().any(char::is_control) {
                    return Err(FileError::BadValue(number));
                }
                if !value.is_empty() {
                    out.username = Some(value.to_owned());
                }
                true
            }
            "desktopwidth" => {
                let w = number_value(kind, value, number)?;
                if width.replace((w, number)).is_some() {
                    return Err(FileError::Duplicate(number));
                }
                true
            }
            "desktopheight" => {
                let h = number_value(kind, value, number)?;
                if height.replace((h, number)).is_some() {
                    return Err(FileError::Duplicate(number));
                }
                true
            }
            "session bpp" => {
                let bpp = number_value(kind, value, number)?;
                out.depth = Some(match bpp {
                    16 => super::Depth::Bpp16,
                    24 => super::Depth::Bpp24,
                    32 => super::Depth::Bpp32,
                    _ => return Err(FileError::BadValue(number)),
                });
                true
            }
            "authentication level" => {
                match number_value(kind, value, number)? {
                    2 => out.options.strict_name = false,
                    1 => out.options.strict_name = true,
                    _ => return Err(FileError::WeakAuthLevel),
                }
                true
            }
            "enablecredsspsupport" => {
                if number_value(kind, value, number)? != 1 {
                    return Err(FileError::NlaDisabled);
                }
                true
            }
            "gatewayhostname" => {
                if kind != "s" {
                    return Err(FileError::BadValue(number));
                }
                if !value.is_empty() {
                    return Err(FileError::GatewayUnsupported);
                }
                true
            }
            "gatewayusagemethod" => {
                match number_value(kind, value, number)? {
                    // 0 — the file says "no gateway". 4 — what the real client
                    // writes with no gateway configured (verified against a file
                    // the Windows 11 client produced): there is no gateway to
                    // use, so the direct connection is what the file asks for.
                    // The setting itself is still not applied, and the form
                    // names it, because this build cannot auto-detect anything.
                    0 => true,
                    4 => {
                        if !out.not_applied.iter().any(|k| k == key) {
                            out.not_applied.push(key.to_owned());
                        }
                        false
                    }
                    // 1, 2, 3 (and anything unknown) name a gateway strategy
                    // this build cannot follow: refuse instead of connecting
                    // where the file expected a gateway.
                    _ => return Err(FileError::GatewayUnsupported),
                }
            }
            "disable wallpaper" => flag(kind, value, number, &mut out.options.wallpaper, true)?,
            "disable full window drag" => {
                flag(kind, value, number, &mut out.options.dragging, true)?
            }
            "disable menu anims" => flag(kind, value, number, &mut out.options.animations, true)?,
            "disable themes" => flag(kind, value, number, &mut out.options.styles, true)?,
            "allow font smoothing" => flag(kind, value, number, &mut out.options.smoothing, false)?,
            "allow desktop composition" => {
                flag(kind, value, number, &mut out.options.composition, false)?
            }
            _ => {
                if !out.not_applied.iter().any(|k| k == key) {
                    out.not_applied.push(key.to_owned());
                }
                false
            }
        };
        if applied {
            if out.applied.iter().any(|k| k == key) {
                return Err(FileError::Duplicate(number));
            }
            out.applied.push(key.to_owned());
        }
    }
    if out.host.is_none() {
        return Err(FileError::NoAddress);
    }
    match (width, height) {
        (Some((w, line)), Some((h, _))) => {
            if w == 0 || h == 0 || w > 16_384 || h > 16_384 {
                return Err(FileError::BadValue(line));
            }
            out.desktop = Some((w, h));
            out.resolution = super::Resolution::ALL
                .into_iter()
                .find(|r| u32::from(r.size().0) == w && u32::from(r.size().1) == h);
        }
        (Some((_, line)), None) | (None, Some((_, line))) => {
            return Err(FileError::BadValue(line));
        }
        (None, None) => {}
    }
    Ok(out)
}

fn decode(bytes: &[u8]) -> Result<String, FileError> {
    if bytes.len() > MAX_BYTES {
        return Err(FileError::TooLarge);
    }
    let text = if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        if !rest.len().is_multiple_of(2) {
            return Err(FileError::NotText);
        }
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| u16::from_le_bytes(*p))
            .collect();
        String::from_utf16(&units).map_err(|_| FileError::NotText)?
    } else {
        if bytes.starts_with(&[0xFE, 0xFF]) {
            return Err(FileError::NotText);
        }
        std::str::from_utf8(bytes)
            .map_err(|_| FileError::NotText)?
            .to_owned()
    };
    if text.contains('\0') {
        return Err(FileError::NotText);
    }
    Ok(text)
}

/// `host`, `host:port`, `[v6]` or `[v6]:port`. The port defaults to 3389 here
/// because that is what the format itself means by a missing port.
fn address(value: &str) -> Option<(String, u16)> {
    if value.len() > 300 {
        return None;
    }
    let (host, port) = if let Some(rest) = value.strip_prefix('[') {
        let (inside, after) = rest.split_once(']')?;
        let port = match after {
            "" => 3389,
            _ => after.strip_prefix(':')?.parse::<u16>().ok()?,
        };
        (inside, port)
    } else {
        match value.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') => (h, p.parse::<u16>().ok()?),
            _ => (value, 3389),
        }
    };
    if !port_ok(port) || !host_ok(host) {
        return None;
    }
    Some((host.to_owned(), port))
}

fn port_ok(port: u16) -> bool {
    port != 0
}

/// The same shape the profile store and the export use: an IP address or a
/// DNS name, no spaces, no controls, 253 bytes at most.
fn host_ok(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && (host.parse::<std::net::IpAddr>().is_ok()
            || host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && label
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            }))
}

fn number_value(kind: &str, value: &str, line: usize) -> Result<u32, FileError> {
    if kind != "i"
        || value.is_empty()
        || value.len() > 6
        || !value.bytes().all(|c| c.is_ascii_digit())
    {
        return Err(FileError::BadValue(line));
    }
    value.parse::<u32>().map_err(|_| FileError::BadValue(line))
}

/// A `0`/`1` key. `inverted` keys (`disable …`) set the flag on `0`.
fn flag(
    kind: &str,
    value: &str,
    line: usize,
    slot: &mut bool,
    inverted: bool,
) -> Result<bool, FileError> {
    *slot = match number_value(kind, value, line)? {
        0 => inverted,
        1 => !inverted,
        _ => return Err(FileError::BadValue(line)),
    };
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(text: &str) -> Vec<u8> {
        std::iter::once(0xFEFF)
            .chain(text.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    /// What the export in the desktop crate writes for a plain profile.
    const EXPORTED: &str = "full address:s:localhost:3389\r\n\
username:s:tester\r\ndesktopwidth:i:1920\r\ndesktopheight:i:1080\r\n\
screen mode id:i:1\r\ngatewayhostname:s:\r\nenablecredsspsupport:i:1\r\n\
prompt for credentials:i:1\r\ndrivestoredirect:s:\r\ndevicestoredirect:s:\r\n\
usbdevicestoredirect:s:\r\nauthentication level:i:2\r\ngatewayusagemethod:i:0\r\n\
gatewayprofileusagemethod:i:1\r\nsession bpp:i:32\r\nredirectclipboard:i:0\r\n\
redirectprinters:i:0\r\nredirectsmartcards:i:0\r\nredirectwebauthn:i:0\r\n\
audiocapturemode:i:0\r\naudiomode:i:2\r\nuse multimon:i:0\r\n\
autoreconnection enabled:i:1\r\ndisable wallpaper:i:1\r\n\
disable full window drag:i:1\r\ndisable menu anims:i:1\r\ndisable themes:i:0\r\n\
allow font smoothing:i:1\r\nallow desktop composition:i:0\r\n";

    #[test]
    fn the_file_the_export_writes_is_read_back_with_the_same_parameters() {
        let got = parse(&utf16(EXPORTED)).unwrap();
        assert_eq!(got.host.as_deref(), Some("localhost"));
        assert_eq!(got.port, Some(3389));
        assert_eq!(got.username.as_deref(), Some("tester"));
        assert_eq!(got.resolution, Some(super::super::Resolution::FullHd));
        assert_eq!(got.desktop, Some((1920, 1080)));
        assert_eq!(got.depth, Some(super::super::Depth::Bpp32));
        assert!(
            !got.options.strict_name,
            "authentication level 2 warns only"
        );
        assert!(!got.options.wallpaper, "disable wallpaper:i:1 turns it off");
        assert!(!got.options.dragging);
        assert!(!got.options.animations);
        assert!(got.options.styles, "disable themes:i:0 keeps styles");
        assert!(got.options.smoothing);
        assert!(!got.options.composition);
        assert!(
            !got.options.clipboard.to_remote && !got.options.clipboard.to_local,
            "a file never switches the tab's channel on"
        );
        assert!(got.applied.contains(&"full address".to_owned()));
        for key in ["redirectclipboard", "screen mode id", "audiomode"] {
            assert!(got.not_applied.contains(&key.to_owned()), "{key}");
        }
    }

    #[test]
    fn plain_utf8_without_a_bom_is_read_and_an_odd_utf16_file_is_not() {
        let got = parse(b"full address:s:10.0.0.5\r\nusername:s:qa\r\n").unwrap();
        assert_eq!(got.host.as_deref(), Some("10.0.0.5"));
        assert_eq!(got.port, Some(3389), "the format defaults the port");
        assert_eq!(got.username.as_deref(), Some("qa"));
        assert_eq!(
            parse(&[0xFF, 0xFE, 0x66, 0x00, 0x00]),
            Err(FileError::NotText)
        );
        assert_eq!(
            parse(&[0xFE, 0xFF, 0x00, 0x66]),
            Err(FileError::NotText),
            "UTF-16BE is not what the format means"
        );
        assert_eq!(parse(b"full address:s:a\0b"), Err(FileError::NotText));
        assert_eq!(parse(&[0xFF, 0xFE]), Err(FileError::NoAddress));
    }

    #[test]
    fn ipv6_and_port_forms_are_parsed_not_guessed() {
        let got = parse(b"full address:s:[fd00::5]:3390\r\n").unwrap();
        assert_eq!(got.host.as_deref(), Some("fd00::5"));
        assert_eq!(got.port, Some(3390));
        let got = parse(b"full address:s:host.example:13389\r\n").unwrap();
        assert_eq!(got.host.as_deref(), Some("host.example"));
        assert_eq!(got.port, Some(13389));
        for bad in [
            "full address:s:\r\n",
            "full address:s:host:0\r\n",
            "full address:s:ho st\r\n",
            "full address:s::3389\r\n",
            "full address:s:a..b\r\n",
        ] {
            assert_eq!(parse(bad.as_bytes()), Err(FileError::BadAddress), "{bad}");
        }
    }

    #[test]
    fn a_file_cannot_turn_the_verified_login_off() {
        let with = |extra: &str| parse(format!("full address:s:h\r\n{extra}").as_bytes());
        assert_eq!(
            with("enablecredsspsupport:i:0\r\n"),
            Err(FileError::NlaDisabled)
        );
        assert_eq!(
            with("authentication level:i:0\r\n"),
            Err(FileError::WeakAuthLevel)
        );
        assert_eq!(
            with("gatewayhostname:s:gw.example\r\n"),
            Err(FileError::GatewayUnsupported)
        );
        assert_eq!(
            with("gatewayusagemethod:i:1\r\n"),
            Err(FileError::GatewayUnsupported)
        );
        // The same keys with the values this build can honour are fine.
        for ok in [
            "enablecredsspsupport:i:1\r\n",
            "authentication level:i:1\r\n",
            "gatewayhostname:s:\r\n",
            "gatewayusagemethod:i:0\r\n",
        ] {
            assert!(with(ok).is_ok(), "{ok}");
        }
    }

    /// A file the real Windows client writes when no gateway is configured:
    /// `gatewayusagemethod:i:4` with an empty `gatewayhostname`. Nothing about
    /// it asks for a gateway, so refusing the whole file hides every other
    /// parameter it carries.
    #[test]
    fn a_real_client_file_with_auto_gateway_and_no_hostname_is_read() {
        const REAL_SHAPE: &str = "screen mode id:i:1\r\n\
use multimon:i:0\r\ndesktopwidth:i:1920\r\ndesktopheight:i:1080\r\n\
session bpp:i:32\r\nwinposstr:s:0,3,0,0,800,600\r\ncompression:i:1\r\n\
keyboardhook:i:2\r\naudiocapturemode:i:0\r\ndisable wallpaper:i:1\r\n\
authentication level:i:2\r\nprompt for credentials:i:0\r\n\
negotiate security layer:i:1\r\nalternate shell:s:\r\n\
shell working directory:s:\r\ngatewayhostname:s:\r\n\
gatewayusagemethod:i:4\r\ngatewaycredentialssource:i:4\r\n\
gatewayprofileusagemethod:i:0\r\npromptcredentialonce:i:1\r\n\
drivestoredirect:s:\r\nredirectclipboard:i:1\r\nredirectprinters:i:1\r\n\
enablecredsspsupport:i:1\r\n";
        let text = format!("full address:s:localhost:3389\r\n{REAL_SHAPE}");
        let got = parse(text.as_bytes()).expect("a file with no gateway must be readable");
        assert_eq!(got.host.as_deref(), Some("localhost"));
        assert_eq!(got.port, Some(3389));
        assert_eq!(got.desktop, Some((1920, 1080)));
        assert_eq!(got.depth, Some(super::super::Depth::Bpp32));
        assert!(got.applied.contains(&"full address".to_owned()));
        assert!(
            got.not_applied.contains(&"gatewayusagemethod".to_owned()),
            "auto-detect is not applied, and the form says so"
        );
        assert!(!got.applied.contains(&"gatewayusagemethod".to_owned()));
        assert!(got.not_applied.contains(&"redirectclipboard".to_owned()));
        // The explicit gateway strategies stay refusals.
        for bad in [
            "gatewayusagemethod:i:1\r\n",
            "gatewayusagemethod:i:2\r\n",
            "gatewayusagemethod:i:3\r\n",
            "gatewayusagemethod:i:9\r\n",
            "gatewayhostname:s:gw.example\r\n",
        ] {
            assert_eq!(
                parse(format!("full address:s:localhost\r\n{bad}").as_bytes()),
                Err(FileError::GatewayUnsupported),
                "{bad}"
            );
        }
    }

    #[test]
    fn shape_errors_stop_the_import_instead_of_being_skipped() {
        let with = |extra: &str| parse(format!("full address:s:h\r\n{extra}").as_bytes());
        assert_eq!(with("noseparator\r\n"), Err(FileError::BadLine(2)));
        assert_eq!(with(":i:1\r\n"), Err(FileError::BadLine(2)));
        assert_eq!(with("key:x:1\r\n"), Err(FileError::BadType(2)));
        assert_eq!(with("desktopwidth:i:\r\n"), Err(FileError::BadValue(2)));
        assert_eq!(with("desktopwidth:i:12a\r\n"), Err(FileError::BadValue(2)));
        assert_eq!(
            with("desktopwidth:i:1024\r\ndesktopwidth:i:1280\r\n"),
            Err(FileError::Duplicate(3))
        );
        assert_eq!(with("session bpp:i:15\r\n"), Err(FileError::BadValue(2)));
        assert_eq!(
            with("desktopwidth:i:1024\r\n"),
            Err(FileError::BadValue(2)),
            "half a size is not a size"
        );
        assert_eq!(
            with("desktopheight:i:768\r\ndesktopwidth:i:1024\r\n")
                .map(|i| i.desktop)
                .unwrap(),
            Some((1024, 768)),
            "order does not matter"
        );
    }

    #[test]
    fn a_size_the_tab_cannot_request_is_kept_but_not_offered_as_a_resolution() {
        let got =
            parse(b"full address:s:h\r\ndesktopwidth:i:1366\r\ndesktopheight:i:768\r\n").unwrap();
        assert_eq!(got.desktop, Some((1366, 768)));
        assert_eq!(got.resolution, None);
        assert!(got.applied.contains(&"desktopwidth".to_owned()));
    }

    #[test]
    fn the_same_unapplied_key_is_named_once_and_an_unknown_key_is_named_too() {
        let got = parse(
            b"full address:s:h\r\nredirectclipboard:i:1\r\nredirectclipboard:i:0\r\n\
              some future key:s:value\r\n",
        )
        .unwrap();
        assert_eq!(
            got.not_applied,
            vec!["redirectclipboard".to_owned(), "some future key".to_owned()]
        );
        assert!(got.applied.contains(&"full address".to_owned()));
        assert!(!got.applied.contains(&"redirectclipboard".to_owned()));
    }

    #[test]
    fn size_and_line_limits_are_refused_before_anything_is_applied() {
        assert_eq!(parse(&vec![b'a'; MAX_BYTES + 1]), Err(FileError::TooLarge));
        let many = format!(
            "full address:s:h\r\n{}",
            "unused key:s:v\r\n".repeat(MAX_LINES)
        );
        assert_eq!(parse(many.as_bytes()), Err(FileError::TooManyLines));
    }
}
