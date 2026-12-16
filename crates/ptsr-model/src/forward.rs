//! Saved SSH forward rules (plan item 6.1).
//!
//! A saved rule describes a port forward that rides an authenticated SSH
//! session. It therefore carries no user, no password, no key and no host of
//! its own: only loopback/destination ports and an optional remote destination.
//!
//! File layout, LF terminated, ASCII only. `name` and `remote_host` are
//! percent-encoded for `%20` (space) and `%25` (`%`) only:
//!
//! ```text
//! portico-forward;1
//! fwd-1 local my%20rule 1 2222 22 10.0.0.5
//! fwd-2 socks proxy 0 1080 0
//! ```
use std::fmt;

/// Hard cap on saved rules; one too many is a refusal, never a truncation.
pub const MAX_RULES: usize = 64;
/// Byte budget of the complete file, including header, escapes and newlines.
pub const MAX_FORWARD_RECORD: usize = 8192;

const HEADER: &str = "portico-forward;1";
const ID_MAX: usize = 32;
const NAME_MAX: usize = 64;
const HOST_MAX: usize = 255;
const FIELDS: usize = 7;

/// Which kind of forward a rule describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardKind {
    /// One loopback port forwarded to a fixed remote destination.
    Local,
    /// The loopback SOCKS5 proxy; it has no fixed destination.
    Socks,
}

impl ForwardKind {
    fn token(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Socks => "socks",
        }
    }

    fn parse_token(token: &str) -> Result<Self, ForwardError> {
        match token {
            "local" => Ok(Self::Local),
            "socks" => Ok(Self::Socks),
            _ => Err(ForwardError::BadKind),
        }
    }
}

/// Why a rule or a rule list was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForwardError {
    TooMany,
    BadId,
    BadName,
    BadPort,
    BadHost,
    BadKind,
    /// 1-based line number inside the stored text, header included.
    BadLine(u32),
    DuplicateId(String),
}

impl fmt::Display for ForwardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooMany => f.write_str("too many saved forward rules"),
            Self::BadId => f.write_str("forward id must be 1-32 lowercase letters, digits or '-'"),
            Self::BadName => f.write_str("forward name must be 1-64 printable characters"),
            Self::BadPort => f.write_str("forward port must be 1-65535 (socks: 0)"),
            Self::BadHost => f.write_str("forward destination is not a valid host"),
            Self::BadKind => f.write_str("forward kind must be local or socks"),
            Self::BadLine(line) => write!(f, "malformed forward rule on line {line}"),
            Self::DuplicateId(id) => write!(f, "saved forward rule {id} already exists"),
        }
    }
}

impl std::error::Error for ForwardError {}

/// One saved forward rule. Every invariant is enforced by [`ForwardRule::new`]
/// and again on parse, so an instance is always consistent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardRule {
    pub id: String,
    pub kind: ForwardKind,
    pub name: String,
    pub auto_start: bool,
    pub local_port: u16,
    pub remote_port: u16,
    pub remote_host: String,
}

impl ForwardRule {
    /// Trims `name` and refuses anything that would not survive a roundtrip.
    pub fn new(
        id: &str,
        kind: ForwardKind,
        name: &str,
        auto_start: bool,
        local_port: u16,
        remote_port: u16,
        remote_host: &str,
    ) -> Result<Self, ForwardError> {
        let name = name.trim();
        if !valid_id(id) {
            return Err(ForwardError::BadId);
        }
        if !valid_name(name) {
            return Err(ForwardError::BadName);
        }
        if local_port == 0 {
            return Err(ForwardError::BadPort);
        }
        match kind {
            ForwardKind::Local => {
                if remote_port == 0 {
                    return Err(ForwardError::BadPort);
                }
                if !valid_host(remote_host) {
                    return Err(ForwardError::BadHost);
                }
            }
            ForwardKind::Socks => {
                // The proxy has no fixed destination, so both fields stay default.
                if remote_port != 0 {
                    return Err(ForwardError::BadPort);
                }
                if !remote_host.is_empty() {
                    return Err(ForwardError::BadHost);
                }
            }
        }
        Ok(Self {
            id: id.to_string(),
            kind,
            name: name.to_string(),
            auto_start,
            local_port,
            remote_port,
            remote_host: remote_host.to_string(),
        })
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= ID_MAX
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= NAME_MAX && name.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= HOST_MAX
        && host
            .bytes()
            .all(|b| (0x21..=0x7e).contains(&b) && b != b'/' && b != b':')
}

/// Percent-encodes only space and '%', so the single-space separator stays
/// unambiguous while every other printable byte stays readable.
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b' ' => out.push_str("%20"),
            b'%' => out.push_str("%25"),
            other => out.push(other as char),
        }
    }
    out
}

