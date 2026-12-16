//! Pinned RDP certificates as the windows show and revoke them.
//!
//! The store owns the file; this module owns the one record format the UI and
//! the command line share, so a row can never be read one way and revoked
//! another. Nothing here touches the disk, the network or a secret: the record
//! holds a host, a port and a public SHA-256 fingerprint.
//!
//! Masking shows eight leading and four trailing hex digits. The middle of the
//! value never reaches a screen unless the person asks for the full form to
//! compare it with an administrator: a list of full fingerprints is a list of
//! values that can be copied from a screenshot.

/// UI record budget in bytes. A valid store may contain more pins than fit.
pub const MAX_RECORD: usize = 64 * 1024;

/// Shown instead of a fingerprint that cannot be parsed.
pub const INVALID: &str = "SHA256:invalid";

/// One pinned certificate: the exact address it is pinned to and the public
/// SHA-256 of the leaf.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pin {
    pub host: String,
    pub port: u16,
    pub fingerprint: String,
}

impl Pin {
    /// The address a pin is bound to. Two rows with the same key but a
    /// different fingerprint are a conflict the window must show, not hide.
    pub fn address(&self) -> (String, u16) {
        (self.host.clone(), self.port)
    }
}

/// Eight leading and four trailing hex digits of a `SHA256:` fingerprint,
/// grouped by bytes. The input's case is preserved; a value that is not a
/// SHA-256 fingerprint yields [`INVALID`] instead of a slice of itself, so a
/// malformed row never leaks partial junk into the window.
pub fn mask(fingerprint: &str) -> String {
    let hex = fingerprint.strip_prefix("SHA256:").unwrap_or(fingerprint);
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return INVALID.to_owned();
    }
    let group = |s: &str| {
        s.as_bytes()
            .chunks(2)
            .map(|c| std::str::from_utf8(c).unwrap_or("??"))
            .collect::<Vec<_>>()
            .join(":")
    };
    format!("SHA256:{}…{}", group(&hex[..8]), group(&hex[60..]))
}

/// SSH uses unpadded base64 rather than the hex used by RDP certificates.
/// Keep the same eight and four characters in the trust list and diagnostics.
pub fn mask_ssh(fingerprint: &str) -> String {
    match fingerprint.strip_prefix("SHA256:") {
        Some(s)
            if s.len() == 43
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/')) =>
        {
            format!("SHA256:{}…{}", &s[..8], &s[39..])
        }
        _ => INVALID.to_owned(),
    }
}

/// Whether a fingerprint has the exact shape the store writes: the `SHA256:`
/// prefix and 64 hex digits. Only the shape is checked here; the store remains
/// the authority that a pin actually exists.
pub fn fingerprint_ok(fingerprint: &str) -> bool {
    fingerprint
        .strip_prefix("SHA256:")
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// One record line per pin: host, port and the stored fingerprint, tab
/// separated. Hosts may contain colons (IPv6 literals) and never contain a
/// tab, so a tab is the only safe separator. Rows arrive already sorted from
/// the store; the order is kept as given. Return `None` rather than a prefix
/// if the complete record would exceed the byte budget.
pub fn encode(rows: &[(String, u16, String)]) -> Option<String> {
    let mut out = String::new();
    let mut remaining = MAX_RECORD;
    for (host, port, fingerprint) in rows {
        let port = port.to_string();
        remaining = [host.len(), port.len(), fingerprint.len(), 3]
            .into_iter()
            .try_fold(remaining, usize::checked_sub)?;
        out.push_str(host);
        out.push('\t');
        out.push_str(&port);
        out.push('\t');
        out.push_str(fingerprint);
        out.push('\n');
    }
    Some(out)
}

/// Whether a record line carries an address the store could have written: the
/// same shape the store's own `check_host` enforces on the way in. A row with a
/// space, a control byte or a non-ASCII letter is a damaged record rather than
/// an address, and offering a revoke for it would name something the store
/// never held.
pub fn host_ok(host: &str, port: u16) -> bool {
    port != 0
        && !host.is_empty()
        && host.len() <= 255
        && host.bytes().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'[' | b']' | b'-')
        })
}

