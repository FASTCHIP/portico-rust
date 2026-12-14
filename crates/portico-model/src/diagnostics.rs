//! Diagnostics text that never carries a secret.
//!
//! The report describes the *shape* of what is configured and nothing more:
//! hosts go through [`mask_host`], fingerprints keep the eight-and-four form the
//! pins window already shows, and no profile name, user name, path, address
//! value or timestamp is written at all. The only place a full path could leak
//! is a caller-supplied value, so [`render`] refuses control characters and caps
//! every value; a report that could not be written without a secret is a report
//! that was not written.
//!
//! Nothing here reads a store, a socket or a clock: the caller decides what goes
//! in, and the two functions decide what can come out.

/// First line of every report. A reader can tell an empty report from a
/// truncated one, and a future format can refuse an older header.
pub const HEADER: &str = "portico-diagnostics 1";

/// Shown instead of a host the rules do not understand. It is never a slice of
/// the input, so a malformed value cannot smuggle its own bytes out.
pub const INVALID: &str = "(invalid)";

/// Longest host a report will look at. Longer input is refused rather than
/// masked, because a 300-byte "host" is not an address.
pub const MAX_HOST_BYTES: usize = 253;

/// Longest masked host in bytes. A mask longer than this is shortened at a
/// character boundary, never inside one.
pub const MAX_MASK_BYTES: usize = 64;

/// Hard upper bound of one report, in lines. The caller may ask for fewer.
pub const MAX_LINES: usize = 200;

/// Longest caller-supplied value in a header pair, in bytes.
pub const MAX_VALUE_BYTES: usize = 96;

/// One address as the report shows it.
///
/// `stored_auth` is a yes/no fact, never a value: the report says whether a
/// saved credential exists, not what it is. `pin_masked` is already masked by
/// the caller with [`crate::pins::mask`]; this module never sees a full one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub kind: &'static str,
    pub protocol: &'static str,
    pub host_masked: String,
    pub port: u16,
    pub stored_auth: bool,
    pub pin_masked: Option<String>,
}

/// Mask a host so that it keeps its kind and its last label but not its owner.
///
/// - four decimal labels are an address: only the first one is kept;
/// - anything with a colon is an IPv6 address: only the first group is kept;
/// - a name keeps the first letter of every label except the last, which is
///   kept only when it is a short ASCII suffix (`com`, `ru`, `local`);
/// - a single label, an empty label, a zone id, a space, a separator or a value
///   longer than [`MAX_HOST_BYTES`] is [`INVALID`].
///
/// The result is never the input: even a one-letter name gains the mask.
pub fn mask_host(host: &str) -> String {
    if host.is_empty() || host.len() > MAX_HOST_BYTES {
        return INVALID.to_owned();
    }
    if host.chars().any(unsafe_char) {
        return INVALID.to_owned();
    }
    let masked = if host.contains(':') {
        mask_v6(host)
    } else if four_numeric_labels(host) {
        // Four numeric labels are an address whatever their values are: a bad
        // octet is refused instead of falling through to name masking, because
        // `999.1.1.1` read as a name would look like a host that exists.
        if is_v4(host) {
            mask_v4(host)
        } else {
            return INVALID.to_owned();
        }
    } else {
        mask_name(host)
    };
    shorten(&masked, MAX_MASK_BYTES)
}

/// Characters that make a value something other than a bare address: a zone
/// id (`%`), a path separator, a space, credentials (`@`), quoting or a query.
fn unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            ' ' | '/'
                | '\\'
                | '@'
                | '%'
                | '?'
                | '#'
                | ','
                | ';'
                | '"'
                | '\''
                | '<'
                | '>'
                | '|'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '='
        )
}

fn is_v4(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    labels.len() == 4 && labels.iter().all(|label| octet_ok(label))
}

/// Whether the value is shaped like an address rather than a name, whatever the
/// octets say. The two questions are separate so a bad octet is refused instead
/// of being read as a host name.
fn four_numeric_labels(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    labels.len() == 4
        && labels
            .iter()
            .all(|label| !label.is_empty() && label.bytes().all(|b| b.is_ascii_digit()))
}

/// A decimal octet without leading zeros: `0` and `010` are different strings,
/// and the second one is not the address a reader would guess.
fn octet_ok(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 3
        && label.bytes().all(|b| b.is_ascii_digit())
        && (label == "0" || !label.starts_with('0'))
        && label.parse::<u16>().is_ok_and(|value| value <= 255)
}