/// Reverses [`encode`]; a '%' that does not start a known escape is refused.
fn decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let escape = bytes.get(index + 1..index + 3)?;
            out.push(match escape {
                b"20" => b' ',
                b"25" => b'%',
                _ => return None,
            });
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn parse_rule(line: &str, number: u32) -> Result<ForwardRule, ForwardError> {
    let bad = || ForwardError::BadLine(number);
    let fields: Vec<&str> = line.split(' ').collect();
    let kind = ForwardKind::parse_token(fields.get(1).ok_or_else(bad)?)?;
    // A socks line has no destination field; a trailing space left by an older
    // record is still accepted, but the render no longer writes it.
    let fields = match (kind, fields.len()) {
        (ForwardKind::Socks, 6) => {
            let mut fields = fields;
            fields.push("");
            fields
        }
        (_, FIELDS) => fields,
        _ => return Err(bad()),
    };
    let rule = ForwardRule::new(
        fields[0],
        kind,
        &decode(fields[2]).ok_or(ForwardError::BadLine(number))?,
        match fields[3] {
            "1" => true,
            "0" => false,
            _ => return Err(ForwardError::BadLine(number)),
        },
        fields[4]
            .parse::<u16>()
            .map_err(|_| ForwardError::BadLine(number))?,
        fields[5]
            .parse::<u16>()
            .map_err(|_| ForwardError::BadLine(number))?,
        &decode(fields[6]).ok_or(ForwardError::BadLine(number))?,
    )
    .map_err(|_| ForwardError::BadLine(number))?;
    Ok(rule)
}

/// An ordered list of saved rules. Insertion order is preserved: no sorting,
/// no de-duplication, no implicit replacement.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForwardList(Vec<ForwardRule>);

impl ForwardList {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &ForwardRule> {
        self.0.iter()
    }

    pub fn get(&self, id: &str) -> Option<&ForwardRule> {
        self.0.iter().find(|rule| rule.id == id)
    }

    /// Appends a rule after re-checking its invariants and identity.
    pub fn add(&mut self, rule: ForwardRule) -> Result<(), ForwardError> {
        let checked = ForwardRule::new(
            &rule.id,
            rule.kind,
            &rule.name,
            rule.auto_start,
            rule.local_port,
            rule.remote_port,
            &rule.remote_host,
        )?;
        if self.get(&checked.id).is_some() {
            return Err(ForwardError::DuplicateId(checked.id));
        }
        if self.0.len() >= MAX_RULES {
            return Err(ForwardError::TooMany);
        }
        self.0.push(checked);
        Ok(())
    }

    /// `true` only when a rule was removed; a missing id changes nothing.
    pub fn remove(&mut self, id: &str) -> bool {
        match self.0.iter().position(|rule| rule.id == id) {
            Some(index) => {
                self.0.remove(index);
                true
            }
            None => false,
        }
    }

    /// `false` for an unknown id.
    pub fn set_auto_start(&mut self, id: &str, on: bool) -> bool {
        match self.0.iter_mut().find(|rule| rule.id == id) {
            Some(rule) => {
                rule.auto_start = on;
                true
            }
            None => false,
        }
    }

    /// Text form; empty list is exactly the header line.
    pub fn render(&self) -> String {
        let mut out = String::with_capacity(HEADER.len() + 1 + self.0.len() * 48);
        out.push_str(HEADER);
        out.push('\n');
        for rule in &self.0 {
            out.push_str(&rule.id);
            out.push(' ');
            out.push_str(rule.kind.token());
            out.push(' ');
            out.push_str(&encode(&rule.name));
            out.push(' ');
            out.push_str(if rule.auto_start { "1" } else { "0" });
            out.push(' ');
            out.push_str(&rule.local_port.to_string());
            out.push(' ');
            out.push_str(&rule.remote_port.to_string());
            // A socks rule has no destination, so its line ends with the port;
            // writing the empty host as a trailing space would only invite an
            // editor to strip it and break the record.
            if rule.kind == ForwardKind::Local {
                out.push(' ');
                out.push_str(&encode(&rule.remote_host));
            }
            out.push('\n');
        }
        out
    }