/// Parses a record into rows. A line that does not hold exactly three
/// tab-separated fields with a port in 1..=65535 and a well-formed fingerprint
/// is skipped whole: a half-read row would offer a revoke for an address the
/// store never held. Never panics and never allocates more than the input
/// allows.
pub fn parse(record: &str) -> Vec<Pin> {
    let mut rows = Vec::new();
    for line in record.lines() {
        let mut parts = line.split('\t');
        let (Some(host), Some(port), Some(fingerprint), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Ok(port) = port.parse::<u16>() else {
            continue;
        };
        if !host_ok(host, port) || !fingerprint_ok(fingerprint) {
            continue;
        }
        rows.push(Pin {
            host: host.to_owned(),
            port,
            fingerprint: fingerprint.to_owned(),
        });
    }
    rows
}

/// Addresses that carry more than one distinct fingerprint. One of them is a
/// leftover from an earlier certificate; until a person revokes it, the window
/// must say so rather than show two rows that look equally current.
pub fn conflicts(rows: &[Pin]) -> Vec<(String, u16)> {
    let mut out: Vec<(String, u16)> = Vec::new();
    for row in rows {
        let same = rows
            .iter()
            .filter(|other| other.host == row.host && other.port == row.port)
            .count();
        let distinct = rows
            .iter()
            .find(|other| {
                other.host == row.host
                    && other.port == row.port
                    && other.fingerprint != row.fingerprint
            })
            .is_some();
        if same > 1 && distinct {
            let address = row.address();
            if !out.contains(&address) {
                out.push(address);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "SHA256:00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
    const B: &str = "SHA256:ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100";

    #[test]
    fn masking_keeps_the_head_and_the_tail_and_drops_the_middle() {
        let masked = mask(A);
        assert_eq!(masked, "SHA256:00:11:22:33…ee:ff");
        // The tail comes from the end of the value, not from position 8..12.
        assert!(masked.ends_with("ee:ff"));
        assert!(!masked.contains("44:55"));
        assert_eq!(masked.len(), "SHA256:".len() + 11 + "…".len() + 5);
    }

    #[test]
    fn masking_never_slices_a_value_it_does_not_understand() {
        for bad in [
            String::new(),
            "SHA256:".to_owned(),
            "SHA256:00".to_owned(),
            "a".repeat(63),
            "a".repeat(65),
            "SHA256:zz112233445566778899aabbccddeeff00112233445566778899aabbccddeeff".to_owned(),
            "кириллица-вместо-отпечатка".to_owned(),
        ] {
            assert_eq!(mask(&bad), INVALID, "input {bad:?}");
        }
        // The bare form without the prefix is accepted, as the command line does.
        assert!(mask(&A["SHA256:".len()..]).starts_with("SHA256:00:11"));
    }

    #[test]
    fn a_record_round_trips_and_keeps_ipv6_hosts_whole() {
        let rows = vec![
            ("a.example".to_owned(), 3389u16, A.to_owned()),
            ("[2001:db8::1]".to_owned(), 65535, B.to_owned()),
        ];
        let text = encode(&rows).unwrap();
        assert_eq!(text.lines().count(), 2);
        let back = parse(&text);
        assert_eq!(back.len(), 2);
        assert_eq!(back[1].host, "[2001:db8::1]");
        assert_eq!(back[1].port, 65535);
        assert_eq!(back[1].fingerprint, B);
        assert_eq!(back, parse(&encode(&rows).unwrap()));
    }

    #[test]
    fn a_damaged_record_drops_the_whole_row_and_never_panics() {
        let text = format!(
            "ok.example\t3389\t{A}\n\nonly-two\t3389\nfour\t3389\t{A}\textra\n\
             \t3389\t{A}\nempty.host\t0\t{A}\nbig.port\t65536\t{A}\n\
             not.a.port\tnotaport\t{A}\nbad.fp\t3389\tSHA256:1234\n\
             mangled кириллица\t3389\t{A}\n"
        );
        let rows = parse(&text);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].host, "ok.example");
        assert!(parse("").is_empty());
        assert!(parse("\n\n\n").is_empty());
    }

    #[test]
    fn an_empty_record_is_an_empty_list_and_encoding_caps_its_size() {
        assert_eq!(encode(&[]).as_deref(), Some(""));
        let many: Vec<(String, u16, String)> = (0..4000)
            .map(|i| (format!("host{i}.example"), 3389, A.to_owned()))
            .collect();
        assert!(encode(&many).is_none());
    }

    #[test]
    fn pin_limit_counts_utf8_bytes_ports_and_separators_before_appending() {
        let mut rows = [
            ("a".into(), 1, "b".into()),
            ("é".into(), 65535, "x".repeat(MAX_RECORD - 16)),
        ];
        let expected = format!("a\t1\tb\né\t65535\t{}\n", rows[1].2);
        assert_eq!(expected.len(), MAX_RECORD);
        assert_eq!(encode(&rows), Some(expected));
        rows[1].2.push('x');
        assert!(encode(&rows).is_none());
        rows[0].0 = "x".repeat(MAX_RECORD);
        assert!(encode(&rows[..1]).is_none());
    }

    #[test]
    fn two_fingerprints_for_one_address_are_reported_as_a_conflict() {
        let rows = vec![
            Pin {
                host: "a".into(),
                port: 3389,
                fingerprint: A.into(),
            },
            Pin {
                host: "a".into(),
                port: 3389,
                fingerprint: B.into(),
            },
            Pin {
                host: "b".into(),
                port: 3389,
                fingerprint: A.into(),
            },
            Pin {
                host: "c".into(),
                port: 3389,
                fingerprint: A.into(),
            },
            Pin {
                host: "c".into(),
                port: 3389,
                fingerprint: A.into(),
            },
        ];
        assert_eq!(conflicts(&rows), vec![("a".to_owned(), 3389)]);
        assert!(conflicts(&[]).is_empty());
    }
}