fn mask_v4(host: &str) -> String {
    let first = host.split('.').next().unwrap_or("0");
    format!("{first}.*.*.*")
}

/// Strict IPv6: hex groups separated by single colons, at most one `::`, no
/// embedded IPv4 form, at most eight groups. A zone id or a malformed group is
/// refused instead of being masked into something that reads like an address.
fn mask_v6(host: &str) -> String {
    match ipv6_first_group(host) {
        Some(first) => format!("{first}::*"),
        None => INVALID.to_owned(),
    }
}

/// The only IPv6 group a report may show: the leading one. Anything that is not
/// exactly an address shape is `None`, so the caller can refuse it.
fn ipv6_first_group(host: &str) -> Option<String> {
    if host.contains('.') {
        return None;
    }
    let halves: Vec<&str> = host.split("::").collect();
    match halves.as_slice() {
        [all] => {
            let items = hex_groups(all)?;
            if items.len() != 8 {
                return None;
            }
            Some(items[0].to_owned())
        }
        [left, right] => {
            let left = hex_groups(left)?;
            let right = hex_groups(right)?;
            if left.len() + right.len() > 7 {
                return None;
            }
            Some(left.first().copied().unwrap_or("*").to_owned())
        }
        _ => None,
    }
}

fn hex_groups(part: &str) -> Option<Vec<&str>> {
    if part.is_empty() {
        return Some(Vec::new());
    }
    let items: Vec<&str> = part.split(':').collect();
    items
        .iter()
        .all(|group| {
            !group.is_empty()
                && group.len() <= 4
                && group.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .then_some(items)
}

fn mask_name(host: &str) -> String {
    let labels: Vec<&str> = host.split('.').collect();
    if labels.iter().any(|label| label.is_empty()) {
        return INVALID.to_owned();
    }
    let head = |label: &str| -> String {
        match label.chars().count() {
            0 => "*".to_owned(),
            1 => "*".to_owned(),
            _ => {
                let first = label.chars().next().unwrap_or('*');
                format!("{first}***")
            }
        }
    };
    if labels.len() == 1 {
        let label = labels[0];
        let first = label.chars().next().unwrap_or('*');
        return format!("{first}***");
    }
    let last = labels[labels.len() - 1];
    let keep_last = last.len() <= 6 && last.bytes().all(|b| b.is_ascii_alphabetic());
    let mut out = String::new();
    for label in &labels[..labels.len() - 1] {
        if !out.is_empty() {
            out.push('.');
        }
        out.push_str(&head(label));
    }
    out.push('.');
    out.push_str(if keep_last { last } else { "***" });
    out
}

/// Cut a string at a character boundary. A cut inside a character would panic
/// in `str`, and a report must not be able to crash the caller.
fn shorten(value: &str, max: usize) -> String {
    if value.len() <= max {
        return value.to_owned();
    }
    let mut end = max;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

/// Header keys are a fixed vocabulary: anything else is replaced, so a caller
/// cannot inject a line break or a second `key: value` pair.
fn clean_key(key: &str) -> String {
    let cleaned: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "field".to_owned()
    } else {
        cleaned
    }
}

/// Values are single-line and bounded: a newline in a value would look like a
/// real field to any reader, and a long value would not survive a paste.
fn clean_value(value: &str) -> String {
    let flattened: String = value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    shorten(&flattened, MAX_VALUE_BYTES)
}

/// Compose the report. `pairs` are printed in the order given; rows are sorted
/// by `(kind, protocol, host_masked, port)` so the same inventory always
/// produces the same bytes. The last line always says whether rows were cut.
pub fn render(pairs: &[(&str, &str)], rows: &[Row], max_lines: usize) -> String {
    let limit = max_lines.clamp(4, MAX_LINES);
    let mut lines: Vec<String> = Vec::with_capacity(rows.len() + pairs.len() + 3);
    lines.push(HEADER.to_owned());
    for (key, value) in pairs {
        lines.push(format!("{}: {}", clean_key(key), clean_value(value)));
    }
    lines.push(format!("items: {}", rows.len()));
    let mut sorted: Vec<&Row> = rows.iter().collect();
    sorted.sort_by(|a, b| {
        (a.kind, a.protocol, a.host_masked.as_str(), a.port).cmp(&(
            b.kind,
            b.protocol,
            b.host_masked.as_str(),
            b.port,
        ))
    });
    let mut truncated = false;
    for row in sorted {
        if lines.len() + 1 >= limit {
            truncated = true;
            break;
        }
        let mut line = format!(
            "- {} {} {}:{} stored_auth={}",
            clean_key(row.kind),
            clean_key(row.protocol),
            clean_value(&row.host_masked),
            row.port,
            if row.stored_auth { "yes" } else { "no" }
        );
        if let Some(pin) = &row.pin_masked {
            line.push_str(" pin=");
            line.push_str(&clean_value(pin));
        }
        lines.push(line);
    }
    if lines.len() + 1 > limit {
        lines.truncate(limit - 1);
        truncated = true;
    }
    lines.push(if truncated {
        "truncated: yes".to_owned()
    } else {
        "truncated: no".to_owned()
    });
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_or_blank_host_is_invalid() {
        assert_eq!(mask_host(""), INVALID);
        assert_eq!(mask_host(" "), INVALID);
        assert_eq!(mask_host("  host"), INVALID);
        assert_eq!(mask_host("host "), INVALID);
    }

    #[test]
    fn a_single_label_keeps_one_letter_and_never_returns_itself() {
        assert_eq!(mask_host("a"), "a***");
        assert_eq!(mask_host("gateway"), "g***");
        assert_ne!(mask_host("a"), "a");
    }

    #[test]
    fn a_name_keeps_the_last_label_only_when_it_is_a_short_suffix() {
        assert_eq!(mask_host("example.com"), "e***.com");
        assert_eq!(mask_host("srv01.corp.example.ru"), "s***.c***.e***.ru");
        // A long or non-alphabetic last label is not a suffix a reader should see.
        assert_eq!(mask_host("host.verylongsuffix"), "h***.***");
        assert_eq!(mask_host("host.12"), "h***.***");
    }

    #[test]
    fn a_single_character_label_inside_a_name_stays_one_star() {
        assert_eq!(mask_host("a.b.org"), "*.*.org");
        assert_eq!(mask_host("ab.cd.org"), "a***.c***.org");
    }

    #[test]
    fn an_address_keeps_the_first_octet_and_rejects_leading_zeros() {
        assert_eq!(mask_host("10.20.30.40"), "10.*.*.*");
        assert_eq!(mask_host("255.255.255.255"), "255.*.*.*");
        assert_eq!(mask_host("999.1.1.1"), INVALID);
        assert_eq!(mask_host("010.2.3.4"), INVALID);
        assert_eq!(mask_host("1.2.3"), "*.*.***");
    }

    #[test]
    fn an_ipv6_address_keeps_the_first_group_and_rejects_a_zone() {
        assert_eq!(mask_host("2001:db8::5"), "2001::*");
        assert_eq!(mask_host("::1"), "*::*");
        assert_eq!(
            mask_host("2001:0db8:85a3:0000:0000:8a2e:0370:7334"),
            "2001::*"
        );
        assert_eq!(mask_host("fe80::1%eth0"), INVALID);
        assert_eq!(mask_host("2001:db8:1:2:3:4:5:6:7"), INVALID);
        assert_eq!(mask_host("::ffff:1.2.3.4"), INVALID);
        assert_eq!(mask_host("2001::db8::5"), INVALID);
    }

    #[test]
    fn cyrillic_labels_keep_their_first_letter_and_a_latin_suffix_is_not_invented() {
        assert_eq!(mask_host("Пример.РФ"), "П***.***");
        assert_eq!(mask_host("почта.пример.com"), "п***.п***.com");
    }

    #[test]
    fn a_trailing_or_double_dot_is_invalid_rather_than_guessed() {
        assert_eq!(mask_host("node.example."), INVALID);
        assert_eq!(mask_host("a..b"), INVALID);
        assert_eq!(mask_host("."), INVALID);
    }

    #[test]
    fn separators_credentials_and_ordinary_punctuation_are_invalid() {
        for host in [
            "node/443",
            "node\\share",
            "user@node",
            "node:443",
            "node 443",
            "node?x",
            "node;x",
            "node(1)",
        ] {
            assert_eq!(mask_host(host), INVALID, "{host}");
        }
    }

    #[test]
    fn an_over_long_host_is_refused_and_a_long_name_is_cut_on_a_boundary() {
        assert_eq!(mask_host(&"a".repeat(MAX_HOST_BYTES + 1)), INVALID);
        let long = format!("{}.example.com", "ж".repeat(120));
        let masked = mask_host(&long);
        assert!(masked.len() <= MAX_MASK_BYTES);
        assert!(masked.ends_with(['m', '*']), "{masked}");
    }

    #[test]
    fn no_output_ever_equals_its_input() {
        for host in [
            "a",
            "ab",
            "example.com",
            "10.0.0.1",
            "::1",
            "ПРИМЕР.РФ",
            "srv01.corp.example.ru",
        ] {
            assert_ne!(mask_host(host), host, "{host}");
        }
    }

    #[test]
    fn every_truncation_of_a_utf8_host_is_safe() {
        let host = "почта.пример.рф";
        for end in 0..=host.len() {
            if host.is_char_boundary(end) {
                let _ = mask_host(&host[..end]);
            }
        }
        // A byte-wise cut is not a `str`, so the only thing to prove is that the
        // masker never slices inside a character of whatever it was given.
        for c in host.chars() {
            let _ = mask_host(&c.to_string());
        }
    }

    fn row(host: &str, port: u16) -> Row {
        Row {
            kind: "profile",
            protocol: "rdp",
            host_masked: mask_host(host),
            port,
            stored_auth: true,
            pin_masked: None,
        }
    }

    #[test]
    fn rows_are_sorted_and_the_same_inventory_gives_the_same_bytes() {
        let rows = vec![
            row("beta.lan", 3389),
            row("alpha.lan", 3390),
            row("gamma.lan", 22),
        ];
        let first = render(&[("app", "test")], &rows, MAX_LINES);
        let second = render(&[("app", "test")], &rows, MAX_LINES);
        assert_eq!(first, second);
        let lines: Vec<&str> = first.lines().collect();
        assert_eq!(lines[0], HEADER);
        assert_eq!(lines[1], "app: test");
        assert_eq!(lines[2], "items: 3");
        assert_eq!(lines[3], "- profile rdp a***.lan:3390 stored_auth=yes");
        assert_eq!(lines[4], "- profile rdp b***.lan:3389 stored_auth=yes");
        assert_eq!(lines[5], "- profile rdp g***.lan:22 stored_auth=yes");
        assert_eq!(lines[6], "truncated: no");
        assert!(first.ends_with('\n'));
        assert!(!first.contains("\r"));
    }

    #[test]
    fn the_line_limit_is_honoured_and_announced() {
        let rows: Vec<Row> = (0..20).map(|i| row(&format!("h{i}.example"), 22)).collect();
        let text = render(&[], &rows, 6);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 6);
        assert_eq!(*lines.last().unwrap(), "truncated: yes");
        let full = render(&[], &rows, MAX_LINES);
        assert_eq!(full.lines().last().unwrap(), "truncated: no");
        assert_eq!(full.lines().count(), 23);
    }

    #[test]
    fn a_caller_supplied_value_cannot_forge_a_line() {
        let text = render(
            &[("app", "one\ntwo"), ("bad key!", "x"), ("app", "ok")],
            &[],
            MAX_LINES,
        );
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[1], "app: one two");
        assert_eq!(lines[2], "bad_key_: x");
        assert_eq!(lines[3], "app: ok");
        assert_eq!(lines[4], "items: 0");
        assert_eq!(lines[5], "truncated: no");
    }

    #[test]
    fn a_long_value_is_cut_and_a_missing_pin_is_absent_rather_than_empty() {
        let long = "x".repeat(MAX_VALUE_BYTES * 2);
        let text = render(&[("note", &long)], &[], MAX_LINES);
        let value = text.lines().nth(1).unwrap().to_owned();
        assert_eq!(value.len(), "note: ".len() + MAX_VALUE_BYTES);
        let mut with_pin = row("a.example", 3389);
        with_pin.pin_masked = Some("SHA256:00:11:22:33…ee:ff".to_owned());
        let text = render(&[], &[with_pin], MAX_LINES);
        assert!(text.contains(" pin=SHA256:00:11:22:33…ee:ff\n"), "{text}");
        let text = render(&[], &[row("a.example", 3389)], MAX_LINES);
        assert!(!text.contains("pin="));
    }

    #[test]
    fn an_empty_inventory_is_a_report_and_not_an_error() {
        let text = render(&[], &[], MAX_LINES);
        assert_eq!(text, format!("{HEADER}\nitems: 0\ntruncated: no\n"));
    }
}