    /// Strict reader: a bad header, field count or value stops the whole read,
    /// so a partially understood file never reaches the transport.
    pub fn parse(text: &str) -> Result<Self, ForwardError> {
        let mut lines = text.split('\n');
        if lines.next() != Some(HEADER) {
            return Err(ForwardError::BadLine(1));
        }
        let body: Vec<&str> = lines.collect();
        let mut list = Self::new();
        for (offset, line) in body.iter().enumerate() {
            let number = offset as u32 + 2;
            if line.is_empty() {
                // The only empty line allowed is the one after the final newline.
                if body[offset..].iter().all(|rest| rest.is_empty()) {
                    break;
                }
                return Err(ForwardError::BadLine(number));
            }
            let rule = parse_rule(line, number)?;
            if list.get(&rule.id).is_some() {
                return Err(ForwardError::DuplicateId(rule.id));
            }
            if list.0.len() >= MAX_RULES {
                return Err(ForwardError::TooMany);
            }
            list.0.push(rule);
        }
        Ok(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(id: &str, name: &str, auto: bool, port: u16, host: &str) -> ForwardRule {
        ForwardRule::new(id, ForwardKind::Local, name, auto, port, 22, host).expect("valid rule")
    }

    fn socks(id: &str, port: u16) -> ForwardRule {
        ForwardRule::new(id, ForwardKind::Socks, "proxy", false, port, 0, "").expect("valid rule")
    }

    #[test]
    fn empty_list_roundtrips() {
        let list = ForwardList::new();
        assert_eq!(list.render(), "portico-forward;1\n");
        assert_eq!(ForwardList::parse(&list.render()), Ok(ForwardList::new()));
    }

    #[test]
    fn roundtrip_preserves_order_and_fields() {
        let mut list = ForwardList::new();
        list.add(local("fwd-1", "db", true, 15432, "10.0.0.5"))
            .expect("room");
        list.add(socks("fwd-2", 1080)).expect("room");
        list.add(local("fwd-3", "web", false, 8080, "example.internal"))
            .expect("room");
        let text = list.render();
        let parsed = ForwardList::parse(&text).expect("own output parses");
        assert_eq!(parsed, list);
        assert_eq!(parsed.render(), text);
        let ids: Vec<&str> = parsed.iter().map(|rule| rule.id.as_str()).collect();
        assert_eq!(ids, ["fwd-1", "fwd-2", "fwd-3"]);
    }

    #[test]
    fn space_and_percent_are_encoded() {
        let mut list = ForwardList::new();
        list.add(local("fwd-1", "my rule %", true, 2222, "host.example"))
            .expect("room");
        let text = list.render();
        let line = text.lines().nth(1).expect("one rule");
        assert!(line.contains("%20"));
        assert!(line.contains("%25"));
        assert!(!line.contains("my rule"));
        assert_eq!(ForwardList::parse(&text).expect("parses"), list);
    }

    #[test]
    fn caps_at_max_rules() {
        let mut list = ForwardList::new();
        for index in 0..MAX_RULES {
            list.add(socks(&format!("fwd-{index}"), 1080))
                .expect("room");
        }
        assert_eq!(list.len(), MAX_RULES);
        assert_eq!(
            list.add(socks("one-too-many", 1081)),
            Err(ForwardError::TooMany)
        );
        assert_eq!(list.len(), MAX_RULES);
    }

    #[test]
    fn duplicate_id_is_refused() {
        let mut list = ForwardList::new();
        list.add(socks("fwd-1", 1080)).expect("room");
        assert_eq!(
            list.add(socks("fwd-1", 1081)),
            Err(ForwardError::DuplicateId("fwd-1".to_string()))
        );
        assert_eq!(list.len(), 1);
        assert_eq!(list.get("fwd-1").map(|rule| rule.local_port), Some(1080));
    }

    #[test]
    fn socks_rejects_destination() {
        assert_eq!(
            ForwardRule::new("fwd-1", ForwardKind::Socks, "p", false, 1080, 0, "example"),
            Err(ForwardError::BadHost)
        );
        assert_eq!(
            ForwardRule::new("fwd-1", ForwardKind::Socks, "p", false, 1080, 22, ""),
            Err(ForwardError::BadPort)
        );
    }

    #[test]
    fn local_requires_destination() {
        assert_eq!(
            ForwardRule::new("fwd-1", ForwardKind::Local, "p", false, 2222, 22, ""),
            Err(ForwardError::BadHost)
        );
        assert_eq!(
            ForwardRule::new("fwd-1", ForwardKind::Local, "p", false, 2222, 0, "host"),
            Err(ForwardError::BadPort)
        );
    }

    #[test]
    fn port_zero_and_boundaries() {
        assert_eq!(socks_checked(0), Err(ForwardError::BadPort));
        assert!(socks_checked(u16::MAX).is_ok());
        assert_eq!(
            ForwardRule::new("fwd-1", ForwardKind::Local, "p", false, 0, 22, "host"),
            Err(ForwardError::BadPort)
        );
        assert!(
            ForwardRule::new(
                "fwd-1",
                ForwardKind::Local,
                "p",
                false,
                u16::MAX,
                u16::MAX,
                "host"
            )
            .is_ok()
        );
    }

    fn socks_checked(port: u16) -> Result<ForwardRule, ForwardError> {
        ForwardRule::new("fwd-1", ForwardKind::Socks, "p", false, port, 0, "")
    }

    #[test]
    fn bad_header_and_bad_line_numbers() {
        assert_eq!(
            ForwardList::parse("portico-forward;2\n"),
            Err(ForwardError::BadLine(1))
        );
        assert_eq!(ForwardList::parse(""), Err(ForwardError::BadLine(1)));
        let text = "portico-forward;1\nfwd-1 local db 1 2222 22 host\nfwd-2 local db 1 2222 host\n";
        assert_eq!(ForwardList::parse(text), Err(ForwardError::BadLine(3)));
    }

    #[test]
    fn unknown_kind_rejected() {
        assert_eq!(
            ForwardList::parse("portico-forward;1\nfwd-1 dynamic db 1 2222 22 host\n"),
            Err(ForwardError::BadKind)
        );
        assert_eq!(
            ForwardRule::new("fwd-1", ForwardKind::Local, "p", false, 1, 1, "a b"),
            Err(ForwardError::BadHost)
        );
    }

    #[test]
    fn set_and_remove_unknown_id_are_no_ops() {
        let mut list = ForwardList::new();
        list.add(socks("fwd-1", 1080)).expect("room");
        let before = list.clone();
        assert!(!list.set_auto_start("missing", true));
        assert!(!list.remove("missing"));
        assert_eq!(list, before);
        assert!(list.set_auto_start("fwd-1", true));
        assert!(list.remove("fwd-1"));
        assert!(list.is_empty());
    }

    #[test]
    fn control_characters_in_name_rejected() {
        assert_eq!(
            ForwardRule::new("fwd-1", ForwardKind::Socks, "p\u{7}", false, 1080, 0, ""),
            Err(ForwardError::BadName)
        );
        assert_eq!(
            ForwardRule::new("fwd-1", ForwardKind::Socks, "   ", false, 1080, 0, ""),
            Err(ForwardError::BadName)
        );
        assert_eq!(
            ForwardRule::new("fwd-1", ForwardKind::Socks, "кириллица", false, 1080, 0, ""),
            Err(ForwardError::BadName)
        );
    }

    #[test]
    fn bad_id_rejected() {
        for id in ["", "FWD-1", "fwd_1", "fwd 1"] {
            assert_eq!(
                ForwardRule::new(id, ForwardKind::Socks, "p", false, 1080, 0, ""),
                Err(ForwardError::BadId),
                "id {id:?}"
            );
        }
        assert!(
            ForwardRule::new(&"a".repeat(32), ForwardKind::Socks, "p", false, 1080, 0, "").is_ok()
        );
        assert_eq!(
            ForwardRule::new(&"a".repeat(33), ForwardKind::Socks, "p", false, 1080, 0, ""),
            Err(ForwardError::BadId)
        );
    }

    #[test]
    fn parse_rejects_duplicate_and_unencodable_percent() {
        let text = "portico-forward;1\nfwd-1 socks p 0 1080 0 \nfwd-1 socks p 0 1081 0 \n";
        assert_eq!(
            ForwardList::parse(text),
            Err(ForwardError::DuplicateId("fwd-1".to_string()))
        );
        assert_eq!(
            ForwardList::parse("portico-forward;1\nfwd-1 socks p%zz 0 1080 \n"),
            Err(ForwardError::BadLine(2))
        );
    }
}
